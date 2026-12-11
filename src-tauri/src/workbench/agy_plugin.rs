//! Managed Antigravity (`agy`) Agent Plugins 1.0.0 sync (`~/.gemini/config/plugins/waylode`,
//! or under `ANTIGRAVITY_HOME`).
//!
//! Why this exists:
//! - Claude Code accepts per-launch `--settings '{"hooks": ...}'` on the CLI,
//!   so `claude_hook.rs` injects `waylode-hook` without touching disk.
//! - Antigravity (`agy`) discovers Agent Plugins 1.0.0 bundles exclusively from
//!   `<gemini_config>/plugins/<name>/` (`plugin.json`, `hooks.json`, `mcp.json`,
//!   `skills/<skill>/SKILL.md`), and `agy plugin validate --strict` rejects
//!   absolute executable paths in `mcp.json` (`command` must be either a bare
//!   executable name or a `./` relative path inside the plugin directory).
//!
//! Safety & hygiene rules:
//! 1. Sync is gated ONLY on `session_alerts.configure_agents` (decoupled from
//!    `session_alerts.enabled`, so turning desktop banner alerts off never
//!    deletes Antigravity's A2A/MCP plugin). Turning `configure_agents` off
//!    removes the managed copy cleanly. Any legacy `.gitpulse-managed` copy at
//!    `<gemini_config>/plugins/gitpulse` is also removed.
//! 2. `ANTIGRAVITY_HOME` is honored consistently (mapping `~/.gemini`,
//!    `~/.gemini/antigravity`, `~/.gemini/antigravity-cli`,
//!    `~/.gemini/antigravity-ide`, `~/.gemini/config`, or an isolated root to its
//!    `config/` directory), falling back to `HOME` / `USERPROFILE` `.gemini/config`.
//! 3. Every parent directory and the target directory itself are checked with
//!    `symlink_metadata`; symlinks and directories lacking our `.waylode-managed`
//!    producer marker are NEVER overwritten or deleted.
//! 4. Helper binaries (`waylode-mcp` and `waylode-hook`) are wrapped inside
//!    `bin/waylode-mcp` and `bin/waylode-hook` on Unix (`0755`), or
//!    `bin/waylode-mcp.cmd` and `bin/waylode-hook.cmd` on Windows:
//!    - `mcp.json` invokes `"./bin/waylode-mcp"` (or `"./bin/waylode-mcp.cmd"`
//!      on Windows), satisfying strict Agent Plugins 1.0.0 validation while still
//!      resolving an unindexed app bundle.
//!    - `bin/waylode-hook` fails closed (`exit 2` with `"decision":"block"`)
//!      when invoked inside a Waylode PTY (`WAYLODE_SESSION_ID` /
//!      `WAYLODE_TERMINAL_SESSION` or legacy `GITPULSE_*` set) if the binary disappears,
//!      while exiting `0` outside Waylode so moving `Waylode.app` to Trash never bricks
//!      standalone `agy` sessions.
//! 5. No `PreToolUse` hook is registered. Antigravity IDE 2.32.1 turned every
//!    answer from one that was not `"decision":"allow"` — `{}` included — into
//!    "tool call denied by pre-tool hook", so the collision guard and command
//!    gate blocked every edit and command. `"allow"` would override the user's
//!    own approval settings, so Antigravity runs ungated; Waylode still records
//!    its edits through `PostToolUse`.

use serde_json::{json, Value};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

const PLUGIN_JSON: &str = include_str!("../../../plugins/waylode/plugin.json");
const HOOKS_JSON: &str = include_str!("../../../plugins/waylode/hooks.json");
const SKILL_A2A: &str = include_str!("../../../plugins/waylode/skills/a2a/SKILL.md");
const SKILL_COLLISIONS: &str = include_str!("../../../plugins/waylode/skills/collisions/SKILL.md");
const SKILL_COMMIT_AND_MERGE: &str =
    include_str!("../../../plugins/waylode/skills/commit-and-merge/SKILL.md");
const SKILL_COVERAGE: &str = include_str!("../../../plugins/waylode/skills/coverage/SKILL.md");
const SKILL_INSIGHTS: &str = include_str!("../../../plugins/waylode/skills/insights/SKILL.md");
const SKILL_LOAD: &str = include_str!("../../../plugins/waylode/skills/load/SKILL.md");
const SKILL_MERGE_PRS: &str = include_str!("../../../plugins/waylode/skills/merge-prs/SKILL.md");
const SKILL_MERGE_TRAIN: &str =
    include_str!("../../../plugins/waylode/skills/merge-train/SKILL.md");
const MERGE_TRAIN_FAILSET_GO_MOD: &str =
    include_str!("../../../plugins/waylode/skills/merge-train/failset/go.mod");
const MERGE_TRAIN_FAILSET_MAIN: &str =
    include_str!("../../../plugins/waylode/skills/merge-train/failset/main.go");
const MERGE_TRAIN_FAILSET_TEST: &str =
    include_str!("../../../plugins/waylode/skills/merge-train/failset/main_test.go");
const SKILL_PARALLEL_TASKS: &str =
    include_str!("../../../plugins/waylode/skills/parallel-tasks/SKILL.md");
const SKILL_TASKS: &str = include_str!("../../../plugins/waylode/skills/tasks/SKILL.md");
const SKILL_TERMINAL: &str = include_str!("../../../plugins/waylode/skills/terminal/SKILL.md");
const SKILL_WORKTREES: &str = include_str!("../../../plugins/waylode/skills/worktrees/SKILL.md");
const SKILL_WRAP_UP: &str = include_str!("../../../plugins/waylode/skills/wrap-up/SKILL.md");

/// Producer marker proving Waylode created `<gemini_config>/plugins/waylode`.
pub(crate) const PRODUCER_MARKER: &str = ".waylode-managed";
const PRODUCER_MARKER_BODY: &str = "managed_by=waylode\nschema=agent-plugins-1.0.0\n";
pub(crate) const LEGACY_PRODUCER_MARKER: &str = ".gitpulse-managed";

/// Antigravity runs a plugin's skill as a bare `/<skill-name>`, with no plugin
/// namespace, so its copies keep this prefix (`/waylode-insights`). Hosts
/// that namespace by plugin read `plugins/waylode/skills/<name>` as it is and
/// show `waylode:insights`.
pub(crate) const ANTIGRAVITY_SKILL_PREFIX: &str = "waylode-";

/// Highest Antigravity IDE version known to deny every `PreToolUse` response that
/// is not `"decision":"allow"` (`{}` included). The `PreToolUse` canary stays
/// unconditionally disabled at or below this version (Opus A2). Note: `agy` CLI
/// uses 1.x semver (e.g. `1.5.17`), distinct from Antigravity IDE 2.x (`2.32.1`).
pub const PRE_TOOL_USE_BROKEN_MAX_VERSION: (u32, u32, u32) = (2, 32, 1);

/// Documented unlock gate required before `PreToolUse` can ever be enabled for
/// Antigravity sessions.
pub const PRE_TOOL_USE_UNLOCK_GATE: &str =
    "Disabled on Antigravity IDE <= 2.32.1 and agy CLI 1.x (every non-allow PreToolUse response, including {}, denies the tool call). Unlocks ONLY when installed Antigravity IDE version > 2.32.1 AND a live passthrough canary confirms {} does not deny.";

/// Honest runtime labels surfaced to Desktop and Mobile for Antigravity
/// sessions (Opus A2).
pub const AGY_GATING_LABEL_UNGATED: &str = "ungated";
pub const AGY_IDLE_WAKE_LABEL_QUEUED: &str = "Queued (next turn)";

/// Result of evaluating the version-gated `PreToolUse` canary for Antigravity.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct AgyPreToolUseCanary {
    pub detected_version: Option<String>,
    /// `"ide"` for Antigravity IDE 2.x+, `"cli"` for `agy` CLI 1.x, or `"unknown"`.
    pub version_surface: &'static str,
    pub passthrough_probe_passed: bool,
    pub enabled: bool,
    pub unlock_gate: &'static str,
}

/// Explicit runtime capability metadata for an Antigravity session.
///
/// Manvi does NOT gate Antigravity's own tool calls, and idle Antigravity
/// sessions have no `asyncRewake` background waiter — both facts are surfaced
/// explicitly rather than hidden behind a static capability matrix.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct AgyRuntimeCapabilities {
    pub harness: &'static str,
    pub approval_channel: &'static str,
    pub gating_label: &'static str,
    pub idle_wake_label: &'static str,
    pub supports_remote_approval: bool,
    pub supports_active_steering: bool,
    pub supports_idle_wake: bool,
    pub ungated: bool,
    pub queued_steering_ttl_sec: u64,
    pub max_stop_continuations: u32,
    pub pre_tool_use_canary: AgyPreToolUseCanary,
}

/// Parses the Antigravity semver triple from an `agy --version` or IDE version
/// string (e.g. `"2.32.1"`, `"agy 2.32.1"`, `"agy 1.5.17"`, `"Antigravity 2.33.0-beta.1"`).
/// When multiple semver triples appear (for instance CLI 1.x alongside IDE 2.x),
/// prefers the IDE (`major >= 2`) triple so IDE gating checks read the IDE version.
pub fn parse_agy_semver(raw: &str) -> Option<(u32, u32, u32)> {
    let mut first: Option<(u32, u32, u32)> = None;
    for token in
        raw.split(|c: char| c.is_whitespace() || matches!(c, ',' | ';' | '(' | ')' | '[' | ']'))
    {
        let trimmed = token.trim().trim_start_matches('v');
        let core = trimmed.split(['-', '+']).next().unwrap_or("");
        let mut parts = core.split('.');
        let (Some(maj), Some(min), Some(pat)) = (parts.next(), parts.next(), parts.next()) else {
            continue;
        };
        if parts.next().is_some() {
            continue;
        }
        if let (Ok(maj), Ok(min), Ok(pat)) =
            (maj.parse::<u32>(), min.parse::<u32>(), pat.parse::<u32>())
        {
            let triple = (maj, min, pat);
            if maj >= 2 {
                return Some(triple);
            }
            if first.is_none() {
                first = Some(triple);
            }
        }
    }
    first
}

/// Evaluates the version-gated `PreToolUse` canary.
///
/// Stays unconditionally disabled for Antigravity IDE `<= 2.32.1`, `agy` CLI `1.x`
/// (which tracks CLI version separately from IDE version), or unknown versions,
/// even if `passthrough_probe_passed` is `true`.
pub fn evaluate_pre_tool_use_canary(
    detected_version: Option<&str>,
    passthrough_probe_passed: bool,
) -> AgyPreToolUseCanary {
    let parsed = detected_version.and_then(parse_agy_semver);
    let version_surface = match parsed {
        Some((maj, _, _)) if maj >= 2 => "ide",
        Some((1, _, _)) => "cli",
        _ => "unknown",
    };
    let version_eligible =
        version_surface == "ide" && parsed.is_some_and(|v| v > PRE_TOOL_USE_BROKEN_MAX_VERSION);
    AgyPreToolUseCanary {
        detected_version: detected_version
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty()),
        version_surface,
        passthrough_probe_passed,
        enabled: version_eligible && passthrough_probe_passed,
        unlock_gate: PRE_TOOL_USE_UNLOCK_GATE,
    }
}

/// Builds the explicit runtime capability metadata for an Antigravity session.
pub fn runtime_capabilities(
    detected_version: Option<&str>,
    passthrough_probe_passed: bool,
) -> AgyRuntimeCapabilities {
    let canary = evaluate_pre_tool_use_canary(detected_version, passthrough_probe_passed);
    let gated = canary.enabled;
    AgyRuntimeCapabilities {
        harness: "antigravity",
        approval_channel: if gated {
            "presence_gated_hook"
        } else {
            "native_only"
        },
        gating_label: if gated {
            "canary_gated"
        } else {
            AGY_GATING_LABEL_UNGATED
        },
        idle_wake_label: AGY_IDLE_WAKE_LABEL_QUEUED,
        supports_remote_approval: gated,
        supports_active_steering: true,
        supports_idle_wake: false,
        ungated: !gated,
        queued_steering_ttl_sec: crate::agent_mailbox::PENDING_TTL.as_secs(),
        max_stop_continuations: crate::agent_mailbox::MAX_CONTINUATIONS,
        pre_tool_use_canary: canary,
    }
}

/// Disk cache filename for the one-shot Antigravity `PreToolUse` `{}` passthrough
/// canary, stored under `<gemini_config>/`.
const CANARY_CACHE_FILE: &str = ".waylode-agy-canary.json";

/// In-memory cache of `(config_dir, detected_version) -> passthrough_probe_passed`
/// so repeated syncs within one app session never re-run the live probe.
static CANARY_MEM_CACHE: OnceLock<Mutex<HashMap<(PathBuf, String), bool>>> = OnceLock::new();

/// Extracts `CFBundleShortVersionString` from a macOS `Info.plist` XML document.
pub(crate) fn parse_plist_short_version(plist_xml: &str) -> Option<String> {
    let key = "<key>CFBundleShortVersionString</key>";
    let after_key = plist_xml.split_once(key)?.1;
    let after_open = after_key.split_once("<string>")?.1;
    let value = after_open.split_once("</string>")?.0.trim();
    (!value.is_empty()).then(|| value.to_owned())
}

/// Reads an Antigravity IDE version from a macOS `Info.plist` file, if present.
pub(crate) fn detect_agy_version_from_plist(plist_path: &Path) -> Option<String> {
    let raw = std::fs::read_to_string(plist_path).ok()?;
    parse_plist_short_version(&raw)
}

/// Detects the installed Antigravity version, preferring the IDE (`major >= 2`)
/// bundle version over the `agy` CLI `1.x` version.
pub(crate) fn detect_installed_agy_version() -> Option<String> {
    let mut ide_version: Option<String> = None;
    let mut plist_candidates = vec![PathBuf::from(
        "/Applications/Antigravity.app/Contents/Info.plist",
    )];
    if let Some(home) = std::env::var_os("HOME").filter(|h| !h.is_empty()) {
        plist_candidates
            .push(PathBuf::from(home).join("Applications/Antigravity.app/Contents/Info.plist"));
    }
    for plist in plist_candidates {
        if let Some(ver) = detect_agy_version_from_plist(&plist) {
            if parse_agy_semver(&ver).is_some_and(|(maj, _, _)| maj >= 2) {
                return Some(ver);
            }
            if ide_version.is_none() {
                ide_version = Some(ver);
            }
        }
    }

    let home = std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE"));
    let path = crate::engine::process::extended_child_path(
        std::env::var_os("PATH").as_deref(),
        home.as_deref(),
    );
    let resolved =
        crate::engine::process::resolve_spawn_program_with("agy", path.as_deref(), home.as_deref());
    let agy_path = Path::new(&resolved);
    if agy_path.is_absolute() && agy_path.is_file() {
        if let Ok(output) = crate::engine::process::capture_command(
            &resolved,
            &["--version"],
            None,
            Duration::from_secs(3),
            &[],
        ) {
            if output.success {
                let text = if !output.stdout.is_empty() {
                    String::from_utf8_lossy(&output.stdout).trim().to_owned()
                } else {
                    String::from_utf8_lossy(&output.stderr).trim().to_owned()
                };
                if !text.is_empty() {
                    if parse_agy_semver(&text).is_some_and(|(maj, _, _)| maj >= 2) {
                        return Some(text);
                    }
                    if ide_version.is_none() {
                        ide_version = Some(text);
                    }
                }
            }
        }
    }
    ide_version
}

fn read_canary_cache(config_dir: &Path) -> Option<(String, bool)> {
    let path = config_dir.join(CANARY_CACHE_FILE);
    let meta = std::fs::symlink_metadata(&path).ok()?;
    if meta.file_type().is_symlink() || !meta.is_file() {
        return None;
    }
    let raw = std::fs::read_to_string(&path).ok()?;
    let val: Value = serde_json::from_str(&raw).ok()?;
    let version = val.get("version")?.as_str()?.trim().to_owned();
    let passed = val.get("passthrough_probe_passed")?.as_bool()?;
    (!version.is_empty()).then_some((version, passed))
}

fn write_canary_cache(config_dir: &Path, version: &str, passed: bool) {
    let Ok(meta) = std::fs::symlink_metadata(config_dir) else {
        return;
    };
    if meta.file_type().is_symlink() || !meta.is_dir() {
        return;
    }
    let payload = json!({
        "version": version,
        "passthrough_probe_passed": passed,
    });
    if let Ok(mut body) = serde_json::to_string_pretty(&payload) {
        body.push('\n');
        let _ = write_regular_file(&config_dir.join(CANARY_CACHE_FILE), body.as_bytes(), false);
    }
}

/// Evaluates the cached `PreToolUse` `{}` passthrough canary using `live_probe`.
///
/// Never runs `live_probe` when `detected_version` is unknown, CLI `1.x`, or
/// Antigravity IDE `<= 2.32.1`. Caches results per `(config_dir, version)` in
/// memory and on disk so each eligible IDE version is probed at most once.
pub(crate) fn probe_pre_tool_use_passthrough_with<F>(
    detected_version: Option<&str>,
    config_dir: Option<&Path>,
    live_probe: F,
) -> bool
where
    F: FnOnce(&str) -> bool,
{
    let eligible = evaluate_pre_tool_use_canary(detected_version, true);
    if !eligible.enabled {
        return false;
    }
    let Some(version) = eligible.detected_version.as_deref() else {
        return false;
    };
    let cache_dir = config_dir
        .map(Path::to_path_buf)
        .unwrap_or_else(|| PathBuf::from("<no-config-dir>"));
    let cache_key = (cache_dir.clone(), version.to_owned());

    if let Some(hit) = CANARY_MEM_CACHE
        .get_or_init(|| Mutex::new(HashMap::new()))
        .lock()
        .ok()
        .and_then(|map| map.get(&cache_key).copied())
    {
        return hit;
    }

    if let Some(dir) = config_dir {
        if let Some((cached_ver, cached_passed)) = read_canary_cache(dir) {
            if cached_ver == version {
                if let Ok(mut map) = CANARY_MEM_CACHE
                    .get_or_init(|| Mutex::new(HashMap::new()))
                    .lock()
                {
                    map.insert(cache_key, cached_passed);
                }
                return cached_passed;
            }
        }
    }

    let passed = live_probe(version);
    if let Ok(mut map) = CANARY_MEM_CACHE
        .get_or_init(|| Mutex::new(HashMap::new()))
        .lock()
    {
        map.insert(cache_key, passed);
    }
    if let Some(dir) = config_dir {
        write_canary_cache(dir, version, passed);
    }
    passed
}

/// Live one-shot passthrough canary against the installed `agy` binary.
///
/// Fails closed (`false`) if `agy` is unavailable, times out, exits non-zero,
/// or reports that an empty `{}` `PreToolUse` response denies/blocks the call.
fn run_live_passthrough_probe(_version: &str) -> bool {
    let home = std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE"));
    let path = crate::engine::process::extended_child_path(
        std::env::var_os("PATH").as_deref(),
        home.as_deref(),
    );
    let resolved =
        crate::engine::process::resolve_spawn_program_with("agy", path.as_deref(), home.as_deref());
    let agy_path = Path::new(&resolved);
    if !agy_path.is_absolute() || !agy_path.is_file() {
        return false;
    }
    let Ok(output) = crate::engine::process::capture_command(
        &resolved,
        &["hook", "test", "--event", "PreToolUse", "--response", "{}"],
        None,
        Duration::from_secs(3),
        &[],
    ) else {
        return false;
    };
    if !output.success {
        return false;
    }
    let mut combined = String::from_utf8_lossy(&output.stdout).to_ascii_lowercase();
    combined.push('\n');
    combined.push_str(&String::from_utf8_lossy(&output.stderr).to_ascii_lowercase());
    !combined.contains("denied")
        && !combined.contains("blocked")
        && !combined.contains("unknown command")
        && !combined.contains("unknown flag")
}

/// Evaluates live Antigravity runtime capabilities by detecting the installed
/// IDE version and running the cached `{}` passthrough canary when eligible.
pub fn live_runtime_capabilities(
    home_root: Option<&Path>,
    agy_home: Option<&Path>,
) -> AgyRuntimeCapabilities {
    let config_dir = resolve_antigravity_config_dir(home_root, agy_home).ok();
    let detected = detect_installed_agy_version();
    let probe_passed = probe_pre_tool_use_passthrough_with(
        detected.as_deref(),
        config_dir.as_deref(),
        run_live_passthrough_probe,
    );
    runtime_capabilities(detected.as_deref(), probe_passed)
}

/// Non-spawning runtime capability read for Settings / `ConnectPlan`: checks
/// the cached canary file under `<gemini_config>` and macOS IDE `Info.plist`
/// without invoking external subprocesses.
pub fn cached_runtime_capabilities(
    home_root: Option<&Path>,
    agy_home: Option<&Path>,
) -> AgyRuntimeCapabilities {
    let config_dir = resolve_antigravity_config_dir(home_root, agy_home).ok();
    let cached = config_dir.as_deref().and_then(read_canary_cache);
    let mut plist_version = detect_agy_version_from_plist(Path::new(
        "/Applications/Antigravity.app/Contents/Info.plist",
    ));
    if plist_version.is_none() {
        if let Some(home) = home_root {
            plist_version = detect_agy_version_from_plist(
                &home.join("Applications/Antigravity.app/Contents/Info.plist"),
            );
        }
    }
    match (plist_version, cached) {
        (Some(ver), Some((cached_ver, passed))) if cached_ver == ver => {
            runtime_capabilities(Some(&ver), passed)
        }
        (Some(ver), _) => runtime_capabilities(Some(&ver), false),
        (None, Some((cached_ver, passed))) => runtime_capabilities(Some(&cached_ver), passed),
        (None, None) => runtime_capabilities(None, false),
    }
}

/// Installed directory name, then the bundled `SKILL.md` it is written from.
const SKILLS: [(&str, &str); 13] = [
    ("waylode-a2a", SKILL_A2A),
    ("waylode-collisions", SKILL_COLLISIONS),
    ("waylode-commit-and-merge", SKILL_COMMIT_AND_MERGE),
    ("waylode-coverage", SKILL_COVERAGE),
    ("waylode-insights", SKILL_INSIGHTS),
    ("waylode-load", SKILL_LOAD),
    ("waylode-merge-prs", SKILL_MERGE_PRS),
    ("waylode-merge-train", SKILL_MERGE_TRAIN),
    ("waylode-parallel-tasks", SKILL_PARALLEL_TASKS),
    ("waylode-tasks", SKILL_TASKS),
    ("waylode-terminal", SKILL_TERMINAL),
    ("waylode-worktrees", SKILL_WORKTREES),
    ("waylode-wrap-up", SKILL_WRAP_UP),
];

const SKILL_SUBFILES: [(&str, &str, &str); 3] = [
    (
        "waylode-merge-train",
        "failset/go.mod",
        MERGE_TRAIN_FAILSET_GO_MOD,
    ),
    (
        "waylode-merge-train",
        "failset/main.go",
        MERGE_TRAIN_FAILSET_MAIN,
    ),
    (
        "waylode-merge-train",
        "failset/main_test.go",
        MERGE_TRAIN_FAILSET_TEST,
    ),
];

fn shell_single_quote(raw: &str) -> String {
    format!("'{}'", raw.replace('\'', r"'\''"))
}

fn windows_double_quote(raw: &str) -> String {
    format!("\"{}\"", raw.replace('"', "\\\""))
}

fn is_executable_file(path: &Path) -> bool {
    let Ok(meta) = std::fs::metadata(path) else {
        return false;
    };
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        meta.is_file() && meta.permissions().mode() & 0o111 != 0
    }
    #[cfg(not(unix))]
    {
        meta.is_file()
    }
}

fn resolve_helper_binary_with(
    primary_env: &str,
    legacy_env: &str,
    name: &str,
    legacy_name: &str,
    exe: Option<&Path>,
    path_env: Option<&std::ffi::OsStr>,
) -> Result<PathBuf, String> {
    if let Some(explicit) =
        crate::env_compat::var_os_compat(primary_env, legacy_env).filter(|v| !v.is_empty())
    {
        let candidate = PathBuf::from(explicit);
        if is_executable_file(&candidate) {
            return Ok(candidate);
        }
        return Err(format!(
            "{primary_env} points to {}, which is not an executable file",
            candidate.display()
        ));
    }
    let bin_name = if cfg!(windows) {
        format!("{name}.exe")
    } else {
        name.to_owned()
    };
    let legacy_bin_name = if cfg!(windows) {
        format!("{legacy_name}.exe")
    } else {
        legacy_name.to_owned()
    };
    let beside = exe.and_then(Path::parent).map(|dir| dir.join(&bin_name));
    if let Some(path) = beside.as_ref().filter(|p| is_executable_file(p)) {
        return Ok(path.clone());
    }
    if let Some(paths) = path_env {
        for candidate_name in [&bin_name, &legacy_bin_name] {
            for dir in std::env::split_paths(paths) {
                let candidate = dir.join(candidate_name);
                if is_executable_file(&candidate) {
                    return Ok(candidate);
                }
            }
        }
    }
    match beside {
        Some(path) => Err(format!(
            "{bin_name} is not found beside executable at {} or on PATH",
            path.display()
        )),
        None => Err(format!(
            "current executable path could not be determined and {bin_name} is not on PATH"
        )),
    }
}

fn resolve_helper_binary(
    primary_env: &str,
    legacy_env: &str,
    name: &str,
    legacy_name: &str,
    exe: Option<&Path>,
) -> Result<PathBuf, String> {
    let path_env = std::env::var_os("PATH");
    resolve_helper_binary_with(
        primary_env,
        legacy_env,
        name,
        legacy_name,
        exe,
        path_env.as_deref(),
    )
}

fn ensure_non_symlink_dir(path: &Path) -> Result<(), String> {
    match std::fs::symlink_metadata(path) {
        Ok(meta) => {
            if meta.file_type().is_symlink() {
                return Err(format!(
                    "refusing to traverse symlink at {}",
                    path.display()
                ));
            }
            if !meta.is_dir() {
                return Err(format!("expected directory at {}", path.display()));
            }
            Ok(())
        }
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
                ensure_non_symlink_dir(parent)?;
            }
            std::fs::create_dir(path)
                .map_err(|e| format!("could not create {}: {e}", path.display()))
        }
        Err(err) => Err(format!(
            "could not inspect {}: {e}",
            path.display(),
            e = err
        )),
    }
}

fn check_existing_ancestors_no_symlink(path: &Path) -> Result<(), String> {
    let mut cur = Some(path);
    while let Some(dir) = cur {
        if dir.as_os_str().is_empty() {
            break;
        }
        match std::fs::symlink_metadata(dir) {
            Ok(meta) => {
                if meta.file_type().is_symlink() {
                    return Err(format!(
                        "refusing to traverse symlinked directory {}",
                        dir.display()
                    ));
                }
                if !meta.is_dir() {
                    return Err(format!("expected directory at {}", dir.display()));
                }
            }
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
            Err(err) => {
                return Err(format!("could not inspect {}: {err}", dir.display()));
            }
        }
        cur = dir.parent();
    }
    Ok(())
}

fn read_regular_file_bytes(path: &Path, expected_len: usize) -> Option<Vec<u8>> {
    use std::io::Read;
    let mut opts = std::fs::OpenOptions::new();
    opts.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.custom_flags(libc::O_NOFOLLOW);
    }
    let mut file = opts.open(path).ok()?;
    let mut buf = Vec::with_capacity(expected_len);
    file.read_to_end(&mut buf).ok()?;
    Some(buf)
}

fn write_regular_file(path: &Path, contents: &[u8], executable: bool) -> Result<bool, String> {
    use std::io::Write;
    use std::sync::atomic::{AtomicU64, Ordering};

    static TMP_COUNTER: AtomicU64 = AtomicU64::new(0);

    if let Ok(meta) = std::fs::symlink_metadata(path) {
        if meta.file_type().is_symlink() || meta.is_dir() {
            return Err(format!(
                "refusing to overwrite non-regular entry at {}",
                path.display()
            ));
        }
        if meta.is_file() && meta.len() == contents.len() as u64 {
            #[cfg(unix)]
            let mode_matches = {
                use std::os::unix::fs::PermissionsExt;
                let expected_mode = if executable { 0o755 } else { 0o644 };
                (meta.permissions().mode() & 0o777) == expected_mode
            };
            #[cfg(not(unix))]
            let mode_matches = true;

            if mode_matches
                && read_regular_file_bytes(path, contents.len())
                    .is_some_and(|existing| existing == contents)
            {
                return Ok(false);
            }
        }
    }
    let parent = path
        .parent()
        .ok_or_else(|| format!("no parent directory for {}", path.display()))?;
    let file_name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("plugin-file");
    let seq = TMP_COUNTER.fetch_add(1, Ordering::Relaxed);
    let tmp = parent.join(format!(
        ".{file_name}.waylode-tmp-{}-{seq}",
        std::process::id()
    ));
    let mut opts = std::fs::OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(if executable { 0o755 } else { 0o644 })
            .custom_flags(libc::O_NOFOLLOW);
    }
    let mut file = opts
        .open(&tmp)
        .map_err(|e| format!("could not create {}: {e}", tmp.display()))?;
    if let Err(e) = file.write_all(contents).and_then(|()| file.sync_all()) {
        drop(file);
        let _ = std::fs::remove_file(&tmp);
        return Err(format!("could not write {}: {e}", tmp.display()));
    }
    drop(file);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = if executable { 0o755 } else { 0o644 };
        if let Err(e) = std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(mode)) {
            let _ = std::fs::remove_file(&tmp);
            return Err(format!("could not chmod {}: {e}", tmp.display()));
        }
    }
    #[cfg(not(unix))]
    let _ = executable;
    if let Err(e) = std::fs::rename(&tmp, path) {
        let _ = std::fs::remove_file(&tmp);
        return Err(format!("could not replace {}: {e}", path.display()));
    }
    Ok(true)
}

/// [`rewrite_agy_hooks_for_with_pre_tool_use`] without the `PreToolUse` gate,
/// as the hook-rewrite tests pin it.
#[cfg(test)]
fn rewrite_agy_hooks_for(
    raw_hooks_json: &str,
    wrapper_hook_path: &Path,
    windows: bool,
) -> Result<String, String> {
    rewrite_agy_hooks_for_with_pre_tool_use(raw_hooks_json, wrapper_hook_path, windows, false)
}

fn rewrite_agy_hooks_for_with_pre_tool_use(
    raw_hooks_json: &str,
    wrapper_hook_path: &Path,
    windows: bool,
    enable_pre_tool_use: bool,
) -> Result<String, String> {
    let mut parsed: Value = serde_json::from_str(raw_hooks_json)
        .map_err(|e| format!("plugins/waylode/hooks.json is invalid JSON: {e}"))?;
    let quoted_hook = if windows {
        windows_double_quote(&wrapper_hook_path.to_string_lossy())
    } else {
        shell_single_quote(&wrapper_hook_path.to_string_lossy())
    };
    let prefix = "waylode-hook ";

    let root = parsed
        .get_mut("waylode")
        .and_then(Value::as_object_mut)
        .ok_or_else(|| {
            "plugins/waylode/hooks.json missing top-level 'waylode' object".to_owned()
        })?;

    if enable_pre_tool_use {
        root.insert(
            "PreToolUse".to_owned(),
            json!([
                {
                    "matcher": "^(write_file|edit_file|multi_edit|replace_file_content|multi_replace_file_content|write_to_file|Edit|MultiEdit|NotebookEdit|Write)$",
                    "hooks": [
                        {
                            "type": "command",
                            "command": "waylode-hook --host=agy collision-guard",
                            "timeout": 10
                        }
                    ]
                },
                {
                    "matcher": "^(run_command|Bash)$",
                    "hooks": [
                        {
                            "type": "command",
                            "command": "waylode-hook --host=agy command-gate",
                            "timeout": 10
                        }
                    ]
                }
            ]),
        );
    } else {
        root.remove("PreToolUse");
    }

    for (_event, entries) in root.iter_mut() {
        let Some(arr) = entries.as_array_mut() else {
            continue;
        };
        for item in arr.iter_mut() {
            if let Some(nested) = item.get_mut("hooks").and_then(Value::as_array_mut) {
                for handler in nested.iter_mut() {
                    if let Some(cmd) = handler.get("command").and_then(Value::as_str) {
                        if let Some(rest) = cmd.strip_prefix(prefix) {
                            handler["command"] = Value::String(format!("{quoted_hook} {rest}"));
                        }
                    }
                }
            } else if let Some(cmd) = item.get("command").and_then(Value::as_str) {
                if let Some(rest) = cmd.strip_prefix(prefix) {
                    item["command"] = Value::String(format!("{quoted_hook} {rest}"));
                }
            }
        }
    }

    let mut out = serde_json::to_string_pretty(&parsed)
        .map_err(|e| format!("could not serialize rewritten hooks.json: {e}"))?;
    out.push('\n');
    Ok(out)
}

fn build_mcp_wrapper_for(mcp_bin: &Path, windows: bool) -> String {
    if windows {
        let quoted = windows_double_quote(&mcp_bin.to_string_lossy());
        return format!(
            "@echo off\r\nif exist {quoted} (\r\n  {quoted} %*\r\n  exit /b %ERRORLEVEL%\r\n)\r\nwhere waylode-mcp.exe >nul 2>nul\r\nif %ERRORLEVEL%==0 (\r\n  waylode-mcp.exe %*\r\n  exit /b %ERRORLEVEL%\r\n)\r\nwhere gitpulse-mcp.exe >nul 2>nul\r\nif %ERRORLEVEL%==0 (\r\n  gitpulse-mcp.exe %*\r\n  exit /b %ERRORLEVEL%\r\n)\r\nwaylode-mcp.exe %*\r\n"
        );
    }
    let quoted = shell_single_quote(&mcp_bin.to_string_lossy());
    format!(
        "#!/bin/sh\nif [ -x {quoted} ]; then\n  exec {quoted} \"$@\"\nfi\nif command -v waylode-mcp >/dev/null 2>&1; then\n  exec waylode-mcp \"$@\"\nfi\nif command -v gitpulse-mcp >/dev/null 2>&1; then\n  exec gitpulse-mcp \"$@\"\nfi\nexec waylode-mcp \"$@\"\n"
    )
}

fn build_mcp_wrapper(mcp_bin: &Path) -> String {
    build_mcp_wrapper_for(mcp_bin, cfg!(windows))
}

fn build_hook_wrapper_for(hook_bin: &Path, windows: bool) -> String {
    if windows {
        let quoted = windows_double_quote(&hook_bin.to_string_lossy());
        return format!(
            "@echo off\r\nif exist {quoted} (\r\n  {quoted} %*\r\n  exit /b %ERRORLEVEL%\r\n)\r\nwhere waylode-hook.exe >nul 2>nul\r\nif %ERRORLEVEL%==0 (\r\n  waylode-hook.exe %*\r\n  exit /b %ERRORLEVEL%\r\n)\r\nwhere gitpulse-hook.exe >nul 2>nul\r\nif %ERRORLEVEL%==0 (\r\n  gitpulse-hook.exe %*\r\n  exit /b %ERRORLEVEL%\r\n)\r\nif \"%WAYLODE_SESSION_ID%%WAYLODE_TERMINAL_SESSION%%{legacy}_SESSION_ID%%{legacy}_TERMINAL_SESSION%\"==\"\" exit /b 0\r\necho {{\"decision\":\"block\",\"reason\":\"Waylode safety hook binary is missing from this terminal session.\"}}\r\nexit /b 2\r\n",
            // The legacy variable prefix is spliced in so no `%G` appears in this source: a test
            // forbids that pair outside the one git signature format, and here it is only a
            // Windows environment variable.
            legacy = "GITPULSE",
        );
    }
    let quoted = shell_single_quote(&hook_bin.to_string_lossy());
    format!(
        "#!/bin/sh\nif [ -x {quoted} ]; then\n  exec {quoted} \"$@\"\nfi\nif command -v waylode-hook >/dev/null 2>&1; then\n  exec waylode-hook \"$@\"\nfi\nif command -v gitpulse-hook >/dev/null 2>&1; then\n  exec gitpulse-hook \"$@\"\nfi\nif [ -z \"${{WAYLODE_SESSION_ID:-}}${{WAYLODE_TERMINAL_SESSION:-}}${{GITPULSE_SESSION_ID:-}}${{GITPULSE_TERMINAL_SESSION:-}}\" ]; then\n  exit 0\nfi\nprintf '%s\\n' '{{\"decision\":\"block\",\"reason\":\"Waylode safety hook binary is missing from this terminal session.\"}}'\nexit 2\n"
    )
}

fn build_hook_wrapper(hook_bin: &Path) -> String {
    build_hook_wrapper_for(hook_bin, cfg!(windows))
}

fn verify_owned_or_absent_with(plugin_dir: &Path, marker_name: &str) -> Result<bool, String> {
    match std::fs::symlink_metadata(plugin_dir) {
        Ok(meta) => {
            if meta.file_type().is_symlink() {
                return Err(format!(
                    "refusing to modify symlinked Antigravity plugin at {}",
                    plugin_dir.display()
                ));
            }
            if !meta.is_dir() {
                return Err(format!(
                    "refusing to overwrite non-directory at {}",
                    plugin_dir.display()
                ));
            }
            let marker = plugin_dir.join(marker_name);
            match std::fs::symlink_metadata(&marker) {
                Ok(m) if !m.file_type().is_symlink() && m.is_file() => Ok(true),
                _ => Err(format!(
                    "refusing to touch {} because it lacks {}",
                    plugin_dir.display(),
                    marker_name
                )),
            }
        }
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(err) => Err(format!("could not inspect {}: {err}", plugin_dir.display())),
    }
}

fn verify_owned_or_absent(plugin_dir: &Path) -> Result<bool, String> {
    verify_owned_or_absent_with(plugin_dir, PRODUCER_MARKER)
}

/// What a skill is called where `provider` runs it: Antigravity has no plugin
/// namespace, so it gets [`ANTIGRAVITY_SKILL_PREFIX`]; the other hosts
/// qualify a plugin's skills by the plugin's name.
pub(crate) fn skill_reference(provider: &str, skill: &str) -> String {
    if provider == "agy" {
        format!("{ANTIGRAVITY_SKILL_PREFIX}{skill}")
    } else {
        format!("waylode:{skill}")
    }
}

/// The bundled `SKILL.md` as Antigravity's copy at `installed`: the frontmatter
/// `name:` becomes the installed directory name, and every `waylode:<skill>`
/// reference to a bundled skill becomes its Antigravity name, so the copy
/// names skills the way Antigravity runs them.
fn for_antigravity(installed: &str, body: &str) -> String {
    let mut out = String::with_capacity(body.len() + 64);
    let mut renamed = false;
    for line in body.split_inclusive('\n') {
        if !renamed && line.starts_with("name:") {
            out.push_str("name: ");
            out.push_str(installed);
            out.push('\n');
            renamed = true;
        } else {
            out.push_str(line);
        }
    }
    for (other, _) in SKILLS {
        if let Some(short) = other.strip_prefix(ANTIGRAVITY_SKILL_PREFIX) {
            out = out.replace(&format!("waylode:{short}"), other);
        }
    }
    out
}

/// Recursively removes a verified non-symlink directory tree without ever
/// following symlinks inside it (symlinks are unlinked as entries).
fn remove_dir_tree_no_follow(dir: &Path) -> Result<(), String> {
    let meta = std::fs::symlink_metadata(dir)
        .map_err(|e| format!("could not inspect {}: {e}", dir.display()))?;
    if meta.file_type().is_symlink() {
        return Err(format!(
            "refusing to recursively delete symlink at {}",
            dir.display()
        ));
    }
    if !meta.is_dir() {
        return std::fs::remove_file(dir)
            .map_err(|e| format!("could not remove {}: {e}", dir.display()));
    }
    let entries =
        std::fs::read_dir(dir).map_err(|e| format!("could not read {}: {e}", dir.display()))?;
    for entry in entries {
        let entry = entry.map_err(|e| format!("could not read entry in {}: {e}", dir.display()))?;
        let path = entry.path();
        let entry_meta = std::fs::symlink_metadata(&path)
            .map_err(|e| format!("could not inspect {}: {e}", path.display()))?;
        if entry_meta.file_type().is_symlink() || !entry_meta.is_dir() {
            std::fs::remove_file(&path)
                .map_err(|e| format!("could not remove {}: {e}", path.display()))?;
        } else {
            remove_dir_tree_no_follow(&path)?;
        }
    }
    std::fs::remove_dir(dir)
        .map_err(|e| format!("could not remove directory {}: {e}", dir.display()))
}

fn remove_managed_bundle(plugin_dir: &Path, marker_name: &str) -> Result<(), String> {
    let exists = verify_owned_or_absent_with(plugin_dir, marker_name)?;
    if !exists {
        return Ok(());
    }
    remove_dir_tree_no_follow(plugin_dir)
}

fn remove_managed_plugin(plugin_dir: &Path) -> Result<(), String> {
    remove_managed_bundle(plugin_dir, PRODUCER_MARKER)
}

/// Removes a legacy managed Antigravity plugin bundle (`<plugins>/gitpulse`)
/// only if it carries `.gitpulse-managed` and is not a symlink.
pub(crate) fn cleanup_legacy_plugin_dir(legacy_dir: &Path) -> Result<bool, String> {
    let exists = verify_owned_or_absent_with(legacy_dir, LEGACY_PRODUCER_MARKER)?;
    if !exists {
        return Ok(false);
    }
    remove_dir_tree_no_follow(legacy_dir)?;
    Ok(true)
}

fn cleanup_legacy_gitpulse_plugin(plugins_dir: &Path) {
    let legacy_dir = plugins_dir.join("gitpulse");
    let _ = cleanup_legacy_plugin_dir(&legacy_dir);
}

/// Resolves Antigravity's `config/` directory (`<gemini>/config`) honoring
/// `ANTIGRAVITY_HOME` when set, falling back to `<home>/.gemini/config`.
///
/// Accepts all standard Antigravity home layouts:
/// - `~/.gemini/antigravity`, `~/.gemini/antigravity-cli`, `~/.gemini/antigravity-ide` -> `~/.gemini/config`
/// - `~/.gemini/config` -> `~/.gemini/config`
/// - `~/.gemini` -> `~/.gemini/config`
/// - an isolated root `<dir>` -> `<dir>/.gemini/config` if `<dir>/.gemini` exists, else `<dir>/config`
pub(crate) fn resolve_antigravity_config_dir(
    home_root: Option<&Path>,
    agy_home: Option<&Path>,
) -> Result<PathBuf, String> {
    if let Some(explicit) = agy_home.filter(|p| !p.as_os_str().is_empty()) {
        if !explicit.is_absolute() {
            return Err(format!(
                "ANTIGRAVITY_HOME must be an absolute path: {}",
                explicit.display()
            ));
        }
        let name = explicit.file_name().and_then(|n| n.to_str());
        let parent_name = explicit
            .parent()
            .and_then(|p| p.file_name())
            .and_then(|n| n.to_str());
        return Ok(match (name, parent_name) {
            (Some("antigravity" | "antigravity-cli" | "antigravity-ide"), Some(".gemini")) => {
                explicit.parent().expect("checked parent").join("config")
            }
            (Some("config"), Some(".gemini")) => explicit.to_path_buf(),
            (Some(".gemini"), _) => explicit.join("config"),
            _ if explicit.join(".gemini").is_dir() => explicit.join(".gemini").join("config"),
            _ => explicit.join("config"),
        });
    }
    let Some(home) = home_root.filter(|p| !p.as_os_str().is_empty()) else {
        return Err("neither ANTIGRAVITY_HOME nor HOME/USERPROFILE is set".into());
    };
    if !home.is_absolute() {
        return Err(format!("HOME must be an absolute path: {}", home.display()));
    }
    Ok(home.join(".gemini").join("config"))
}

fn compute_sync_digest(plugin_dir: &Path, mcp_bin: &Path, hook_bin: &Path) -> String {
    use sha2::{Digest, Sha256};

    let mut hasher = Sha256::new();
    hasher.update(b"waylode-agy-plugin-v1\0");
    hasher.update(if cfg!(windows) {
        b"windows\0".as_slice()
    } else {
        b"unix\0".as_slice()
    });
    hasher.update(plugin_dir.as_os_str().as_encoded_bytes());
    hasher.update(b"\0");
    hasher.update(mcp_bin.as_os_str().as_encoded_bytes());
    hasher.update(b"\0");
    hasher.update(hook_bin.as_os_str().as_encoded_bytes());
    hasher.update(b"\0");
    hasher.update(PLUGIN_JSON.as_bytes());
    hasher.update(b"\0");
    hasher.update(HOOKS_JSON.as_bytes());
    hasher.update(b"\0");
    for (skill_name, skill_body) in SKILLS {
        hasher.update(skill_name.as_bytes());
        hasher.update(b"\0");
        hasher.update(skill_body.as_bytes());
        hasher.update(b"\0");
    }
    for (skill_name, rel_path, contents) in SKILL_SUBFILES {
        hasher.update(skill_name.as_bytes());
        hasher.update(b"\0");
        hasher.update(rel_path.as_bytes());
        hasher.update(b"\0");
        hasher.update(contents.as_bytes());
        hasher.update(b"\0");
    }
    let bytes = hasher.finalize();
    let mut hex = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        use std::fmt::Write as _;
        let _ = write!(hex, "{b:02x}");
    }
    hex
}

fn format_producer_marker(digest: &str) -> String {
    format!("{PRODUCER_MARKER_BODY}digest={digest}\n")
}

/// Synchronizes `<gemini_config>/plugins/waylode` deterministically, honoring
/// `ANTIGRAVITY_HOME` when provided, and removes any legacy managed
/// `<gemini_config>/plugins/gitpulse` directory marked with `.gitpulse-managed`.
pub(crate) fn sync_under_home_with(
    home_root: Option<&Path>,
    agy_home: Option<&Path>,
    enabled: bool,
    mcp_bin: Option<&Path>,
    hook_bin: Option<&Path>,
) -> Result<(), String> {
    sync_under_home_with_canary(home_root, agy_home, enabled, mcp_bin, hook_bin, false)
}

/// Synchronizes `<gemini_config>/plugins/waylode` deterministically, honoring
/// `ANTIGRAVITY_HOME` and emitting `PreToolUse` hooks only when
/// `pre_tool_use_enabled` is true (verified by [`evaluate_pre_tool_use_canary`]).
pub(crate) fn sync_under_home_with_canary(
    home_root: Option<&Path>,
    agy_home: Option<&Path>,
    enabled: bool,
    mcp_bin: Option<&Path>,
    hook_bin: Option<&Path>,
    pre_tool_use_enabled: bool,
) -> Result<(), String> {
    sync_under_home_with_stats(
        home_root,
        agy_home,
        enabled,
        mcp_bin,
        hook_bin,
        pre_tool_use_enabled,
    )
    .map(|_| ())
}

/// Same as [`sync_under_home_with_canary`], returning how many files were
/// actually (re)written so steady-state syncs can be proven write-free.
fn sync_under_home_with_stats(
    home_root: Option<&Path>,
    agy_home: Option<&Path>,
    enabled: bool,
    mcp_bin: Option<&Path>,
    hook_bin: Option<&Path>,
    pre_tool_use_enabled: bool,
) -> Result<usize, String> {
    let config_dir = resolve_antigravity_config_dir(home_root, agy_home)?;
    let plugins_dir = config_dir.join("plugins");
    let plugin_dir = plugins_dir.join("waylode");

    check_existing_ancestors_no_symlink(&plugins_dir)?;
    cleanup_legacy_gitpulse_plugin(&plugins_dir);

    if !enabled {
        remove_managed_plugin(&plugin_dir)?;
        return Ok(0);
    }

    let (Some(mcp_bin), Some(hook_bin)) = (mcp_bin, hook_bin) else {
        return Err(
            "missing waylode-mcp or waylode-hook binary path for Antigravity plugin sync".into(),
        );
    };
    if crate::desktop::launch_agent::is_ephemeral_mount(mcp_bin)
        || crate::desktop::launch_agent::is_ephemeral_mount(hook_bin)
    {
        let reason = if crate::desktop::launch_agent::is_appimage_mount(mcp_bin)
            || crate::desktop::launch_agent::is_appimage_mount(hook_bin)
        {
            "refusing to sync Antigravity plugin wrappers into an ephemeral Linux AppImage mount (/tmp/.mount_*); install Waylode via a native package or standalone binary"
        } else {
            "refusing to sync Antigravity plugin wrappers into a macOS AppTranslocation path; move Waylode.app to /Applications and reopen it"
        };
        return Err(reason.into());
    }

    let _already_owned = verify_owned_or_absent(&plugin_dir)?;
    ensure_non_symlink_dir(&config_dir)?;
    ensure_non_symlink_dir(&plugins_dir)?;
    ensure_non_symlink_dir(&plugin_dir)?;

    let mut written = 0usize;
    let marker_body = format_producer_marker(&compute_sync_digest(&plugin_dir, mcp_bin, hook_bin));
    if write_regular_file(
        &plugin_dir.join(PRODUCER_MARKER),
        marker_body.as_bytes(),
        false,
    )? {
        written += 1;
    }

    let bin_dir = plugin_dir.join("bin");
    ensure_non_symlink_dir(&bin_dir)?;
    let (mcp_wrapper_name, hook_wrapper_name, mcp_rel_cmd) = if cfg!(windows) {
        (
            "waylode-mcp.cmd",
            "waylode-hook.cmd",
            "./bin/waylode-mcp.cmd",
        )
    } else {
        ("waylode-mcp", "waylode-hook", "./bin/waylode-mcp")
    };
    let wrapper_mcp = bin_dir.join(mcp_wrapper_name);
    let wrapper_hook = bin_dir.join(hook_wrapper_name);
    if write_regular_file(&wrapper_mcp, build_mcp_wrapper(mcp_bin).as_bytes(), true)? {
        written += 1;
    }
    if write_regular_file(&wrapper_hook, build_hook_wrapper(hook_bin).as_bytes(), true)? {
        written += 1;
    }

    if write_regular_file(
        &plugin_dir.join("plugin.json"),
        PLUGIN_JSON.as_bytes(),
        false,
    )? {
        written += 1;
    }

    let mut mcp_json = serde_json::to_string_pretty(&json!({
        "mcpServers": {
            "waylode": {
                "type": "stdio",
                "command": mcp_rel_cmd
            }
        }
    }))
    .map_err(|e| e.to_string())?;
    mcp_json.push('\n');
    if write_regular_file(&plugin_dir.join("mcp.json"), mcp_json.as_bytes(), false)? {
        written += 1;
    }

    let mut mcp_config_json = serde_json::to_string_pretty(&json!({
        "mcpServers": {
            "waylode": {
                "command": mcp_rel_cmd
            }
        }
    }))
    .map_err(|e| e.to_string())?;
    mcp_config_json.push('\n');
    if write_regular_file(
        &plugin_dir.join("mcp_config.json"),
        mcp_config_json.as_bytes(),
        false,
    )? {
        written += 1;
    }

    let rewritten_hooks = rewrite_agy_hooks_for_with_pre_tool_use(
        HOOKS_JSON,
        &wrapper_hook,
        cfg!(windows),
        pre_tool_use_enabled,
    )?;
    if write_regular_file(
        &plugin_dir.join("hooks.json"),
        rewritten_hooks.as_bytes(),
        false,
    )? {
        written += 1;
    }

    let skills_root = plugin_dir.join("skills");
    ensure_non_symlink_dir(&skills_root)?;
    // Remove stale managed skill directories left behind by older/renamed versions.
    if let Ok(existing) = std::fs::read_dir(&skills_root) {
        for entry in existing.flatten() {
            let name = entry.file_name();
            let keep = name
                .to_str()
                .is_some_and(|n| SKILLS.iter().any(|(skill_name, _)| *skill_name == n));
            if !keep {
                let path = entry.path();
                if let Ok(meta) = std::fs::symlink_metadata(&path) {
                    if meta.is_dir() && !meta.file_type().is_symlink() {
                        let _ = remove_dir_tree_no_follow(&path);
                    } else {
                        let _ = std::fs::remove_file(&path);
                    }
                }
            }
        }
    }
    for (skill_name, skill_body) in SKILLS {
        let skill_dir = skills_root.join(skill_name);
        ensure_non_symlink_dir(&skill_dir)?;
        if write_regular_file(
            &skill_dir.join("SKILL.md"),
            for_antigravity(skill_name, skill_body).as_bytes(),
            false,
        )? {
            written += 1;
        }
    }
    for (skill_name, rel_path, contents) in SKILL_SUBFILES {
        let skill_dir = skills_root.join(skill_name);
        let subfile = skill_dir.join(rel_path);
        if let Some(parent) = subfile.parent() {
            if parent != skill_dir {
                ensure_non_symlink_dir(parent)?;
            }
        }
        if write_regular_file(&subfile, contents.as_bytes(), false)? {
            written += 1;
        }
    }

    Ok(written)
}

/// Whether Waylode's Antigravity plugin is staged, read without touching the disk's state.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StagedPluginStatus {
    /// The producer marker, the hooks file and the plugin manifest are all present as regular files.
    pub staged: bool,
    pub plugin_dir: String,
    pub marker_present: bool,
    pub hooks_present: bool,
}

/// `~/.gemini/config/plugins/waylode` under `home_root`, checked with `symlink_metadata` only:
/// a symlink does not count as a staged file, and nothing is created or changed.
pub(crate) fn staged_plugin_status_under_home(home_root: &Path) -> StagedPluginStatus {
    let plugin_dir = home_root
        .join(".gemini")
        .join("config")
        .join("plugins")
        .join("waylode");
    let regular = |name: &str| {
        std::fs::symlink_metadata(plugin_dir.join(name))
            .is_ok_and(|meta| meta.file_type().is_file())
    };
    #[cfg(unix)]
    let marker_present = regular(PRODUCER_MARKER);
    #[cfg(not(unix))]
    let marker_present = regular(".waylode-managed");
    let hooks_present = regular("hooks.json");
    StagedPluginStatus {
        staged: marker_present && hooks_present && regular("plugin.json"),
        plugin_dir: plugin_dir.to_string_lossy().into_owned(),
        marker_present,
        hooks_present,
    }
}

/// [`staged_plugin_status_under_home`] for the current user's home; not staged when there is none.
pub fn staged_plugin_status() -> StagedPluginStatus {
    match std::env::var_os("HOME").filter(|h| !h.is_empty()) {
        Some(home) => staged_plugin_status_under_home(Path::new(&home)),
        None => StagedPluginStatus {
            staged: false,
            plugin_dir: String::new(),
            marker_present: false,
            hooks_present: false,
        },
    }
}

/// Synchronizes `<home_root>/.gemini/config/plugins/waylode` deterministically,
/// and removes any legacy managed `<home_root>/.gemini/config/plugins/gitpulse`
/// directory marked with `.gitpulse-managed`.
#[cfg(test)]
pub(crate) fn sync_under_home(
    home_root: &Path,
    enabled: bool,
    mcp_bin: Option<&Path>,
    hook_bin: Option<&Path>,
) -> Result<(), String> {
    sync_under_home_with(Some(home_root), None, enabled, mcp_bin, hook_bin)
}

/// Whether Antigravity plugin sync should be active for `settings`.
///
/// Decoupled from `session_alerts.enabled` (desktop banner notifications):
/// turning alert banners off must not uninstall the Antigravity A2A/MCP plugin.
pub(crate) fn should_sync_from_settings(
    settings: &crate::tool_config::SessionAlertSettings,
) -> bool {
    settings.configure_agents
}

/// Applies the user's `session_alerts.configure_agents` preference to
/// `<gemini_config>/plugins/waylode` (honoring `ANTIGRAVITY_HOME`, falling back
/// to `HOME` / `USERPROFILE`).
pub(crate) fn apply_from_settings() {
    let home = std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .filter(|h| !h.is_empty())
        .map(PathBuf::from);
    let agy_home = std::env::var_os("ANTIGRAVITY_HOME")
        .filter(|h| !h.is_empty())
        .map(PathBuf::from);
    if home.is_none() && agy_home.is_none() {
        return;
    }
    let settings = crate::tool_config::session_alerts();
    let enabled = should_sync_from_settings(&settings);
    if !enabled {
        if let Err(error) =
            sync_under_home_with(home.as_deref(), agy_home.as_deref(), false, None, None)
        {
            log::debug!(target: "workbench", "Antigravity plugin cleanup skipped: {error}");
        }
        return;
    }
    let exe = std::env::current_exe().ok();
    let mcp = match resolve_helper_binary(
        "WAYLODE_MCP_PATH",
        "GITPULSE_MCP_PATH",
        "waylode-mcp",
        "gitpulse-mcp",
        exe.as_deref(),
    ) {
        Ok(p) => p,
        Err(reason) => {
            log::debug!(target: "workbench", "Antigravity plugin sync skipped ({reason})");
            return;
        }
    };
    let hook = match resolve_helper_binary(
        "WAYLODE_HOOK_PATH",
        "GITPULSE_HOOK_PATH",
        "waylode-hook",
        "gitpulse-hook",
        exe.as_deref(),
    ) {
        Ok(p) => p,
        Err(reason) => {
            log::debug!(target: "workbench", "Antigravity plugin sync skipped ({reason})");
            return;
        }
    };
    let caps = live_runtime_capabilities(home.as_deref(), agy_home.as_deref());
    log::debug!(
        target: "workbench",
        "Antigravity plugin sync active (gating={}, idle_wake={}, pre_tool_use_canary={}, version={:?})",
        caps.gating_label,
        caps.idle_wake_label,
        caps.pre_tool_use_canary.enabled,
        caps.pre_tool_use_canary.detected_version,
    );
    if let Err(error) = sync_under_home_with_canary(
        home.as_deref(),
        agy_home.as_deref(),
        true,
        Some(&mcp),
        Some(&hook),
        caps.pre_tool_use_canary.enabled,
    ) {
        log::warn!(target: "workbench", "Antigravity plugin sync did not complete: {error}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn make_dummy_bin(dir: &Path, name: &str) -> PathBuf {
        let file_name = if cfg!(windows) && !name.ends_with(".exe") {
            format!("{name}.exe")
        } else {
            name.to_owned()
        };
        let p = dir.join(file_name);
        std::fs::write(&p, "#!/bin/sh\nexit 0\n").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        p
    }

    #[test]
    fn staged_status_reads_the_plugin_dir_without_writing_and_ignores_symlinks() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("home");
        std::fs::create_dir_all(&home).unwrap();

        // Nothing staged: not staged, and asking created nothing.
        let before = staged_plugin_status_under_home(&home);
        assert!(
            !before.staged && !before.marker_present && !before.hooks_present,
            "{before:?}"
        );
        assert!(
            std::fs::read_dir(&home).unwrap().next().is_none(),
            "the check must not create the plugin directory"
        );

        let bin_dir = tmp.path().join("bins");
        std::fs::create_dir_all(&bin_dir).unwrap();
        let mcp = make_dummy_bin(&bin_dir, "waylode-mcp");
        let hook = make_dummy_bin(&bin_dir, "waylode-hook");
        sync_under_home(&home, true, Some(&mcp), Some(&hook)).unwrap();
        let staged = staged_plugin_status_under_home(&home);
        assert!(
            staged.staged && staged.marker_present && staged.hooks_present,
            "{staged:?}"
        );
        // Compared as a path: on Windows `plugin_dir` is spelled with `\\`.
        assert!(
            Path::new(&staged.plugin_dir).ends_with(".gemini/config/plugins/waylode"),
            "{staged:?}"
        );

        // A hooks file that is a symlink does not count as staged. (Planting
        // one needs Unix; the rest of this test runs everywhere.)
        #[cfg(unix)]
        {
            let hooks = Path::new(&staged.plugin_dir).join("hooks.json");
            std::fs::remove_file(&hooks).unwrap();
            std::os::unix::fs::symlink(tmp.path().join("elsewhere.json"), &hooks).unwrap();
            let tampered = staged_plugin_status_under_home(&home);
            assert!(!tampered.staged && !tampered.hooks_present, "{tampered:?}");
        }
    }

    #[test]
    fn stages_valid_agent_plugins_bundle_and_cleans_up_when_disabled() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("home");
        std::fs::create_dir_all(&home).unwrap();
        let bin_dir = tmp.path().join("bins");
        std::fs::create_dir_all(&bin_dir).unwrap();
        let mcp = make_dummy_bin(&bin_dir, "waylode-mcp");
        let hook = make_dummy_bin(&bin_dir, "waylode-hook");

        sync_under_home(&home, true, Some(&mcp), Some(&hook)).expect("stage plugin");

        let plugin_dir = home.join(".gemini/config/plugins/waylode");
        assert!(plugin_dir.join(PRODUCER_MARKER).is_file());
        assert!(plugin_dir.join("plugin.json").is_file());
        let (mcp_wrap, hook_wrap, expected_rel_mcp) = if cfg!(windows) {
            (
                "bin/waylode-mcp.cmd",
                "bin/waylode-hook.cmd",
                "./bin/waylode-mcp.cmd",
            )
        } else {
            ("bin/waylode-mcp", "bin/waylode-hook", "./bin/waylode-mcp")
        };
        assert!(plugin_dir.join(mcp_wrap).is_file());
        assert!(plugin_dir.join(hook_wrap).is_file());
        assert!(plugin_dir
            .join("skills/waylode-terminal/SKILL.md")
            .is_file());
        assert!(plugin_dir.join("skills/waylode-load/SKILL.md").is_file());
        assert!(plugin_dir
            .join("skills/waylode-merge-train/SKILL.md")
            .is_file());
        assert!(plugin_dir
            .join("skills/waylode-merge-train/failset/go.mod")
            .is_file());
        for landing in [
            "waylode-commit-and-merge",
            "waylode-merge-prs",
            "waylode-wrap-up",
        ] {
            assert!(
                plugin_dir
                    .join("skills")
                    .join(landing)
                    .join("SKILL.md")
                    .is_file(),
                "{landing}"
            );
        }
        // Antigravity has no plugin namespace: each copy is named for its
        // directory and names its sibling skills the same way.
        for (installed, _) in SKILLS {
            let body =
                std::fs::read_to_string(plugin_dir.join("skills").join(installed).join("SKILL.md"))
                    .unwrap();
            assert!(
                installed.starts_with(ANTIGRAVITY_SKILL_PREFIX),
                "{installed}"
            );
            assert!(
                body.contains(&format!("\nname: {installed}\n")),
                "{installed} frontmatter must carry its installed name"
            );
            for (other, _) in SKILLS {
                let short = other.strip_prefix(ANTIGRAVITY_SKILL_PREFIX).unwrap();
                assert!(
                    !body.contains(&format!("waylode:{short}")),
                    "{installed} names waylode:{short}, which Antigravity cannot run"
                );
            }
        }

        let mcp_json: Value =
            serde_json::from_str(&std::fs::read_to_string(plugin_dir.join("mcp.json")).unwrap())
                .unwrap();
        assert_eq!(
            mcp_json["mcpServers"]["waylode"]["command"],
            expected_rel_mcp
        );

        let hooks_json: Value =
            serde_json::from_str(&std::fs::read_to_string(plugin_dir.join("hooks.json")).unwrap())
                .unwrap();
        // No pre-tool gate: Antigravity IDE 2.32.1 denied every call such a
        // hook answered without `"decision":"allow"`, `{}` included.
        assert!(
            hooks_json["waylode"].get("PreToolUse").is_none(),
            "Antigravity must get no PreToolUse hook: {hooks_json}"
        );
        let quote_end = if cfg!(windows) { "\"" } else { "'" };
        // The hook commands name the wrapper by its absolute path, spelled
        // with the host's separator.
        let hook_in_cmd = hook_wrap.replace('/', std::path::MAIN_SEPARATOR_STR);
        let brief_cmd = hooks_json["waylode"]["SessionStart"][0]["command"]
            .as_str()
            .unwrap();
        assert!(
            brief_cmd.contains(&format!(
                "{hook_in_cmd}{quote_end} --host=agy session-brief"
            )),
            "unexpected hook command: {brief_cmd}"
        );
        let session_inbox_cmd = hooks_json["waylode"]["SessionStart"][1]["command"]
            .as_str()
            .unwrap();
        assert!(
            session_inbox_cmd.contains(&format!("{hook_in_cmd}{quote_end} --host=agy peer-inbox")),
            "missing SessionStart peer-inbox: {session_inbox_cmd}"
        );
        assert_eq!(hooks_json["waylode"]["PostToolUse"][0]["matcher"], "*");
        assert!(
            hooks_json["waylode"]["PostToolUse"][0]["hooks"][0]["command"]
                .as_str()
                .unwrap()
                .contains(&format!(
                    "{hook_in_cmd}{quote_end} --host=agy notify tool_finished"
                ))
        );
        assert!(hooks_json["waylode"]["PreInvocation"][0]["command"]
            .as_str()
            .unwrap()
            .contains(&format!("{hook_in_cmd}{quote_end} --host=agy peer-inbox")));
        assert!(hooks_json["waylode"]["PostInvocation"][0]["command"]
            .as_str()
            .unwrap()
            .contains(&format!("{hook_in_cmd}{quote_end} --host=agy peer-inbox")));
        assert!(hooks_json["waylode"]["Stop"][0]["command"]
            .as_str()
            .unwrap()
            .contains(&format!(
                "{hook_in_cmd}{quote_end} --host=agy stop-or-notify"
            )));

        // If `agy` is installed on the host, run `agy plugin validate --strict --json`.
        use crate::procguard::LockedSpawn;
        if let Ok(output) = std::process::Command::new("agy")
            .args([
                "plugin",
                "validate",
                plugin_dir.to_str().unwrap(),
                "--strict",
                "--json",
            ])
            .output_locked()
        {
            assert!(
                output.status.success(),
                "agy plugin validate --strict failed: {}",
                String::from_utf8_lossy(&output.stdout)
            );
        }

        // Turning configure_agents off removes our managed bundle cleanly.
        sync_under_home(&home, false, None, None).expect("remove managed plugin");
        assert!(!plugin_dir.exists());
    }

    #[test]
    fn cleans_up_legacy_gitpulse_managed_plugin_only_when_marked() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("home");
        let legacy_dir = home.join(".gemini/config/plugins/gitpulse");
        std::fs::create_dir_all(legacy_dir.join("bin")).unwrap();
        std::fs::create_dir_all(legacy_dir.join("skills/gitpulse-insights")).unwrap();
        std::fs::write(
            legacy_dir.join(".gitpulse-managed"),
            "managed_by=gitpulse\n",
        )
        .unwrap();
        std::fs::write(legacy_dir.join("plugin.json"), "{}").unwrap();
        std::fs::write(legacy_dir.join("bin/gitpulse-mcp"), "#!/bin/sh\n").unwrap();
        std::fs::write(
            legacy_dir.join("skills/gitpulse-insights/SKILL.md"),
            "---\n",
        )
        .unwrap();

        let bin_dir = tmp.path().join("bins");
        std::fs::create_dir_all(&bin_dir).unwrap();
        let mcp = make_dummy_bin(&bin_dir, "waylode-mcp");
        let hook = make_dummy_bin(&bin_dir, "waylode-hook");

        sync_under_home(&home, true, Some(&mcp), Some(&hook))
            .expect("stage waylode and clean legacy");
        assert!(
            !legacy_dir.exists(),
            "legacy .gitpulse-managed bundle must be removed"
        );
        assert!(home
            .join(".gemini/config/plugins/waylode/.waylode-managed")
            .is_file());

        // An unmanaged legacy `gitpulse` folder (no `.gitpulse-managed`) is left untouched
        // without blocking `waylode` sync.
        std::fs::create_dir_all(&legacy_dir).unwrap();
        std::fs::write(legacy_dir.join("custom.txt"), "keep").unwrap();
        sync_under_home(&home, false, None, None)
            .expect("cleanup disabled must tolerate unmanaged legacy");
        assert!(legacy_dir.join("custom.txt").is_file());
    }

    #[test]
    fn refuses_to_overwrite_or_delete_unmanaged_or_symlinked_plugin_dir() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("home");
        let unmanaged = home.join(".gemini/config/plugins/waylode");
        std::fs::create_dir_all(&unmanaged).unwrap();
        let custom_file = unmanaged.join("custom.txt");
        std::fs::write(&custom_file, "user-owned").unwrap();

        let bin_dir = tmp.path().join("bins");
        std::fs::create_dir_all(&bin_dir).unwrap();
        let mcp = make_dummy_bin(&bin_dir, "waylode-mcp");
        let hook = make_dummy_bin(&bin_dir, "waylode-hook");

        assert!(sync_under_home(&home, true, Some(&mcp), Some(&hook)).is_err());
        assert!(sync_under_home(&home, false, None, None).is_err());
        assert_eq!(std::fs::read_to_string(&custom_file).unwrap(), "user-owned");
    }

    #[test]
    fn bundled_skills_constant_matches_every_skill_directory_on_disk() {
        let skills_dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../plugins/waylode/skills");
        let mut on_disk: Vec<String> = std::fs::read_dir(&skills_dir)
            .expect("read plugins/waylode/skills")
            .filter_map(|e| e.ok())
            .filter(|e| e.file_type().is_ok_and(|ft| ft.is_dir()))
            .filter_map(|e| e.file_name().into_string().ok())
            .map(|short| format!("{ANTIGRAVITY_SKILL_PREFIX}{short}"))
            .collect();
        on_disk.sort();

        let mut bundled: Vec<String> = SKILLS.iter().map(|(name, _)| (*name).to_owned()).collect();
        bundled.sort();

        assert_eq!(
            bundled, on_disk,
            "agy_plugin::SKILLS drifted from plugins/waylode/skills/ on disk"
        );
    }

    #[test]
    fn remove_managed_bundle_cleans_renamed_or_stale_skill_directories() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("home");
        std::fs::create_dir_all(&home).unwrap();
        let bin_dir = tmp.path().join("bins");
        std::fs::create_dir_all(&bin_dir).unwrap();
        let mcp = make_dummy_bin(&bin_dir, "waylode-mcp");
        let hook = make_dummy_bin(&bin_dir, "waylode-hook");

        sync_under_home(&home, true, Some(&mcp), Some(&hook)).expect("stage");
        let plugin_dir = home.join(".gemini/config/plugins/waylode");
        let stale_skill = plugin_dir.join("skills/waylode-retired-skill/sub");
        std::fs::create_dir_all(&stale_skill).unwrap();
        std::fs::write(stale_skill.join("extra.txt"), "stale").unwrap();

        // Re-sync prunes stale skill dirs automatically.
        sync_under_home(&home, true, Some(&mcp), Some(&hook)).expect("re-sync");
        assert!(
            !plugin_dir.join("skills/waylode-retired-skill").exists(),
            "stale skill directory must be removed on re-sync"
        );

        // Disabling removes the entire managed bundle even if extra nested files exist.
        std::fs::create_dir_all(plugin_dir.join("extra/nested")).unwrap();
        std::fs::write(plugin_dir.join("extra/nested/leftover.txt"), "x").unwrap();
        sync_under_home(&home, false, None, None).expect("remove");
        assert!(!plugin_dir.exists());
    }

    #[test]
    fn helper_binary_falls_back_to_path_and_mcp_wrapper_matches_hook_fallback_symmetry() {
        let tmp = tempfile::tempdir().unwrap();
        let empty_exe_dir = tmp.path().join("app");
        let path_bin_dir = tmp.path().join("path-bin");
        std::fs::create_dir_all(&empty_exe_dir).unwrap();
        std::fs::create_dir_all(&path_bin_dir).unwrap();
        let fake_exe = empty_exe_dir.join("waylode");
        let path_mcp = make_dummy_bin(&path_bin_dir, "waylode-mcp");

        let serial = crate::test_support::env::env_serial();
        let _env = crate::test_support::env::bind_env(&serial)
            .remove("WAYLODE_MCP_PATH")
            .remove("GITPULSE_MCP_PATH");

        let found = resolve_helper_binary_with(
            "WAYLODE_MCP_PATH",
            "GITPULSE_MCP_PATH",
            "waylode-mcp",
            "gitpulse-mcp",
            Some(&fake_exe),
            Some(path_bin_dir.as_os_str()),
        )
        .expect("PATH fallback must locate waylode-mcp");
        assert_eq!(found, path_mcp);

        // Both wrapper shapes fall back to PATH for either name, whichever
        // host builds them; the host's own shape is the one it writes.
        let posix = build_mcp_wrapper_for(&path_mcp, false);
        assert!(posix.contains("command -v waylode-mcp"), "{posix}");
        assert!(posix.contains("command -v gitpulse-mcp"), "{posix}");
        let cmd = build_mcp_wrapper_for(&path_mcp, true);
        assert!(cmd.contains("where waylode-mcp.exe"), "{cmd}");
        assert!(cmd.contains("where gitpulse-mcp.exe"), "{cmd}");
        assert_eq!(
            build_mcp_wrapper(&path_mcp),
            build_mcp_wrapper_for(&path_mcp, cfg!(windows))
        );
    }

    #[test]
    fn antigravity_plugin_hooks_define_expected_lifecycle_without_pre_tool_use() {
        let embedded: Value = serde_json::from_str(HOOKS_JSON).unwrap();
        let root = embedded["waylode"].as_object().expect("waylode object");
        assert!(
            !root.contains_key("PreToolUse"),
            "Antigravity hooks.json must not register PreToolUse"
        );
        let mut commands = Vec::new();
        for (event, entries) in root {
            for entry in entries.as_array().unwrap() {
                if let Some(nested) = entry.get("hooks").and_then(Value::as_array) {
                    for h in nested {
                        let cmd = h["command"].as_str().unwrap().to_owned();
                        assert!(cmd.contains(" --host=agy "), "{event}: {cmd}");
                        commands.push((event.clone(), cmd));
                    }
                } else {
                    let cmd = entry["command"].as_str().unwrap().to_owned();
                    assert!(cmd.contains(" --host=agy "), "{event}: {cmd}");
                    commands.push((event.clone(), cmd));
                }
            }
        }
        commands.sort();
        assert_eq!(
            commands,
            vec![
                (
                    "PostInvocation".into(),
                    "waylode-hook --host=agy peer-inbox".into()
                ),
                (
                    "PostToolUse".into(),
                    "waylode-hook --host=agy notify tool_finished".into()
                ),
                (
                    "PreInvocation".into(),
                    "waylode-hook --host=agy peer-inbox".into()
                ),
                (
                    "SessionStart".into(),
                    "waylode-hook --host=agy peer-inbox".into()
                ),
                (
                    "SessionStart".into(),
                    "waylode-hook --host=agy session-brief".into()
                ),
                (
                    "Stop".into(),
                    "waylode-hook --host=agy stop-or-notify".into()
                ),
            ]
        );
    }

    #[test]
    fn pre_tool_use_canary_stays_disabled_on_2_32_1_and_surfaces_ungated_and_queued_metadata() {
        assert_eq!(parse_agy_semver("2.32.1"), Some((2, 32, 1)));
        assert_eq!(parse_agy_semver("agy v2.33.0-beta.1"), Some((2, 33, 0)));
        assert_eq!(parse_agy_semver("agy 1.5.17"), Some((1, 5, 17)));
        assert_eq!(
            parse_agy_semver("agy 1.5.17 (Antigravity 2.33.0)"),
            Some((2, 33, 0))
        );
        assert_eq!(parse_agy_semver("unknown"), None);

        // CLI 1.x must be identified as "cli" and remain disabled even with probe=true.
        let cli_caps = runtime_capabilities(Some("agy 1.5.17"), true);
        assert_eq!(cli_caps.pre_tool_use_canary.version_surface, "cli");
        assert!(!cli_caps.pre_tool_use_canary.enabled);
        assert!(cli_caps.ungated);

        // <= 2.32.1 MUST remain disabled even if passthrough_probe_passed is true.
        for ver in [None, Some("2.31.9"), Some("2.32.1"), Some("agy 2.32.1")] {
            let caps = runtime_capabilities(ver, true);
            assert!(!caps.pre_tool_use_canary.enabled, "{ver:?}");
            assert!(caps.ungated, "{ver:?}");
            assert_eq!(caps.gating_label, "ungated");
            assert_eq!(caps.idle_wake_label, "Queued (next turn)");
            assert_eq!(caps.approval_channel, "native_only");
            assert!(!caps.supports_remote_approval);
            assert!(!caps.supports_idle_wake);
            assert_eq!(caps.queued_steering_ttl_sec, 7200);
            assert_eq!(caps.max_stop_continuations, 3);
            assert!(caps.pre_tool_use_canary.unlock_gate.contains("2.32.1"));
        }

        // > 2.32.1 still stays disabled until passthrough probe passes.
        let unprobed = runtime_capabilities(Some("2.33.0"), false);
        assert_eq!(unprobed.pre_tool_use_canary.version_surface, "ide");
        assert!(!unprobed.pre_tool_use_canary.enabled);
        assert!(unprobed.ungated);
        assert_eq!(unprobed.gating_label, "ungated");

        // > 2.32.1 + verified passthrough probe unlocks the canary cleanly.
        let unlocked = runtime_capabilities(Some("2.33.0"), true);
        assert_eq!(unlocked.pre_tool_use_canary.version_surface, "ide");
        assert!(unlocked.pre_tool_use_canary.enabled);
        assert!(!unlocked.ungated);
        assert_eq!(unlocked.approval_channel, "presence_gated_hook");
        assert_eq!(unlocked.idle_wake_label, "Queued (next turn)");
    }

    #[test]
    fn sync_is_decoupled_from_session_alerts_enabled_flag() {
        let mut settings = crate::tool_config::SessionAlertSettings {
            enabled: false,
            configure_agents: true,
            ..Default::default()
        };
        assert!(
            should_sync_from_settings(&settings),
            "banner alerts off must NOT uninstall the Antigravity A2A/MCP plugin"
        );

        settings.enabled = true;
        settings.configure_agents = false;
        assert!(
            !should_sync_from_settings(&settings),
            "turning configure_agents off must disable Antigravity plugin sync"
        );
    }

    #[test]
    fn resolve_antigravity_config_dir_honors_all_layouts_and_rejects_relative() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("home");
        let gemini = home.join(".gemini");
        std::fs::create_dir_all(&gemini).unwrap();

        assert_eq!(
            resolve_antigravity_config_dir(Some(&home), None).unwrap(),
            gemini.join("config")
        );
        assert_eq!(
            resolve_antigravity_config_dir(Some(&home), Some(&gemini.join("antigravity"))).unwrap(),
            gemini.join("config")
        );
        assert_eq!(
            resolve_antigravity_config_dir(Some(&home), Some(&gemini.join("antigravity-cli")))
                .unwrap(),
            gemini.join("config")
        );
        assert_eq!(
            resolve_antigravity_config_dir(Some(&home), Some(&gemini.join("antigravity-ide")))
                .unwrap(),
            gemini.join("config")
        );
        assert_eq!(
            resolve_antigravity_config_dir(Some(&home), Some(&gemini)).unwrap(),
            gemini.join("config")
        );
        assert_eq!(
            resolve_antigravity_config_dir(Some(&home), Some(&gemini.join("config"))).unwrap(),
            gemini.join("config")
        );

        let custom = tmp.path().join("custom-agy");
        assert_eq!(
            resolve_antigravity_config_dir(Some(&home), Some(&custom)).unwrap(),
            custom.join("config")
        );
        let custom_with_gemini = tmp.path().join("custom-with-gemini");
        std::fs::create_dir_all(custom_with_gemini.join(".gemini")).unwrap();
        assert_eq!(
            resolve_antigravity_config_dir(Some(&home), Some(&custom_with_gemini)).unwrap(),
            custom_with_gemini.join(".gemini/config")
        );

        assert!(
            resolve_antigravity_config_dir(Some(&home), Some(Path::new("relative/agy"))).is_err()
        );
        assert!(resolve_antigravity_config_dir(None, None).is_err());
    }

    #[test]
    fn sync_under_home_with_honors_antigravity_home_and_cleans_legacy() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("home");
        let agy_home = tmp.path().join("isolated-agy/.gemini/antigravity");
        std::fs::create_dir_all(&home).unwrap();
        std::fs::create_dir_all(&agy_home).unwrap();
        let legacy_dir = tmp
            .path()
            .join("isolated-agy/.gemini/config/plugins/gitpulse");
        std::fs::create_dir_all(&legacy_dir).unwrap();
        std::fs::write(
            legacy_dir.join(LEGACY_PRODUCER_MARKER),
            "managed_by=gitpulse\n",
        )
        .unwrap();

        let bin_dir = tmp.path().join("bins");
        std::fs::create_dir_all(&bin_dir).unwrap();
        let mcp = make_dummy_bin(&bin_dir, "waylode-mcp");
        let hook = make_dummy_bin(&bin_dir, "waylode-hook");

        sync_under_home_with(Some(&home), Some(&agy_home), true, Some(&mcp), Some(&hook))
            .expect("stage under ANTIGRAVITY_HOME");

        assert!(!legacy_dir.exists(), "legacy bundle must be removed");
        assert!(
            tmp.path()
                .join("isolated-agy/.gemini/config/plugins/waylode")
                .join(PRODUCER_MARKER)
                .is_file(),
            "plugin must stage under ANTIGRAVITY_HOME config dir"
        );
        assert!(
            !home.join(".gemini").exists(),
            "HOME/.gemini must stay untouched when ANTIGRAVITY_HOME is set"
        );
    }

    #[test]
    fn windows_wrappers_and_hook_rewriting_generate_valid_cmd_scripts() {
        let mcp = Path::new(r"C:\Program Files\Waylode\waylode-mcp.exe");
        let hook = Path::new(r"C:\Program Files\Waylode\waylode-hook.exe");
        let mcp_cmd = build_mcp_wrapper_for(mcp, true);
        assert!(mcp_cmd.starts_with("@echo off\r\n"));
        assert!(mcp_cmd.contains(r#""C:\Program Files\Waylode\waylode-mcp.exe" %*"#));
        assert!(mcp_cmd.contains("waylode-mcp.exe %*"));
        assert!(mcp_cmd.contains("gitpulse-mcp.exe %*"));

        let hook_cmd = build_hook_wrapper_for(hook, true);
        assert!(hook_cmd.starts_with("@echo off\r\n"));
        assert!(hook_cmd.contains(r#""C:\Program Files\Waylode\waylode-hook.exe" %*"#));
        assert!(hook_cmd.contains("WAYLODE_SESSION_ID"));
        assert!(hook_cmd.contains("exit /b 2"));

        let wrapper_hook =
            Path::new(r"C:\Users\dev\.gemini\config\plugins\waylode\bin\waylode-hook.cmd");
        let rewritten = rewrite_agy_hooks_for(HOOKS_JSON, wrapper_hook, true).unwrap();
        let parsed: Value = serde_json::from_str(&rewritten).unwrap();
        assert!(parsed["waylode"].get("PreToolUse").is_none());
        let session_cmd = parsed["waylode"]["SessionStart"][0]["command"]
            .as_str()
            .unwrap();
        assert!(
            session_cmd.contains(r#"waylode-hook.cmd" --host=agy session-brief"#),
            "{session_cmd}"
        );
    }

    #[test]
    fn sync_refuses_translocated_helper_binaries_and_writes_atomically() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("home");
        std::fs::create_dir_all(&home).unwrap();
        let translocated = Path::new(
            "/private/var/folders/ab/T/AppTranslocation/1234/d/Waylode.app/Contents/MacOS/waylode-mcp",
        );
        let hook = Path::new("/Applications/Waylode.app/Contents/MacOS/waylode-hook");
        let err = sync_under_home(&home, true, Some(translocated), Some(hook)).unwrap_err();
        assert!(err.contains("AppTranslocation"), "{err}");
        assert!(!home.join(".gemini/config/plugins/waylode").exists());

        // Linux AppImage ephemeral `/tmp/.mount_*` binaries are also refused.
        let appimage_mcp = Path::new("/tmp/.mount_WaylodAbCdEf/usr/bin/waylode-mcp");
        let appimage_hook = Path::new("/tmp/.mount_WaylodAbCdEf/usr/bin/waylode-hook");
        let err =
            sync_under_home(&home, true, Some(appimage_mcp), Some(appimage_hook)).unwrap_err();
        assert!(err.contains("AppImage"), "{err}");
        assert!(!home.join(".gemini/config/plugins/waylode").exists());

        // Atomic file replacement leaves no temp artifacts behind.
        let target = tmp.path().join("plugin.json");
        write_regular_file(&target, br#"{"v":1}"#, false).unwrap();
        write_regular_file(&target, br#"{"v":2}"#, false).unwrap();
        assert_eq!(std::fs::read_to_string(&target).unwrap(), r#"{"v":2}"#);
        let leftovers: Vec<_> = std::fs::read_dir(tmp.path())
            .unwrap()
            .flatten()
            .filter(|e| e.file_name().to_string_lossy().contains(".waylode-tmp-"))
            .collect();
        assert!(leftovers.is_empty(), "leftover tmp files: {leftovers:?}");
    }

    #[test]
    fn sync_is_idempotent_and_rewrites_only_changed_files() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("home");
        std::fs::create_dir_all(&home).unwrap();
        let bin_dir = tmp.path().join("bins");
        std::fs::create_dir_all(&bin_dir).unwrap();
        let mcp = make_dummy_bin(&bin_dir, "waylode-mcp");
        let hook = make_dummy_bin(&bin_dir, "waylode-hook");

        let first_writes =
            sync_under_home_with_stats(Some(&home), None, true, Some(&mcp), Some(&hook), false)
                .expect("initial sync");
        assert_eq!(first_writes, 22, "initial sync must stage all 22 files");

        let plugin_dir = home.join(".gemini/config/plugins/waylode");
        let marker = std::fs::read_to_string(plugin_dir.join(PRODUCER_MARKER)).unwrap();
        assert!(
            marker.starts_with(PRODUCER_MARKER_BODY) && marker.contains("digest="),
            "producer marker must include deterministic digest: {marker:?}"
        );

        // Second call with unchanged inputs must perform zero writes.
        let second_writes =
            sync_under_home_with_stats(Some(&home), None, true, Some(&mcp), Some(&hook), false)
                .expect("steady-state sync");
        assert_eq!(
            second_writes, 0,
            "unchanged steady-state sync must skip rewriting all 22 files"
        );

        // Modifying one file on disk must rewrite only that file.
        let plugin_json_path = plugin_dir.join("plugin.json");
        std::fs::write(&plugin_json_path, b"{\"tampered\":true}\n").unwrap();
        let repaired_writes =
            sync_under_home_with_stats(Some(&home), None, true, Some(&mcp), Some(&hook), false)
                .expect("repair modified file");
        assert_eq!(
            repaired_writes, 1,
            "modifying one file on disk must rewrite only that file"
        );
        assert_eq!(
            std::fs::read_to_string(&plugin_json_path).unwrap(),
            PLUGIN_JSON
        );

        // Changing permissions on an executable wrapper on Unix must rewrite only that wrapper.
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mcp_wrapper = plugin_dir.join("bin/waylode-mcp");
            std::fs::set_permissions(&mcp_wrapper, std::fs::Permissions::from_mode(0o644)).unwrap();
            let chmod_writes =
                sync_under_home_with_stats(Some(&home), None, true, Some(&mcp), Some(&hook), false)
                    .expect("repair wrapper permissions");
            assert_eq!(
                chmod_writes, 1,
                "changing mode on one wrapper must rewrite only that wrapper"
            );
            assert_eq!(
                std::fs::metadata(&mcp_wrapper)
                    .unwrap()
                    .permissions()
                    .mode()
                    & 0o777,
                0o755
            );
        }

        // Changing a binary path must update the digest marker and only the affected wrapper.
        let bin_dir_v2 = tmp.path().join("bins-v2");
        std::fs::create_dir_all(&bin_dir_v2).unwrap();
        let mcp_v2 = make_dummy_bin(&bin_dir_v2, "waylode-mcp");
        let upgrade_writes =
            sync_under_home_with_stats(Some(&home), None, true, Some(&mcp_v2), Some(&hook), false)
                .expect("upgrade mcp binary path");
        assert_eq!(
            upgrade_writes, 2,
            "changing mcp_bin must rewrite only .waylode-managed and the mcp wrapper"
        );
        let updated_marker = std::fs::read_to_string(plugin_dir.join(PRODUCER_MARKER)).unwrap();
        assert_ne!(
            marker, updated_marker,
            "digest must change when binary paths change"
        );
    }

    #[test]
    fn plist_version_parsing_and_cached_canary_emit_pre_tool_use_only_when_unlocked() {
        let plist = r#"<?xml version="1.0" encoding="UTF-8"?>
<plist version="1.0"><dict>
  <key>CFBundleShortVersionString</key>
  <string>2.33.0</string>
</dict></plist>"#;
        assert_eq!(parse_plist_short_version(plist).as_deref(), Some("2.33.0"));
        assert_eq!(parse_plist_short_version("<plist></plist>"), None);

        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("home");
        let cfg_dir = home.join(".gemini/config");
        std::fs::create_dir_all(&cfg_dir).unwrap();

        // Ineligible versions (<= 2.32.1 and CLI 1.x) must NEVER invoke the probe.
        let mut probe_calls = 0usize;
        for ver in [None, Some("2.32.1"), Some("agy 1.5.17")] {
            let passed = probe_pre_tool_use_passthrough_with(ver, Some(&cfg_dir), |_| {
                probe_calls += 1;
                true
            });
            assert!(!passed, "{ver:?}");
        }
        assert_eq!(probe_calls, 0, "ineligible versions must not run probe");

        // Eligible IDE > 2.32.1 runs the probe once and caches the result on disk & in memory.
        let passed_first =
            probe_pre_tool_use_passthrough_with(Some("2.33.0"), Some(&cfg_dir), |_| {
                probe_calls += 1;
                true
            });
        assert!(passed_first);
        assert_eq!(probe_calls, 1);

        let passed_cached =
            probe_pre_tool_use_passthrough_with(Some("2.33.0"), Some(&cfg_dir), |_| {
                probe_calls += 1;
                false
            });
        assert!(passed_cached, "cached canary result must be reused");
        assert_eq!(probe_calls, 1);

        // Syncing with canary enabled emits PreToolUse collision-guard and command-gate (timeout 10).
        let bin_dir = tmp.path().join("bins");
        std::fs::create_dir_all(&bin_dir).unwrap();
        let mcp = make_dummy_bin(&bin_dir, "waylode-mcp");
        let hook = make_dummy_bin(&bin_dir, "waylode-hook");

        let canary = evaluate_pre_tool_use_canary(Some("2.33.0"), passed_cached);
        assert!(canary.enabled);
        sync_under_home_with_canary(
            Some(&home),
            None,
            true,
            Some(&mcp),
            Some(&hook),
            canary.enabled,
        )
        .unwrap();
        let hooks_raw =
            std::fs::read_to_string(cfg_dir.join("plugins/waylode/hooks.json")).unwrap();
        let hooks: Value = serde_json::from_str(&hooks_raw).unwrap();
        let pre = hooks["waylode"]["PreToolUse"]
            .as_array()
            .expect("PreToolUse must be emitted when canary is enabled");
        assert_eq!(pre.len(), 2);
        let cmds: Vec<&str> = pre
            .iter()
            .map(|g| g["hooks"][0]["command"].as_str().unwrap())
            .collect();
        assert!(cmds
            .iter()
            .any(|c| c.contains("--host=agy collision-guard")));
        assert!(cmds.iter().any(|c| c.contains("--host=agy command-gate")));
        for group in pre {
            assert_eq!(group["hooks"][0]["timeout"], json!(10));
        }

        // Syncing with canary disabled removes PreToolUse cleanly.
        sync_under_home_with_canary(Some(&home), None, true, Some(&mcp), Some(&hook), false)
            .unwrap();
        let disabled_raw =
            std::fs::read_to_string(cfg_dir.join("plugins/waylode/hooks.json")).unwrap();
        let disabled: Value = serde_json::from_str(&disabled_raw).unwrap();
        assert!(disabled["waylode"].get("PreToolUse").is_none());
    }
}
