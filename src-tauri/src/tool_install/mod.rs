//! In-app install / update of the `devmap` and `manvi` CLIs.
//!
//! Four-rung ladder (best available first):
//! 1. Already on PATH / saved config
//! 2. Prebuilt GitHub release (checksum-verified; mismatch refuses)
//! 3. `cargo install --git` / `go install …@latest` (toolchain, no checkout)
//! 4. Build from a local checkout (sibling or saved source root)
//!
//! Precedence for resolution: env → saved config → sibling (source) → PATH.
//! Progress streams via rate-limited `tool-install-progress` events.

pub mod components;
pub mod release;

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
/// Commits the remote installs build, as 40-hex SHAs rather than tags or
/// `latest`: a tag can be moved and `@latest` follows whatever was pushed
/// last, while a SHA names one tree. Bump them together with the version
/// Waylode is qualified against, never to "whatever is newest".
pub const PUBLIC_DEVMAP_REV: &str = "5266e2c5e76f68af2d48f415d596c378f3d62d9a";
pub const MANVI_GO_REV: &str = "785d9883bc0ee594626dad3584ddd2127b7878ea";
pub const MANVI_GO_INSTALL: &str =
    "github.com/bharathvbcr/Manvi/manvi/cmd/manvi@785d9883bc0ee594626dad3584ddd2127b7878ea";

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

    fn env_bin_override(self) -> Option<(&'static str, String)> {
        if let Ok(explicit) = std::env::var(self.env_bin()) {
            if !explicit.is_empty() {
                return Some((self.env_bin(), explicit));
            }
        }
        if let Ok(explicit) = std::env::var(self.legacy_env_bin()) {
            return Some((self.legacy_env_bin(), explicit));
        }
        None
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
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ToolLookup {
    ExplicitEnv,
    /// Binary path from persisted `tools.json`.
    SavedConfig,
    /// Sidecar binary bundled beside the running Waylode executable.
    Bundled,
    PathSearch,
    Missing,
    /// `GITPULSE_*_BIN` is set but does not name a file — search stopped.
    ExplicitMissing,
}

#[cfg(test)]
static TEST_BUNDLED_DIR: Mutex<Option<PathBuf>> = Mutex::new(None);

#[cfg(test)]
#[cfg_attr(not(unix), allow(dead_code))] // called by Unix-only tests
pub(crate) fn set_test_bundled_dir(dir: Option<PathBuf>) {
    *TEST_BUNDLED_DIR
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = dir;
}

/// Whether `name` matches a bundled sidecar binary for `stem`: exact `<stem>`
/// (or `<stem>.exe`), or Tauri's target-triple form `<stem>-<triple>[.exe]`.
fn looks_like_sidecar_binary(name: &str, stem: &str) -> bool {
    let trimmed = name.strip_suffix(".exe").unwrap_or(name);
    trimmed == stem
        || trimmed
            .strip_prefix(stem)
            .is_some_and(|rest| rest.starts_with('-'))
}

#[cfg(unix)]
fn is_runnable_sidecar_file(path: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    std::fs::metadata(path)
        .map(|meta| meta.is_file() && meta.permissions().mode() & 0o111 != 0)
        .unwrap_or(false)
}

#[cfg(not(unix))]
fn is_runnable_sidecar_file(path: &Path) -> bool {
    std::fs::metadata(path)
        .map(|meta| meta.is_file())
        .unwrap_or(false)
}

/// Searches `dir` for a bundled sidecar executable matching `stem`, preferring
/// the bare name (`<stem>` / `<stem>.exe`) before a target-triple-suffixed file.
pub(crate) fn bundled_sidecar_in_dir(dir: &Path, stem: &str) -> Option<PathBuf> {
    let exact = if cfg!(windows) {
        dir.join(format!("{stem}.exe"))
    } else {
        dir.join(stem)
    };
    if is_runnable_sidecar_file(&exact) {
        return Some(exact);
    }
    let entries = std::fs::read_dir(dir).ok()?;
    let mut matches: Vec<PathBuf> = entries
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| {
            path.file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|name| looks_like_sidecar_binary(name, stem))
                && is_runnable_sidecar_file(path)
        })
        .collect();
    matches.sort();
    matches.into_iter().next()
}

/// Resolves a sidecar executable bundled beside the running Waylode executable
/// (e.g. `Waylode.app/Contents/MacOS/<stem>` on macOS, or the app install bin
/// directory on Linux and Windows).
pub(crate) fn bundled_sidecar_binary(stem: &str) -> Option<PathBuf> {
    #[cfg(test)]
    {
        if let Some(dir) = TEST_BUNDLED_DIR
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
        {
            return bundled_sidecar_in_dir(&dir, stem);
        }
    }
    let exe = std::env::current_exe().ok()?;
    let dir = exe.parent()?;
    bundled_sidecar_in_dir(dir, stem)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum InstallRung {
    AlreadyOnPath,
    PrebuiltRelease,
    ToolchainRemote,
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
    package: &'static str,
    bin: Option<&'static str>,
}

const DEVCOUNCIL_ANALYSIS_CRATES: [AnalysisCrateSpec; 4] = [
    AnalysisCrateSpec {
        id: "devmap",
        subdir: "rust/devmap-cli",
        alt_subdir: Some("crates/devmap-cli"),
        package: "devmap-cli",
        bin: None,
    },
    AnalysisCrateSpec {
        id: "dcstore",
        subdir: "rust/dc-store",
        alt_subdir: None,
        package: "dc-store",
        bin: Some("dcstore"),
    },
    AnalysisCrateSpec {
        id: "dcverify",
        subdir: "rust/dc-verify",
        alt_subdir: None,
        package: "dc-verify",
        bin: Some("dcverify"),
    },
    AnalysisCrateSpec {
        id: "dcgrep",
        subdir: "rust/dc-grep",
        alt_subdir: None,
        package: "dc-grep",
        bin: Some("dcgrep"),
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
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ToolInstallProgress {
    pub tool: String,
    pub line: String,
    pub rung: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub phase: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bytes_downloaded: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bytes_total: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub percent: Option<u8>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub retry_attempt: Option<u32>,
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

fn install_guard() -> &'static Mutex<Option<ExternalTool>> {
    static GUARD: OnceLock<Mutex<Option<ExternalTool>>> = OnceLock::new();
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

#[cfg(feature = "gui")]
fn emit_structured_progress(progress: ToolInstallProgress, force: bool) {
    let trimmed = progress.line.trim();
    if trimmed.is_empty() {
        return;
    }
    {
        let mut last = PROGRESS_LAST
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if !force {
            if let Some(prev) = *last {
                if prev.elapsed() < PROGRESS_MIN_INTERVAL {
                    return;
                }
            }
        }
        *last = Some(Instant::now());
    }
    use tauri::Emitter;
    if let Some(app) = APP.get() {
        let _ = app.emit(
            "tool-install-progress",
            ToolInstallProgress {
                line: trimmed.chars().take(400).collect(),
                ..progress
            },
        );
    }
}

#[cfg(not(feature = "gui"))]
fn emit_structured_progress(_progress: ToolInstallProgress, _force: bool) {}

fn emit_progress(tool: ExternalTool, line: &str, rung: Option<InstallRung>) {
    emit_structured_progress(
        ToolInstallProgress {
            tool: tool.as_str().into(),
            line: line.to_string(),
            rung: rung.map(|r| format!("{r:?}").to_ascii_lowercase()),
            phase: None,
            bytes_downloaded: None,
            bytes_total: None,
            percent: None,
            retry_attempt: None,
        },
        false,
    );
}

fn emit_download_progress(tool: ExternalTool, progress: release::DownloadProgress) {
    let force = progress.phase != "downloading"
        || progress.percent == Some(100)
        || progress.retry_attempt.is_some();
    emit_structured_progress(
        ToolInstallProgress {
            tool: tool.as_str().into(),
            line: progress.line,
            rung: Some("prebuilt_release".into()),
            phase: Some(progress.phase.into()),
            bytes_downloaded: progress.bytes_downloaded,
            bytes_total: progress.bytes_total,
            percent: progress.percent,
            retry_attempt: progress.retry_attempt,
        },
        force,
    );
}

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

/// Source root: env → saved config → sibling walk.
pub fn resolve_source_root(tool: ExternalTool) -> Result<PathBuf, String> {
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
    for root in search_roots() {
        if let Some(found) = find_sibling(tool, &root) {
            return Ok(found);
        }
    }
    Err(format!(
        "no {} checkout found beside Waylode (set {} or run setup)",
        tool.sibling_names()[0],
        tool.env_root()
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

fn documented_command(tool: ExternalTool, target: Option<&Path>) -> String {
    match (tool, target) {
        (ExternalTool::Devmap, Some(path)) => {
            format!("cargo install --path {} --locked --force", path.display())
        }
        (ExternalTool::Devmap, None) => {
            "cargo install --path <DevCouncil>/rust/devmap-cli --locked --force".into()
        }
        (ExternalTool::Manvi, Some(path)) => {
            format!("go -C {} install ./cmd/manvi", path.display())
        }
        (ExternalTool::Manvi, None) => "go -C <Manvi>/manvi install ./cmd/manvi".into(),
    }
}

/// Arguments after the program for the pinned remote install. One owner for
/// both the command that runs and the one shown to the user.
fn remote_install_args(tool: ExternalTool) -> Vec<&'static str> {
    match tool {
        ExternalTool::Devmap => vec![
            "install",
            "--git",
            PUBLIC_DEVMAP_GIT,
            "--rev",
            PUBLIC_DEVMAP_REV,
            "--locked",
            "--force",
            "devmap-cli",
        ],
        ExternalTool::Manvi => vec!["install", MANVI_GO_INSTALL],
    }
}

fn remote_install_command(tool: ExternalTool) -> String {
    let program = match tool {
        ExternalTool::Devmap => "cargo",
        ExternalTool::Manvi => "go",
    };
    format!("{program} {}", remote_install_args(tool).join(" "))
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
enum ReleaseProbe {
    /// Platform + URL only. Used on the app-mount status path.
    UrlsOnly,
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
    assess_ladder_with(tool, ReleaseProbe::UrlsOnly)
}

fn assess_ladder_with(tool: ExternalTool, probe: ReleaseProbe) -> LadderAssessment {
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
        ReleaseProbe::UrlsOnly => release::release_urls(tool),
        ReleaseProbe::Network => release::probe_release(tool),
    };
    rungs.push(match release {
        release::ReleaseAvailability::Available { ref asset_name, .. } => RungStatus {
            rung: InstallRung::PrebuiltRelease,
            available: true,
            block: None,
            command: Some(format!("download {asset_name} + verify checksum")),
            cost: "seconds".into(),
        },
        release::ReleaseAvailability::Unavailable { reason } => RungStatus {
            rung: InstallRung::PrebuiltRelease,
            available: false,
            block: Some(reason),
            command: None,
            cost: "seconds".into(),
        },
    });

    // Rung 3 — toolchain remote
    let (toolchain_ok, toolchain_block) = match tool {
        ExternalTool::Devmap => match process::find_external_tool("cargo") {
            Some(_) => (true, None),
            None => (
                false,
                Some("cargo is not installed (needed for cargo install --git)".into()),
            ),
        },
        ExternalTool::Manvi => match process::find_external_tool("go") {
            Some(_) => (true, None),
            None => (
                false,
                Some("go is not installed (needed for go install @latest)".into()),
            ),
        },
    };
    rungs.push(RungStatus {
        rung: InstallRung::ToolchainRemote,
        available: toolchain_ok,
        block: toolchain_block,
        command: Some(remote_install_command(tool)),
        cost: match tool {
            // Phase 0 measured: cargo install --git succeeded in 83s; cold
            // release build 77s. Keep the UI honest rather than "several minutes".
            ExternalTool::Devmap => "~1–2 min (measured cargo --git ~83s)".into(),
            ExternalTool::Manvi => "under a minute typically".into(),
        },
    });

    // Rung 4 — local checkout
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
                    .unwrap_or_else(|| {
                        format!(
                            "no local checkout (clone {}, or set {} / {})",
                            tool.public_git(),
                            tool.env_root(),
                            tool.legacy_env_root(),
                        )
                    }),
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

pub fn resolve_status(tool: ExternalTool) -> ToolStatus {
    let ladder = assess_ladder_for_status(tool);
    let source = resolve_source_root(tool).ok();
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

    let stale_config = tool_config::view().ok().and_then(|v| {
        v.stale
            .into_iter()
            .find(|s| s.field.starts_with(tool.as_str()))
            .map(|s| s.detail)
    });

    // Explicit env first — refuse rather than search past.
    if let Some((var, explicit)) = tool.env_bin_override() {
        let path = PathBuf::from(&explicit);
        if path.is_file() {
            let path_s = explicit;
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
                selected_rung: Some(InstallRung::AlreadyOnPath),
                ladder: ladder.rungs,
                stale_config,
                disabled: false,
            };
        }
        return ToolStatus {
            tool,
            installed: false,
            path: None,
            lookup: ToolLookup::ExplicitMissing,
            version: None,
            reason: Some(format!(
                "{var} is set to {explicit}, but that path is not a file",
            )),
            source_checkout: source.map(|p| p.display().to_string()),
            install_ready,
            install_block,
            install_command,
            selected_rung: ladder.selected,
            ladder: ladder.rungs,
            stale_config,
            disabled: false,
        };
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
            selected_rung: Some(InstallRung::AlreadyOnPath),
            ladder: ladder.rungs,
            stale_config,
            disabled: false,
        };
    }

    let resolved = match tool {
        ExternalTool::Devmap => crate::devmap::cli::resolve_binary_uncached().ok().map(|r| {
            let lookup = match r.lookup {
                crate::devmap::cli::DevmapLookup::Bundled => ToolLookup::Bundled,
                _ => ToolLookup::PathSearch,
            };
            (r.path, lookup)
        }),
        ExternalTool::Manvi => crate::harness::sidecar::resolve_binary_uncached().map(|p| {
            let is_bundled = bundled_sidecar_binary("manvi")
                .map(|b| b.display().to_string())
                .as_deref()
                == Some(p.as_str());
            let lookup = if is_bundled {
                ToolLookup::Bundled
            } else {
                ToolLookup::PathSearch
            };
            (p, lookup)
        }),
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
        reason: Some(format!(
            "{} is not installed (searched env, saved config, PATH; set {} or run setup)",
            tool.as_str(),
            tool.env_bin()
        )),
        source_checkout: source.map(|p| p.display().to_string()),
        install_ready,
        install_block,
        install_command,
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

/// Lightweight status check backed by [`tool_capability`] and filesystem
/// existence checks only.
///
/// Does not invalidate [`tool_capability`], does not evaluate install ladders,
/// and does not spawn `probe_version` subprocesses (`devmap --version` /
/// `manvi --help`). Used on cold start for first-run detection and inline
/// notices that only need to know whether a tool binary is installed.
pub fn resolve_status_lightweight(tool: ExternalTool) -> ToolStatus {
    if let Some((var, explicit)) = tool.env_bin_override() {
        let path = PathBuf::from(&explicit);
        if path.is_file() {
            return ToolStatus {
                tool,
                installed: true,
                path: Some(explicit),
                lookup: ToolLookup::ExplicitEnv,
                version: None,
                reason: None,
                source_checkout: None,
                install_ready: false,
                install_block: None,
                install_command: String::new(),
                selected_rung: Some(InstallRung::AlreadyOnPath),
                ladder: Vec::new(),
                stale_config: None,
                disabled: false,
            };
        }
        return ToolStatus {
            tool,
            installed: false,
            path: None,
            lookup: ToolLookup::ExplicitMissing,
            version: None,
            reason: Some(format!(
                "{var} is set to {explicit}, but that path is not a file",
            )),
            source_checkout: None,
            install_ready: false,
            install_block: None,
            install_command: String::new(),
            selected_rung: None,
            ladder: Vec::new(),
            stale_config: None,
            disabled: false,
        };
    }

    if tool_config::is_disabled(tool) {
        return ToolStatus {
            tool,
            installed: false,
            path: None,
            lookup: ToolLookup::Missing,
            version: None,
            reason: Some(format!("{} is disabled in Waylode settings", tool.as_str())),
            source_checkout: None,
            install_ready: false,
            install_block: None,
            install_command: String::new(),
            selected_rung: None,
            ladder: Vec::new(),
            stale_config: None,
            disabled: true,
        };
    }

    let resolved = match tool {
        ExternalTool::Devmap => crate::devmap::cli::resolve_binary().ok().map(|r| {
            let lookup = match r.lookup {
                crate::devmap::DevmapLookup::ExplicitEnv => ToolLookup::ExplicitEnv,
                crate::devmap::DevmapLookup::SavedConfig => ToolLookup::SavedConfig,
                _ => ToolLookup::PathSearch,
            };
            (r.path, lookup)
        }),
        ExternalTool::Manvi => crate::harness::sidecar::resolve_binary().map(|path| {
            let lookup = if tool_config::saved_binary(ExternalTool::Manvi).as_deref()
                == Some(path.as_str())
            {
                ToolLookup::SavedConfig
            } else {
                ToolLookup::PathSearch
            };
            (path, lookup)
        }),
    };

    if let Some((path, lookup)) = resolved {
        return ToolStatus {
            tool,
            installed: true,
            path: Some(path),
            lookup,
            version: None,
            reason: None,
            source_checkout: None,
            install_ready: false,
            install_block: None,
            install_command: String::new(),
            selected_rung: Some(InstallRung::AlreadyOnPath),
            ladder: Vec::new(),
            stale_config: None,
            disabled: false,
        };
    }

    ToolStatus {
        tool,
        installed: false,
        path: None,
        lookup: ToolLookup::Missing,
        version: None,
        reason: Some(format!(
            "{} is not installed (searched env, saved config, PATH; set {} or run setup)",
            tool.as_str(),
            tool.env_bin()
        )),
        source_checkout: None,
        install_ready: false,
        install_block: None,
        install_command: String::new(),
        selected_rung: None,
        ladder: Vec::new(),
        stale_config: None,
        disabled: false,
    }
}

/// Lightweight status for both external tools without invalidating
/// [`tool_capability`], evaluating install ladders, or spawning subprocesses.
pub fn status_all_lightweight() -> ToolsStatus {
    ToolsStatus {
        devmap: resolve_status_lightweight(ExternalTool::Devmap),
        manvi: resolve_status_lightweight(ExternalTool::Manvi),
    }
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
    tool: ExternalTool,
    rung: Option<InstallRung>,
    lines: [Vec<u8>; 2],
}

impl process::ProcessObserver for InstallProgress {
    fn cancelled(&self) -> bool {
        cancelled()
    }

    fn output(&mut self, stream: process::OutputStream, bytes: &[u8]) {
        let index = match stream {
            process::OutputStream::Stdout => 0,
            process::OutputStream::Stderr => 1,
        };
        let line = &mut self.lines[index];
        for &byte in bytes {
            if byte == b'\n' {
                emit_progress(self.tool, &String::from_utf8_lossy(line), self.rung);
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
    let mut progress = InstallProgress {
        tool,
        rung,
        lines: [Vec::new(), Vec::new()],
    };
    let result = process::run_observed(
        cmd,
        label,
        INSTALL_DEADLINE,
        None,
        INSTALL_STDOUT_CAP,
        &mut progress,
    );
    for line in &progress.lines {
        if !line.is_empty() {
            emit_progress(tool, &String::from_utf8_lossy(line), rung);
        }
    }
    match result {
        Ok(run) if run.cancelled => InstallRun::Cancelled {
            stdout: bytes_to_string(run.stdout),
            stderr: bytes_to_string(run.stderr),
        },
        Ok(run) => InstallRun::Finished(run),
        Err(_) if cancelled() => InstallRun::Cancelled {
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
        *guard = Some(tool);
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
        InstallRung::ToolchainRemote => install_toolchain_remote(tool),
        InstallRung::LocalCheckout => install_from_checkout(tool),
    }
}

fn analysis_remote_args(spec: &AnalysisCrateSpec) -> Vec<&'static str> {
    let mut args = vec![
        "install",
        "--git",
        PUBLIC_DEVMAP_GIT,
        "--rev",
        PUBLIC_DEVMAP_REV,
        "--locked",
        "--force",
    ];
    if let Some(bin) = spec.bin {
        args.push("--bin");
        args.push(bin);
    }
    args.push(spec.package);
    args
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

    if rung == InstallRung::PrebuiltRelease {
        emit_progress(
            ExternalTool::Devmap,
            "installing DevCouncil Analysis suite (devmap, dcstore, dcverify, dcgrep) from prebuilt release…",
            Some(InstallRung::PrebuiltRelease),
        );
        return install_prebuilt_analysis_suite_rung();
    }

    let mut commands = Vec::new();
    let mut all_stdout = String::new();
    let mut all_stderr = String::new();
    let build_rung = rung;
    let mut source_used: Option<String> = None;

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
                Some("cargo is not installed".into()),
            );
        }
    };

    let checkout_targets = if build_rung == InstallRung::LocalCheckout {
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
        source_used = Some(root.display().to_string());
        match analysis_checkout_targets(&root) {
            Ok(targets) => Some(targets),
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
        }
    } else {
        None
    };

    let work_dir = if build_rung != InstallRung::LocalCheckout {
        match release::install_work_dir() {
            Ok(dir) => Some(dir),
            Err(reason) => {
                return analysis_outcome_error(
                    Some(build_rung),
                    source_used,
                    commands.join(" && "),
                    all_stdout,
                    all_stderr,
                    None,
                    false,
                    false,
                    None,
                    Some(reason),
                );
            }
        }
    } else {
        None
    };

    let total = DEVCOUNCIL_ANALYSIS_CRATES.len();
    for (idx, spec) in DEVCOUNCIL_ANALYSIS_CRATES.iter().enumerate() {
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

        let mut cmd = Command::new(&cargo);
        let cmd_text = if let Some(targets) = &checkout_targets {
            let crate_dir = &targets[idx].1;
            let crate_path = crate_dir.display().to_string();
            cmd.args(["install", "--path"]);
            cmd.arg(&crate_path);
            if let Some(bin) = spec.bin {
                cmd.args(["--bin", bin]);
            }
            cmd.args(["--locked", "--force"]);
            cmd.current_dir(crate_dir);
            if let Some(bin) = spec.bin {
                format!("cargo install --path {crate_path} --bin {bin} --locked --force")
            } else {
                format!("cargo install --path {crate_path} --locked --force")
            }
        } else {
            let args = analysis_remote_args(spec);
            cmd.args(&args);
            if let Some(dir) = &work_dir {
                cmd.current_dir(dir);
            }
            format!("cargo {}", args.join(" "))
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
                let failed_source = if let Some(targets) = &checkout_targets {
                    let crate_dir = &targets[idx].1;
                    if crate::repository_trust::refused(err.message()) {
                        Some(
                            git_cli::find_git_root(crate_dir)
                                .unwrap_or_else(|| crate_dir.clone())
                                .display()
                                .to_string(),
                        )
                    } else {
                        source_used
                    }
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
        build_rung,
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
    // is not an install: it would be reported as done and then refused.
    let incompatible = if tool == ExternalTool::Devmap && status.installed {
        devmap_too_old(verify_devmap().store_schema)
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
            Some(format!("devmap installed but is {reason}"))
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
    install_prebuilt_binaries_rung(tool, &[tool.as_str()])
}

fn install_prebuilt_analysis_suite_rung() -> InstallOutcome {
    let ids: Vec<&str> = DEVCOUNCIL_ANALYSIS_CRATES.iter().map(|s| s.id).collect();
    install_prebuilt_binaries_rung(ExternalTool::Devmap, &ids)
}

fn install_prebuilt_binaries_rung(tool: ExternalTool, binary_ids: &[&str]) -> InstallOutcome {
    emit_structured_progress(
        ToolInstallProgress {
            tool: tool.as_str().into(),
            line: format!("downloading {} (prebuilt release)…", tool.as_str()),
            rung: Some("prebuilt_release".into()),
            phase: Some("downloading".into()),
            bytes_downloaded: Some(0),
            bytes_total: None,
            percent: None,
            retry_attempt: None,
        },
        true,
    );
    let mut on_progress = |progress: release::DownloadProgress| {
        emit_download_progress(tool, progress);
    };
    let installed =
        release::install_prebuilt_binaries(tool, binary_ids, &cancelled, &mut on_progress)
            .and_then(|paths| {
                let primary = paths
                    .first()
                    .cloned()
                    .ok_or_else(|| CommandError::from("prebuilt install produced no binary"))?;
                tool_config::set_binary(tool, &primary.display().to_string())
                    .map(|()| paths)
                    .map_err(|e| {
                        CommandError::from(format!(
                            "{} installed but its path could not be saved: {e}",
                            tool.as_str()
                        ))
                    })
            });
    match installed {
        Ok(paths) => {
            tool_capability::invalidate(tool);
            let summary = paths
                .iter()
                .map(|p| p.display().to_string())
                .collect::<Vec<_>>()
                .join(", ");
            finish_ok(
                tool,
                InstallRung::PrebuiltRelease,
                format!("prebuilt → {summary}"),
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

fn install_toolchain_remote(tool: ExternalTool) -> InstallOutcome {
    let command = remote_install_command(tool);
    if cancelled() {
        return InstallOutcome {
            tool,
            ok: false,
            binary: None,
            lookup: None,
            version: None,
            source_used: None,
            command,
            exit_code: None,
            stdout: String::new(),
            stderr: String::new(),
            timed_out: false,
            cancelled: true,
            reason: Some("cancelled before start".into()),
            rung: Some(InstallRung::ToolchainRemote),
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
                        source_used: None,
                        command,
                        exit_code: None,
                        stdout: String::new(),
                        stderr: String::new(),
                        timed_out: false,
                        cancelled: false,
                        reason: Some("cargo is not installed".into()),
                        rung: Some(InstallRung::ToolchainRemote),
                        reason_kind: None,
                    };
                }
            };
            let mut cmd = Command::new(&cargo);
            cmd.args(remote_install_args(ExternalTool::Devmap));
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
                        source_used: None,
                        command,
                        exit_code: None,
                        stdout: String::new(),
                        stderr: String::new(),
                        timed_out: false,
                        cancelled: false,
                        reason: Some("go is not installed".into()),
                        rung: Some(InstallRung::ToolchainRemote),
                        reason_kind: None,
                    };
                }
            };
            let mut cmd = Command::new(&go);
            cmd.args(remote_install_args(ExternalTool::Manvi));
            cmd
        }
    };
    // A fixed, empty directory of our own: `cargo` reads `.cargo/config.toml`
    // from every ancestor of its cwd and `go` reads `go.work`/`go.mod`, so
    // inheriting whatever directory GitPulse was launched from would let a
    // file there redirect the install to another source or toolchain.
    match release::install_work_dir() {
        Ok(dir) => {
            cmd.current_dir(dir);
        }
        Err(reason) => {
            return InstallOutcome {
                tool,
                ok: false,
                binary: None,
                lookup: None,
                version: None,
                source_used: None,
                command,
                exit_code: None,
                stdout: String::new(),
                stderr: String::new(),
                timed_out: false,
                cancelled: false,
                reason: Some(reason),
                rung: Some(InstallRung::ToolchainRemote),
                reason_kind: None,
            };
        }
    }
    let label = match tool {
        ExternalTool::Devmap => "cargo install --git --rev",
        ExternalTool::Manvi => "go install @<commit>",
    };
    match run_cancellable_install(&mut cmd, label, tool, Some(InstallRung::ToolchainRemote)) {
        InstallRun::Cancelled { stdout, stderr } => InstallOutcome {
            tool,
            ok: false,
            binary: None,
            lookup: None,
            version: None,
            source_used: None,
            command,
            exit_code: None,
            stdout,
            stderr,
            timed_out: false,
            cancelled: true,
            reason: Some("cancelled".into()),
            rung: Some(InstallRung::ToolchainRemote),
            reason_kind: None,
        },
        InstallRun::Failed(err) => InstallOutcome {
            tool,
            ok: false,
            binary: None,
            lookup: None,
            version: None,
            source_used: None,
            command,
            exit_code: None,
            stdout: String::new(),
            stderr: err.message().to_string(),
            timed_out: process::is_run_timeout(err.message()),
            cancelled: cancelled(),
            reason_kind: reason_kind_of(&err),
            reason: Some(err.into_message()),
            rung: Some(InstallRung::ToolchainRemote),
        },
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
                    source_used: None,
                    command,
                    exit_code: Some(run.status_code),
                    stdout,
                    stderr,
                    timed_out: false,
                    cancelled: false,
                    reason: Some(format!(
                        "{} remote install exited {}",
                        tool.as_str(),
                        run.status_code
                    )),
                    rung: Some(InstallRung::ToolchainRemote),
                    reason_kind: None,
                };
            }
            finish_ok(
                tool,
                InstallRung::ToolchainRemote,
                command,
                None,
                stdout,
                stderr,
                Some(run.status_code),
            )
        }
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
            cmd.args([
                "-C",
                &target.display().to_string(),
                "install",
                "./cmd/manvi",
            ]);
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
    let mut requirements = Vec::new();
    match tool {
        ExternalTool::Devmap => {
            let cargo = process::find_external_tool("cargo");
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
            let cc = process::find_external_tool("cc")
                .or_else(|| process::find_external_tool("clang"))
                .or_else(|| process::find_external_tool("gcc"));
            requirements.push(PreflightRequirement {
                name: "c_compiler".into(),
                found: cc.is_some(),
                path: cc.clone(),
                version: None,
                satisfies: cc.is_some(),
                note: cc.is_none().then(|| {
                    "devmap-extract compiles tree-sitter grammars; missing cc fails mid-build"
                        .into()
                }),
            });
        }
        ExternalTool::Manvi => {
            let go = process::find_external_tool("go");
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
    let curl = process::find_external_tool("curl");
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
            "prebuilt: seconds; go install @latest / checkout: under a minute typically".into()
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

/// Fields GitPulse needs from `devmap doctor --json`.
///
/// Contract (DevCouncil `doctor_report`): `schema_version` (on disk, may be
/// null), `expected_schema_version` (what the binary speaks),
/// `code_graph_schema_version`, plus `linked_grammar_count` / `store_path` /
/// `version` which hosts may ignore.
struct DoctorSchemas {
    /// Binary's declared store schema — primary handshake value.
    expected_schema_version: Option<i32>,
    /// On-disk store schema when a sqlite exists; null otherwise.
    schema_version: Option<i32>,
    code_graph_schema_version: Option<u32>,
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
    }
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
    let expected_store = crate::codeintel::SUPPORTED_STORE_SCHEMA;
    let expected_cg = devmap_query::code_graph::CODE_GRAPH_SCHEMA_VERSION;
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
            };
        }
    };

    // Prefer `devmap doctor --json` over scraping `--version` prose.
    let mut cmd = Command::new(&binary);
    cmd.args(["doctor", "--json"]);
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
                // Handshake the binary's declared schema against the vendored
                // constant — not on-disk `schema_version`, which is null with
                // no store and can belong to a different repo's cwd.
                let spoken = parsed.expected_schema_version;
                let ok = spoken == Some(expected_store);
                let cg = parsed.code_graph_schema_version;
                return VerifyReport {
                    tool: ExternalTool::Devmap,
                    ok,
                    binary: Some(binary),
                    detail: if ok {
                        format!(
                            "doctor ok — expected_schema_version {expected_store}, code_graph_schema_version {}",
                            cg.map(|n| n.to_string()).unwrap_or_else(|| "?".into())
                        )
                    } else if let Some(reason) = devmap_too_old(spoken) {
                        reason
                    } else {
                        format!(
                            "doctor expected_schema_version {:?} ≠ vendored {expected_store}",
                            spoken
                        )
                    },
                    store_schema: spoken.or(parsed.schema_version),
                    expected_store_schema: Some(expected_store),
                    code_graph_schema: cg,
                    expected_code_graph_schema: Some(expected_cg),
                    manvi_protocol: None,
                    manvi_posture: None,
                };
            }
        }
    }

    let mut cmd = Command::new(&binary);
    cmd.arg("--version");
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
            };
        }
    };
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&run.stdout),
        String::from_utf8_lossy(&run.stderr)
    );
    let store = scrape_schema(&text, "store schema");
    let ok = run.success
        && run.incomplete.is_none()
        && run.stderr_incomplete.is_none()
        && store == Some(expected_store);
    VerifyReport {
        tool: ExternalTool::Devmap,
        ok,
        binary: Some(binary),
        detail: if ok {
            format!("version handshake ok — store schema {expected_store}")
        } else if let Some(reason) = devmap_too_old(store) {
            reason
        } else {
            format!(
                "version text did not confirm store schema {expected_store}: {}",
                text.lines()
                    .next()
                    .unwrap_or("")
                    .chars()
                    .take(160)
                    .collect::<String>()
            )
        },
        store_schema: store,
        expected_store_schema: Some(expected_store),
        code_graph_schema: scrape_schema_u32(&text, "code graph schema"),
        expected_code_graph_schema: Some(expected_cg),
        manvi_protocol: None,
        manvi_posture: None,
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
    match crate::harness::sidecar::handshake() {
        Ok((binary, hello)) => VerifyReport {
            tool: ExternalTool::Manvi,
            ok: true,
            binary: Some(binary),
            detail: format!(
                "hello ok — protocol {}, posture {}, {} ops",
                hello.protocol,
                hello.posture,
                hello.ops.len()
            ),
            store_schema: None,
            expected_store_schema: None,
            code_graph_schema: None,
            expected_code_graph_schema: None,
            manvi_protocol: Some(hello.protocol),
            manvi_posture: Some(hello.posture),
        },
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
        },
    }
}

/// Clone the public source repo into `parent_dir/<Name>` and persist source_root.
pub fn clone_source(tool: ExternalTool, parent_dir: &str) -> CloneSourceOutcome {
    let parent = PathBuf::from(parent_dir);
    if !parent.is_dir() {
        return CloneSourceOutcome {
            tool,
            ok: false,
            path: None,
            reason: Some(format!("{parent_dir} is not a directory")),
        };
    }
    let url = tool.public_git();
    match crate::engine::git_writer::GitWriter::clone_repo(url, parent_dir) {
        Ok(cloned) => {
            let dest = PathBuf::from(&cloned);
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
    fn remote_commands_use_public_urls() {
        let cmd = remote_install_command(ExternalTool::Devmap);
        assert!(cmd.contains(PUBLIC_DEVMAP_GIT));
        assert!(cmd.contains("devmap-cli"));
        let cmd = remote_install_command(ExternalTool::Manvi);
        assert!(cmd.contains(MANVI_GO_INSTALL));
        assert!(!MANVI_GO_INSTALL.ends_with("@latest"));
    }

    /// Remote installs name one commit: no `latest`, no branch, no tag that
    /// can move.
    #[test]
    fn remote_installs_are_pinned_to_a_full_commit() {
        for rev in [PUBLIC_DEVMAP_REV, MANVI_GO_REV] {
            assert_eq!(rev.len(), 40, "{rev}");
            assert!(
                rev.chars().all(|c| matches!(c, '0'..='9' | 'a'..='f')),
                "{rev}"
            );
        }
        let devmap = remote_install_args(ExternalTool::Devmap);
        let at = devmap.iter().position(|a| *a == "--rev").expect("--rev");
        assert_eq!(devmap[at + 1], PUBLIC_DEVMAP_REV);
        assert!(devmap.contains(&"--locked"));
        let manvi = remote_install_args(ExternalTool::Manvi);
        assert_eq!(
            manvi.last().copied(),
            Some(format!("github.com/bharathvbcr/Manvi/manvi/cmd/manvi@{MANVI_GO_REV}").as_str())
        );
        assert!(remote_install_command(ExternalTool::Manvi).contains(MANVI_GO_REV));
    }

    #[test]
    fn doctor_json_reads_expected_schema_not_legacy_store_schema() {
        // Real `devmap doctor --json` contract from DevCouncil — never
        // `store_schema`. A binary with no on-disk store still handshakes.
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
    fn preflight_devmap_estimate_cites_measured_times() {
        let report = preflight(ExternalTool::Devmap);
        assert!(
            report.estimate.contains("83") && report.estimate.contains("77"),
            "estimate must cite phase-0 measured seconds, got: {}",
            report.estimate
        );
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
            std::fs::write(&go, "#!/bin/sh\nprintf ran > \"$0.marker\"\nexit 7\n").unwrap();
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
        // App-mount status uses release_urls, never curl HEAD. A network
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

    /// Serializes the two tests that care about the process-wide network probe
    /// count: the one that asserts it does not move, and the one that moves it.
    ///
    /// Poison-tolerant for the reason `sidecar::test_serial` is — a panicking
    /// test must not wedge the ones after it, and what is behind this lock is
    /// the emptiness of `()`.
    fn network_serial() -> std::sync::MutexGuard<'static, ()> {
        static LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
        LOCK.lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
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
                rung: InstallRung::ToolchainRemote,
                available: true,
                block: None,
                command: Some("cargo install --git …".into()),
                cost: "minutes".into(),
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
            Some(InstallRung::ToolchainRemote)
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
        let cfg = dir.path().join("tools.json");
        let serial = crate::test_support::env::env_serial();
        let _env = crate::test_support::env::bind_env(&serial)
            .set(crate::tool_config::TOOL_CONFIG_ENV, &cfg)
            .set("GITPULSE_DEVMAP_BIN", &binary)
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

    #[test]
    fn public_urls_are_constants() {
        assert!(PUBLIC_DEVMAP_REPO.contains("DevCouncil"));
        assert!(PUBLIC_MANVI_REPO.contains("Manvi"));
    }

    #[test]
    fn analysis_remote_args_pin_rev_and_explicit_bins() {
        let rendered: Vec<(String, String)> = DEVCOUNCIL_ANALYSIS_CRATES
            .iter()
            .map(|spec| (spec.id.to_string(), analysis_remote_args(spec).join(" ")))
            .collect();
        assert_eq!(rendered.len(), 4);
        for (id, cmd) in &rendered {
            assert!(cmd.contains("--rev"), "{id}: {cmd}");
            assert!(cmd.contains(PUBLIC_DEVMAP_REV), "{id}: {cmd}");
            assert!(cmd.contains("--locked"), "{id}: {cmd}");
            assert!(cmd.contains("--force"), "{id}: {cmd}");
        }
        assert!(rendered[1].1.contains("--bin dcstore dc-store"));
        assert!(rendered[2].1.contains("--bin dcverify dc-verify"));
        assert!(rendered[3].1.contains("--bin dcgrep dc-grep"));
    }

    #[test]
    fn analysis_checkout_targets_require_all_four_crates() {
        let tmp = TempDir::new().unwrap();
        for sub in ["rust/devmap-cli", "rust/dc-verify", "rust/dc-grep"] {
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
        assert_eq!(targets.len(), 4);
    }

    #[test]
    fn analysis_preset_serde_roundtrip() {
        let devmap: DevcouncilInstallPreset = serde_json::from_str("\"devmap\"").unwrap();
        let analysis: DevcouncilInstallPreset = serde_json::from_str("\"analysis\"").unwrap();
        assert_eq!(devmap, DevcouncilInstallPreset::Devmap);
        assert_eq!(analysis, DevcouncilInstallPreset::Analysis);
        assert_eq!(serde_json::to_string(&analysis).unwrap(), "\"analysis\"");
    }

    #[cfg_attr(not(unix), allow(dead_code))] // called by Unix-only tests
    struct BundledDirGuard;
    impl Drop for BundledDirGuard {
        fn drop(&mut self) {
            set_test_bundled_dir(None);
        }
    }

    #[cfg(unix)]
    fn write_executable(path: &Path, body: &str) {
        use std::os::unix::fs::PermissionsExt;
        fs::write(path, body).unwrap();
        fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn bundled_sidecars_resolve_as_bundled_and_respect_precedence_and_disable() {
        let _lock = crate::harness::sidecar::test_serial();
        let dir = TempDir::new().unwrap();
        let bundled_dir = dir.path().join("Contents/MacOS");
        fs::create_dir_all(&bundled_dir).unwrap();
        let bundled_devmap = bundled_dir.join("devmap");
        let bundled_manvi = bundled_dir.join("manvi");
        write_executable(
            &bundled_devmap,
            "#!/bin/sh\necho 'devmap 0.3.0 (store schema 29)'\n",
        );
        write_executable(&bundled_manvi, "#!/bin/sh\necho 'manvi 0.1.0'\n");

        let custom_devmap = dir.path().join("custom-devmap");
        write_executable(
            &custom_devmap,
            "#!/bin/sh\necho 'devmap 0.4.0-custom (store schema 29)'\n",
        );
        let saved_devmap = dir.path().join("saved-devmap");
        write_executable(
            &saved_devmap,
            "#!/bin/sh\necho 'devmap 0.3.5-saved (store schema 29)'\n",
        );

        let cfg = dir.path().join("tools.json");
        let serial = crate::test_support::env::env_serial();
        set_test_bundled_dir(Some(bundled_dir.clone()));
        let _bundled_guard = BundledDirGuard;

        // 1. Clean environment (empty PATH, no overrides): both devmap and manvi resolve as Bundled.
        {
            let _env = crate::test_support::env::bind_env(&serial)
                .set(crate::tool_config::TOOL_CONFIG_ENV, &cfg)
                .remove("WAYLODE_DEVMAP_BIN")
                .remove("GITPULSE_DEVMAP_BIN")
                .remove("WAYLODE_MANVI_BIN")
                .remove("GITPULSE_MANVI_BIN")
                .set("PATH", "")
                .invalidating(crate::tool_config::invalidate_cache)
                .invalidating(tool_capability::invalidate_all);

            let devmap_status = resolve_status(ExternalTool::Devmap);
            assert!(devmap_status.installed);
            assert_eq!(devmap_status.lookup, ToolLookup::Bundled);
            assert_eq!(
                devmap_status.path.as_deref(),
                Some(bundled_devmap.to_string_lossy().as_ref())
            );
            assert_eq!(
                serde_json::to_string(&devmap_status.lookup).unwrap(),
                "\"bundled\""
            );

            let resolved_cli = crate::devmap::cli::resolve_binary_uncached().unwrap();
            assert_eq!(
                resolved_cli.lookup,
                crate::devmap::cli::DevmapLookup::Bundled
            );

            let manvi_status = resolve_status(ExternalTool::Manvi);
            assert!(manvi_status.installed);
            assert_eq!(manvi_status.lookup, ToolLookup::Bundled);
            assert_eq!(
                manvi_status.path.as_deref(),
                Some(bundled_manvi.to_string_lossy().as_ref())
            );

            // 2. Explicit env override takes precedence over bundled sidecar.
            let _env_override = crate::test_support::env::bind_env(&serial)
                .set("WAYLODE_DEVMAP_BIN", &custom_devmap)
                .invalidating(tool_capability::invalidate_all);
            let override_status = resolve_status(ExternalTool::Devmap);
            assert!(override_status.installed);
            assert_eq!(override_status.lookup, ToolLookup::ExplicitEnv);
            assert_eq!(
                override_status.path.as_deref(),
                Some(custom_devmap.to_string_lossy().as_ref())
            );
        }

        // 3. Saved config in tools.json takes precedence over bundled sidecar.
        {
            let _env = crate::test_support::env::bind_env(&serial)
                .set(crate::tool_config::TOOL_CONFIG_ENV, &cfg)
                .remove("WAYLODE_DEVMAP_BIN")
                .remove("GITPULSE_DEVMAP_BIN")
                .remove("WAYLODE_MANVI_BIN")
                .remove("GITPULSE_MANVI_BIN")
                .set("PATH", "")
                .invalidating(crate::tool_config::invalidate_cache)
                .invalidating(tool_capability::invalidate_all);

            crate::tool_config::set_binary(
                ExternalTool::Devmap,
                saved_devmap.to_string_lossy().as_ref(),
            )
            .unwrap();
            let saved_status = resolve_status(ExternalTool::Devmap);
            assert!(saved_status.installed);
            assert_eq!(saved_status.lookup, ToolLookup::SavedConfig);
            assert_eq!(
                saved_status.path.as_deref(),
                Some(saved_devmap.to_string_lossy().as_ref())
            );

            // 4. Disabling manvi suppresses the bundled sidecar cleanly.
            crate::tool_config::set_disabled(ExternalTool::Manvi, true).unwrap();
            let disabled_manvi = resolve_status(ExternalTool::Manvi);
            assert!(!disabled_manvi.installed);
            assert!(disabled_manvi.disabled);
            assert!(disabled_manvi.path.is_none());
            assert!(crate::harness::sidecar::resolve_binary_uncached().is_none());
        }
    }

    #[cfg(unix)]
    #[test]
    fn bundled_sidecar_in_dir_prefers_bare_name_and_supports_triple_suffix() {
        let dir = TempDir::new().unwrap();
        let non_exec = dir.path().join("devmap");
        fs::write(&non_exec, "not executable").unwrap();
        assert!(bundled_sidecar_in_dir(dir.path(), "devmap").is_none());

        let suffixed = dir.path().join("devmap-x86_64-unknown-linux-gnu");
        write_executable(&suffixed, "#!/bin/sh\necho ok\n");
        assert_eq!(
            bundled_sidecar_in_dir(dir.path(), "devmap"),
            Some(suffixed.clone())
        );

        write_executable(&non_exec, "#!/bin/sh\necho ok\n");
        assert_eq!(bundled_sidecar_in_dir(dir.path(), "devmap"), Some(non_exec));
    }

    #[test]
    fn lightweight_status_uses_capability_cache_without_spawning_version_probes() {
        let tmp = TempDir::new().unwrap();
        let fake_devmap = tmp.path().join("devmap");
        let fake_manvi = tmp.path().join("manvi");
        fs::write(&fake_devmap, "not-an-executable").unwrap();
        fs::write(&fake_manvi, "not-an-executable").unwrap();

        let _env = crate::test_support::env::bind_env_owned(crate::test_support::env::env_serial())
            .remove("WAYLODE_DEVMAP_BIN")
            .remove("GITPULSE_DEVMAP_BIN")
            .remove("WAYLODE_MANVI_BIN")
            .remove("GITPULSE_MANVI_BIN")
            .set(
                "WAYLODE_TOOL_CONFIG_PATH",
                tmp.path().join("tools.json").to_str().unwrap(),
            )
            .invalidating(crate::tool_config::invalidate_cache)
            .invalidating(tool_capability::invalidate_all);

        tool_capability::set(
            ExternalTool::Devmap,
            tool_capability::CapabilityAnswer::Present {
                path: fake_devmap.display().to_string(),
            },
        );
        tool_capability::set(
            ExternalTool::Manvi,
            tool_capability::CapabilityAnswer::Present {
                path: fake_manvi.display().to_string(),
            },
        );

        let status = crate::engine::process::with_forced_spawn_failure(status_all_lightweight);

        assert!(status.devmap.installed);
        assert_eq!(
            status.devmap.path.as_deref(),
            Some(fake_devmap.to_str().unwrap())
        );
        assert!(status.devmap.version.is_none());
        assert!(status.devmap.ladder.is_empty());

        assert!(status.manvi.installed);
        assert_eq!(
            status.manvi.path.as_deref(),
            Some(fake_manvi.to_str().unwrap())
        );
        assert!(status.manvi.version.is_none());
        assert!(status.manvi.ladder.is_empty());

        // Capability cache entries remain intact after lightweight status.
        assert_eq!(
            tool_capability::get(ExternalTool::Devmap),
            Some(tool_capability::CapabilityAnswer::Present {
                path: fake_devmap.display().to_string(),
            })
        );
        assert_eq!(
            tool_capability::get(ExternalTool::Manvi),
            Some(tool_capability::CapabilityAnswer::Present {
                path: fake_manvi.display().to_string(),
            })
        );
    }

    #[test]
    fn lightweight_status_respects_cached_absence_and_explicit_missing_env() {
        let tmp = TempDir::new().unwrap();
        let missing = tmp.path().join("does-not-exist");

        let _env = crate::test_support::env::bind_env_owned(crate::test_support::env::env_serial())
            .set("WAYLODE_DEVMAP_BIN", missing.to_str().unwrap())
            .remove("GITPULSE_DEVMAP_BIN")
            .remove("WAYLODE_MANVI_BIN")
            .remove("GITPULSE_MANVI_BIN")
            .set(
                "WAYLODE_TOOL_CONFIG_PATH",
                tmp.path().join("tools.json").to_str().unwrap(),
            )
            .invalidating(crate::tool_config::invalidate_cache)
            .invalidating(tool_capability::invalidate_all);

        tool_capability::set(
            ExternalTool::Manvi,
            tool_capability::CapabilityAnswer::Absent {
                reason: "cached absent".into(),
            },
        );

        let status = crate::engine::process::with_forced_spawn_failure(status_all_lightweight);
        assert!(!status.devmap.installed);
        assert_eq!(status.devmap.lookup, ToolLookup::ExplicitMissing);
        assert!(!status.manvi.installed);
        assert_eq!(status.manvi.lookup, ToolLookup::Missing);
        assert!(matches!(
            tool_capability::get(ExternalTool::Manvi),
            Some(tool_capability::CapabilityAnswer::Absent { .. })
        ));
    }
}
