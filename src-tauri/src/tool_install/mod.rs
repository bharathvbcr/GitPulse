// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! In-app install / update of the `devmap` and `manvi` CLIs.
//!
//! Three-rung ladder (best available first):
//! 1. Already on PATH / saved config / explicit env override
//! 2. Prebuilt GitHub release pinned in `waylode-dist-manifest.json` (SHA-256 verified; mismatch refuses)
//! 3. Build from a local checkout (named in the environment, saved by Setup, or
//!    in a development build only, a sibling)
//!
//! Precedence for resolution: env → saved config → sibling (source, development
//! builds only) → PATH.
//! Progress streams via rate-limited `tool-install-progress` events.

pub mod companion;
pub mod compat;
pub mod components;
pub mod release;
pub mod runtime_catalog;

use crate::engine::git_cli;
use crate::engine::process::{self, BoundedRun};
use crate::ipc_error::CommandError;
use crate::ipc_error::IpcErrorKind;
use crate::tool_capability;
use crate::tool_config;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

/// Public clone / install URLs (constants — never taken from IPC).
pub const PUBLIC_DEVMAP_REPO: &str = "https://github.com/bharathvbcr/DevCouncil";
pub const PUBLIC_MANVI_REPO: &str = "https://github.com/bharathvbcr/Manvi";
pub const PUBLIC_DEVMAP_GIT: &str = "https://github.com/bharathvbcr/DevCouncil.git";
pub const PUBLIC_MANVI_GIT: &str = "https://github.com/bharathvbcr/Manvi.git";

/// Wall-clock budget for `cargo install` / `go install`.
pub const INSTALL_DEADLINE: Duration = Duration::from_secs(20 * 60);

/// Cap on captured install stdout/stderr combined tails.
pub const INSTALL_STDOUT_CAP: usize = 4 * 1024 * 1024;

const PROGRESS_MIN_INTERVAL: Duration = Duration::from_millis(150);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExternalTool {
    Devmap,
    Manvi,
}

impl ExternalTool {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Devmap => "devmap",
            Self::Manvi => "manvi",
        }
    }

    fn env_bin(self) -> &'static str {
        match self {
            Self::Devmap => "WAYLODE_DEVMAP_BIN",
            Self::Manvi => "WAYLODE_MANVI_BIN",
        }
    }

    fn legacy_env_bin(self) -> &'static str {
        match self {
            Self::Devmap => "GITPULSE_DEVMAP_BIN",
            Self::Manvi => "GITPULSE_MANVI_BIN",
        }
    }

    fn env_root(self) -> &'static str {
        match self {
            Self::Devmap => "WAYLODE_DEVCOUNCIL_ROOT",
            Self::Manvi => "WAYLODE_MANVI_ROOT",
        }
    }

    fn legacy_env_root(self) -> &'static str {
        match self {
            Self::Devmap => "GITPULSE_DEVCOUNCIL_ROOT",
            Self::Manvi => "GITPULSE_MANVI_ROOT",
        }
    }

    fn env_root_override(self) -> Option<(&'static str, String)> {
        if let Ok(explicit) = std::env::var(self.env_root()) {
            if !explicit.is_empty() {
                return Some((self.env_root(), explicit));
            }
        }
        if let Ok(explicit) = std::env::var(self.legacy_env_root()) {
            return Some((self.legacy_env_root(), explicit));
        }
        None
    }

    fn sibling_names(self) -> &'static [&'static str] {
        match self {
            Self::Devmap => &["DevCouncil", "devcouncil"],
            Self::Manvi => &["Manvi", "manvi"],
        }
    }

    fn public_git(self) -> &'static str {
        match self {
            Self::Devmap => PUBLIC_DEVMAP_GIT,
            Self::Manvi => PUBLIC_MANVI_GIT,
        }
    }

    fn pinned_rev(self) -> &'static str {
        match self {
            Self::Devmap => env!("WAYLODE_DEVMAP_REV"),
            Self::Manvi => env!("WAYLODE_MANVI_REV"),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ToolLookup {
    ExplicitEnv,
    /// Binary path from persisted `tools.json`.
    SavedConfig,
    PathSearch,
    Missing,
    /// `GITPULSE_*_BIN` is set but does not name a file — search stopped.
    ExplicitMissing,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum InstallRung {
    AlreadyOnPath,
    PrebuiltRelease,
    LocalCheckout,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DevcouncilInstallPreset {
    #[default]
    Devmap,
    Analysis,
}

#[derive(Debug)]
struct AnalysisCrateSpec {
    id: &'static str,
    subdir: &'static str,
    alt_subdir: Option<&'static str>,
    bin: Option<&'static str>,
}

const DEVCOUNCIL_ANALYSIS_CRATES: [AnalysisCrateSpec; 5] = [
    AnalysisCrateSpec {
        id: "devmap",
        subdir: "rust/devmap-cli",
        alt_subdir: Some("crates/devmap-cli"),
        bin: None,
    },
    AnalysisCrateSpec {
        id: "dcstore",
        subdir: "rust/dc-store",
        alt_subdir: None,
        bin: Some("dcstore"),
    },
    AnalysisCrateSpec {
        id: "dcverify",
        subdir: "rust/dc-verify",
        alt_subdir: None,
        bin: Some("dcverify"),
    },
    AnalysisCrateSpec {
        id: "dcgrep",
        subdir: "rust/dc-grep",
        alt_subdir: None,
        bin: Some("dcgrep"),
    },
    AnalysisCrateSpec {
        id: "dcredact",
        subdir: "rust/dc-redact-cli",
        alt_subdir: None,
        bin: Some("dcredact"),
    },
];

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RungStatus {
    pub rung: InstallRung,
    pub available: bool,
    pub block: Option<String>,
    pub command: Option<String>,
    pub cost: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LadderAssessment {
    pub tool: ExternalTool,
    pub selected: Option<InstallRung>,
    pub rungs: Vec<RungStatus>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ToolStatus {
    pub tool: ExternalTool,
    pub installed: bool,
    pub path: Option<String>,
    pub lookup: ToolLookup,
    pub version: Option<String>,
    pub reason: Option<String>,
    pub source_checkout: Option<String>,
    pub install_ready: bool,
    pub install_block: Option<String>,
    pub install_command: String,
    /// Whether the DevCouncil analysis suite (`devmap`, `dcstore`, `dcverify`,
    /// `dcgrep`, `dcredact`) can be installed in-app right now.
    ///
    /// Kept separate from `install_ready` (which covers the core `devmap` /
    /// `manvi` binary) so prebuilt `devmap` readiness never advertises the
    /// Cargo-built analysis suite as ready when prerequisites are missing.
    #[serde(default)]
    pub analysis_install_ready: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub analysis_install_block: Option<String>,
    /// Best available install rung when not already installed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub selected_rung: Option<InstallRung>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub ladder: Vec<RungStatus>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stale_config: Option<String>,
    #[serde(default)]
    pub disabled: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ToolsStatus {
    pub devmap: ToolStatus,
    pub manvi: ToolStatus,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct InstallOutcome {
    pub tool: ExternalTool,
    pub ok: bool,
    pub binary: Option<String>,
    pub lookup: Option<ToolLookup>,
    pub version: Option<String>,
    pub source_used: Option<String>,
    pub command: String,
    pub exit_code: Option<i32>,
    pub stdout: String,
    pub stderr: String,
    pub timed_out: bool,
    pub cancelled: bool,
    pub reason: Option<String>,
    /// What `reason` is, when it is one the UI acts on (a repository that has
    /// not been approved, say). Set once, in [`install_with_rung`], so the
    /// desktop never reads the wording of `reason` to find out.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason_kind: Option<IpcErrorKind>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rung: Option<InstallRung>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PreflightRequirement {
    pub name: String,
    pub found: bool,
    pub path: Option<String>,
    pub version: Option<String>,
    pub satisfies: bool,
    pub note: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PreflightReport {
    pub tool: ExternalTool,
    pub ok: bool,
    pub requirements: Vec<PreflightRequirement>,
    pub estimate: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VerifyReport {
    pub tool: ExternalTool,
    pub ok: bool,
    pub binary: Option<String>,
    pub detail: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub store_schema: Option<i32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected_store_schema: Option<i32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub code_graph_schema: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected_code_graph_schema: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub manvi_protocol: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub manvi_posture: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub contract_package_version: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected_contract_package_version: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub contract_manifest_digest: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected_contract_manifest_digest: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub contract_compatibility_warning: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ToolInstallProgress {
    pub tool: String,
    pub line: String,
    pub rung: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CloneSourceOutcome {
    pub tool: ExternalTool,
    pub ok: bool,
    pub path: Option<String>,
    pub reason: Option<String>,
}

fn cancel_flag() -> &'static AtomicBool {
    static FLAG: OnceLock<AtomicBool> = OnceLock::new();
    FLAG.get_or_init(|| AtomicBool::new(false))
}

/// What is being installed, when something is. One install runs at a time,
/// whether of a companion tool or of a [`runtime_catalog`] program.
fn install_guard() -> &'static Mutex<Option<&'static str>> {
    static GUARD: OnceLock<Mutex<Option<&'static str>>> = OnceLock::new();
    GUARD.get_or_init(|| Mutex::new(None))
}

/// How long a network ladder probe stays valid for wizard/install callers.
///
/// Status (`cmd_external_tools_status`) never uses this cache: it assesses
/// without a release HEAD so app mount does not wait on curl.
const LADDER_CACHE_TTL: Duration = Duration::from_secs(60);

struct LadderCacheEntry {
    at: Instant,
    assessment: LadderAssessment,
}

fn ladder_cache() -> &'static Mutex<[Option<LadderCacheEntry>; 2]> {
    static CACHE: OnceLock<Mutex<[Option<LadderCacheEntry>; 2]>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new([None, None]))
}

fn tool_slot(tool: ExternalTool) -> usize {
    match tool {
        ExternalTool::Devmap => 0,
        ExternalTool::Manvi => 1,
    }
}

/// Drop memoized ladder assessments (call after install / PATH changes).
pub fn invalidate_ladder_cache() {
    let mut guard = ladder_cache()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    *guard = [None, None];
}

fn cached_network_ladder(tool: ExternalTool) -> Option<LadderAssessment> {
    let guard = ladder_cache()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let entry = guard[tool_slot(tool)].as_ref()?;
    if entry.at.elapsed() > LADDER_CACHE_TTL {
        return None;
    }
    Some(entry.assessment.clone())
}

fn store_network_ladder(tool: ExternalTool, assessment: LadderAssessment) {
    let mut guard = ladder_cache()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    guard[tool_slot(tool)] = Some(LadderCacheEntry {
        at: Instant::now(),
        assessment,
    });
}

#[cfg(feature = "gui")]
static APP: OnceLock<tauri::AppHandle> = OnceLock::new();
static PROGRESS_LAST: Mutex<Option<Instant>> = Mutex::new(None);

#[cfg(feature = "gui")]
pub fn set_app_handle(handle: tauri::AppHandle) {
    let _ = APP.set(handle);
}

fn emit_progress(tool: ExternalTool, line: &str, rung: Option<InstallRung>) {
    emit_progress_for(tool.as_str(), line, rung);
}

#[cfg(feature = "gui")]
fn emit_progress_for(name: &str, line: &str, rung: Option<InstallRung>) {
    let trimmed = line.trim();
    if trimmed.is_empty() {
        return;
    }
    {
        let mut last = PROGRESS_LAST
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(prev) = *last {
            if prev.elapsed() < PROGRESS_MIN_INTERVAL {
                return;
            }
        }
        *last = Some(Instant::now());
    }
    use tauri::Emitter;
    if let Some(app) = APP.get() {
        let _ = app.emit(
            "tool-install-progress",
            ToolInstallProgress {
                tool: name.into(),
                line: trimmed.chars().take(400).collect(),
                rung: rung.map(|r| format!("{r:?}").to_ascii_lowercase()),
            },
        );
    }
}

/// No window to tell without the desktop shell.
#[cfg(not(feature = "gui"))]
fn emit_progress_for(_name: &str, _line: &str, _rung: Option<InstallRung>) {}

pub fn request_cancel() {
    cancel_flag().store(true, Ordering::SeqCst);
}

fn path_is_under(child: &Path, parent: &Path) -> bool {
    let Ok(child) = child.canonicalize() else {
        return false;
    };
    let Ok(parent) = parent.canonicalize() else {
        return false;
    };
    child.starts_with(parent)
}

/// Delete a GitPulse-owned binary and forget the saved path.
///
/// Only files inside the app bin directory are removed. A cargo/go install
/// on PATH is left on disk; we just stop pointing at it.
pub fn uninstall_tool(tool: ExternalTool) -> Result<String, String> {
    let bin_dir = release::app_bin_dir()?;
    let dest = bin_dir.join(release::binary_name(tool));
    let saved = tool_config::saved_binary(tool);
    let mut removed: Option<String> = None;

    match remove_owned_bin(&dest) {
        Ok(Some(path)) => removed = Some(path),
        Ok(None) => {}
        Err(e) => return Err(e),
    }
    if let Some(ref saved_path) = saved {
        let p = PathBuf::from(saved_path);
        if path_is_under(&p, &bin_dir) && Some(saved_path.as_str()) != removed.as_deref() {
            if let Ok(Some(path)) = remove_owned_bin(&p) {
                if removed.is_none() {
                    removed = Some(path);
                }
            }
        }
    }
    tool_config::clear_binary(tool)?;
    tool_capability::invalidate(tool);
    Ok(match removed {
        Some(path) => format!("removed {path}"),
        None => format!(
            "cleared the saved {} path; the binary was not in the Waylode bin directory so it was left on disk",
            tool.as_str()
        ),
    })
}

fn remove_owned_bin(path: &Path) -> Result<Option<String>, String> {
    let meta = match std::fs::symlink_metadata(path) {
        Ok(m) => m,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => {
            return Err(format!("failed to inspect {}: {e}", path.display()));
        }
    };
    if meta.is_dir() {
        return Ok(None);
    }
    std::fs::remove_file(path).map_err(|e| format!("failed to remove {}: {e}", path.display()))?;
    Ok(Some(path.display().to_string()))
}

pub fn set_tool_disabled(tool: ExternalTool, disabled: bool) -> Result<(), String> {
    tool_config::set_disabled(tool, disabled)?;
    tool_capability::invalidate(tool);
    Ok(())
}

fn clear_cancel() {
    cancel_flag().store(false, Ordering::SeqCst);
}

fn cancelled() -> bool {
    cancel_flag().load(Ordering::SeqCst)
}

/// Walks up to eight ancestors of `from` and returns the first directory named
/// one of `names` that `accept` takes. A same-named directory that `accept`
/// refuses (a data folder, an unrelated project) is walked past, not returned.
pub fn find_ancestor_dir(
    names: &[&str],
    from: &Path,
    accept: impl Fn(&Path) -> bool,
) -> Option<PathBuf> {
    let mut dir = from.to_path_buf();
    for _ in 0..8 {
        for name in names {
            let candidate = dir.join(name);
            if candidate.is_dir() && accept(&candidate) {
                return Some(candidate);
            }
        }
        let parent = match dir.parent() {
            Some(p) if p != dir => p.to_path_buf(),
            _ => break,
        };
        dir = parent;
    }
    None
}

/// A checkout of `tool` beside or above `from`: a directory with the name the
/// tool's repository goes by *and* the layout `install_target` installs from.
pub fn find_sibling(tool: ExternalTool, from: &Path) -> Option<PathBuf> {
    find_ancestor_dir(tool.sibling_names(), from, |root| {
        install_target(tool, root).is_ok()
    })
}

fn search_roots() -> Vec<PathBuf> {
    let mut roots = Vec::new();
    if let Ok(exe) = std::env::current_exe() {
        if let Some(parent) = exe.parent() {
            roots.push(parent.to_path_buf());
        }
    }
    let manifest = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    roots.push(manifest.clone());
    if let Some(parent) = manifest.parent() {
        roots.push(parent.to_path_buf());
    }
    roots
}

/// What to know before setting [`ExternalTool::env_root`]: it is read from this process's
/// own environment. Of the login shell the app reads only `PATH`.
fn env_root_hint(tool: ExternalTool) -> String {
    if cfg!(target_os = "macos") {
        format!(
            "Waylode itself has to see the variable, and an app started from the Dock does not see one from a shell profile: run `launchctl setenv {} <folder>` and restart Waylode (it lasts until you log out)",
            tool.env_root()
        )
    } else {
        "Waylode itself has to see the variable, so restart it afterwards".into()
    }
}

/// Source root: env → saved config → in a development build, the sibling walk.
pub fn resolve_source_root(tool: ExternalTool) -> Result<PathBuf, String> {
    resolve_source_root_from(tool, cfg!(debug_assertions), &search_roots())
}

/// [`resolve_source_root`] with the kind of build and the folders the sibling
/// walk starts from as parameters.
///
/// Only a development build walks: it runs inside its own source tree. What this
/// returns is built and run as the person, so an installed app uses only a
/// folder the person chose, never one it found above its own.
fn resolve_source_root_from(
    tool: ExternalTool,
    development_build: bool,
    walk_from: &[PathBuf],
) -> Result<PathBuf, String> {
    if let Some((var, explicit)) = tool.env_root_override() {
        let path = PathBuf::from(&explicit);
        if path.is_dir() {
            return Ok(path);
        }
        return Err(format!(
            "{var} is set to {explicit}, but that path is not a directory",
        ));
    }
    if let Some(saved) = tool_config::saved_source_root(tool) {
        return Ok(saved);
    }
    if development_build {
        for root in walk_from {
            if let Some(found) = find_sibling(tool, root) {
                return Ok(found);
            }
        }
    }
    if let Some(problem) = tool_config::saved_source_root_problem(tool) {
        return Err(format!(
            "the saved {} source folder {problem}: clone it again in the Source step of Set up optional tools, or set {} to its folder; {}",
            tool.sibling_names()[0],
            tool.env_root(),
            env_root_hint(tool)
        ));
    }
    Err(format!(
        "no {} source folder is set: clone it in the Source step of Set up optional tools, or set {} to its folder; {}",
        tool.sibling_names()[0],
        tool.env_root(),
        env_root_hint(tool)
    ))
}

pub fn install_target(tool: ExternalTool, root: &Path) -> Result<PathBuf, String> {
    match tool {
        ExternalTool::Devmap => {
            let crate_path = root.join("rust/devmap-cli");
            if crate_path.join("Cargo.toml").is_file() {
                return Ok(crate_path);
            }
            let alt = root.join("crates/devmap-cli");
            if alt.join("Cargo.toml").is_file() {
                return Ok(alt);
            }
            Err(format!(
                "{} has no rust/devmap-cli (looked under {})",
                tool.env_root(),
                root.display()
            ))
        }
        ExternalTool::Manvi => {
            let module = root.join("manvi");
            if module.join("go.mod").is_file() && module.join("cmd/manvi").is_dir() {
                return Ok(module);
            }
            if root.join("go.mod").is_file() && root.join("cmd/manvi").is_dir() {
                return Ok(root.to_path_buf());
            }
            Err(format!(
                "{} has no manvi/go.mod + manvi/cmd/manvi (looked under {})",
                tool.env_root(),
                root.display()
            ))
        }
    }
}

/// The packages a Manvi checkout installs. `anthropic-account` pairs a Claude
/// key with its workspace (`harness::anthropic_account`). `go install` refuses
/// every package when one is missing, so a checkout from before it was added
/// installs `manvi` alone.
fn manvi_packages(target: &Path) -> &'static [&'static str] {
    if target.join("cmd/anthropic-account").is_dir() {
        &["./cmd/manvi", "./cmd/anthropic-account"]
    } else {
        &["./cmd/manvi"]
    }
}

fn documented_command(tool: ExternalTool, target: Option<&Path>) -> String {
    match (tool, target) {
        (ExternalTool::Devmap, Some(path)) => {
            format!("cargo install --path {} --locked --force", path.display())
        }
        (ExternalTool::Devmap, None) => {
            "cargo install --path <DevCouncil>/rust/devmap-cli --locked --force".into()
        }
        (ExternalTool::Manvi, Some(path)) => {
            format!(
                "go -C {} install {}",
                path.display(),
                manvi_packages(path).join(" ")
            )
        }
        (ExternalTool::Manvi, None) => {
            "go -C <Manvi>/manvi install ./cmd/manvi ./cmd/anthropic-account".into()
        }
    }
}

pub(crate) fn probe_version(path: &str, tool: ExternalTool) -> Option<String> {
    let mut cmd = Command::new(path);
    match tool {
        ExternalTool::Devmap => {
            cmd.arg("--version");
        }
        ExternalTool::Manvi => {
            cmd.args(["--help"]);
        }
    }
    let run =
        process::run_bounded_capped(cmd, tool.as_str(), Duration::from_secs(5), None, 64 * 1024)
            .ok()?
            .require_complete(tool.as_str())
            .ok()?;
    if !run.success {
        return None;
    }
    let text = String::from_utf8_lossy(&run.stdout);
    let err = String::from_utf8_lossy(&run.stderr);
    let combined = if text.trim().is_empty() {
        err.into_owned()
    } else {
        text.into_owned()
    };
    version_line(&combined, tool.as_str())
}

/// Pick the line of a tool's version output that actually carries a version.
///
/// Two passes, and the order is the point. `manvi --version` prints a block
/// whose first line is the bare program name and whose *second* line holds the
/// version, so a single pass that accepts either a "version" match or a
/// name match reports the string `manvi` as the version — which is worse than
/// reporting none, because it reads like a successful probe. Prefer a line
/// that mentions a version; fall back to the program name only when nothing
/// does, which is how `devmap 0.2.1 (store schema 20, …)` is read.
///
/// Internal whitespace is collapsed: these blocks are column-aligned, and the
/// padding is meaningless once the line is out of its block.
pub(crate) fn version_line(text: &str, needle: &str) -> Option<String> {
    if let Ok(value) = serde_json::from_str::<serde_json::Value>(text.trim()) {
        if let Some(version) = value.get("version").and_then(|v| v.as_str()) {
            let trimmed = version.trim();
            if !trimmed.is_empty() {
                return Some(trimmed.chars().take(120).collect());
            }
        }
    }
    let name = needle.to_ascii_lowercase();
    let collapse = |line: &str| -> String { line.split_whitespace().collect::<Vec<_>>().join(" ") };
    let chosen = text
        .lines()
        .find(|line| line.to_ascii_lowercase().contains("version"))
        .or_else(|| {
            text.lines()
                .find(|line| line.to_ascii_lowercase().contains(&name))
        })?;
    let collapsed = collapse(chosen);
    if collapsed.is_empty() {
        return None;
    }
    Some(collapsed.chars().take(120).collect())
}

/// Whether the prebuilt rung may hit the network for a release HEAD probe.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ReleaseProbe<'m> {
    /// Platform + URL only, resolved against this dist manifest. Used on the
    /// app-mount status path.
    UrlsOnly(&'m release::DistManifest),
    /// `curl -I` against the release asset. Wizard / install only.
    Network,
}

/// Assess every rung with a live release HEAD probe (memoized per process).
///
/// Used by the setup wizard and install path. App-mount status goes through
/// [`assess_ladder_for_status`] so a cold start never waits on curl.
pub fn assess_ladder(tool: ExternalTool) -> LadderAssessment {
    if let Some(cached) = cached_network_ladder(tool) {
        return cached;
    }
    let assessment = assess_ladder_with(tool, ReleaseProbe::Network);
    store_network_ladder(tool, assessment.clone());
    assessment
}

/// Ladder for `cmd_external_tools_status`: no release HEAD, no network.
pub fn assess_ladder_for_status(tool: ExternalTool) -> LadderAssessment {
    assess_ladder_with(
        tool,
        ReleaseProbe::UrlsOnly(release::embedded_dist_manifest()),
    )
}

/// The prebuilt rung as a person reads it: a signature is mentioned only when
/// one was checked.
fn prebuilt_rung(release: release::ReleaseAvailability) -> RungStatus {
    let (block, command) = match release {
        release::ReleaseAvailability::Available {
            asset_name,
            signed_by,
            ..
        } => {
            let download = format!("download {asset_name} + verify checksum");
            let command = match signed_by {
                Some(key) => format!("signature checked with key {key}; {download}"),
                None => download,
            };
            (None, Some(command))
        }
        release::ReleaseAvailability::Unavailable { reason } => (Some(reason), None),
    };
    RungStatus {
        rung: InstallRung::PrebuiltRelease,
        available: command.is_some(),
        block,
        command,
        cost: "seconds".into(),
    }
}

/// Why the local-checkout rung cannot be used when there is no source folder.
fn no_source_block(tool: ExternalTool) -> String {
    // A folder named in the environment is used before a saved one.
    if tool.env_root_override().is_none() {
        if let Some(problem) = tool_config::saved_source_root_problem(tool) {
            return format!(
                "the saved source folder {problem} (clone {} again in the Source step of Set up optional tools, or set {} / {} to its folder; {})",
                tool.public_git(),
                tool.env_root(),
                tool.legacy_env_root(),
                env_root_hint(tool),
            );
        }
    }
    format!(
        "no local checkout (clone {} in the Source step of Set up optional tools, or set {} / {} to its folder; {})",
        tool.public_git(),
        tool.env_root(),
        tool.legacy_env_root(),
        env_root_hint(tool),
    )
}

fn assess_ladder_with(tool: ExternalTool, probe: ReleaseProbe<'_>) -> LadderAssessment {
    let on_path = match tool {
        ExternalTool::Devmap => crate::devmap::cli::resolve_binary().ok().map(|r| r.path),
        ExternalTool::Manvi => crate::harness::sidecar::resolve_binary(),
    };

    let mut rungs = Vec::new();

    // Rung 1 — already present
    rungs.push(if on_path.is_some() {
        RungStatus {
            rung: InstallRung::AlreadyOnPath,
            available: true,
            block: None,
            command: None,
            cost: "nothing".into(),
        }
    } else {
        RungStatus {
            rung: InstallRung::AlreadyOnPath,
            available: false,
            block: Some(format!(
                "{} is not on PATH or in saved config",
                tool.as_str()
            )),
            command: None,
            cost: "nothing".into(),
        }
    });

    // Rung 2 — prebuilt. Status uses URLs only; wizard/install HEAD-probes.
    let release = match probe {
        ReleaseProbe::UrlsOnly(manifest) => release::release_urls_in(manifest, tool),
        ReleaseProbe::Network => release::probe_release(tool),
    };
    rungs.push(prebuilt_rung(release));

    // Local checkout build (Rung 4)
    let source = resolve_source_root(tool).ok();
    let target = source
        .as_ref()
        .and_then(|root| install_target(tool, root).ok());
    let installer_ok = match tool {
        ExternalTool::Devmap => process::find_external_tool("cargo").is_some(),
        ExternalTool::Manvi => process::find_external_tool("go").is_some(),
    };
    let (local_ok, local_block) = match (&target, installer_ok) {
        (Some(_), true) => (true, None),
        (None, _) => (
            false,
            Some(
                source
                    .as_ref()
                    .map(|s| {
                        install_target(tool, s)
                            .err()
                            .unwrap_or_else(|| format!("source at {} is incomplete", s.display()))
                    })
                    .unwrap_or_else(|| no_source_block(tool)),
            ),
        ),
        (Some(_), false) => (
            false,
            Some(match tool {
                ExternalTool::Devmap => "cargo is not installed".into(),
                ExternalTool::Manvi => "go is not installed".into(),
            }),
        ),
    };
    rungs.push(RungStatus {
        rung: InstallRung::LocalCheckout,
        available: local_ok,
        block: local_block,
        command: Some(documented_command(tool, target.as_deref())),
        cost: match tool {
            ExternalTool::Devmap => "~1–2 min (cold release measured ~77s)".into(),
            ExternalTool::Manvi => "under a minute typically".into(),
        },
    });

    let selected = if on_path.is_some() {
        Some(InstallRung::AlreadyOnPath)
    } else {
        rungs
            .iter()
            .find(|r| r.available && !matches!(r.rung, InstallRung::AlreadyOnPath))
            .map(|r| r.rung)
    };

    LadderAssessment {
        tool,
        selected,
        rungs,
    }
}

/// Evaluates whether the optional DevCouncil analysis suite (`devmap`,
/// `dcstore`, `dcverify`, `dcgrep`, `dcredact`) can be installed in-app.
///
/// Separate from `ToolStatus::install_ready` so prebuilt `devmap` availability
/// does not advertise the Cargo-built analysis suite as ready when `cargo` or a
/// complete local DevCouncil checkout is missing. Passing
/// `prebuilt_analysis_available = true` short-circuits to ready so future
/// prebuilt analysis bundles enable the preset automatically.
fn assess_analysis_readiness(
    tool: ExternalTool,
    source: &Result<PathBuf, String>,
    prebuilt_analysis_available: bool,
) -> (bool, Option<String>) {
    if tool != ExternalTool::Devmap {
        return (false, None);
    }
    if prebuilt_analysis_available {
        return (true, None);
    }

    let mut blocks = Vec::new();
    if process::find_external_tool("cargo").is_none() {
        blocks.push("cargo is not installed".to_string());
    }
    match source {
        Ok(root) => {
            if let Err(err) = analysis_checkout_targets(root) {
                blocks.push(err);
            }
        }
        Err(err) => blocks.push(err.clone()),
    }

    if blocks.is_empty() {
        (true, None)
    } else {
        (false, Some(blocks.join("; ")))
    }
}

pub fn resolve_status(tool: ExternalTool) -> ToolStatus {
    resolve_status_in(tool, release::embedded_dist_manifest())
}

/// [`resolve_status`] against an explicit dist manifest, so tests can pin a
/// prebuilt release without changing the shipped `waylode-dist-manifest.json`.
fn resolve_status_in(tool: ExternalTool, manifest: &release::DistManifest) -> ToolStatus {
    let ladder = assess_ladder_with(tool, ReleaseProbe::UrlsOnly(manifest));
    let source_result = resolve_source_root(tool);
    let source = source_result.as_ref().ok().cloned();
    let target = source
        .as_ref()
        .and_then(|root| install_target(tool, root).ok());
    let install_command = ladder
        .selected
        .and_then(|rung| {
            ladder
                .rungs
                .iter()
                .find(|r| r.rung == rung)
                .and_then(|r| r.command.clone())
        })
        .unwrap_or_else(|| documented_command(tool, target.as_deref()));

    let install_ready = ladder
        .rungs
        .iter()
        .any(|r| r.available && !matches!(r.rung, InstallRung::AlreadyOnPath));
    let install_block = if install_ready {
        None
    } else {
        Some(
            ladder
                .rungs
                .iter()
                .filter(|r| !r.available)
                .filter_map(|r| r.block.clone())
                .collect::<Vec<_>>()
                .join("; "),
        )
    };
    let (analysis_install_ready, analysis_install_block) =
        assess_analysis_readiness(tool, &source_result, false);

    let stale_config = tool_config::view().ok().and_then(|v| {
        v.stale
            .into_iter()
            .find(|s| s.field.starts_with(tool.as_str()))
            .map(|s| s.detail)
    });

    // Explicit env first — refuse rather than search past.
    match companion::check_explicit_env(&[tool.env_bin(), tool.legacy_env_bin()]) {
        Ok(Some(resolved)) => {
            let path_s = resolved.path;
            let version = probe_version(&path_s, tool);
            return ToolStatus {
                tool,
                installed: true,
                path: Some(path_s),
                lookup: ToolLookup::ExplicitEnv,
                version,
                reason: None,
                source_checkout: source.map(|p| p.display().to_string()),
                install_ready,
                install_block,
                install_command,
                analysis_install_ready,
                analysis_install_block,
                selected_rung: Some(InstallRung::AlreadyOnPath),
                ladder: ladder.rungs,
                stale_config,
                disabled: false,
            };
        }
        Err(err) => {
            return ToolStatus {
                tool,
                installed: false,
                path: None,
                lookup: ToolLookup::ExplicitMissing,
                version: None,
                reason: Some(err.into_message()),
                source_checkout: source.map(|p| p.display().to_string()),
                install_ready,
                install_block,
                install_command,
                analysis_install_ready,
                analysis_install_block,
                selected_rung: ladder.selected,
                ladder: ladder.rungs,
                stale_config,
                disabled: false,
            };
        }
        Ok(None) => {}
    }

    if tool_config::is_disabled(tool) {
        return ToolStatus {
            tool,
            installed: false,
            path: None,
            lookup: ToolLookup::Missing,
            version: None,
            reason: Some(format!("{} is disabled in Waylode settings", tool.as_str())),
            source_checkout: source.map(|p| p.display().to_string()),
            install_ready,
            install_block,
            install_command,
            analysis_install_ready,
            analysis_install_block,
            selected_rung: ladder.selected,
            ladder: ladder.rungs,
            stale_config,
            disabled: true,
        };
    }

    // Saved config binary (only when the file still exists).
    if let Some(path) = tool_config::saved_binary(tool) {
        let version = probe_version(&path, tool);
        return ToolStatus {
            tool,
            installed: true,
            path: Some(path),
            lookup: ToolLookup::SavedConfig,
            version,
            reason: None,
            source_checkout: source.map(|p| p.display().to_string()),
            install_ready,
            install_block,
            install_command,
            analysis_install_ready,
            analysis_install_block,
            selected_rung: Some(InstallRung::AlreadyOnPath),
            ladder: ladder.rungs,
            stale_config,
            disabled: false,
        };
    }

    let resolved = match tool {
        ExternalTool::Devmap => crate::devmap::cli::resolve_binary_uncached()
            .ok()
            .map(|r| (r.path, ToolLookup::PathSearch)),
        ExternalTool::Manvi => {
            crate::harness::sidecar::resolve_binary_uncached().map(|p| (p, ToolLookup::PathSearch))
        }
    };

    if let Some((path, lookup)) = resolved {
        let version = probe_version(&path, tool);
        return ToolStatus {
            tool,
            installed: true,
            path: Some(path),
            lookup,
            version,
            reason: None,
            source_checkout: source.map(|p| p.display().to_string()),
            install_ready,
            install_block,
            install_command,
            analysis_install_ready,
            analysis_install_block,
            selected_rung: Some(InstallRung::AlreadyOnPath),
            ladder: ladder.rungs,
            stale_config,
            disabled: false,
        };
    }

    ToolStatus {
        tool,
        installed: false,
        path: None,
        lookup: ToolLookup::Missing,
        version: None,
        reason: Some(companion::there_but_not_used(tool).unwrap_or_else(|| {
            format!(
                "{} is not installed (searched env, saved config, PATH; set {} or run setup)",
                tool.as_str(),
                tool.env_bin()
            )
        })),
        source_checkout: source.map(|p| p.display().to_string()),
        install_ready,
        install_block,
        install_command,
        analysis_install_ready,
        analysis_install_block,
        selected_rung: ladder.selected,
        ladder: ladder.rungs,
        stale_config,
        disabled: false,
    }
}

pub fn status_all() -> ToolsStatus {
    // Probe both tools concurrently: each resolve is independent (PATH lookups
    // + local rung assessment). Serial was ~2× the wall time of the slower tool.
    std::thread::scope(|scope| {
        let devmap = scope.spawn(|| resolve_status(ExternalTool::Devmap));
        let manvi = scope.spawn(|| resolve_status(ExternalTool::Manvi));
        ToolsStatus {
            devmap: devmap
                .join()
                .unwrap_or_else(|_| panic!("devmap status thread panicked")),
            manvi: manvi
                .join()
                .unwrap_or_else(|_| panic!("manvi status thread panicked")),
        }
    })
}

fn bytes_to_string(bytes: Vec<u8>) -> String {
    String::from_utf8_lossy(&bytes).into_owned()
}

enum InstallRun {
    Finished(BoundedRun),
    Cancelled { stdout: String, stderr: String },
    Failed(CommandError),
}

struct InstallProgress {
    name: &'static str,
    rung: Option<InstallRung>,
    cancelled: fn() -> bool,
    lines: [Vec<u8>; 2],
}

impl process::ProcessObserver for InstallProgress {
    fn cancelled(&self) -> bool {
        (self.cancelled)()
    }

    fn output(&mut self, stream: process::OutputStream, bytes: &[u8]) {
        let index = match stream {
            process::OutputStream::Stdout => 0,
            process::OutputStream::Stderr => 1,
        };
        let line = &mut self.lines[index];
        for &byte in bytes {
            if byte == b'\n' {
                emit_progress_for(self.name, &String::from_utf8_lossy(line), self.rung);
                line.clear();
            } else if byte != b'\r' && line.len() < 500 {
                line.push(byte);
            }
        }
    }
}

fn run_cancellable_install(
    cmd: &mut Command,
    label: &str,
    tool: ExternalTool,
    rung: Option<InstallRung>,
) -> InstallRun {
    run_install_process(cmd, label, tool.as_str(), rung, INSTALL_DEADLINE, cancelled)
}

/// Runs one installer to its end, its deadline or `is_cancelled`, and streams
/// its lines to the window under `name`.
fn run_install_process(
    cmd: &mut Command,
    label: &str,
    name: &'static str,
    rung: Option<InstallRung>,
    deadline: Duration,
    is_cancelled: fn() -> bool,
) -> InstallRun {
    let mut progress = InstallProgress {
        name,
        rung,
        cancelled: is_cancelled,
        lines: [Vec::new(), Vec::new()],
    };
    let result = process::run_observed(
        cmd,
        label,
        deadline,
        None,
        INSTALL_STDOUT_CAP,
        &mut progress,
    );
    for line in &progress.lines {
        if !line.is_empty() {
            emit_progress_for(name, &String::from_utf8_lossy(line), rung);
        }
    }
    match result {
        Ok(run) if run.cancelled => InstallRun::Cancelled {
            stdout: bytes_to_string(run.stdout),
            stderr: bytes_to_string(run.stderr),
        },
        Ok(run) => InstallRun::Finished(run),
        Err(_) if is_cancelled() => InstallRun::Cancelled {
            stdout: String::new(),
            stderr: format!("{label} cancelled before completion"),
        },
        Err(error) => InstallRun::Failed(error),
    }
}

pub fn install(tool: ExternalTool) -> InstallOutcome {
    install_with_rung(tool, None)
}

/// Says whether a failed install was the repository trust refusal, for the
/// desktop to read instead of the wording of `reason`.
///
/// The answer is the error's own origin (see `crate::ipc_error`): the refusal
/// is wrapped in a spawn error before it reaches `reason`, so the text is not
/// searched, and a checkout whose path spells the marker cannot raise it.
fn reason_kind_of(error: &CommandError) -> Option<IpcErrorKind> {
    (error.origin() == Some(IpcErrorKind::RepositoryTrustRequired))
        .then_some(IpcErrorKind::RepositoryTrustRequired)
}

pub fn install_with_rung(tool: ExternalTool, preferred: Option<InstallRung>) -> InstallOutcome {
    install_with_options(tool, preferred, DevcouncilInstallPreset::Devmap)
}

pub fn install_with_options(
    tool: ExternalTool,
    preferred: Option<InstallRung>,
    preset: DevcouncilInstallPreset,
) -> InstallOutcome {
    clear_cancel();
    tool_capability::invalidate_all();
    invalidate_ladder_cache();

    {
        let mut guard = install_guard()
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if guard.is_some() {
            return InstallOutcome {
                tool,
                ok: false,
                binary: None,
                lookup: None,
                version: None,
                source_used: None,
                command: if tool == ExternalTool::Devmap
                    && preset == DevcouncilInstallPreset::Analysis
                {
                    "install devmap, dcstore, dcverify, dcgrep".into()
                } else {
                    documented_command(tool, None)
                },
                exit_code: None,
                stdout: String::new(),
                stderr: String::new(),
                timed_out: false,
                cancelled: false,
                reason: Some("another tool install is already running".into()),
                rung: preferred,
                reason_kind: None,
            };
        }
        *guard = Some(tool.as_str());
    }

    let outcome = install_inner(tool, preferred, preset);

    *install_guard()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = None;
    clear_cancel();
    tool_capability::invalidate_all();
    invalidate_ladder_cache();
    outcome
}

fn first_installable_rung(assessment: &LadderAssessment) -> Option<InstallRung> {
    assessment
        .rungs
        .iter()
        .find(|r| r.available && !matches!(r.rung, InstallRung::AlreadyOnPath))
        .map(|r| r.rung)
}

fn install_inner(
    tool: ExternalTool,
    preferred: Option<InstallRung>,
    preset: DevcouncilInstallPreset,
) -> InstallOutcome {
    if tool == ExternalTool::Devmap && preset == DevcouncilInstallPreset::Analysis {
        return install_analysis_suite(preferred);
    }

    let assessment = assess_ladder(tool);
    if assessment.selected == Some(InstallRung::AlreadyOnPath) && preferred.is_none() {
        let status = resolve_status(tool);
        return InstallOutcome {
            tool,
            ok: status.installed,
            binary: status.path,
            lookup: Some(status.lookup),
            version: status.version,
            source_used: status.source_checkout,
            command: "already installed".into(),
            exit_code: Some(0),
            stdout: String::new(),
            stderr: String::new(),
            timed_out: false,
            cancelled: false,
            reason: None,
            rung: Some(InstallRung::AlreadyOnPath),
            reason_kind: None,
        };
    }

    let rung = preferred.or_else(|| first_installable_rung(&assessment));

    let Some(rung) = rung else {
        let blocks: Vec<_> = assessment
            .rungs
            .iter()
            .filter_map(|r| r.block.clone())
            .collect();
        return InstallOutcome {
            tool,
            ok: false,
            binary: None,
            lookup: None,
            version: None,
            source_used: None,
            command: String::new(),
            exit_code: None,
            stdout: String::new(),
            stderr: String::new(),
            timed_out: false,
            cancelled: cancelled(),
            reason: Some(format!("no install rung available: {}", blocks.join("; "))),
            rung: None,
            reason_kind: None,
        };
    };

    // Confirm the chosen rung is still available.
    let rung_status = assessment.rungs.iter().find(|r| r.rung == rung);
    if let Some(rs) = rung_status {
        if !rs.available {
            return InstallOutcome {
                tool,
                ok: false,
                binary: None,
                lookup: None,
                version: None,
                source_used: None,
                command: rs.command.clone().unwrap_or_default(),
                exit_code: None,
                stdout: String::new(),
                stderr: String::new(),
                timed_out: false,
                cancelled: false,
                reason: rs.block.clone(),
                rung: Some(rung),
                reason_kind: None,
            };
        }
    }

    match rung {
        InstallRung::AlreadyOnPath => {
            let status = resolve_status(tool);
            InstallOutcome {
                tool,
                ok: status.installed,
                binary: status.path,
                lookup: Some(status.lookup),
                version: status.version,
                source_used: status.source_checkout,
                command: "already installed".into(),
                exit_code: Some(0),
                stdout: String::new(),
                stderr: String::new(),
                timed_out: false,
                cancelled: false,
                reason: None,
                rung: Some(rung),
                reason_kind: None,
            }
        }
        InstallRung::PrebuiltRelease => install_prebuilt_rung(tool),
        InstallRung::LocalCheckout => install_from_checkout(tool),
    }
}

fn analysis_checkout_targets(
    root: &Path,
) -> Result<Vec<(&'static AnalysisCrateSpec, PathBuf)>, String> {
    let mut targets = Vec::with_capacity(DEVCOUNCIL_ANALYSIS_CRATES.len());
    for spec in &DEVCOUNCIL_ANALYSIS_CRATES {
        let primary = root.join(spec.subdir);
        if primary.join("Cargo.toml").is_file() {
            targets.push((spec, primary));
            continue;
        }
        if let Some(alt_sub) = spec.alt_subdir {
            let alt = root.join(alt_sub);
            if alt.join("Cargo.toml").is_file() {
                targets.push((spec, alt));
                continue;
            }
        }
        return Err(format!(
            "{} has no {} (looked under {})",
            ExternalTool::Devmap.env_root(),
            spec.subdir,
            root.display()
        ));
    }
    Ok(targets)
}

#[allow(clippy::too_many_arguments)]
fn analysis_outcome_error(
    rung: Option<InstallRung>,
    source_used: Option<String>,
    command: String,
    stdout: String,
    stderr: String,
    exit_code: Option<i32>,
    timed_out: bool,
    was_cancelled: bool,
    reason_kind: Option<IpcErrorKind>,
    reason: Option<String>,
) -> InstallOutcome {
    InstallOutcome {
        tool: ExternalTool::Devmap,
        ok: false,
        binary: None,
        lookup: None,
        version: None,
        source_used,
        command,
        exit_code,
        stdout,
        stderr,
        timed_out,
        cancelled: was_cancelled,
        reason,
        reason_kind,
        rung,
    }
}

fn install_analysis_suite(preferred: Option<InstallRung>) -> InstallOutcome {
    let assessment = assess_ladder(ExternalTool::Devmap);
    let rung = preferred
        .filter(|r| !matches!(r, InstallRung::AlreadyOnPath))
        .or_else(|| first_installable_rung(&assessment));

    let Some(rung) = rung else {
        let blocks: Vec<_> = assessment
            .rungs
            .iter()
            .filter_map(|r| r.block.clone())
            .collect();
        return analysis_outcome_error(
            None,
            None,
            String::new(),
            String::new(),
            String::new(),
            None,
            false,
            cancelled(),
            None,
            Some(format!("no install rung available: {}", blocks.join("; "))),
        );
    };

    if let Some(rs) = assessment.rungs.iter().find(|r| r.rung == rung) {
        if !rs.available {
            return analysis_outcome_error(
                Some(rung),
                None,
                rs.command.clone().unwrap_or_default(),
                String::new(),
                String::new(),
                None,
                false,
                false,
                None,
                rs.block.clone(),
            );
        }
    }

    let mut commands = Vec::new();
    let mut all_stdout = String::new();
    let mut all_stderr = String::new();
    let mut skip_devmap = false;
    let build_rung = InstallRung::LocalCheckout;

    if rung == InstallRung::PrebuiltRelease {
        emit_progress(
            ExternalTool::Devmap,
            "installing 1/4: devmap (prebuilt release)…",
            Some(InstallRung::PrebuiltRelease),
        );
        let prebuilt = install_prebuilt_rung(ExternalTool::Devmap);
        if !prebuilt.ok {
            return prebuilt;
        }
        commands.push(prebuilt.command);
        skip_devmap = true;
    }

    let cargo = match process::find_external_tool("cargo") {
        Some(c) => c,
        None => {
            return analysis_outcome_error(
                Some(build_rung),
                None,
                commands.join(" && "),
                all_stdout,
                all_stderr,
                None,
                false,
                false,
                None,
                Some(if skip_devmap {
                    "devmap prebuilt installed, but cargo is required to build dcstore, dcverify, and dcgrep from a local checkout".into()
                } else {
                    "cargo is not installed".into()
                }),
            );
        }
    };

    let root = match resolve_source_root(ExternalTool::Devmap) {
        Ok(r) => r,
        Err(reason) => {
            return analysis_outcome_error(
                Some(build_rung),
                None,
                commands.join(" && "),
                all_stdout,
                all_stderr,
                None,
                false,
                cancelled(),
                None,
                Some(reason),
            );
        }
    };
    let source_used = Some(root.display().to_string());
    let checkout_targets = match analysis_checkout_targets(&root) {
        Ok(targets) => targets,
        Err(reason) => {
            return analysis_outcome_error(
                Some(build_rung),
                source_used,
                commands.join(" && "),
                all_stdout,
                all_stderr,
                None,
                false,
                cancelled(),
                None,
                Some(reason),
            );
        }
    };

    let total = DEVCOUNCIL_ANALYSIS_CRATES.len();
    for (idx, spec) in DEVCOUNCIL_ANALYSIS_CRATES.iter().enumerate() {
        if skip_devmap && spec.id == "devmap" {
            continue;
        }
        if cancelled() {
            return analysis_outcome_error(
                Some(build_rung),
                source_used,
                commands.join(" && "),
                all_stdout,
                all_stderr,
                None,
                false,
                true,
                None,
                Some(format!("cancelled before {}", spec.id)),
            );
        }
        emit_progress(
            ExternalTool::Devmap,
            &format!("installing {}/{total}: {}…", idx + 1, spec.id),
            Some(build_rung),
        );

        let crate_dir = &checkout_targets[idx].1;
        let crate_path = crate_dir.display().to_string();
        let mut cmd = Command::new(&cargo);
        cmd.args(["install", "--path"]);
        cmd.arg(&crate_path);
        if let Some(bin) = spec.bin {
            cmd.args(["--bin", bin]);
        }
        cmd.args(["--locked", "--force"]);
        cmd.current_dir(crate_dir);
        let cmd_text = if let Some(bin) = spec.bin {
            format!("cargo install --path {crate_path} --bin {bin} --locked --force")
        } else {
            format!("cargo install --path {crate_path} --locked --force")
        };
        commands.push(cmd_text);

        let label = format!("install {}", spec.id);
        match run_cancellable_install(&mut cmd, &label, ExternalTool::Devmap, Some(build_rung)) {
            InstallRun::Cancelled { stdout, stderr } => {
                if !stdout.is_empty() {
                    all_stdout.push_str(&format!("=== {} ===\n{stdout}\n", spec.id));
                }
                if !stderr.is_empty() {
                    all_stderr.push_str(&format!("=== {} ===\n{stderr}\n", spec.id));
                }
                return analysis_outcome_error(
                    Some(build_rung),
                    source_used,
                    commands.join(" && "),
                    all_stdout,
                    all_stderr,
                    None,
                    false,
                    true,
                    None,
                    Some("cancelled".into()),
                );
            }
            InstallRun::Failed(err) => {
                let was_timeout = process::is_run_timeout(err.message());
                let kind = reason_kind_of(&err);
                let failed_source = if crate::repository_trust::refused(err.message()) {
                    Some(
                        git_cli::find_git_root(crate_dir)
                            .unwrap_or_else(|| crate_dir.clone())
                            .display()
                            .to_string(),
                    )
                } else {
                    source_used
                };
                if !err.message().is_empty() {
                    all_stderr.push_str(&format!("=== {} ===\n{}\n", spec.id, err.message()));
                }
                return analysis_outcome_error(
                    Some(build_rung),
                    failed_source,
                    commands.join(" && "),
                    all_stdout,
                    all_stderr,
                    None,
                    was_timeout,
                    cancelled(),
                    kind,
                    Some(err.into_message()),
                );
            }
            InstallRun::Finished(run) => {
                let stdout = bytes_to_string(run.stdout);
                let stderr = bytes_to_string(run.stderr);
                if !stdout.is_empty() {
                    all_stdout.push_str(&format!("=== {} ===\n{stdout}\n", spec.id));
                }
                if !stderr.is_empty() {
                    all_stderr.push_str(&format!("=== {} ===\n{stderr}\n", spec.id));
                }
                if !run.success {
                    return analysis_outcome_error(
                        Some(build_rung),
                        source_used,
                        commands.join(" && "),
                        all_stdout,
                        all_stderr,
                        Some(run.status_code),
                        false,
                        false,
                        None,
                        Some(format!("{} install exited {}", spec.id, run.status_code)),
                    );
                }
            }
        }
    }

    tool_capability::invalidate_all();
    let mut outcome = finish_ok(
        ExternalTool::Devmap,
        if skip_devmap {
            InstallRung::PrebuiltRelease
        } else {
            build_rung
        },
        commands.join(" && "),
        source_used,
        all_stdout,
        all_stderr,
        Some(0),
    );
    let suite = components::suite_status();
    let missing_details: Vec<String> = suite
        .components
        .iter()
        .filter(|c| matches!(c.id.as_str(), "dcstore" | "dcverify" | "dcgrep") && !c.installed)
        .map(|c| {
            c.reason
                .clone()
                .unwrap_or_else(|| format!("{} is not installed", c.id))
        })
        .collect();
    if !missing_details.is_empty() {
        outcome.ok = false;
        let joined = missing_details.join("; ");
        outcome.reason = Some(match outcome.reason.take() {
            Some(prev) => format!("{prev}; {joined}"),
            None => joined,
        });
    }
    outcome
}

fn finish_ok(
    tool: ExternalTool,
    rung: InstallRung,
    command: String,
    source_used: Option<String>,
    stdout: String,
    stderr: String,
    exit_code: Option<i32>,
) -> InstallOutcome {
    tool_capability::invalidate(tool);
    let status = resolve_status(tool);
    // A path that could not be saved resolves again only until the next
    // launch, so the install is not reported as done.
    let persist_error = status
        .path
        .as_deref()
        .and_then(|path| tool_config::set_binary(tool, path).err());
    // Whatever rung produced it, a devmap whose store this build cannot read
    // or a manvi that fails handshake/contract verification is not an install:
    // it would be reported as done and then refused.
    let incompatible = if status.installed {
        match tool {
            ExternalTool::Devmap => devmap_too_old(verify_devmap().store_schema)
                .map(|reason| format!("devmap installed but is {reason}")),
            ExternalTool::Manvi => {
                crate::harness::sidecar::reset();
                let report = verify_manvi();
                if report.ok {
                    None
                } else {
                    Some(report.detail)
                }
            }
        }
    } else {
        None
    };
    InstallOutcome {
        tool,
        ok: status.installed && persist_error.is_none() && incompatible.is_none(),
        binary: status.path.clone(),
        lookup: Some(status.lookup.clone()),
        version: status.version.clone(),
        source_used,
        command,
        exit_code,
        stdout,
        stderr,
        timed_out: false,
        cancelled: false,
        reason: if let Some(error) = persist_error {
            Some(format!(
                "{} installed but its path could not be saved: {error}",
                tool.as_str()
            ))
        } else if let Some(reason) = incompatible {
            Some(reason)
        } else if status.installed {
            None
        } else {
            Some(format!(
                "install finished but {} is still not resolvable — check PATH / saved config",
                tool.as_str()
            ))
        },
        rung: Some(rung),
        reason_kind: None,
    }
}

fn install_prebuilt_rung(tool: ExternalTool) -> InstallOutcome {
    emit_progress(
        tool,
        "downloading prebuilt release…",
        Some(InstallRung::PrebuiltRelease),
    );
    let installed = release::install_prebuilt(tool).and_then(|path| {
        tool_config::set_binary(tool, &path.display().to_string())
            .map(|()| path)
            .map_err(|e| {
                CommandError::from(format!(
                    "{} installed but its path could not be saved: {e}",
                    tool.as_str()
                ))
            })
    });
    match installed {
        Ok(path) => {
            tool_capability::invalidate(tool);
            finish_ok(
                tool,
                InstallRung::PrebuiltRelease,
                format!("prebuilt → {}", path.display()),
                None,
                String::new(),
                String::new(),
                Some(0),
            )
        }
        Err(reason) => InstallOutcome {
            tool,
            ok: false,
            binary: None,
            lookup: None,
            version: None,
            source_used: None,
            command: "download + verify checksum".into(),
            exit_code: None,
            stdout: String::new(),
            stderr: reason.message().to_string(),
            timed_out: false,
            cancelled: cancelled(),
            reason_kind: reason_kind_of(&reason),
            reason: Some(reason.into_message()),
            rung: Some(InstallRung::PrebuiltRelease),
        },
    }
}

fn install_from_checkout(tool: ExternalTool) -> InstallOutcome {
    let root = match resolve_source_root(tool) {
        Ok(r) => r,
        Err(reason) => {
            return InstallOutcome {
                tool,
                ok: false,
                binary: None,
                lookup: None,
                version: None,
                source_used: None,
                command: documented_command(tool, None),
                exit_code: None,
                stdout: String::new(),
                stderr: String::new(),
                timed_out: false,
                cancelled: cancelled(),
                reason: Some(reason),
                rung: Some(InstallRung::LocalCheckout),
                reason_kind: None,
            };
        }
    };
    let target = match install_target(tool, &root) {
        Ok(t) => t,
        Err(reason) => {
            return InstallOutcome {
                tool,
                ok: false,
                binary: None,
                lookup: None,
                version: None,
                source_used: Some(root.display().to_string()),
                command: documented_command(tool, None),
                exit_code: None,
                stdout: String::new(),
                stderr: String::new(),
                timed_out: false,
                cancelled: cancelled(),
                reason: Some(reason),
                rung: Some(InstallRung::LocalCheckout),
                reason_kind: None,
            };
        }
    };
    let command = documented_command(tool, Some(&target));
    if cancelled() {
        return InstallOutcome {
            tool,
            ok: false,
            binary: None,
            lookup: None,
            version: None,
            source_used: Some(root.display().to_string()),
            command,
            exit_code: None,
            stdout: String::new(),
            stderr: String::new(),
            timed_out: false,
            cancelled: true,
            reason: Some("cancelled before start".into()),
            rung: Some(InstallRung::LocalCheckout),
            reason_kind: None,
        };
    }

    let mut cmd = match tool {
        ExternalTool::Devmap => {
            let cargo = match process::find_external_tool("cargo") {
                Some(c) => c,
                None => {
                    return InstallOutcome {
                        tool,
                        ok: false,
                        binary: None,
                        lookup: None,
                        version: None,
                        source_used: Some(root.display().to_string()),
                        command,
                        exit_code: None,
                        stdout: String::new(),
                        stderr: String::new(),
                        timed_out: false,
                        cancelled: false,
                        reason: Some("cargo is not installed".into()),
                        rung: Some(InstallRung::LocalCheckout),
                        reason_kind: None,
                    };
                }
            };
            let mut cmd = Command::new(&cargo);
            cmd.args([
                "install",
                "--path",
                &target.display().to_string(),
                "--locked",
                "--force",
            ]);
            cmd
        }
        ExternalTool::Manvi => {
            let go = match process::find_external_tool("go") {
                Some(g) => g,
                None => {
                    return InstallOutcome {
                        tool,
                        ok: false,
                        binary: None,
                        lookup: None,
                        version: None,
                        source_used: Some(root.display().to_string()),
                        command,
                        exit_code: None,
                        stdout: String::new(),
                        stderr: String::new(),
                        timed_out: false,
                        cancelled: false,
                        reason: Some("go is not installed".into()),
                        rung: Some(InstallRung::LocalCheckout),
                        reason_kind: None,
                    };
                }
            };
            let mut cmd = Command::new(&go);
            cmd.args(["-C", &target.display().to_string(), "install"])
                .args(manvi_packages(&target));
            cmd
        }
    };

    cmd.current_dir(&target);

    let label = match tool {
        ExternalTool::Devmap => "cargo install",
        ExternalTool::Manvi => "go install",
    };
    match run_cancellable_install(&mut cmd, label, tool, Some(InstallRung::LocalCheckout)) {
        InstallRun::Cancelled { stdout, stderr } => InstallOutcome {
            tool,
            ok: false,
            binary: None,
            lookup: None,
            version: None,
            source_used: Some(root.display().to_string()),
            command,
            exit_code: None,
            stdout,
            stderr,
            timed_out: false,
            cancelled: true,
            reason: Some("cancelled".into()),
            rung: Some(InstallRung::LocalCheckout),
            reason_kind: None,
        },
        InstallRun::Failed(err) => {
            let was_timeout = process::is_run_timeout(err.message());
            // The source module may itself be a nested checkout. The approval
            // flow must name the same repository that process admission checks.
            let source = if crate::repository_trust::refused(err.message()) {
                git_cli::find_git_root(&target).unwrap_or_else(|| root.clone())
            } else {
                root.clone()
            };
            InstallOutcome {
                tool,
                ok: false,
                binary: None,
                lookup: None,
                version: None,
                source_used: Some(source.display().to_string()),
                command,
                exit_code: None,
                stdout: String::new(),
                stderr: err.message().to_string(),
                timed_out: was_timeout,
                cancelled: cancelled(),
                reason_kind: reason_kind_of(&err),
                reason: Some(err.into_message()),
                rung: Some(InstallRung::LocalCheckout),
            }
        }
        InstallRun::Finished(run) => {
            let stdout = bytes_to_string(run.stdout);
            let stderr = bytes_to_string(run.stderr);
            if !run.success {
                return InstallOutcome {
                    tool,
                    ok: false,
                    binary: None,
                    lookup: None,
                    version: None,
                    source_used: Some(root.display().to_string()),
                    command,
                    exit_code: Some(run.status_code),
                    stdout,
                    stderr,
                    timed_out: false,
                    cancelled: false,
                    reason: Some(format!(
                        "{} install exited {}",
                        tool.as_str(),
                        run.status_code
                    )),
                    rung: Some(InstallRung::LocalCheckout),
                    reason_kind: None,
                };
            }
            finish_ok(
                tool,
                InstallRung::LocalCheckout,
                command,
                Some(root.display().to_string()),
                stdout,
                stderr,
                Some(run.status_code),
            )
        }
    }
}

pub fn preflight(tool: ExternalTool) -> PreflightReport {
    preflight_with(
        tool,
        cfg!(windows),
        process::find_external_tool,
        find_windows_cl_via_vswhere,
    )
}

/// Parse the first non-empty path line from `vswhere.exe -find ... cl.exe` output.
fn parse_vswhere_cl_output(stdout: &str) -> Option<String> {
    stdout
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .map(ToOwned::to_owned)
}

/// Locate MSVC `cl.exe` via Visual Studio Installer's `vswhere.exe` on Windows.
fn find_windows_cl_via_vswhere() -> Option<String> {
    let mut candidates = Vec::new();
    for env_key in ["ProgramFiles(x86)", "ProgramFiles"] {
        if let Some(root) = std::env::var_os(env_key).filter(|v| !v.is_empty()) {
            candidates.push(
                PathBuf::from(root)
                    .join("Microsoft Visual Studio")
                    .join("Installer")
                    .join("vswhere.exe"),
            );
        }
    }
    candidates.push(
        PathBuf::from(r"C:\Program Files (x86)")
            .join("Microsoft Visual Studio")
            .join("Installer")
            .join("vswhere.exe"),
    );
    if let Some(on_path) = process::find_external_tool("vswhere.exe") {
        candidates.push(PathBuf::from(on_path));
    }
    let vswhere = candidates.into_iter().find(|p| p.is_file())?;
    let mut cmd = Command::new(&vswhere);
    cmd.args([
        "-latest",
        "-products",
        "*",
        "-requires",
        "Microsoft.VisualStudio.Component.VC.Tools.x86.x64",
        "-find",
        r"VC\Tools\MSVC\**\bin\Host*\*\cl.exe",
    ]);
    let run = process::run_bounded_capped(cmd, "vswhere", Duration::from_secs(5), None, 64 * 1024)
        .ok()?;
    let run = run.require_complete("vswhere").ok()?;
    if !run.success {
        return None;
    }
    let path = parse_vswhere_cl_output(&String::from_utf8_lossy(&run.stdout))?;
    Path::new(&path).is_file().then_some(path)
}

/// The C compiler on this machine. Windows has MSVC's `cl.exe` as well, which is
/// on `PATH` only in a developer prompt, so the Visual Studio Installer is asked.
fn find_c_compiler(
    is_windows: bool,
    find_tool: &mut dyn FnMut(&str) -> Option<String>,
    find_vswhere_cl: &mut dyn FnMut() -> Option<String>,
) -> Option<String> {
    for name in ["cc", "clang", "gcc"] {
        if let Some(path) = find_tool(name) {
            return Some(path);
        }
    }
    if !is_windows {
        return None;
    }
    find_tool("cl.exe")
        .or_else(|| find_tool("cl"))
        .or_else(find_vswhere_cl)
}

fn preflight_with<F, V>(
    tool: ExternalTool,
    is_windows: bool,
    mut find_tool: F,
    mut find_vswhere_cl: V,
) -> PreflightReport
where
    F: FnMut(&str) -> Option<String>,
    V: FnMut() -> Option<String>,
{
    let mut requirements = Vec::new();
    match tool {
        ExternalTool::Devmap => {
            let cargo = find_tool("cargo");
            let ver = cargo.as_ref().and_then(|p| {
                let mut cmd = Command::new(p);
                cmd.arg("--version");
                process::run_bounded_capped(cmd, "cargo", Duration::from_secs(5), None, 8 * 1024)
                    .ok()
                    .and_then(|run| run.require_complete("cargo").ok())
                    .filter(|run| run.success)
                    .map(|r| String::from_utf8_lossy(&r.stdout).trim().to_string())
            });
            requirements.push(PreflightRequirement {
                name: "cargo".into(),
                found: cargo.is_some(),
                path: cargo.clone(),
                version: ver,
                satisfies: cargo.is_some(),
                note: cargo
                    .is_none()
                    .then(|| "needed for cargo install / --git".into()),
            });
            let cc = find_c_compiler(is_windows, &mut find_tool, &mut find_vswhere_cl);
            requirements.push(PreflightRequirement {
                name: "c_compiler".into(),
                found: cc.is_some(),
                path: cc.clone(),
                version: None,
                satisfies: cc.is_some(),
                note: cc.is_none().then(|| {
                    if is_windows {
                        "devmap-extract compiles tree-sitter grammars; install Visual Studio Build Tools (cl.exe) or a C compiler".into()
                    } else {
                        "devmap-extract compiles tree-sitter grammars; missing cc fails mid-build"
                            .into()
                    }
                }),
            });
        }
        ExternalTool::Manvi => {
            let go = find_tool("go");
            let ver = go.as_ref().and_then(|p| {
                let mut cmd = Command::new(p);
                cmd.arg("version");
                process::run_bounded_capped(cmd, "go", Duration::from_secs(5), None, 8 * 1024)
                    .ok()
                    .and_then(|run| run.require_complete("go").ok())
                    .filter(|run| run.success)
                    .map(|r| String::from_utf8_lossy(&r.stdout).trim().to_string())
            });
            let satisfies = ver
                .as_deref()
                .map(|v| {
                    // go 1.27+ preferred (module directive); accept 1.22+ as soft.
                    v.contains("go1.2") || v.contains("go1.3") || v.contains("devel")
                })
                .unwrap_or(false);
            requirements.push(PreflightRequirement {
                name: "go".into(),
                found: go.is_some(),
                path: go,
                version: ver,
                satisfies,
                note: (!satisfies)
                    .then(|| "Manvi go.mod directs go 1.27.4; install a matching toolchain".into()),
            });
        }
    }
    let curl = find_tool("curl");
    requirements.push(PreflightRequirement {
        name: "curl".into(),
        found: curl.is_some(),
        path: curl.clone(),
        version: None,
        satisfies: curl.is_some(),
        note: curl
            .is_none()
            .then(|| "needed only for the prebuilt-release rung".into()),
    });

    let estimate = match tool {
        ExternalTool::Devmap => {
            // Phase 0 measured on this machine: cargo install --git 83s;
            // cold release (fresh CARGO_TARGET_DIR) 77s.
            "prebuilt: seconds; cargo --git ~83s measured / cold release ~77s; checkout similar (grammars + LTO)".into()
        }
        ExternalTool::Manvi => {
            "prebuilt: seconds; go install / checkout: under a minute typically".into()
        }
    };
    PreflightReport {
        tool,
        ok: requirements.iter().any(|r| r.satisfies),
        requirements,
        estimate,
    }
}

pub fn verify_connected(tool: ExternalTool) -> VerifyReport {
    match tool {
        ExternalTool::Devmap => verify_devmap(),
        ExternalTool::Manvi => verify_manvi(),
    }
}

/// Expected `@bharathvbcr/shared-contracts` version, canonical bundle digest,
/// and per-owner file digests for this Waylode build.
#[derive(Debug, Clone, PartialEq, Eq)]
struct ExpectedContractManifest {
    version: String,
    digest: String,
    /// DevCouncil-owned `schema-versions/v1.json` SHA-256 digest.
    schema_versions_digest: String,
    /// DevCouncil-owned `devmap-tools.json` SHA-256 digest.
    devmap_tools_digest: String,
    /// Manvi-owned `serve.ops.schema.json` SHA-256 digest.
    serve_ops_digest: String,
}

/// Resolves the expected shared contracts manifest locally without network
/// access: prefers a bundled `contracts/manifest.json` shipped beside the
/// desktop binary (portable archive / Tauri resource), falling back to the
/// compile-time embedded constants from `packages/shared-contracts/manifest.json`.
fn expected_contract_manifest() -> ExpectedContractManifest {
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            for candidate in [
                dir.join("contracts/manifest.json"),
                dir.join("../Resources/contracts/manifest.json"),
                dir.join("resources/contracts/manifest.json"),
            ] {
                if let Some(parsed) = read_local_contract_manifest(&candidate) {
                    return parsed;
                }
            }
        }
    }
    ExpectedContractManifest {
        version: env!("WAYLODE_CONTRACT_PACKAGE_VERSION").to_string(),
        digest: env!("WAYLODE_CONTRACT_MANIFEST_DIGEST").to_string(),
        schema_versions_digest: env!("WAYLODE_COMPAT_MANIFEST_DIGEST").to_string(),
        devmap_tools_digest: env!("WAYLODE_DEVMAP_TOOLS_DIGEST").to_string(),
        serve_ops_digest: env!("WAYLODE_SERVE_CONTRACT_DIGEST").to_string(),
    }
}

fn read_local_contract_manifest(path: &Path) -> Option<ExpectedContractManifest> {
    let raw = std::fs::read_to_string(path).ok()?;
    let doc: serde_json::Value = serde_json::from_str(&raw).ok()?;
    let version = doc
        .get("version")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())?
        .to_string();
    let digest = doc
        .get("digest")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit()))?
        .to_string();
    let file_digest = |key: &str, fallback: &str| -> String {
        doc.get("files")
            .and_then(|files| files.get(key))
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit()))
            .map(str::to_string)
            .unwrap_or_else(|| fallback.to_string())
    };
    Some(ExpectedContractManifest {
        version,
        digest,
        schema_versions_digest: file_digest(
            "schema-versions/v1.json",
            env!("WAYLODE_COMPAT_MANIFEST_DIGEST"),
        ),
        devmap_tools_digest: file_digest("devmap-tools.json", env!("WAYLODE_DEVMAP_TOOLS_DIGEST")),
        serve_ops_digest: file_digest(
            "serve.ops.schema.json",
            env!("WAYLODE_SERVE_CONTRACT_DIGEST"),
        ),
    })
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum ContractCheck {
    Match,
    LegacyWarning(String),
    Mismatch(String),
}

fn short_digest(d: &str) -> &str {
    d.get(..12).unwrap_or(d)
}

fn strict_contracts_enabled() -> bool {
    std::env::var("WAYLODE_STRICT_CONTRACTS")
        .ok()
        .is_some_and(|v| matches!(v.trim(), "1" | "true" | "TRUE" | "yes" | "YES"))
}

/// Validates a tool's reported `(contract_package_version, contract_manifest_digest)`
/// against Waylode's expected contract bundle.
///
/// - Exact match on both version and digest -> `Match`.
/// - Any reported version or digest that disagrees -> `Mismatch` (hard block).
/// - Partial metadata (only one of version/digest) -> `Mismatch` (hard block).
/// - Legacy binary omitting both fields -> `LegacyWarning` during the staged
///   migration window, or `Mismatch` when `strict` is enabled.
fn evaluate_contract_compatibility(
    tool_name: &str,
    expected: &ExpectedContractManifest,
    actual_version: Option<&str>,
    actual_digest: Option<&str>,
    strict: bool,
) -> ContractCheck {
    fn norm(opt: Option<&str>) -> Option<&str> {
        opt.map(str::trim).filter(|s| !s.is_empty())
    }
    match (norm(actual_version), norm(actual_digest)) {
        (Some(ver), Some(dig)) => {
            if ver == expected.version && dig == expected.digest {
                ContractCheck::Match
            } else {
                ContractCheck::Mismatch(format!(
                    "incompatible {tool_name} contract bundle: expected @bharathvbcr/shared-contracts {} ({}), got {} ({}); upgrade {tool_name} to match Waylode",
                    expected.version,
                    short_digest(&expected.digest),
                    ver,
                    short_digest(dig),
                ))
            }
        }
        (Some(ver), None) => ContractCheck::Mismatch(format!(
            "incompatible {tool_name} contract bundle: expected @bharathvbcr/shared-contracts {} ({}), got version {} without manifest digest; upgrade {tool_name} to match Waylode",
            expected.version,
            short_digest(&expected.digest),
            ver,
        )),
        (None, Some(dig)) => ContractCheck::Mismatch(format!(
            "incompatible {tool_name} contract bundle: expected @bharathvbcr/shared-contracts {} ({}), got digest {} without package version; upgrade {tool_name} to match Waylode",
            expected.version,
            short_digest(&expected.digest),
            short_digest(dig),
        )),
        (None, None) => {
            if strict {
                ContractCheck::Mismatch(format!(
                    "incompatible {tool_name} contract bundle: expected @bharathvbcr/shared-contracts {} ({}), got legacy binary with no contract metadata; upgrade {tool_name}",
                    expected.version,
                    short_digest(&expected.digest),
                ))
            } else {
                ContractCheck::LegacyWarning(format!(
                    "legacy {tool_name} build omits contract_package_version/contract_manifest_digest (expected {} / {}); accepted during staged migration — upgrade {tool_name}",
                    expected.version,
                    short_digest(&expected.digest),
                ))
            }
        }
    }
}

/// The DevCouncil-owned files of a shared-contracts bundle published before
/// `devmap` reported them one by one: bundle version, bundle digest,
/// `schema-versions/v1.json`, `devmap-tools.json`.
///
/// The `devmap` at `sidecar-pins.json` `devmap_rev` reports only the bundle. Its
/// bundle digest covers Manvi's file and the release train too, so without this
/// an edit to either would make Waylode refuse the build it pins itself.
const DEVCOUNCIL_FILES_BY_BUNDLE: [(&str, &str, &str, &str); 1] = [(
    "1.2.0",
    "16cdecba6372ccc793ba86140b9db285003770d1ce80baa223ffcba54c2c6c6d",
    "965313279b1bfc099bf6c2d6c2015937877fd7bea0403da897af11dda5af3f52",
    "1b3f3e78f709a56f62d50d60e9bc3e6456bb65a9ad18f54b0cd57f126f7714ba",
)];

/// Validates `devmap` against DevCouncil-owned file digests (`schema-versions/v1.json`
/// and `devmap-tools.json`) rather than the combined monolithic bundle digest so edits
/// to Manvi's `serve.ops.schema.json` never invalidate `devmap` handshakes.
///
/// A `devmap` that omits both per-owner digests but names a bundle listed in
/// [`DEVCOUNCIL_FILES_BY_BUNDLE`] is judged by that bundle's files, just as strictly.
/// Any other falls back to [`evaluate_contract_compatibility`].
fn evaluate_devmap_contract_compatibility(
    expected: &ExpectedContractManifest,
    actual_schema_versions_digest: Option<&str>,
    actual_devmap_tools_digest: Option<&str>,
    actual_version: Option<&str>,
    actual_bundle_digest: Option<&str>,
    strict: bool,
) -> ContractCheck {
    fn norm(opt: Option<&str>) -> Option<&str> {
        opt.map(str::trim).filter(|s| !s.is_empty())
    }
    let reported = (
        norm(actual_schema_versions_digest),
        norm(actual_devmap_tools_digest),
    );
    let files = match reported {
        (None, None) => DEVCOUNCIL_FILES_BY_BUNDLE
            .iter()
            .find(|(version, digest, _, _)| {
                norm(actual_version) == Some(*version)
                    && norm(actual_bundle_digest) == Some(*digest)
            })
            .map_or((None, None), |(_, _, sv, tools)| (Some(*sv), Some(*tools))),
        _ => reported,
    };
    match files {
        (Some(sv), Some(tools)) => {
            let mut mismatches = Vec::new();
            if sv != expected.schema_versions_digest {
                mismatches.push(format!(
                    "schema-versions/v1.json expected {}, got {}",
                    short_digest(&expected.schema_versions_digest),
                    short_digest(sv),
                ));
            }
            if tools != expected.devmap_tools_digest {
                mismatches.push(format!(
                    "devmap-tools.json expected {}, got {}",
                    short_digest(&expected.devmap_tools_digest),
                    short_digest(tools),
                ));
            }
            if mismatches.is_empty() {
                ContractCheck::Match
            } else {
                ContractCheck::Mismatch(format!(
                    "incompatible devmap DevCouncil contract digest: {}; upgrade devmap to match Waylode",
                    mismatches.join("; "),
                ))
            }
        }
        (Some(sv), None) => ContractCheck::Mismatch(format!(
            "incompatible devmap DevCouncil contract digest: got schema_versions_digest {} without devmap_tools_digest (expected {}); upgrade devmap to match Waylode",
            short_digest(sv),
            short_digest(&expected.devmap_tools_digest),
        )),
        (None, Some(tools)) => ContractCheck::Mismatch(format!(
            "incompatible devmap DevCouncil contract digest: got devmap_tools_digest {} without schema_versions_digest (expected {}); upgrade devmap to match Waylode",
            short_digest(tools),
            short_digest(&expected.schema_versions_digest),
        )),
        (None, None) => evaluate_contract_compatibility(
            "devmap",
            expected,
            actual_version,
            actual_bundle_digest,
            strict,
        ),
    }
}

/// Validates `manvi serve` against Manvi's `serve.ops.schema.json` digest
/// (`expected.serve_ops_digest` / `COMPILED_CONTRACT_DIGEST`) independently of
/// DevCouncil schema bumps, while retaining `contract_package_version` reporting
/// for diagnostics.
fn evaluate_manvi_contract_compatibility(
    expected: &ExpectedContractManifest,
    hello: &crate::harness::protocol::HelloResult,
    strict: bool,
) -> ContractCheck {
    use crate::harness::protocol::ContractDigestStatus;
    match hello.contract_digest_status(&expected.serve_ops_digest) {
        ContractDigestStatus::Matched => ContractCheck::Match,
        ContractDigestStatus::Mismatch { expected, actual } => ContractCheck::Mismatch(format!(
            "contract digest mismatch: manvi advertised {actual}, Waylode expects {expected}; upgrade manvi or rebuild Waylode"
        )),
        ContractDigestStatus::Missing => evaluate_contract_compatibility(
            "manvi",
            expected,
            hello.contract_package_version.as_deref(),
            hello.contract_manifest_digest.as_deref(),
            strict,
        ),
    }
}

/// Fields GitPulse needs from `devmap doctor --json`.
///
/// Contract (DevCouncil `doctor_report`): `schema_version` (on disk, may be
/// null), `expected_schema_version` (what the binary speaks),
/// `code_graph_schema_version`, `contract_package_version`,
/// `contract_manifest_digest`, plus the full `protocols/schema-versions/v1.json`
/// format vector (`extraction_schema_version`, `resolution_reuse_epoch`,
/// `stack_lease_format`, `csr_graph_version`, `dc_store`, `workbench_schema`),
/// plus `linked_grammar_count` / `store_path` / `version` which hosts may ignore.
struct DoctorSchemas {
    /// Binary's declared store schema — primary handshake value.
    #[allow(dead_code)]
    expected_schema_version: Option<i32>,
    /// On-disk store schema when a sqlite exists; null otherwise.
    #[allow(dead_code)]
    schema_version: Option<i32>,
    #[allow(dead_code)]
    code_graph_schema_version: Option<u32>,
    contract_package_version: Option<String>,
    contract_manifest_digest: Option<String>,
    schema_versions_digest: Option<String>,
    devmap_tools_digest: Option<String>,
    csr_graph_version: Option<u32>,
    extraction_schema_version: Option<String>,
    resolution_reuse_epoch: Option<String>,
    #[cfg(test)]
    stack_lease_format: Option<u32>,
    #[cfg(test)]
    dc_store: Option<u32>,
    #[cfg(test)]
    workbench_schema: Option<i64>,
}

fn parse_doctor_json(v: &serde_json::Value) -> DoctorSchemas {
    let i32_field = |keys: &[&str]| {
        keys.iter().find_map(|k| {
            v.get(*k).and_then(|x| {
                if x.is_null() {
                    None
                } else {
                    x.as_i64().and_then(|n| i32::try_from(n).ok())
                }
            })
        })
    };
    #[cfg(test)]
    let i64_field = |keys: &[&str]| {
        keys.iter().find_map(|k| {
            v.get(*k)
                .and_then(|x| if x.is_null() { None } else { x.as_i64() })
        })
    };
    let u32_field = |keys: &[&str]| {
        keys.iter().find_map(|k| {
            v.get(*k).and_then(|x| {
                if x.is_null() {
                    None
                } else {
                    x.as_u64().and_then(|n| u32::try_from(n).ok())
                }
            })
        })
    };
    let str_field = |keys: &[&str]| {
        keys.iter().find_map(|k| {
            v.get(*k)
                .and_then(|x| x.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
        })
    };
    let string_or_int_field = |keys: &[&str]| {
        keys.iter().find_map(|k| {
            v.get(*k).and_then(|x| {
                if x.is_null() {
                    None
                } else if let Some(s) = x.as_str() {
                    let trimmed = s.trim();
                    (!trimmed.is_empty()).then(|| trimmed.to_string())
                } else {
                    x.as_i64().map(|n| n.to_string())
                }
            })
        })
    };
    DoctorSchemas {
        // Prefer the binary's declared schema. Legacy aliases kept so an older
        // doctor payload does not force a --version scrape fallback.
        expected_schema_version: i32_field(&[
            "expected_schema_version",
            "store_schema",
            "store_schema_version",
        ]),
        schema_version: i32_field(&["schema_version"]),
        code_graph_schema_version: u32_field(&["code_graph_schema_version", "code_graph_schema"]),
        contract_package_version: str_field(&["contract_package_version"]),
        contract_manifest_digest: str_field(&["contract_manifest_digest"]),
        schema_versions_digest: str_field(&["schema_versions_digest"]),
        devmap_tools_digest: str_field(&["devmap_tools_digest"]),
        csr_graph_version: u32_field(&["csr_graph_version"]),
        extraction_schema_version: string_or_int_field(&["extraction_schema_version"]),
        resolution_reuse_epoch: string_or_int_field(&["resolution_reuse_epoch"]),
        #[cfg(test)]
        stack_lease_format: u32_field(&["stack_lease_format"]),
        #[cfg(test)]
        dc_store: u32_field(&["dc_store"]),
        #[cfg(test)]
        workbench_schema: i64_field(&["workbench_schema"]),
    }
}

/// Verifies every required format field from `devmap doctor --json` against
/// Waylode's vendored DevCouncil crate constants. Fails closed on any mismatch
/// or missing field so an out-of-sync `devmap` cannot slip past store-only
/// verification.
#[cfg(test)]
fn check_doctor_format_vector(parsed: &DoctorSchemas) -> Vec<String> {
    let expected_store = crate::codeintel::SUPPORTED_STORE_SCHEMA;
    let expected_cg = devmap_query::code_graph::CODE_GRAPH_SCHEMA_VERSION;
    let expected_extract = devmap_extract::cache::EXTRACTION_SCHEMA_VERSION;
    let expected_reuse = devmap_resolve::resolver::RESOLUTION_REUSE_EPOCH;
    let expected_lease = devmap_query::stacked::STACK_FORMAT_VERSION;
    let expected_csr = devmap_store::csr::DC_GRAPH_VERSION;
    let expected_dc_store = dc_store::SCHEMA_VERSION;
    let expected_workbench = dc_store::workbench::WORKBENCH_SCHEMA;

    let mut mismatches = Vec::new();
    if parsed.expected_schema_version != Some(expected_store) {
        mismatches.push(format!(
            "expected_schema_version {:?} ≠ vendored {expected_store}",
            parsed.expected_schema_version
        ));
    }
    if parsed.code_graph_schema_version != Some(expected_cg) {
        mismatches.push(format!(
            "code_graph_schema_version {:?} ≠ vendored {expected_cg}",
            parsed.code_graph_schema_version
        ));
    }
    if parsed.extraction_schema_version.as_deref() != Some(expected_extract) {
        mismatches.push(format!(
            "extraction_schema_version {:?} ≠ vendored {expected_extract:?}",
            parsed.extraction_schema_version
        ));
    }
    if parsed.resolution_reuse_epoch.as_deref() != Some(expected_reuse) {
        mismatches.push(format!(
            "resolution_reuse_epoch {:?} ≠ vendored {expected_reuse:?}",
            parsed.resolution_reuse_epoch
        ));
    }
    if parsed.stack_lease_format != Some(expected_lease) {
        mismatches.push(format!(
            "stack_lease_format {:?} ≠ vendored {expected_lease}",
            parsed.stack_lease_format
        ));
    }
    if parsed.csr_graph_version != Some(expected_csr) {
        mismatches.push(format!(
            "csr_graph_version {:?} ≠ vendored {expected_csr}",
            parsed.csr_graph_version
        ));
    }
    if parsed.dc_store != Some(expected_dc_store) {
        mismatches.push(format!(
            "dc_store {:?} ≠ vendored {expected_dc_store}",
            parsed.dc_store
        ));
    }
    if parsed.workbench_schema != Some(expected_workbench) {
        mismatches.push(format!(
            "workbench_schema {:?} ≠ vendored {expected_workbench}",
            parsed.workbench_schema
        ));
    }
    mismatches
}

/// `Some("too old for this Waylode: writes schema N, needs ≥ M")` when a
/// devmap reports a store schema below what this build's reader accepts
/// (`MIN_READER_SCHEMA_VERSION`). An unreported schema is not "too old": that
/// is "unverified", which [`verify_devmap`] reports as not ok on its own.
fn devmap_too_old(spoken: Option<i32>) -> Option<String> {
    let minimum = devmap_store::schema::MIN_READER_SCHEMA_VERSION;
    spoken
        .filter(|n| *n < minimum)
        .map(|n| format!("too old for this Waylode: writes schema {n}, needs ≥ {minimum}"))
}

fn verify_devmap() -> VerifyReport {
    let expected_schemas = compat::expected_devmap_schemas();
    let expected_store = expected_schemas.store_schema;
    let expected_cg = expected_schemas.code_graph_schema;
    let expected_contract = expected_contract_manifest();
    let strict = strict_contracts_enabled();
    let expected_csr = expected_schemas.csr_graph_version;
    let expected_extraction = expected_schemas.extraction_schema.as_str();
    let expected_epoch = expected_schemas.resolution_reuse_epoch.as_str();
    let binary = match crate::devmap::cli::resolve_binary() {
        Ok(r) => r.path,
        Err(e) => {
            return VerifyReport {
                tool: ExternalTool::Devmap,
                ok: false,
                binary: None,
                detail: e,
                store_schema: None,
                expected_store_schema: Some(expected_store),
                code_graph_schema: None,
                expected_code_graph_schema: Some(expected_cg),
                manvi_protocol: None,
                manvi_posture: None,
                contract_package_version: None,
                expected_contract_package_version: Some(expected_contract.version),
                contract_manifest_digest: None,
                expected_contract_manifest_digest: Some(expected_contract.digest),
                contract_compatibility_warning: None,
            };
        }
    };

    // The compatibility verifier must accept devmap first: the in-process check
    // against the digest-pinned shared manifest, and `DC_COMPAT_BINARY` too when
    // it is set. Passing it is necessary, not sufficient: the direct fail-closed
    // `devmap doctor --json` handshake below still enforces every canonical
    // schema field against the vendored constants plus the shared-contracts
    // metadata, so devmap is accepted only when both accept it.
    let compat_refusal = |detail: String,
                          spoken: Option<i32>,
                          cg: Option<u32>,
                          reported_version: Option<String>,
                          reported_digest: Option<String>,
                          warning: Option<String>| VerifyReport {
        tool: ExternalTool::Devmap,
        ok: false,
        binary: Some(binary.clone()),
        detail,
        store_schema: spoken,
        expected_store_schema: Some(expected_store),
        code_graph_schema: cg,
        expected_code_graph_schema: Some(expected_cg),
        manvi_protocol: None,
        manvi_posture: None,
        contract_package_version: reported_version,
        expected_contract_package_version: Some(expected_contract.version.clone()),
        contract_manifest_digest: reported_digest,
        expected_contract_manifest_digest: Some(expected_contract.digest.clone()),
        contract_compatibility_warning: warning,
    };
    match compat::verify_binary("devmap", &binary) {
        Ok(res) if res.ok => {}
        Ok(res) => {
            let spoken = res
                .reported
                .get("expected_schema_version")
                .and_then(serde_json::Value::as_i64)
                .and_then(|n| i32::try_from(n).ok());
            let cg = res
                .reported
                .get("code_graph_schema_version")
                .and_then(serde_json::Value::as_u64)
                .and_then(|n| u32::try_from(n).ok());
            let reported_str = |key: &str| {
                res.reported
                    .get(key)
                    .and_then(serde_json::Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string)
            };
            let reported_version = reported_str("contract_package_version");
            let reported_digest = reported_str("contract_manifest_digest");
            let reported_schema_versions_digest = reported_str("schema_versions_digest");
            let reported_devmap_tools_digest = reported_str("devmap_tools_digest");
            let mut detail = match devmap_too_old(spoken) {
                Some(reason) => format!("{reason}; {}", compat::format_diagnostics(&res)),
                None => compat::format_diagnostics(&res),
            };
            let warning = match evaluate_devmap_contract_compatibility(
                &expected_contract,
                reported_schema_versions_digest.as_deref(),
                reported_devmap_tools_digest.as_deref(),
                reported_version.as_deref(),
                reported_digest.as_deref(),
                strict,
            ) {
                ContractCheck::Mismatch(reason) => {
                    detail = format!("{detail}; {reason}");
                    None
                }
                ContractCheck::LegacyWarning(warn) => Some(warn),
                ContractCheck::Match => None,
            };
            return compat_refusal(
                detail,
                spoken,
                cg,
                reported_version,
                reported_digest,
                warning,
            );
        }
        Err(err) => return compat_refusal(err, None, None, None, None, None),
    }

    // Prefer `devmap doctor --json` over scraping `--version` prose.
    // Run in temp_dir so the probe never creates or mutates workspace state.
    let mut cmd = Command::new(&binary);
    cmd.args(["doctor", "--json"]);
    cmd.current_dir(std::env::temp_dir());
    if let Ok(run) = process::run_bounded_capped(
        cmd,
        "devmap doctor",
        Duration::from_secs(10),
        None,
        256 * 1024,
    ) {
        if run.success && run.incomplete.is_none() && run.stderr_incomplete.is_none() {
            if let Ok(v) = serde_json::from_slice::<serde_json::Value>(&run.stdout) {
                let parsed = parse_doctor_json(&v);
                // Handshake every declared schema field against vendored
                // constants — never pass on `expected_schema_version` alone.
                let spoken = parsed.expected_schema_version;
                let cg = parsed.code_graph_schema_version;
                let csr = parsed.csr_graph_version;
                let extraction = parsed.extraction_schema_version.as_deref();
                let epoch = parsed.resolution_reuse_epoch.as_deref();

                let mut mismatches: Vec<String> = Vec::new();
                if spoken != Some(expected_store) {
                    mismatches.push(format!(
                        "expected_schema_version={spoken:?} (expected {expected_store})"
                    ));
                }
                if cg != Some(expected_cg) {
                    mismatches.push(format!(
                        "code_graph_schema_version={cg:?} (expected {expected_cg})"
                    ));
                }
                if csr != Some(expected_csr) {
                    mismatches.push(format!(
                        "csr_graph_version={csr:?} (expected {expected_csr})"
                    ));
                }
                if extraction != Some(expected_extraction) {
                    mismatches.push(format!(
                        "extraction_schema_version={extraction:?} (expected {expected_extraction:?})"
                    ));
                }
                if epoch != Some(expected_epoch) {
                    mismatches.push(format!(
                        "resolution_reuse_epoch={epoch:?} (expected {expected_epoch:?})"
                    ));
                }
                let contract_check = evaluate_devmap_contract_compatibility(
                    &expected_contract,
                    parsed.schema_versions_digest.as_deref(),
                    parsed.devmap_tools_digest.as_deref(),
                    parsed.contract_package_version.as_deref(),
                    parsed.contract_manifest_digest.as_deref(),
                    strict,
                );
                let base_err = || {
                    if let Some(reason) = devmap_too_old(spoken) {
                        format!("{reason} ({binary}: {})", mismatches.join("; "))
                    } else {
                        format!(
                            "`{binary}` schema handshake failed: {}; update devmap to match Waylode",
                            mismatches.join("; ")
                        )
                    }
                };
                let (ok, detail, warning) = match (&contract_check, mismatches.is_empty()) {
                    (ContractCheck::Mismatch(reason), true) => (false, reason.clone(), None),
                    (ContractCheck::Mismatch(reason), false) => {
                        (false, format!("{}; {reason}", base_err()), None)
                    }
                    (ContractCheck::Match, true) => (
                        true,
                        format!(
                            "doctor ok — expected_schema_version {expected_store}, code_graph_schema_version {expected_cg}, csr_graph_version {expected_csr}, extraction_schema_version {expected_extraction}, resolution_reuse_epoch {expected_epoch}, contracts {} ({})",
                            expected_contract.version,
                            short_digest(&expected_contract.digest),
                        ),
                        None,
                    ),
                    (ContractCheck::LegacyWarning(warn), true) => (
                        true,
                        format!(
                            "doctor ok — expected_schema_version {expected_store}, code_graph_schema_version {expected_cg}, csr_graph_version {expected_csr}, extraction_schema_version {expected_extraction}, resolution_reuse_epoch {expected_epoch} (warning: {warn})"
                        ),
                        Some(warn.clone()),
                    ),
                    (_, false) => {
                        let warn = match contract_check {
                            ContractCheck::LegacyWarning(w) => Some(w),
                            _ => None,
                        };
                        (false, base_err(), warn)
                    }
                };
                return VerifyReport {
                    tool: ExternalTool::Devmap,
                    ok,
                    binary: Some(binary),
                    detail,
                    store_schema: spoken.or(parsed.schema_version),
                    expected_store_schema: Some(expected_store),
                    code_graph_schema: cg,
                    expected_code_graph_schema: Some(expected_cg),
                    manvi_protocol: None,
                    manvi_posture: None,
                    contract_package_version: parsed.contract_package_version,
                    expected_contract_package_version: Some(expected_contract.version),
                    contract_manifest_digest: parsed.contract_manifest_digest,
                    expected_contract_manifest_digest: Some(expected_contract.digest),
                    contract_compatibility_warning: warning,
                };
            }
        }
    }

    let mut cmd = Command::new(&binary);
    cmd.arg("--version");
    cmd.current_dir(std::env::temp_dir());
    let run = match process::run_bounded_capped(
        cmd,
        "devmap --version",
        Duration::from_secs(5),
        None,
        64 * 1024,
    ) {
        Ok(r) => r,
        Err(e) => {
            return VerifyReport {
                tool: ExternalTool::Devmap,
                ok: false,
                binary: Some(binary),
                detail: e.into_message(),
                store_schema: None,
                expected_store_schema: Some(expected_store),
                code_graph_schema: None,
                expected_code_graph_schema: Some(expected_cg),
                manvi_protocol: None,
                manvi_posture: None,
                contract_package_version: None,
                expected_contract_package_version: Some(expected_contract.version),
                contract_manifest_digest: None,
                expected_contract_manifest_digest: Some(expected_contract.digest),
                contract_compatibility_warning: None,
            };
        }
    };
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&run.stdout),
        String::from_utf8_lossy(&run.stderr)
    );
    let store = scrape_schema(&text, "store schema");
    let detail = if let Some(reason) = devmap_too_old(store) {
        reason
    } else {
        format!(
            "`{binary}` did not answer `devmap doctor --json` with full schema handshake (expected expected_schema_version={expected_store}, code_graph_schema_version={expected_cg}, csr_graph_version={expected_csr}, extraction_schema_version={expected_extraction:?}, resolution_reuse_epoch={expected_epoch:?}); --version output: {}",
            text.lines()
                .next()
                .unwrap_or("")
                .chars()
                .take(160)
                .collect::<String>()
        )
    };
    VerifyReport {
        tool: ExternalTool::Devmap,
        ok: false,
        binary: Some(binary),
        detail,
        store_schema: store,
        expected_store_schema: Some(expected_store),
        code_graph_schema: scrape_schema_u32(&text, "code graph schema"),
        expected_code_graph_schema: Some(expected_cg),
        manvi_protocol: None,
        manvi_posture: None,
        contract_package_version: None,
        expected_contract_package_version: Some(expected_contract.version),
        contract_manifest_digest: None,
        expected_contract_manifest_digest: Some(expected_contract.digest),
        contract_compatibility_warning: None,
    }
}

fn scrape_schema(text: &str, label: &str) -> Option<i32> {
    let lower = text.to_ascii_lowercase();
    let needle = label.to_ascii_lowercase();
    let idx = lower.find(&needle)?;
    let after = &text[idx + label.len()..];
    let digits: String = after
        .chars()
        .skip_while(|c| !c.is_ascii_digit())
        .take_while(|c| c.is_ascii_digit())
        .collect();
    digits.parse().ok()
}

fn scrape_schema_u32(text: &str, label: &str) -> Option<u32> {
    scrape_schema(text, label).map(|v| v as u32)
}

fn verify_manvi() -> VerifyReport {
    let expected_contract = expected_contract_manifest();
    let strict = strict_contracts_enabled();
    match crate::harness::sidecar::handshake() {
        Ok((binary, hello)) => {
            use crate::harness::protocol::ContractDigestStatus;
            let digest_status = hello.contract_digest_status(&expected_contract.serve_ops_digest);
            let contract_check =
                evaluate_manvi_contract_compatibility(&expected_contract, &hello, strict);
            let (ok, detail, warning) = match contract_check {
                ContractCheck::Match => {
                    let reported_ver = hello
                        .contract_package_version
                        .as_deref()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .unwrap_or(expected_contract.version.as_str());
                    (
                        true,
                        match digest_status {
                            ContractDigestStatus::Matched => format!(
                                "hello ok — protocol {}, posture {}, {} ops, contract_digest {}, contracts {}",
                                hello.protocol,
                                hello.posture,
                                hello.ops.len(),
                                short_digest(&expected_contract.serve_ops_digest),
                                reported_ver,
                            ),
                            _ => format!(
                                "hello ok — protocol {}, posture {}, {} ops, contracts {} ({})",
                                hello.protocol,
                                hello.posture,
                                hello.ops.len(),
                                expected_contract.version,
                                short_digest(&expected_contract.digest),
                            ),
                        },
                        None,
                    )
                }
                ContractCheck::LegacyWarning(warn) => (
                    true,
                    format!(
                        "hello ok — protocol {}, posture {}, {} ops (warning: {warn})",
                        hello.protocol,
                        hello.posture,
                        hello.ops.len(),
                    ),
                    Some(warn),
                ),
                ContractCheck::Mismatch(reason) => (false, reason, None),
            };
            VerifyReport {
                tool: ExternalTool::Manvi,
                ok,
                binary: Some(binary),
                detail,
                store_schema: None,
                expected_store_schema: None,
                code_graph_schema: None,
                expected_code_graph_schema: None,
                manvi_protocol: Some(hello.protocol),
                manvi_posture: Some(hello.posture),
                contract_package_version: hello.contract_package_version,
                expected_contract_package_version: Some(expected_contract.version),
                contract_manifest_digest: hello.contract_manifest_digest,
                expected_contract_manifest_digest: Some(expected_contract.digest),
                contract_compatibility_warning: warning,
            }
        }
        Err(e) => VerifyReport {
            tool: ExternalTool::Manvi,
            ok: false,
            binary: crate::harness::sidecar::resolve_binary(),
            detail: e.message(),
            store_schema: None,
            expected_store_schema: None,
            code_graph_schema: None,
            expected_code_graph_schema: None,
            manvi_protocol: None,
            manvi_posture: None,
            contract_package_version: None,
            expected_contract_package_version: Some(expected_contract.version),
            contract_manifest_digest: None,
            expected_contract_manifest_digest: Some(expected_contract.digest),
            contract_compatibility_warning: None,
        },
    }
}

/// Clone the public source repo into `parent_dir/<Name>`, check out the pinned
/// commit detached, and persist `source_root`.
pub fn clone_source(tool: ExternalTool, parent_dir: &str) -> CloneSourceOutcome {
    clone_source_from(tool, tool.public_git(), tool.pinned_rev(), parent_dir)
}

fn clone_source_from(
    tool: ExternalTool,
    url: &str,
    pinned_rev: &str,
    parent_dir: &str,
) -> CloneSourceOutcome {
    let parent = PathBuf::from(parent_dir);
    if !parent.is_dir() {
        return CloneSourceOutcome {
            tool,
            ok: false,
            path: None,
            reason: Some(format!("{parent_dir} is not a directory")),
        };
    }
    if pinned_rev.is_empty() || pinned_rev.starts_with('-') {
        return CloneSourceOutcome {
            tool,
            ok: false,
            path: None,
            reason: Some(format!("invalid pinned revision {pinned_rev:?}")),
        };
    }
    match crate::engine::git_writer::GitWriter::clone_repo(url, parent_dir) {
        Ok(cloned) => {
            let dest = PathBuf::from(&cloned);
            if let Err(error) = git_cli::git_text(&dest, &["checkout", "--detach", pinned_rev]) {
                return CloneSourceOutcome {
                    tool,
                    ok: false,
                    path: Some(cloned),
                    reason: Some(format!(
                        "cloned repository, but failed to check out pinned commit {pinned_rev}: {}",
                        error.into_message()
                    )),
                };
            }
            match install_target(tool, &dest) {
                Ok(_) => match tool_config::set_source_root(tool, &cloned) {
                    Ok(()) => CloneSourceOutcome {
                        tool,
                        ok: true,
                        path: Some(cloned),
                        reason: None,
                    },
                    Err(error) => CloneSourceOutcome {
                        tool,
                        ok: false,
                        path: Some(cloned),
                        reason: Some(format!(
                            "cloned but the source root could not be saved: {error}"
                        )),
                    },
                },
                Err(reason) => CloneSourceOutcome {
                    tool,
                    ok: false,
                    path: Some(cloned),
                    reason: Some(format!("clone landed but layout invalid: {reason}")),
                },
            }
        }
        Err(e) => CloneSourceOutcome {
            tool,
            ok: false,
            path: None,
            reason: Some(e.into_message()),
        },
    }
}

/// Select which rung `assess_ladder` would pick when prerequisites are forced.
#[cfg(test)]
pub fn select_rung_for_test(rungs: &[RungStatus]) -> Option<InstallRung> {
    if rungs
        .iter()
        .any(|r| r.rung == InstallRung::AlreadyOnPath && r.available)
    {
        return Some(InstallRung::AlreadyOnPath);
    }
    rungs
        .iter()
        .find(|r| r.available && !matches!(r.rung, InstallRung::AlreadyOnPath))
        .map(|r| r.rung)
}

#[cfg(test)]
mod tests {
    #[cfg(unix)]
    use crate::procguard::LockedSpawn;
    #[test]
    fn audit_schema_numbers_cannot_wrap_into_supported_versions() {
        let value = serde_json::json!({"expected_schema_version": 4294967315_i64, "code_graph_schema_version": 4294967298_i64});
        let parsed = super::parse_doctor_json(&value);
        assert_eq!(parsed.expected_schema_version, None);
        assert_eq!(parsed.code_graph_schema_version, None);
    }
    use super::*;
    use std::fs;
    use tempfile::TempDir;

    #[cfg(unix)]
    fn audit_binary(dir: &Path, script: &str) -> String {
        use std::os::unix::fs::PermissionsExt;
        let path = dir.join("devmap");
        fs::write(&path, format!("#!/bin/sh\n{script}\n")).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
        path.to_string_lossy().into_owned()
    }

    #[test]
    #[cfg(unix)]
    fn audit_version_probe_requires_success_and_complete_output() {
        let dir = TempDir::new().unwrap();
        for script in [
            "echo 'devmap version 1'; exit 1",
            "echo 'devmap version 1' >&2; sleep 3 &",
        ] {
            let binary = audit_binary(dir.path(), script);
            assert!(
                probe_version(&binary, ExternalTool::Devmap).is_none(),
                "accepted: {script}"
            );
        }
    }

    #[test]
    #[cfg(unix)]
    fn audit_schema_handshake_requires_success() {
        let _lock = crate::harness::sidecar::test_serial();
        let dir = TempDir::new().unwrap();
        let binary = audit_binary(
            dir.path(),
            &format!(
                "echo 'devmap (store schema {})'; exit 1",
                devmap_store::schema::CURRENT_SCHEMA_VERSION
            ),
        );
        let bound = crate::devmap::cli::bind_test_binary(binary);
        let report = verify_devmap();
        drop(bound);
        assert!(!report.ok, "failed command approved: {report:?}");
    }

    #[test]
    #[cfg(unix)]
    fn audit_installer_retained_pipes_are_bounded_and_incomplete() {
        let _lock = crate::harness::sidecar::test_serial();
        clear_cancel();
        let mut cmd = Command::new("sh");
        cmd.args(["-c", "printf progress; sleep 4 &"]);
        let started = Instant::now();
        let run = run_cancellable_install(&mut cmd, "fixture", ExternalTool::Devmap, None);
        assert!(
            started.elapsed() < crate::test_support::coverage_relaxed(Duration::from_secs(3)),
            "install drain hung: {:?}",
            started.elapsed()
        );
        match run {
            InstallRun::Finished(run) => assert!(run.incomplete.is_some()),
            _ => panic!("lost child exit status"),
        }
    }

    #[test]
    fn find_sibling_walks_ancestors() {
        let tmp = TempDir::new().unwrap();
        let nest = tmp.path().join("a/b/c");
        fs::create_dir_all(&nest).unwrap();
        let sibling = tmp.path().join("a/DevCouncil");
        make_devcouncil_checkout(&sibling);
        let found = find_sibling(ExternalTool::Devmap, &nest).expect("sibling");
        assert_eq!(found, sibling);
    }

    fn make_devcouncil_checkout(root: &Path) {
        let crate_dir = root.join("rust/devmap-cli");
        fs::create_dir_all(&crate_dir).unwrap();
        fs::write(
            crate_dir.join("Cargo.toml"),
            "[package]\nname=\"devmap-cli\"\n",
        )
        .unwrap();
    }

    fn make_manvi_checkout(root: &Path) {
        fs::create_dir_all(root.join("manvi/cmd/manvi")).unwrap();
        fs::write(root.join("manvi/go.mod"), "module manvi\n").unwrap();
    }

    #[test]
    fn find_sibling_skips_same_named_directory_without_a_checkout() {
        // Manvi's own data folder (%LOCALAPPDATA%\\Manvi) is named like the repo.
        let tmp = TempDir::new().unwrap();
        let nest = tmp.path().join("Local/Waylode");
        fs::create_dir_all(&nest).unwrap();
        fs::create_dir_all(tmp.path().join("Local/Manvi/state")).unwrap();
        assert_eq!(find_sibling(ExternalTool::Manvi, &nest), None);
    }

    #[test]
    fn find_sibling_decoy_does_not_hide_a_real_manvi_checkout() {
        let tmp = TempDir::new().unwrap();
        let nest = tmp.path().join("src/Local/Waylode");
        fs::create_dir_all(&nest).unwrap();
        fs::create_dir_all(tmp.path().join("src/Local/Manvi")).unwrap();
        let real = tmp.path().join("src/Manvi");
        make_manvi_checkout(&real);
        assert_eq!(find_sibling(ExternalTool::Manvi, &nest), Some(real));
    }

    #[test]
    fn find_sibling_decoy_does_not_hide_a_real_devcouncil_checkout() {
        let tmp = TempDir::new().unwrap();
        let nest = tmp.path().join("src/Local/Waylode");
        fs::create_dir_all(&nest).unwrap();
        fs::create_dir_all(tmp.path().join("src/Local/DevCouncil")).unwrap();
        let real = tmp.path().join("src/DevCouncil");
        make_devcouncil_checkout(&real);
        assert_eq!(find_sibling(ExternalTool::Devmap, &nest), Some(real));
    }

    #[test]
    fn find_ancestor_dir_applies_the_caller_predicate() {
        let tmp = TempDir::new().unwrap();
        let nest = tmp.path().join("a/b");
        fs::create_dir_all(&nest).unwrap();
        fs::create_dir_all(tmp.path().join("a/b/Thing")).unwrap();
        fs::create_dir_all(tmp.path().join("a/Thing")).unwrap();
        fs::write(tmp.path().join("a/Thing/marker"), "").unwrap();
        let found = find_ancestor_dir(&["Thing"], &nest, |d| d.join("marker").is_file());
        assert_eq!(found, Some(tmp.path().join("a/Thing")));
    }

    #[test]
    fn find_sibling_misses_cleanly() {
        let tmp = TempDir::new().unwrap();
        let nest = tmp.path().join("alone");
        fs::create_dir_all(&nest).unwrap();
        // Layout-checked, so a stray directory above the temp tree cannot
        // satisfy it (e.g. %LOCALAPPDATA%\\Manvi on a Windows host).
        assert!(find_sibling(ExternalTool::Devmap, &nest).is_none());
        assert!(find_sibling(ExternalTool::Manvi, &nest).is_none());
    }

    /// Both tools' source beside `<tmp>/apps/Waylode`, the folder to walk from.
    fn sources_beside_the_app(tmp: &Path) -> PathBuf {
        let app = tmp.join("apps/Waylode");
        fs::create_dir_all(&app).unwrap();
        make_devcouncil_checkout(&tmp.join("apps/DevCouncil"));
        make_manvi_checkout(&tmp.join("apps/Manvi"));
        app
    }

    const ROOT_ENVS: [&str; 4] = [
        "WAYLODE_DEVCOUNCIL_ROOT",
        "GITPULSE_DEVCOUNCIL_ROOT",
        "WAYLODE_MANVI_ROOT",
        "GITPULSE_MANVI_ROOT",
    ];

    fn assert_says_who_reads_the_variable(text: &str, root_env: &str) {
        assert!(text.contains("Waylode itself has to see"), "{text}");
        if cfg!(target_os = "macos") {
            let command = format!("`launchctl setenv {root_env} <folder>`");
            assert!(text.contains("Dock"), "{text}");
            assert!(text.contains(&command), "{text}");
        }
    }

    #[test]
    fn only_a_development_build_looks_for_source_above_its_own_folder() {
        let serial = crate::test_support::env::env_serial();
        let tmp = TempDir::new().unwrap();
        let mut env = crate::test_support::env::bind_env(&serial).set(
            crate::tool_config::TOOL_CONFIG_ENV,
            tmp.path().join("tools.json"),
        );
        for name in ROOT_ENVS {
            env = env.remove(name);
        }
        let _env = env.invalidating(crate::tool_config::invalidate_cache);
        let walk_from = [sources_beside_the_app(tmp.path())];
        for (tool, name, root_env) in [
            (
                ExternalTool::Devmap,
                "DevCouncil",
                "WAYLODE_DEVCOUNCIL_ROOT",
            ),
            (ExternalTool::Manvi, "Manvi", "WAYLODE_MANVI_ROOT"),
        ] {
            assert_eq!(
                resolve_source_root_from(tool, true, &walk_from),
                Ok(tmp.path().join("apps").join(name))
            );
            let reason = resolve_source_root_from(tool, false, &walk_from)
                .expect_err("an installed app does not search");
            for step in [name, "Source step", root_env] {
                assert!(reason.contains(step), "{step} missing: {reason}");
            }
            assert_says_who_reads_the_variable(&reason, root_env);
            assert_says_who_reads_the_variable(&no_source_block(tool), root_env);
        }
    }

    #[test]
    fn a_source_folder_the_person_set_is_used_in_every_build() {
        let serial = crate::test_support::env::env_serial();
        let tmp = TempDir::new().unwrap();
        let mut env = crate::test_support::env::bind_env(&serial).set(
            crate::tool_config::TOOL_CONFIG_ENV,
            tmp.path().join("tools.json"),
        );
        for name in ROOT_ENVS {
            env = env.remove(name);
        }
        let _env = env.invalidating(crate::tool_config::invalidate_cache);
        let walk_from = [sources_beside_the_app(tmp.path())];
        let saved = tmp.path().join("saved");
        let named = tmp.path().join("named");
        fs::create_dir_all(&saved).unwrap();
        fs::create_dir_all(&named).unwrap();
        for (tool, root_env) in [
            (ExternalTool::Devmap, "WAYLODE_DEVCOUNCIL_ROOT"),
            (ExternalTool::Manvi, "WAYLODE_MANVI_ROOT"),
        ] {
            crate::tool_config::set_source_root(tool, saved.to_str().unwrap()).unwrap();
            for development_build in [false, true] {
                assert_eq!(
                    resolve_source_root_from(tool, development_build, &walk_from),
                    Ok(saved.clone())
                );
            }
            let _named = crate::test_support::env::bind_env(&serial).set(root_env, &named);
            for development_build in [false, true] {
                assert_eq!(
                    resolve_source_root_from(tool, development_build, &walk_from),
                    Ok(named.clone())
                );
            }
        }
    }

    #[test]
    fn a_saved_source_folder_that_is_gone_is_named() {
        let _lock = crate::harness::sidecar::test_serial();
        let serial = crate::test_support::env::env_serial();
        let tmp = TempDir::new().unwrap();
        let mut env = crate::test_support::env::bind_env(&serial).set(
            crate::tool_config::TOOL_CONFIG_ENV,
            tmp.path().join("tools.json"),
        );
        for name in ROOT_ENVS {
            env = env.remove(name);
        }
        let _env = env.invalidating(crate::tool_config::invalidate_cache);
        let walk_from = [sources_beside_the_app(tmp.path())];
        for (tool, name, root_env) in [
            (
                ExternalTool::Devmap,
                "DevCouncil",
                "WAYLODE_DEVCOUNCIL_ROOT",
            ),
            (ExternalTool::Manvi, "Manvi", "WAYLODE_MANVI_ROOT"),
        ] {
            let gone = tmp.path().join(format!("moved-away-{name}"));
            let saved = gone.to_str().unwrap();
            crate::tool_config::set_source_root(tool, saved).unwrap();
            let reason = resolve_source_root_from(tool, false, &walk_from).unwrap_err();
            for part in [name, saved, "no longer there", "Source step", root_env] {
                assert!(reason.contains(part), "{part} missing: {reason}");
            }
            assert_says_who_reads_the_variable(&reason, root_env);
            assert!(!reason.contains("is set:"), "{reason}");

            // What Setup shows, for a build that found no other source.
            let block = no_source_block(tool);
            for part in [saved, "no longer there", "Source step", root_env] {
                assert!(block.contains(part), "{part} missing: {block}");
            }
            assert_says_who_reads_the_variable(&block, root_env);

            // Something else is at that place now: it is not gone, and not usable.
            fs::write(&gone, "").unwrap();
            let reason = resolve_source_root_from(tool, false, &walk_from).unwrap_err();
            assert!(reason.contains(saved), "{reason}");
            assert!(reason.contains("is not a folder"), "{reason}");

            // A folder named in the environment is what counts then, saved or not.
            let missing = tmp.path().join("missing");
            let _named = crate::test_support::env::bind_env(&serial).set(root_env, &missing);
            let reason = resolve_source_root_from(tool, false, &walk_from).unwrap_err();
            assert!(reason.contains(root_env), "{reason}");
            assert!(!reason.contains(saved), "{reason}");
            assert!(!no_source_block(tool).contains(saved));
        }
    }

    #[test]
    fn install_target_requires_real_layout() {
        let tmp = TempDir::new().unwrap();
        let err = install_target(ExternalTool::Devmap, tmp.path()).unwrap_err();
        assert!(err.contains("devmap-cli"), "{err}");

        let crate_dir = tmp.path().join("rust/devmap-cli");
        fs::create_dir_all(&crate_dir).unwrap();
        fs::write(
            crate_dir.join("Cargo.toml"),
            "[package]\nname=\"devmap-cli\"\n",
        )
        .unwrap();
        let ok = install_target(ExternalTool::Devmap, tmp.path()).unwrap();
        assert_eq!(ok, crate_dir);
    }

    #[test]
    fn manvi_install_target_accepts_module_root() {
        let tmp = TempDir::new().unwrap();
        let module = tmp.path().join("manvi");
        fs::create_dir_all(module.join("cmd/manvi")).unwrap();
        fs::write(module.join("go.mod"), "module manvi\n").unwrap();
        let ok = install_target(ExternalTool::Manvi, tmp.path()).unwrap();
        assert_eq!(ok, module);
    }

    #[test]
    fn documented_commands_match_product_contract() {
        let cmd = documented_command(ExternalTool::Devmap, Some(Path::new("/x/devmap-cli")));
        assert!(cmd.contains("cargo install --path"));
        assert!(cmd.contains("--locked"));
        assert!(cmd.contains("--force"));

        let fallback = documented_command(ExternalTool::Devmap, None);
        assert!(fallback.contains("rust/devmap-cli"), "{fallback}");

        let cmd = documented_command(ExternalTool::Manvi, Some(Path::new("/x/manvi")));
        assert!(cmd.contains("go -C"));
        assert!(cmd.contains("install ./cmd/manvi"));
    }

    #[test]
    fn a_manvi_checkout_installs_the_account_launcher_when_it_has_one() {
        let tmp = TempDir::new().unwrap();
        make_manvi_checkout(tmp.path());
        let module = tmp.path().join("manvi");
        let documented = || documented_command(ExternalTool::Manvi, Some(&module));

        // `go install` fails as a whole on a package that is not there.
        assert_eq!(manvi_packages(&module), ["./cmd/manvi"]);
        assert!(documented().ends_with(" install ./cmd/manvi"));

        fs::create_dir_all(module.join("cmd/anthropic-account")).unwrap();
        assert_eq!(
            manvi_packages(&module),
            ["./cmd/manvi", "./cmd/anthropic-account"]
        );
        assert!(documented().ends_with(" install ./cmd/manvi ./cmd/anthropic-account"));
    }

    #[test]
    fn ladder_omits_remote_source_build_rung_and_points_to_local_checkout() {
        for tool in [ExternalTool::Devmap, ExternalTool::Manvi] {
            let ladder = assess_ladder_for_status(tool);
            let rungs: Vec<InstallRung> = ladder.rungs.iter().map(|r| r.rung).collect();
            assert_eq!(
                rungs,
                vec![
                    InstallRung::AlreadyOnPath,
                    InstallRung::PrebuiltRelease,
                    InstallRung::LocalCheckout,
                ]
            );
            for r in &ladder.rungs {
                if let Some(cmd) = &r.command {
                    assert!(!cmd.contains("cargo install --git"), "{cmd}");
                    assert!(!cmd.starts_with("go install "), "{cmd}");
                }
            }
        }
    }

    #[test]
    fn live_compat_and_contract_handshake_against_real_binaries() {
        let _guard = crate::test_support::env::env_serial();
        let manifest_dir = Path::new(env!("CARGO_MANIFEST_DIR"));
        let workspace_parent = manifest_dir
            .parent()
            .and_then(Path::parent)
            .unwrap_or_else(|| Path::new(".."));
        let exe = |name: &str| {
            if cfg!(windows) {
                format!("{name}.exe")
            } else {
                name.to_string()
            }
        };
        let find_live = |env_var: &str, candidates: &[PathBuf]| -> Option<PathBuf> {
            if let Ok(v) = std::env::var(env_var) {
                let trimmed = v.trim();
                if !trimmed.is_empty() {
                    return Some(PathBuf::from(trimmed));
                }
            }
            candidates.iter().find(|p| p.is_file()).cloned()
        };

        let dc_compat = find_live(
            "WAYLODE_LIVE_DC_COMPAT_BIN",
            &[
                workspace_parent
                    .join("DevCouncil/rust/target/release")
                    .join(exe("dc-compat")),
                workspace_parent
                    .join("DevCouncil/rust/target/debug")
                    .join(exe("dc-compat")),
            ],
        );
        let devmap = find_live(
            "WAYLODE_LIVE_DEVMAP_BIN",
            &[
                workspace_parent
                    .join("DevCouncil/rust/target/release")
                    .join(exe("devmap")),
                workspace_parent
                    .join("DevCouncil/rust/target/debug")
                    .join(exe("devmap")),
            ],
        );
        let manvi = find_live(
            "WAYLODE_LIVE_MANVI_BIN",
            &[
                PathBuf::from("/tmp").join(exe("manvi-live")),
                workspace_parent.join("Manvi/manvi").join(exe("manvi")),
            ],
        );

        let require_all = std::env::var("WAYLODE_LIVE_REQUIRE_BINARIES").as_deref() == Ok("1");
        if dc_compat.is_none() || devmap.is_none() || manvi.is_none() {
            if require_all {
                panic!(
                    "WAYLODE_LIVE_REQUIRE_BINARIES=1 but missing live binaries: dc-compat={dc_compat:?} devmap={devmap:?} manvi={manvi:?}"
                );
            }
            return;
        }

        let dc_compat = dc_compat.unwrap();
        let devmap = devmap.unwrap();
        let manvi = manvi.unwrap();

        // Name the real dc-compat through DC_COMPAT_BINARY, the only way
        // Waylode consults it, so the verdict must pass both the in-process
        // verifier and the real dc-compat, whose manifest digest must match.
        let serial = crate::test_support::env::env_serial();
        let _env =
            crate::test_support::env::bind_env(&serial).set(compat::ENV_COMPAT_BINARY, &dc_compat);

        // 1. Real dc-compat and the in-process verifier both accept real
        // devmap (validating COMPAT_MANIFEST_DIGEST too).
        let compat_res = compat::verify_binary("devmap", devmap.to_str().unwrap())
            .expect("real dc-compat must accept real devmap with matching manifest digest");
        assert!(
            compat_res.ok && compat_res.status == "compatible",
            "real dc-compat rejected real devmap: {compat_res:?}"
        );

        // 2. Real devmap doctor --json contract bundle matches Waylode's expected contract.
        let expected = expected_contract_manifest();
        // Fully qualified: the module's `LockedSpawn` import is unix-only.
        let devmap_out = crate::procguard::LockedSpawn::output_locked(
            Command::new(&devmap)
                .args(["doctor", "--json"])
                .current_dir(std::env::temp_dir()),
        )
        .expect("run real devmap doctor --json");
        assert!(
            devmap_out.status.success(),
            "devmap doctor --json failed: {}",
            String::from_utf8_lossy(&devmap_out.stderr)
        );
        let devmap_doc: serde_json::Value =
            serde_json::from_slice(&devmap_out.stdout).expect("parse devmap doctor --json");
        let devmap_parsed = parse_doctor_json(&devmap_doc);
        assert_eq!(
            evaluate_contract_compatibility(
                "devmap",
                &expected,
                devmap_parsed.contract_package_version.as_deref(),
                devmap_parsed.contract_manifest_digest.as_deref(),
                true,
            ),
            ContractCheck::Match,
            "real devmap contract metadata mismatched Waylode expected {expected:?}"
        );

        // 3. Real manvi serve hello handshake contract bundle matches Waylode's expected contract.
        let mut child = crate::procguard::LockedSpawn::spawn_locked(
            Command::new(&manvi)
                .arg("serve")
                .current_dir(std::env::temp_dir())
                .stdin(std::process::Stdio::piped())
                .stdout(std::process::Stdio::piped())
                .stderr(std::process::Stdio::piped()),
        )
        .expect("spawn real manvi serve");
        {
            use std::io::Write as _;
            let mut stdin = child.stdin.take().expect("manvi serve stdin");
            writeln!(
                    stdin,
                    "{{\"id\":\"1\",\"op\":\"hello\",\"params\":{{\"protocol\":1,\"host\":\"waylode-live-test\"}}}}"
                )
                .expect("write hello request");
        }
        let manvi_out = child.wait_with_output().expect("wait real manvi serve");
        let stdout_text = String::from_utf8_lossy(&manvi_out.stdout);
        let first_line = stdout_text
            .lines()
            .find(|l| !l.trim().is_empty())
            .expect("manvi serve hello response line");
        let hello_doc: serde_json::Value =
            serde_json::from_str(first_line).expect("parse manvi serve hello JSON");
        assert_eq!(hello_doc["ok"], serde_json::json!(true), "{hello_doc}");
        let manvi_ver = hello_doc["result"]["contract_package_version"].as_str();
        let manvi_dig = hello_doc["result"]["contract_manifest_digest"].as_str();
        assert_eq!(
                evaluate_contract_compatibility("manvi", &expected, manvi_ver, manvi_dig, true),
                ContractCheck::Match,
                "real manvi serve hello metadata ({manvi_ver:?}, {manvi_dig:?}) mismatched Waylode expected {expected:?}"
            );
    }

    #[test]
    fn doctor_json_reads_expected_schema_not_legacy_store_schema() {
        // Real `devmap doctor --json` contract from DevCouncil — never
        // `store_schema`. A binary with no on-disk store still handshakes. The
        // numbers are fixed on purpose: only the parser is under test.
        let v: serde_json::Value = serde_json::json!({
            "schema_version": null,
            "expected_schema_version": 19,
            "code_graph_schema_version": 2,
            "linked_grammar_count": 33,
            "store_path": "./.devcouncil/codeintel/devmap.sqlite",
            "version": "1.2.3"
        });
        let parsed = parse_doctor_json(&v);
        assert_eq!(parsed.expected_schema_version, Some(19));
        assert_eq!(parsed.schema_version, None);
        assert_eq!(parsed.code_graph_schema_version, Some(2));

        let with_disk: serde_json::Value = serde_json::json!({
            "schema_version": 19,
            "expected_schema_version": 19,
            "code_graph_schema_version": 2
        });
        let parsed = parse_doctor_json(&with_disk);
        assert_eq!(parsed.schema_version, Some(19));
        assert_eq!(parsed.expected_schema_version, Some(19));
    }

    #[test]
    fn doctor_format_vector_passes_when_all_fields_match_and_fails_closed_on_any_drift() {
        let matching = serde_json::json!({
            "schema_version": null,
            "expected_schema_version": crate::codeintel::SUPPORTED_STORE_SCHEMA,
            "code_graph_schema_version": devmap_query::code_graph::CODE_GRAPH_SCHEMA_VERSION,
            "extraction_schema_version": devmap_extract::cache::EXTRACTION_SCHEMA_VERSION,
            "resolution_reuse_epoch": devmap_resolve::resolver::RESOLUTION_REUSE_EPOCH,
            "stack_lease_format": devmap_query::stacked::STACK_FORMAT_VERSION,
            "csr_graph_version": devmap_store::csr::DC_GRAPH_VERSION,
            "dc_store": dc_store::SCHEMA_VERSION,
            "workbench_schema": dc_store::workbench::WORKBENCH_SCHEMA,
        });
        assert!(
            check_doctor_format_vector(&parse_doctor_json(&matching)).is_empty(),
            "matching full format vector should pass"
        );

        let mut csr_drift = matching.clone();
        csr_drift["csr_graph_version"] = serde_json::json!(999);
        let csr_errs = check_doctor_format_vector(&parse_doctor_json(&csr_drift));
        assert!(
            csr_errs.iter().any(|e| e.contains("csr_graph_version")),
            "expected csr_graph_version mismatch, got {csr_errs:?}"
        );

        let mut missing_epoch = matching.clone();
        missing_epoch
            .as_object_mut()
            .unwrap()
            .remove("resolution_reuse_epoch");
        let epoch_errs = check_doctor_format_vector(&parse_doctor_json(&missing_epoch));
        assert!(
            epoch_errs
                .iter()
                .any(|e| e.contains("resolution_reuse_epoch")),
            "missing resolution_reuse_epoch must fail closed, got {epoch_errs:?}"
        );
    }

    #[test]
    fn preflight_devmap_estimate_cites_measured_times() {
        let report = preflight(ExternalTool::Devmap);
        assert!(
            report.estimate.contains("83") && report.estimate.contains("77"),
            "estimate must cite phase-0 measured seconds, got: {}",
            report.estimate
        );
    }

    #[test]
    fn preflight_windows_detects_cl_exe_on_path_and_via_vswhere() {
        let cl_path = r"C:\BuildTools\VC\Tools\MSVC\14.40\bin\Hostx64\x64\cl.exe".to_string();
        let on_path = preflight_with(
            ExternalTool::Devmap,
            true,
            |name| (name == "cl.exe").then(|| cl_path.clone()),
            || None,
        );
        let cc = on_path
            .requirements
            .iter()
            .find(|r| r.name == "c_compiler")
            .expect("c_compiler requirement");
        assert!(cc.found && cc.satisfies);
        assert_eq!(cc.path.as_deref(), Some(cl_path.as_str()));

        let via_vswhere = preflight_with(
            ExternalTool::Devmap,
            true,
            |_| None,
            || Some(cl_path.clone()),
        );
        let cc_vs = via_vswhere
            .requirements
            .iter()
            .find(|r| r.name == "c_compiler")
            .expect("c_compiler requirement");
        assert!(cc_vs.found && cc_vs.satisfies);
        assert_eq!(cc_vs.path.as_deref(), Some(cl_path.as_str()));

        // On non-Windows hosts, cl.exe / vswhere are not consulted.
        let unix_missing = preflight_with(
            ExternalTool::Devmap,
            false,
            |name| (name == "cl.exe").then(|| cl_path.clone()),
            || Some(cl_path.clone()),
        );
        let cc_unix = unix_missing
            .requirements
            .iter()
            .find(|r| r.name == "c_compiler")
            .expect("c_compiler requirement");
        assert!(!cc_unix.found && !cc_unix.satisfies);

        assert_eq!(
            parse_vswhere_cl_output(
                "\n  C:\\Program Files\\Microsoft Visual Studio\\2022\\BuildTools\\VC\\Tools\\MSVC\\14.40.33807\\bin\\Hostx64\\x64\\cl.exe  \r\n"
            ),
            Some(
                r"C:\Program Files\Microsoft Visual Studio\2022\BuildTools\VC\Tools\MSVC\14.40.33807\bin\Hostx64\x64\cl.exe"
                    .to_string()
            )
        );
        assert_eq!(parse_vswhere_cl_output("   \r\n  "), None);
    }

    #[test]
    fn explicit_missing_devmap_env_is_refused() {
        let serial = crate::harness::sidecar::test_serial();
        let _env = crate::test_support::env::bind_env(&serial)
            .set("GITPULSE_DEVMAP_BIN", "/no/such/devmap-binary")
            .invalidating(|| tool_capability::invalidate(ExternalTool::Devmap));
        let status = resolve_status(ExternalTool::Devmap);
        assert!(!status.installed);
        assert_eq!(status.lookup, ToolLookup::ExplicitMissing);
        assert!(
            status
                .reason
                .as_deref()
                .unwrap_or("")
                .contains("GITPULSE_DEVMAP_BIN"),
            "{:?}",
            status.reason
        );
    }

    #[test]
    fn explicit_missing_manvi_env_is_refused() {
        let serial = crate::harness::sidecar::test_serial();
        let _env = crate::test_support::env::bind_env(&serial)
            .remove("WAYLODE_MANVI_BIN")
            .set("GITPULSE_MANVI_BIN", "/no/such/manvi-binary")
            .invalidating(|| tool_capability::invalidate(ExternalTool::Manvi));
        let status = resolve_status(ExternalTool::Manvi);
        assert!(!status.installed);
        assert_eq!(status.lookup, ToolLookup::ExplicitMissing);
    }

    #[cfg(unix)]
    #[test]
    fn local_source_installs_require_repository_trust_before_starting_tools() {
        use std::os::unix::fs::PermissionsExt;
        let _lock = crate::harness::sidecar::test_serial();
        for nested in [false, true] {
            let root = tempfile::tempdir().unwrap();
            let repo = root.path().join("source");
            std::fs::create_dir(&repo).unwrap();
            assert!(crate::test_support::pinned_git_command()
                .args(["init", "-q"])
                .arg(&repo)
                .status_locked()
                .unwrap()
                .success());
            std::fs::create_dir_all(repo.join("manvi/cmd/manvi")).unwrap();
            std::fs::create_dir_all(repo.join("manvi/cmd/anthropic-account")).unwrap();
            std::fs::write(repo.join("manvi/go.mod"), "module fixture\n").unwrap();
            let checkout = if nested {
                repo.join("manvi")
            } else {
                repo.clone()
            };
            if nested {
                assert!(crate::test_support::pinned_git_command()
                    .args(["init", "-q"])
                    .arg(&checkout)
                    .status_locked()
                    .unwrap()
                    .success());
            }
            let bin = root.path().join("bin");
            std::fs::create_dir(&bin).unwrap();
            let go = bin.join("go");
            std::fs::write(
                &go,
                "#!/bin/sh\nprintf '%s ' \"$@\" > \"$0.marker\"\nexit 7\n",
            )
            .unwrap();
            std::fs::set_permissions(&go, std::fs::Permissions::from_mode(0o700)).unwrap();
            let path = std::env::join_paths(std::iter::once(bin.clone()).chain(
                std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default()),
            ))
            .unwrap();
            let (denied, started_before_approval, admitted) = {
                let _env = crate::test_support::env::bind_env(&_lock)
                    .set("PATH", path)
                    .set("GITPULSE_MANVI_ROOT", &repo);
                let denied = install_from_checkout(ExternalTool::Manvi);
                let started_before_approval = bin.join("go.marker").exists();
                crate::test_support::trust_repo(&checkout);
                (
                    denied,
                    started_before_approval,
                    install_from_checkout(ExternalTool::Manvi),
                )
            };
            assert!(
                !started_before_approval,
                "unapproved source installer started"
            );
            // The desktop retries after approval on this kind, not on the
            // wording of `reason`.
            assert_eq!(
                denied.reason_kind,
                Some(IpcErrorKind::RepositoryTrustRequired)
            );
            assert!(denied
                .reason
                .unwrap_or_default()
                .contains(crate::repository_trust::REQUIRED));
            assert_eq!(
                denied.source_used,
                Some(checkout.canonicalize().unwrap().display().to_string()),
                "approval must name the actual nested execution checkout"
            );
            assert!(
                bin.join("go.marker").exists(),
                "approved installer did not start"
            );
            let args = std::fs::read_to_string(bin.join("go.marker")).unwrap();
            assert!(
                args.ends_with(" install ./cmd/manvi ./cmd/anthropic-account "),
                "{args}"
            );
            assert_eq!(admitted.exit_code, Some(7));
        }
    }

    #[test]
    fn install_without_source_fails_closed_on_forced_checkout_rung() {
        let serial = crate::harness::sidecar::test_serial();
        let _env = crate::test_support::env::bind_env(&serial)
            .set("GITPULSE_DEVCOUNCIL_ROOT", "/no/such/devcouncil-root")
            .invalidating(|| tool_capability::invalidate(ExternalTool::Devmap));
        let outcome = install_with_rung(ExternalTool::Devmap, Some(InstallRung::LocalCheckout));
        assert!(!outcome.ok);
        assert!(
            outcome
                .reason
                .as_deref()
                .unwrap_or("")
                .contains("GITPULSE_DEVCOUNCIL_ROOT"),
            "{:?}",
            outcome.reason
        );
    }

    #[test]
    fn status_all_returns_both_tools() {
        let all = status_all();
        assert_eq!(all.devmap.tool, ExternalTool::Devmap);
        assert_eq!(all.manvi.tool, ExternalTool::Manvi);
        assert!(!all.devmap.install_command.is_empty());
        assert!(!all.manvi.install_command.is_empty());
        assert!(!all.devmap.ladder.is_empty());
    }

    #[test]
    fn status_ladder_does_not_surface_release_network_errors() {
        // App-mount status uses release_urls_in, never curl HEAD. A network
        // failure reason would mean the status path regressed onto probe_release.
        for tool in [ExternalTool::Devmap, ExternalTool::Manvi] {
            let ladder = assess_ladder_for_status(tool);
            let prebuilt = ladder
                .rungs
                .iter()
                .find(|r| r.rung == InstallRung::PrebuiltRelease)
                .expect("prebuilt rung");
            if let Some(block) = &prebuilt.block {
                assert!(
                    !block.contains("could not check releases"),
                    "status ladder hit the network for {tool:?}: {block}"
                );
            }
        }
    }

    #[test]
    fn ladder_cache_invalidates_after_clear() {
        // Holds the same lock as `status_all_attribution_is_local_work`: this is
        // the one test that reaches the release HEAD probe on purpose, and that
        // test's whole assertion is that the counter does not move while it runs.
        let _serial = network_serial();
        invalidate_ladder_cache();
        let first = assess_ladder(ExternalTool::Devmap);
        let second = assess_ladder(ExternalTool::Devmap);
        assert_eq!(first.tool, second.tool);
        invalidate_ladder_cache();
        let third = assess_ladder(ExternalTool::Devmap);
        assert_eq!(third.tool, ExternalTool::Devmap);
    }

    #[test]
    fn status_all_attribution_is_local_work() {
        // Attribution: PATH/env resolve + cargo/go presence + local checkout
        // discovery. The release HEAD probe belongs to `assess_ladder` (wizard
        // and install only), and this is the assertion that keeps it there.
        //
        // It used to be `elapsed < 5s`. That is not a test of "no network call":
        // a HEAD served from a warm cache lands in milliseconds and would pass,
        // while a machine busy compiling fails it with no probe made at all —
        // which is exactly how it failed, in company with every other test on
        // this host that waited on a child process. So count the probes instead.
        let _serial = network_serial();
        let before = release::network_probes();
        let started = Instant::now();
        let _ = status_all();
        let elapsed = started.elapsed();
        eprintln!(
            "attribution cmd_external_tools_status/status_all: {:?} (no release HEAD)",
            elapsed
        );
        assert_eq!(
            release::network_probes(),
            before,
            "status_all reached the network; the release HEAD probe belongs to the wizard path \
             (took {elapsed:?})"
        );
    }

    #[test]
    fn helper_tool_status_checks_stay_off_the_network() {
        let _serial = network_serial();
        let before = release::network_probes();

        let _ = status_all();
        assert_eq!(
            release::network_probes(),
            before,
            "status_all() must not trigger any network probe"
        );

        let _ = components::suite_status();
        assert_eq!(
            release::network_probes(),
            before,
            "components::suite_status() must not trigger any network probe"
        );

        let _ = runtime_catalog::preflight();
        assert_eq!(
            release::network_probes(),
            before,
            "runtime_catalog::preflight() must not trigger any network probe"
        );
    }

    /// Serializes the tests that care about the process-wide network probe
    /// count: those that assert it does not move, and the one that moves it.
    ///
    /// Poison-tolerant for the reason `sidecar::test_serial` is — a panicking
    /// test must not wedge the ones after it, and what is behind this lock is
    /// the emptiness of `()`.
    pub(super) fn network_serial() -> std::sync::MutexGuard<'static, ()> {
        static LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
        LOCK.lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    #[test]
    fn the_prebuilt_rung_mentions_a_signature_only_when_one_was_checked() {
        let available = |signed_by: Option<&str>| {
            prebuilt_rung(release::ReleaseAvailability::Available {
                asset_url: "https://example.invalid/devmap".into(),
                version: "v0.3.0".into(),
                sha256: "ab".repeat(32),
                asset_name: "devmap.tar.xz".into(),
                signed_by: signed_by.map(String::from),
            })
        };
        let signed = available(Some("2027-a"));
        assert!(signed.available && signed.block.is_none());
        let command = signed.command.unwrap();
        assert!(
            command.contains("signature checked with key 2027-a"),
            "{command}"
        );
        let pinned = available(None).command.unwrap();
        assert!(!pinned.contains("signature"), "{pinned}");
        assert!(pinned.contains("verify checksum"), "{pinned}");

        let refused = prebuilt_rung(release::ReleaseAvailability::Unavailable {
            reason: "why".into(),
        });
        assert!(!refused.available && refused.command.is_none());
        assert_eq!(refused.block.as_deref(), Some("why"));
    }

    #[test]
    fn rung_selection_skips_blocked_prebuilt() {
        let rungs = vec![
            RungStatus {
                rung: InstallRung::AlreadyOnPath,
                available: false,
                block: Some("missing".into()),
                command: None,
                cost: "nothing".into(),
            },
            RungStatus {
                rung: InstallRung::PrebuiltRelease,
                available: false,
                block: Some("no release for this platform".into()),
                command: None,
                cost: "seconds".into(),
            },
            RungStatus {
                rung: InstallRung::LocalCheckout,
                available: true,
                block: None,
                command: Some("cargo install --path …".into()),
                cost: "minutes".into(),
            },
        ];
        assert_eq!(
            select_rung_for_test(&rungs),
            Some(InstallRung::LocalCheckout)
        );
    }

    #[test]
    fn rung_selection_prefers_already_on_path() {
        let rungs = vec![
            RungStatus {
                rung: InstallRung::AlreadyOnPath,
                available: true,
                block: None,
                command: None,
                cost: "nothing".into(),
            },
            RungStatus {
                rung: InstallRung::PrebuiltRelease,
                available: true,
                block: None,
                command: Some("download".into()),
                cost: "seconds".into(),
            },
        ];
        assert_eq!(
            select_rung_for_test(&rungs),
            Some(InstallRung::AlreadyOnPath)
        );
    }

    #[test]
    fn saved_config_binary_precedes_path_and_tags_lookup() {
        let _lock = crate::harness::sidecar::test_serial();
        let _cfg_env = crate::test_support::env::env_serial();
        let dir = TempDir::new().unwrap();
        let bin = dir.path().join("fake-devmap");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::write(&bin, "#!/bin/sh\necho 'devmap 0.0.0 (store schema 19)'\n").unwrap();
            let mut perms = fs::metadata(&bin).unwrap().permissions();
            perms.set_mode(0o755);
            fs::set_permissions(&bin, perms).unwrap();
        }
        #[cfg(not(unix))]
        {
            fs::write(&bin, b"x").unwrap();
        }
        let cfg_path = dir.path().join("tools.json");
        let _env = crate::test_support::env::bind_env(&_cfg_env)
            .set(crate::tool_config::TOOL_CONFIG_ENV, &cfg_path)
            .remove("GITPULSE_DEVMAP_BIN")
            .invalidating(crate::tool_config::invalidate_cache)
            .invalidating(|| tool_capability::invalidate(ExternalTool::Devmap));
        let mut cfg = crate::tool_config::ToolConfig::default();
        cfg.devmap.binary = Some(bin.display().to_string());
        crate::tool_config::save(&cfg).unwrap();
        tool_capability::invalidate(ExternalTool::Devmap);

        let status = resolve_status(ExternalTool::Devmap);
        assert!(status.installed, "{:?}", status.reason);
        assert_eq!(status.lookup, ToolLookup::SavedConfig);
        assert_eq!(
            status.path.as_deref(),
            Some(bin.display().to_string().as_str())
        );
    }

    #[test]
    fn disabled_tool_is_not_installed_without_env() {
        let _lock = crate::harness::sidecar::test_serial();
        let _cfg_env = crate::test_support::env::env_serial();
        let dir = TempDir::new().unwrap();
        let cfg_path = dir.path().join("tools.json");
        let _env = crate::test_support::env::bind_env(&_cfg_env)
            .set(crate::tool_config::TOOL_CONFIG_ENV, &cfg_path)
            .remove("GITPULSE_DEVMAP_BIN")
            .invalidating(crate::tool_config::invalidate_cache)
            .invalidating(|| tool_capability::invalidate(ExternalTool::Devmap));
        crate::tool_config::set_disabled(ExternalTool::Devmap, true).unwrap();
        tool_capability::invalidate(ExternalTool::Devmap);
        let status = resolve_status(ExternalTool::Devmap);
        assert!(!status.installed);
        assert!(status.disabled);
        assert!(
            status.reason.as_deref().unwrap_or("").contains("disabled"),
            "{:?}",
            status.reason
        );
    }

    #[test]
    fn app_bin_dir_follows_tool_config_env() {
        let _lock = crate::harness::sidecar::test_serial();
        let _cfg_env = crate::test_support::env::env_serial();
        let dir = TempDir::new().unwrap();
        let cfg_path = dir.path().join("tools.json");
        let _env = crate::test_support::env::bind_env(&_cfg_env)
            .set(crate::tool_config::TOOL_CONFIG_ENV, &cfg_path)
            .invalidating(crate::tool_config::invalidate_cache);
        let bin = release::app_bin_dir().expect("app bin");
        assert_eq!(bin, dir.path().join("bin"), "{bin:?}");
    }

    #[cfg(unix)]
    #[test]
    fn uninstall_removes_broken_symlink_and_skips_directory() {
        let _lock = crate::harness::sidecar::test_serial();
        let _cfg_env = crate::test_support::env::env_serial();
        let dir = TempDir::new().unwrap();
        let cfg_path = dir.path().join("tools.json");
        let _env = crate::test_support::env::bind_env(&_cfg_env)
            .set(crate::tool_config::TOOL_CONFIG_ENV, &cfg_path)
            .remove("GITPULSE_DEVMAP_BIN")
            .invalidating(crate::tool_config::invalidate_cache)
            .invalidating(|| tool_capability::invalidate(ExternalTool::Devmap));

        let bin_dir = release::app_bin_dir().unwrap();
        assert!(
            bin_dir.starts_with(dir.path()),
            "app bin {bin_dir:?} escaped TOOL_CONFIG_ENV dir {dir:?}"
        );
        let dest = bin_dir.join(release::binary_name(ExternalTool::Devmap));
        std::os::unix::fs::symlink("/no/such/gitpulse-devmap", &dest).unwrap();
        let msg = uninstall_tool(ExternalTool::Devmap).unwrap();
        assert!(msg.contains("removed"), "{msg}");
        assert!(
            fs::symlink_metadata(&dest).is_err(),
            "broken symlink survived uninstall"
        );

        fs::create_dir_all(&dest).unwrap();
        let keep = dest.join("keep");
        fs::write(&keep, "x").unwrap();
        let msg = uninstall_tool(ExternalTool::Devmap).unwrap();
        assert!(
            keep.exists(),
            "directory named like a binary was removed: {msg}"
        );
    }

    #[test]
    fn a_devmap_below_the_reader_minimum_is_too_old_and_an_unknown_one_is_not() {
        let min = devmap_store::schema::MIN_READER_SCHEMA_VERSION;
        assert_eq!(
            devmap_too_old(Some(22)).as_deref(),
            Some(format!("too old for this Waylode: writes schema 22, needs ≥ {min}").as_str())
        );
        assert!(devmap_too_old(Some(min)).is_none());
        assert!(devmap_too_old(Some(min + 1)).is_none());
        assert!(devmap_too_old(None).is_none());
    }

    /// Installing a devmap that writes schema 22 (what DevCouncil v0.2.3
    /// ships) through any rung must end in "incompatible", not "installed".
    #[cfg(unix)]
    #[test]
    fn installing_a_devmap_that_writes_an_old_schema_is_reported_incompatible() {
        let _lock = crate::harness::sidecar::test_serial();
        let dir = TempDir::new().unwrap();
        let binary = audit_binary(
            dir.path(),
            r#"case "$1" in
doctor) echo '{"schema_version":null,"expected_schema_version":22,"code_graph_schema_version":2}';;
*) echo 'devmap 0.2.3 (store schema 22)';;
esac"#,
        );
        let compat_bin = dir.path().join("dc-compat-stub");
        std::fs::write(
            &compat_bin,
            format!(
                r#"#!/bin/sh
if [ "$1" = "--version" ]; then
  printf '{{"ok":true,"id":"dc-compat","component":"dc-compat","protocol_version":{},"manifest_digest":"{}"}}\n'
  exit 0
fi
# Read the request first, as the real one does: exiting early breaks the pipe.
cat >/dev/null
printf '{{"protocol_version":{},"manifest_digest":"{}","results":[{{"name":"devmap","path":"{}","ok":false,"status":"incompatible","expected":{{"expected_schema_version":30,"code_graph_schema_version":5}},"reported":{{"expected_schema_version":22,"code_graph_schema_version":2}},"mismatches":[{{"field":"expected_schema_version","expected":30,"reported":22}}],"missing_fields":[],"detail":"devmap expected_schema_version mismatch: expected 30, reported 22","remediation":"Upgrade devmap."}}]}}\n'
exit 0
"#,
                compat::COMPAT_PROTOCOL_VERSION,
                compat::COMPAT_MANIFEST_DIGEST,
                compat::COMPAT_PROTOCOL_VERSION,
                compat::COMPAT_MANIFEST_DIGEST,
                binary,
            ),
        )
        .unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mut perms = std::fs::metadata(&compat_bin).unwrap().permissions();
            perms.set_mode(0o755);
            std::fs::set_permissions(&compat_bin, perms).unwrap();
        }
        let cfg = dir.path().join("tools.json");
        let serial = crate::test_support::env::env_serial();
        let _env = crate::test_support::env::bind_env(&serial)
            .set(crate::tool_config::TOOL_CONFIG_ENV, &cfg)
            .set("GITPULSE_DEVMAP_BIN", &binary)
            .set(compat::ENV_COMPAT_BINARY, &compat_bin)
            .invalidating(crate::tool_config::invalidate_cache)
            .invalidating(|| tool_capability::invalidate(ExternalTool::Devmap));
        let outcome = finish_ok(
            ExternalTool::Devmap,
            InstallRung::PrebuiltRelease,
            "fixture".into(),
            None,
            String::new(),
            String::new(),
            Some(0),
        );
        assert!(
            !outcome.ok,
            "an unreadable devmap was reported installed: {outcome:?}"
        );
        let reason = outcome.reason.expect("a reason");
        assert!(
            reason.contains("too old for this Waylode: writes schema 22, needs ≥"),
            "{reason}"
        );
        let report = verify_devmap();
        assert!(!report.ok);
        assert!(
            report.detail.contains("too old for this Waylode"),
            "{}",
            report.detail
        );
    }

    /// Installing a manvi binary that fails `verify_manvi()` (for example,
    /// advertising a stale serve contract digest) must report `ok: false` and
    /// surface the digest mismatch detail instead of claiming success.
    #[cfg(unix)]
    #[test]
    fn installing_a_manvi_that_fails_verify_manvi_is_reported_incompatible() {
        let _lock = crate::harness::sidecar::test_serial();
        crate::harness::sidecar::reset();
        let dir = TempDir::new().unwrap();
        let bad_digest = "0".repeat(64);
        let binary = audit_binary(
            dir.path(),
            &format!(
                r#"case "$1" in
  --version|-v|version) echo 'manvi 0.1.0-stub'; exit 0 ;;
esac
while IFS= read -r line; do
  id=$(printf '%s' "$line" | sed -n 's/^{{"id":"\([0-9]*\)".*/\1/p')
  case "$line" in
    *'"op":"hello"'*) printf '{{"id":"%s","ok":true,"result":{{"protocol":1,"ops":["hello"],"posture":"host","contract_digest":"{bad_digest}"}}}}\n' "$id" ;;
    *) printf '{{"id":"%s","ok":true,"result":{{}}}}\n' "$id" ;;
  esac
done
"#
            ),
        );
        let cfg = dir.path().join("tools.json");
        let serial = crate::test_support::env::env_serial();
        let _env = crate::test_support::env::bind_env(&serial)
            .set(crate::tool_config::TOOL_CONFIG_ENV, &cfg)
            .set("WAYLODE_MANVI_BIN", &binary)
            .invalidating(crate::tool_config::invalidate_cache)
            .invalidating(|| {
                tool_capability::invalidate(ExternalTool::Manvi);
                crate::harness::sidecar::reset();
            });
        let outcome = finish_ok(
            ExternalTool::Manvi,
            InstallRung::LocalCheckout,
            "fixture".into(),
            None,
            String::new(),
            String::new(),
            Some(0),
        );
        assert!(
            !outcome.ok,
            "a manvi failing verify_manvi() must not be reported installed: {outcome:?}"
        );
        let reason = outcome
            .reason
            .expect("incompatible manvi must include reason");
        assert!(
            reason.contains("contract digest mismatch"),
            "reason must surface verify_manvi() digest error: {reason}"
        );
        assert!(
            reason.contains(&bad_digest),
            "reason must include advertised digest: {reason}"
        );
        assert!(
            reason.contains(crate::harness::protocol::COMPILED_CONTRACT_DIGEST),
            "reason must include expected compiled digest: {reason}"
        );
    }

    #[test]
    #[cfg(unix)]
    fn verify_devmap_validates_all_five_canonical_schema_fields() {
        let _lock = crate::harness::sidecar::test_serial();
        let store = crate::codeintel::SUPPORTED_STORE_SCHEMA;
        let cg = devmap_query::code_graph::CODE_GRAPH_SCHEMA_VERSION;
        let csr = devmap_store::csr::DC_GRAPH_VERSION;
        let extraction = devmap_extract::cache::EXTRACTION_SCHEMA_VERSION;
        let epoch = devmap_resolve::resolver::RESOLUTION_REUSE_EPOCH;
        let host = devmap_query::contract::HOST_CONTRACT_VERSION;

        let run_stub = |json_payload: &str| {
            let dir = TempDir::new().unwrap();
            let binary = audit_binary(
                dir.path(),
                &format!("printf '%s\\n' '{}'", json_payload.replace('\'', "'\\''")),
            );
            let bound = crate::devmap::cli::bind_test_binary(binary);
            let report = verify_devmap();
            drop(bound);
            report
        };

        // 1. Full matching payload passes.
        let full = serde_json::json!({
            "expected_schema_version": store,
            "code_graph_schema_version": cg,
            "csr_graph_version": csr,
            "extraction_schema_version": extraction,
            "resolution_reuse_epoch": epoch,
            "host_contract_version": host,
        })
        .to_string();
        let ok_report = run_stub(&full);
        assert!(ok_report.ok, "full schema payload must pass: {ok_report:?}");

        // 2. Missing CSR / extraction / epoch fields (legacy doctor JSON) must fail closed.
        let legacy = serde_json::json!({
            "expected_schema_version": store,
            "code_graph_schema_version": cg,
        })
        .to_string();
        let legacy_report = run_stub(&legacy);
        assert!(
            !legacy_report.ok,
            "legacy doctor payload missing CSR/extraction/epoch must fail: {legacy_report:?}"
        );
        assert!(legacy_report.detail.contains("csr_graph_version"));
        assert!(legacy_report.detail.contains("extraction_schema_version"));
        assert!(legacy_report.detail.contains("resolution_reuse_epoch"));

        // 3. Mixed-schema: store & code_graph match, but each individual format field diverges.
        let mixed_cases = [
            (
                "code_graph_schema_version",
                serde_json::json!({
                    "expected_schema_version": store,
                    "code_graph_schema_version": cg + 1,
                    "csr_graph_version": csr,
                    "extraction_schema_version": extraction,
                    "resolution_reuse_epoch": epoch,
                    "host_contract_version": host,
                }),
            ),
            (
                "csr_graph_version",
                serde_json::json!({
                    "expected_schema_version": store,
                    "code_graph_schema_version": cg,
                    "csr_graph_version": csr.saturating_sub(1),
                    "extraction_schema_version": extraction,
                    "resolution_reuse_epoch": epoch,
                    "host_contract_version": host,
                }),
            ),
            (
                "extraction_schema_version",
                serde_json::json!({
                    "expected_schema_version": store,
                    "code_graph_schema_version": cg,
                    "csr_graph_version": csr,
                    "extraction_schema_version": "0",
                    "resolution_reuse_epoch": epoch,
                    "host_contract_version": host,
                }),
            ),
            (
                "resolution_reuse_epoch",
                serde_json::json!({
                    "expected_schema_version": store,
                    "code_graph_schema_version": cg,
                    "csr_graph_version": csr,
                    "extraction_schema_version": extraction,
                    "resolution_reuse_epoch": "0",
                    "host_contract_version": host,
                }),
            ),
        ];
        for (field, payload) in mixed_cases {
            let report = run_stub(&payload.to_string());
            assert!(
                !report.ok,
                "mixed-schema payload diverging on {field} must fail: {report:?}"
            );
            assert!(
                report.detail.contains(field),
                "detail must name mismatched field {field}: {}",
                report.detail
            );
        }
    }

    #[test]
    fn public_urls_are_constants() {
        assert!(PUBLIC_DEVMAP_REPO.contains("DevCouncil"));
        assert!(PUBLIC_MANVI_REPO.contains("Manvi"));
    }

    #[test]
    fn contract_compatibility_enforces_exact_match_and_staged_legacy_warning() {
        let expected = ExpectedContractManifest {
            version: "1.0.0".into(),
            digest: "a".repeat(64),
            schema_versions_digest: "c".repeat(64),
            devmap_tools_digest: "d".repeat(64),
            serve_ops_digest: "e".repeat(64),
        };
        assert_eq!(
            evaluate_contract_compatibility(
                "devmap",
                &expected,
                Some("1.0.0"),
                Some(&"a".repeat(64)),
                false,
            ),
            ContractCheck::Match
        );

        match evaluate_contract_compatibility(
            "devmap",
            &expected,
            Some("0.9.0"),
            Some(&"a".repeat(64)),
            false,
        ) {
            ContractCheck::Mismatch(msg) => {
                assert!(msg.contains("1.0.0"), "missing expected version: {msg}");
                assert!(msg.contains("0.9.0"), "missing actual version: {msg}");
            }
            other => panic!("expected mismatch, got {other:?}"),
        }

        match evaluate_contract_compatibility(
            "manvi",
            &expected,
            Some("1.0.0"),
            Some(&"b".repeat(64)),
            false,
        ) {
            ContractCheck::Mismatch(msg) => {
                assert!(
                    msg.contains("aaaaaaaaaaaa"),
                    "missing expected digest: {msg}"
                );
                assert!(msg.contains("bbbbbbbbbbbb"), "missing actual digest: {msg}");
            }
            other => panic!("expected digest mismatch, got {other:?}"),
        }

        match evaluate_contract_compatibility("manvi", &expected, None, None, false) {
            ContractCheck::LegacyWarning(msg) => {
                assert!(msg.contains("staged migration"), "{msg}");
            }
            other => panic!("expected legacy warning, got {other:?}"),
        }

        match evaluate_contract_compatibility("manvi", &expected, None, None, true) {
            ContractCheck::Mismatch(msg) => {
                assert!(msg.contains("1.0.0"), "{msg}");
            }
            other => panic!("expected strict mismatch for legacy binary, got {other:?}"),
        }
    }

    #[test]
    fn devmap_contract_compatibility_ignores_serve_ops_changes_and_blocks_devcouncil_drift() {
        let expected = ExpectedContractManifest {
            version: "1.3.0".into(),
            digest: "a".repeat(64),
            schema_versions_digest: "c".repeat(64),
            devmap_tools_digest: "d".repeat(64),
            serve_ops_digest: "e".repeat(64),
        };

        // When Manvi edits serve.ops.schema.json (changing bundle version and digest),
        // devmap still passes because DevCouncil-owned file digests match.
        assert_eq!(
            evaluate_devmap_contract_compatibility(
                &expected,
                Some(&"c".repeat(64)),
                Some(&"d".repeat(64)),
                Some("1.4.0"),
                Some(&"f".repeat(64)),
                true,
            ),
            ContractCheck::Match
        );

        // Any schema-versions/v1.json mismatch hard-fails.
        match evaluate_devmap_contract_compatibility(
            &expected,
            Some(&"9".repeat(64)),
            Some(&"d".repeat(64)),
            Some("1.3.0"),
            Some(&"a".repeat(64)),
            false,
        ) {
            ContractCheck::Mismatch(msg) => {
                assert!(msg.contains("schema-versions/v1.json"), "{msg}");
            }
            other => panic!("expected schema-versions mismatch, got {other:?}"),
        }

        // Any devmap-tools.json mismatch hard-fails.
        match evaluate_devmap_contract_compatibility(
            &expected,
            Some(&"c".repeat(64)),
            Some(&"8".repeat(64)),
            Some("1.3.0"),
            Some(&"a".repeat(64)),
            false,
        ) {
            ContractCheck::Mismatch(msg) => {
                assert!(msg.contains("devmap-tools.json"), "{msg}");
            }
            other => panic!("expected devmap-tools mismatch, got {other:?}"),
        }
    }

    /// The `devmap` this build pins reports its bundle and no files. It has to be
    /// accepted, and only while the DevCouncil files it was built with are ours.
    #[test]
    fn the_pinned_devmap_is_judged_by_the_files_of_the_bundle_it_names() {
        let (version, digest, schema_versions, tools) = DEVCOUNCIL_FILES_BY_BUNDLE[0];
        let check = |expected: &ExpectedContractManifest, digest: &str| {
            evaluate_devmap_contract_compatibility(
                expected,
                None,
                None,
                Some(version),
                Some(digest),
                true,
            )
        };
        let ours = ExpectedContractManifest {
            version: env!("WAYLODE_CONTRACT_PACKAGE_VERSION").into(),
            digest: env!("WAYLODE_CONTRACT_MANIFEST_DIGEST").into(),
            schema_versions_digest: env!("WAYLODE_COMPAT_MANIFEST_DIGEST").into(),
            devmap_tools_digest: env!("WAYLODE_DEVMAP_TOOLS_DIGEST").into(),
            serve_ops_digest: env!("WAYLODE_SERVE_CONTRACT_DIGEST").into(),
        };
        assert_eq!(check(&ours, digest), ContractCheck::Match);

        for moved in [
            ExpectedContractManifest {
                schema_versions_digest: "c".repeat(64),
                devmap_tools_digest: tools.into(),
                ..ours.clone()
            },
            ExpectedContractManifest {
                schema_versions_digest: schema_versions.into(),
                devmap_tools_digest: "d".repeat(64),
                ..ours.clone()
            },
        ] {
            assert!(matches!(check(&moved, digest), ContractCheck::Mismatch(_)));
        }
        // The same version with another digest is not that bundle.
        assert!(matches!(
            check(&ours, &"f".repeat(64)),
            ContractCheck::Mismatch(_)
        ));
    }

    #[test]
    fn manvi_contract_compatibility_ignores_devcouncil_schema_bumps_and_blocks_serve_ops_drift() {
        let expected = ExpectedContractManifest {
            version: "1.3.0".into(),
            digest: "a".repeat(64),
            schema_versions_digest: "c".repeat(64),
            devmap_tools_digest: "d".repeat(64),
            serve_ops_digest: "e".repeat(64),
        };

        // When DevCouncil bumps schema-versions/v1.json (changing bundle version and digest),
        // manvi still passes because serve.ops.schema.json (contract_digest) matches.
        let hello_ok = crate::harness::protocol::HelloResult {
            protocol: 1,
            contract_package_version: Some("1.4.0".into()),
            contract_manifest_digest: Some("f".repeat(64)),
            contract_digest: Some("e".repeat(64)),
            ..Default::default()
        };
        assert_eq!(
            evaluate_manvi_contract_compatibility(&expected, &hello_ok, true),
            ContractCheck::Match
        );

        // Any serve.ops.schema.json (contract_digest) mismatch hard-fails.
        let hello_bad = crate::harness::protocol::HelloResult {
            protocol: 1,
            contract_package_version: Some("1.3.0".into()),
            contract_manifest_digest: Some("a".repeat(64)),
            contract_digest: Some("9".repeat(64)),
            ..Default::default()
        };
        match evaluate_manvi_contract_compatibility(&expected, &hello_bad, false) {
            ContractCheck::Mismatch(msg) => {
                assert!(msg.contains("contract digest mismatch"), "{msg}");
            }
            other => panic!("expected serve.ops.schema.json mismatch, got {other:?}"),
        }
    }

    #[test]
    #[cfg(unix)]
    fn verify_devmap_blocks_incompatible_contract_version_and_accepts_match() {
        let _lock = crate::harness::sidecar::test_serial();
        let expected = expected_contract_manifest();
        let expected_schemas = compat::expected_devmap_schemas();
        let dir = TempDir::new().unwrap();
        let compat_bin = dir.path().join("dc-compat-stub");
        std::fs::write(
            &compat_bin,
            format!(
                r#"#!/bin/sh
if [ "$1" = "--version" ]; then
  printf '{{"ok":true,"id":"dc-compat","component":"dc-compat","protocol_version":{},"manifest_digest":"{}"}}\n'
  exit 0
fi
req=$(cat)
path=$(printf '%s' "$req" | sed -n 's/.*"path":"\([^"]*\)".*/\1/p')
printf '{{"ok":true,"protocol_version":{},"manifest_digest":"{}","results":[{{"name":"devmap","path":"%s","ok":true,"status":"ok","reported":{{"expected_schema_version":{},"code_graph_schema_version":{}}},"detail":"ok"}}]}}\n' "$path"
"#,
                compat::COMPAT_PROTOCOL_VERSION,
                compat::COMPAT_MANIFEST_DIGEST,
                compat::COMPAT_PROTOCOL_VERSION,
                compat::COMPAT_MANIFEST_DIGEST,
                expected_schemas.store_schema,
                expected_schemas.code_graph_schema,
            ),
        )
        .unwrap();
        {
            use std::os::unix::fs::PermissionsExt;
            let mut perms = std::fs::metadata(&compat_bin).unwrap().permissions();
            perms.set_mode(0o755);
            std::fs::set_permissions(&compat_bin, perms).unwrap();
        }
        let serial = crate::test_support::env::env_serial();
        let _env =
            crate::test_support::env::bind_env(&serial).set(compat::ENV_COMPAT_BINARY, &compat_bin);

        // A devmap that answers every canonical schema field correctly, so the
        // contract metadata is the only thing that can tell the two apart.
        let doctor_json = |version: &str| {
            serde_json::json!({
                "expected_schema_version": expected_schemas.store_schema,
                "code_graph_schema_version": expected_schemas.code_graph_schema,
                "csr_graph_version": expected_schemas.csr_graph_version,
                "extraction_schema_version": expected_schemas.extraction_schema,
                "resolution_reuse_epoch": expected_schemas.resolution_reuse_epoch,
                "host_contract_version": devmap_query::contract::HOST_CONTRACT_VERSION,
                "contract_package_version": version,
                "contract_manifest_digest": expected.digest,
            })
            .to_string()
        };
        let mismatch_bin = audit_binary(
            dir.path(),
            &format!("printf '%s\\n' '{}'", doctor_json("0.1.0")),
        );
        let bound = crate::devmap::cli::bind_test_binary(mismatch_bin);
        let report = verify_devmap();
        drop(bound);
        assert!(
            !report.ok,
            "mismatched contract version must be blocked: {report:?}"
        );
        assert!(
            report.detail.contains(&expected.version),
            "{}",
            report.detail
        );
        assert!(report.detail.contains("0.1.0"), "{}", report.detail);
        assert_eq!(report.contract_package_version.as_deref(), Some("0.1.0"));
        assert_eq!(
            report.expected_contract_package_version.as_deref(),
            Some(expected.version.as_str())
        );

        let match_bin = audit_binary(
            dir.path(),
            &format!("printf '%s\\n' '{}'", doctor_json(&expected.version)),
        );
        let bound = crate::devmap::cli::bind_test_binary(match_bin);
        let ok_report = verify_devmap();
        drop(bound);
        assert!(
            ok_report.ok,
            "matching contract version must pass: {ok_report:?}"
        );
        assert!(ok_report.contract_compatibility_warning.is_none());
    }

    #[test]
    fn analysis_checkout_targets_require_all_five_crates() {
        let tmp = TempDir::new().unwrap();
        for sub in [
            "rust/devmap-cli",
            "rust/dc-verify",
            "rust/dc-grep",
            "rust/dc-redact-cli",
        ] {
            let dir = tmp.path().join(sub);
            fs::create_dir_all(&dir).unwrap();
            fs::write(dir.join("Cargo.toml"), "[package]\nname=\"x\"\n").unwrap();
        }
        let err = analysis_checkout_targets(tmp.path()).unwrap_err();
        assert!(err.contains("rust/dc-store"), "{err}");

        let store = tmp.path().join("rust/dc-store");
        fs::create_dir_all(&store).unwrap();
        fs::write(store.join("Cargo.toml"), "[package]\nname=\"dc-store\"\n").unwrap();
        let targets = analysis_checkout_targets(tmp.path()).unwrap();
        assert_eq!(targets.len(), 5);
    }

    #[test]
    fn analysis_preset_serde_roundtrip() {
        let devmap: DevcouncilInstallPreset = serde_json::from_str("\"devmap\"").unwrap();
        let analysis: DevcouncilInstallPreset = serde_json::from_str("\"analysis\"").unwrap();
        assert_eq!(devmap, DevcouncilInstallPreset::Devmap);
        assert_eq!(analysis, DevcouncilInstallPreset::Analysis);
        assert_eq!(serde_json::to_string(&analysis).unwrap(), "\"analysis\"");
    }

    #[test]
    fn resolve_status_decouples_prebuilt_devmap_readiness_from_analysis_suite() {
        let _lock = crate::harness::sidecar::test_serial();
        let _cfg_env = crate::test_support::env::env_serial();
        let tmp = TempDir::new().unwrap();
        let empty_home = tmp.path().join("home");
        let empty_path = tmp.path().join("bin");
        let missing_checkout = tmp.path().join("missing-devcouncil");
        let cfg_path = tmp.path().join("tools.json");
        fs::create_dir_all(&empty_home).unwrap();
        fs::create_dir_all(&empty_path).unwrap();

        let _env = crate::test_support::env::bind_env(&_cfg_env)
            .set(crate::tool_config::TOOL_CONFIG_ENV, &cfg_path)
            .set("HOME", &empty_home)
            .set("PATH", &empty_path)
            .set("WAYLODE_DEVCOUNCIL_ROOT", &missing_checkout)
            .remove("GITPULSE_DEVCOUNCIL_ROOT")
            .remove("WAYLODE_DEVMAP_BIN")
            .remove("GITPULSE_DEVMAP_BIN")
            .invalidating(crate::tool_config::invalidate_cache);

        // The shipped manifest pins no prebuilt devmap yet, so inject a fixture
        // that pins one for this platform; the readiness split under test is
        // independent of which release is pinned.
        let mut sidecars = std::collections::BTreeMap::new();
        sidecars.insert(
            "devmap".to_string(),
            release::SidecarReleasePin {
                version: "v0.3.0".to_string(),
                devmap_store_schema: Some(devmap_store::schema::CURRENT_SCHEMA_VERSION),
                dc_store_schema: Some(dc_store::SCHEMA_VERSION),
                workbench_schema: Some(dc_store::workbench::WORKBENCH_SCHEMA),
                assets: vec![release::SidecarAssetPin {
                    target: release::platform_target().to_string(),
                    asset_name: format!("devmap-cli-{}.tar.xz", release::platform_target()),
                    asset_url: format!(
                        "https://github.com/bharathvbcr/DevCouncil/releases/download/v0.3.0/devmap-cli-{}.tar.xz",
                        release::platform_target()
                    ),
                    format: release::AssetFormat::TarXz,
                    sha256: "0123456789abcdef".repeat(4),
                }],
            },
        );
        let manifest = release::DistManifest {
            schema_version: 1,
            expected_schemas: Some(release::ExpectedSchemas {
                devmap_store_schema: devmap_store::schema::CURRENT_SCHEMA_VERSION,
                dc_store_schema: dc_store::SCHEMA_VERSION,
                workbench_schema: dc_store::workbench::WORKBENCH_SCHEMA,
            }),
            sidecars,
        };
        release::validate_dist_manifest(&manifest).expect("fixture manifest must validate");

        let status = resolve_status_in(ExternalTool::Devmap, &manifest);
        let prebuilt_available = status
            .ladder
            .iter()
            .any(|r| r.rung == InstallRung::PrebuiltRelease && r.available);
        assert!(
            prebuilt_available,
            "expected PrebuiltRelease rung to be available on this platform: {:?}",
            status.ladder
        );
        assert!(
            status.install_ready,
            "core devmap preset must be install_ready when PrebuiltRelease is available"
        );
        assert!(
            !status.analysis_install_ready,
            "analysis_install_ready must be false when cargo and local checkout are missing"
        );
        let block = status
            .analysis_install_block
            .as_deref()
            .expect("expected analysis_install_block reason");
        assert!(
            block.contains("cargo"),
            "expected cargo block, got: {block}"
        );
        assert!(
            block.contains("WAYLODE_DEVCOUNCIL_ROOT"),
            "expected checkout block, got: {block}"
        );

        let manvi_status = resolve_status_in(ExternalTool::Manvi, &manifest);
        assert!(!manvi_status.analysis_install_ready);
        assert!(manvi_status.analysis_install_block.is_none());
    }

    #[test]
    fn resolve_status_marks_analysis_ready_when_cargo_and_checkout_present() {
        let _lock = crate::harness::sidecar::test_serial();
        let _cfg_env = crate::test_support::env::env_serial();
        let tmp = TempDir::new().unwrap();
        let fake_home = tmp.path().join("home");
        let fake_bin = tmp.path().join("bin");
        let checkout = tmp.path().join("DevCouncil");
        let cfg_path = tmp.path().join("tools.json");
        fs::create_dir_all(&fake_home).unwrap();
        fs::create_dir_all(&fake_bin).unwrap();
        for sub in [
            "rust/devmap-cli",
            "rust/dc-store",
            "rust/dc-verify",
            "rust/dc-grep",
            "rust/dc-redact-cli",
        ] {
            let dir = checkout.join(sub);
            fs::create_dir_all(&dir).unwrap();
            fs::write(dir.join("Cargo.toml"), "[package]\nname=\"x\"\n").unwrap();
        }
        let fake_cargo = fake_bin.join(if cfg!(windows) { "cargo.exe" } else { "cargo" });
        fs::write(&fake_cargo, "#!/bin/sh\nexit 0\n").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mut perms = fs::metadata(&fake_cargo).unwrap().permissions();
            perms.set_mode(0o755);
            fs::set_permissions(&fake_cargo, perms).unwrap();
        }

        let _env = crate::test_support::env::bind_env(&_cfg_env)
            .set(crate::tool_config::TOOL_CONFIG_ENV, &cfg_path)
            .set("HOME", &fake_home)
            .set("PATH", &fake_bin)
            .set("WAYLODE_DEVCOUNCIL_ROOT", &checkout)
            .remove("GITPULSE_DEVCOUNCIL_ROOT")
            .remove("WAYLODE_DEVMAP_BIN")
            .remove("GITPULSE_DEVMAP_BIN")
            .invalidating(crate::tool_config::invalidate_cache);

        let status = resolve_status(ExternalTool::Devmap);
        assert!(status.install_ready);
        assert!(
            status.analysis_install_ready,
            "expected analysis_install_ready when cargo and all 5 crates exist: {:?}",
            status.analysis_install_block
        );
        assert!(status.analysis_install_block.is_none());

        // Forward-compatibility: when prebuilt analysis archives ship, readiness
        // becomes true even without a local checkout or cargo.
        let (prebuilt_ready, prebuilt_block) = assess_analysis_readiness(
            ExternalTool::Devmap,
            &Err("no DevCouncil checkout".into()),
            true,
        );
        assert!(prebuilt_ready);
        assert!(prebuilt_block.is_none());
    }

    fn init_two_commit_devcouncil_repo(origin: &Path) -> (String, String) {
        fs::create_dir_all(origin.join("rust/devmap-cli")).unwrap();
        fs::write(
            origin.join("rust/devmap-cli/Cargo.toml"),
            "[package]\nname = \"devmap-cli\"\nversion = \"0.2.5\"\n",
        )
        .unwrap();
        let run_git = |args: &[&str]| -> String {
            // Fully qualified: the module's `LockedSpawn` import is unix-only,
            // and this fixture runs on every platform.
            let out = crate::procguard::LockedSpawn::output_locked(
                Command::new("git").args(args).current_dir(origin),
            )
            .expect("run git in fixture");
            assert!(
                out.status.success(),
                "git {:?} failed: {}",
                args,
                String::from_utf8_lossy(&out.stderr)
            );
            String::from_utf8_lossy(&out.stdout).trim().to_string()
        };
        run_git(&["init"]);
        run_git(&["config", "user.name", "Waylode Test"]);
        run_git(&["config", "user.email", "test@waylode.local"]);
        run_git(&["add", "."]);
        run_git(&["commit", "-m", "pinned commit"]);
        let pinned_sha = run_git(&["rev-parse", "HEAD"]);

        fs::write(origin.join("floating-head.txt"), "ahead of pin\n").unwrap();
        run_git(&["add", "floating-head.txt"]);
        run_git(&["commit", "-m", "floating head"]);
        let head_sha = run_git(&["rev-parse", "HEAD"]);
        assert_ne!(pinned_sha, head_sha);
        (pinned_sha, head_sha)
    }

    #[test]
    fn clone_source_checks_out_pinned_commit_detached() {
        let _lock = crate::harness::sidecar::test_serial();
        let _cfg_env = crate::test_support::env::env_serial();
        let tmp = TempDir::new().unwrap();
        let origin = tmp.path().join("origin/DevCouncil");
        let (pinned_sha, _head_sha) = init_two_commit_devcouncil_repo(&origin);

        let dest_parent = tmp.path().join("workspace");
        fs::create_dir_all(&dest_parent).unwrap();
        let cfg_path = tmp.path().join("tools.json");
        let _env = crate::test_support::env::bind_env(&_cfg_env)
            .set(crate::tool_config::TOOL_CONFIG_ENV, &cfg_path)
            .invalidating(crate::tool_config::invalidate_cache);

        let outcome = clone_source_from(
            ExternalTool::Devmap,
            origin.to_str().unwrap(),
            &pinned_sha,
            dest_parent.to_str().unwrap(),
        );
        // The checkout runs Git in the new clone. Only Unix can tell that a repository names
        // no program to run; elsewhere nobody has approved this clone, so the checkout is
        // refused, reported as not done, and the clone is not used as a source.
        if !cfg!(unix) {
            assert!(!outcome.ok, "{outcome:?}");
            assert!(
                outcome
                    .reason
                    .as_deref()
                    .is_some_and(crate::repository_trust::refused),
                "{outcome:?}"
            );
            assert_eq!(tool_config::saved_source_root(ExternalTool::Devmap), None);
            return;
        }
        assert!(outcome.ok, "expected pinned clone to succeed: {outcome:?}");
        let cloned_path = PathBuf::from(outcome.path.as_deref().expect("cloned path"));
        let checked_out = git_cli::git_text(&cloned_path, &["rev-parse", "HEAD"])
            .unwrap()
            .trim()
            .to_string();
        assert_eq!(checked_out, pinned_sha);
        assert!(
            git_cli::git_text(&cloned_path, &["symbolic-ref", "-q", "HEAD"]).is_err(),
            "HEAD must be detached at the pinned commit"
        );
        assert_eq!(
            tool_config::saved_source_root(ExternalTool::Devmap).as_deref(),
            Some(cloned_path.as_path())
        );
    }

    #[test]
    fn clone_source_fails_without_saving_source_root_when_pinned_commit_missing() {
        let _lock = crate::harness::sidecar::test_serial();
        let _cfg_env = crate::test_support::env::env_serial();
        let tmp = TempDir::new().unwrap();
        let origin = tmp.path().join("origin/DevCouncil");
        let _ = init_two_commit_devcouncil_repo(&origin);

        let dest_parent = tmp.path().join("workspace");
        fs::create_dir_all(&dest_parent).unwrap();
        let cfg_path = tmp.path().join("tools.json");
        let _env = crate::test_support::env::bind_env(&_cfg_env)
            .set(crate::tool_config::TOOL_CONFIG_ENV, &cfg_path)
            .invalidating(crate::tool_config::invalidate_cache);

        let missing_sha = "0".repeat(40);
        let outcome = clone_source_from(
            ExternalTool::Devmap,
            origin.to_str().unwrap(),
            &missing_sha,
            dest_parent.to_str().unwrap(),
        );
        assert!(!outcome.ok, "missing pinned commit must fail: {outcome:?}");
        assert!(
            outcome
                .reason
                .as_deref()
                .is_some_and(|r| r.contains(&missing_sha)),
            "error should name the missing commit: {outcome:?}"
        );
        assert_eq!(
            tool_config::saved_source_root(ExternalTool::Devmap),
            None,
            "failed checkout must not persist an unpinned source_root"
        );
    }
}
