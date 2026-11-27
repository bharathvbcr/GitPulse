//! Managed Antigravity (`agy`) Agent Plugins 1.0.0 sync (`~/.gemini/config/plugins/waylode`).
//!
//! Why this exists:
//! - Claude Code accepts per-launch `--settings '{"hooks": ...}'` on the CLI,
//!   so `claude_hook.rs` injects `waylode-hook` without touching disk.
//! - Antigravity (`agy`) discovers Agent Plugins 1.0.0 bundles exclusively from
//!   `~/.gemini/config/plugins/<name>/` (`plugin.json`, `hooks.json`, `mcp.json`,
//!   `skills/<skill>/SKILL.md`), and `agy plugin validate --strict` rejects
//!   absolute executable paths in `mcp.json` (`command` must be either a bare
//!   executable name or a `./` relative path inside the plugin directory).
//!
//! Safety & hygiene rules:
//! 1. Sync runs ONLY when `session_alerts.enabled && session_alerts.configure_agents`.
//!    Turning either off removes the managed copy cleanly. Any legacy
//!    `.gitpulse-managed` copy at `~/.gemini/config/plugins/gitpulse` is also removed.
//! 2. Every parent directory and the target directory itself are checked with
//!    `symlink_metadata`; symlinks and directories lacking our `.waylode-managed`
//!    producer marker are NEVER overwritten or deleted.
//! 3. Helper binaries (`waylode-mcp` and `waylode-hook`) are wrapped inside
//!    `bin/waylode-mcp` and `bin/waylode-hook` (`0755`) inside the plugin:
//!    - `mcp.json` invokes `"./bin/waylode-mcp"` (satisfying strict Agent
//!      Plugins 1.0.0 validation while still resolving an unindexed app bundle).
//!    - `bin/waylode-hook` fails closed (`exit 2` with `"decision":"block"`)
//!      when invoked inside a Waylode PTY (`WAYLODE_SESSION_ID` /
//!      `WAYLODE_TERMINAL_SESSION` or legacy `GITPULSE_*` set) if the binary disappears,
//!      while exiting `0` outside Waylode so moving `Waylode.app` to Trash never bricks
//!      standalone `agy` sessions.
//! 4. No `PreToolUse` hook is registered. Antigravity IDE 2.32.1 turned every
//!    answer from one that was not `"decision":"allow"` — `{}` included — into
//!    "tool call denied by pre-tool hook", so the collision guard and command
//!    gate blocked every edit and command. `"allow"` would override the user's
//!    own approval settings, so Antigravity runs ungated; Waylode still records
//!    its edits through `PostToolUse`.

#[cfg(unix)]
use serde_json::{json, Value};
#[cfg(unix)]
use std::path::{Path, PathBuf};

#[cfg(unix)]
const PLUGIN_JSON: &str = include_str!("../../../plugins/waylode/plugin.json");
#[cfg(unix)]
const HOOKS_JSON: &str = include_str!("../../../plugins/waylode/hooks.json");
#[cfg(unix)]
const SKILL_A2A: &str = include_str!("../../../plugins/waylode/skills/a2a/SKILL.md");
#[cfg(unix)]
const SKILL_COLLISIONS: &str = include_str!("../../../plugins/waylode/skills/collisions/SKILL.md");
#[cfg(unix)]
const SKILL_COMMIT_AND_MERGE: &str =
    include_str!("../../../plugins/waylode/skills/commit-and-merge/SKILL.md");
#[cfg(unix)]
const SKILL_INSIGHTS: &str = include_str!("../../../plugins/waylode/skills/insights/SKILL.md");
#[cfg(unix)]
const SKILL_LOAD: &str = include_str!("../../../plugins/waylode/skills/load/SKILL.md");
#[cfg(unix)]
const SKILL_MERGE_PRS: &str = include_str!("../../../plugins/waylode/skills/merge-prs/SKILL.md");
#[cfg(unix)]
const SKILL_MERGE_TRAIN: &str =
    include_str!("../../../plugins/waylode/skills/merge-train/SKILL.md");
#[cfg(unix)]
const MERGE_TRAIN_FAILSET_GO_MOD: &str =
    include_str!("../../../plugins/waylode/skills/merge-train/failset/go.mod");
#[cfg(unix)]
const MERGE_TRAIN_FAILSET_MAIN: &str =
    include_str!("../../../plugins/waylode/skills/merge-train/failset/main.go");
#[cfg(unix)]
const MERGE_TRAIN_FAILSET_TEST: &str =
    include_str!("../../../plugins/waylode/skills/merge-train/failset/main_test.go");
#[cfg(unix)]
const SKILL_PARALLEL_TASKS: &str =
    include_str!("../../../plugins/waylode/skills/parallel-tasks/SKILL.md");
#[cfg(unix)]
const SKILL_TASKS: &str = include_str!("../../../plugins/waylode/skills/tasks/SKILL.md");
#[cfg(unix)]
const SKILL_TERMINAL: &str = include_str!("../../../plugins/waylode/skills/terminal/SKILL.md");
#[cfg(unix)]
const SKILL_WORKTREES: &str = include_str!("../../../plugins/waylode/skills/worktrees/SKILL.md");
#[cfg(unix)]
const SKILL_WRAP_UP: &str = include_str!("../../../plugins/waylode/skills/wrap-up/SKILL.md");

/// Producer marker proving Waylode created `~/.gemini/config/plugins/waylode`.
#[cfg(unix)]
pub(crate) const PRODUCER_MARKER: &str = ".waylode-managed";
#[cfg(unix)]
const PRODUCER_MARKER_BODY: &str = "managed_by=waylode\nschema=agent-plugins-1.0.0\n";
#[cfg(unix)]
const LEGACY_PRODUCER_MARKER: &str = ".gitpulse-managed";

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
    for token in raw.split(|c: char| {
        c.is_whitespace() || matches!(c, ',' | ';' | '(' | ')' | '[' | ']')
    }) {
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

/// Installed directory name, then the bundled `SKILL.md` it is written from.
#[cfg(unix)]
const SKILLS: [(&str, &str); 12] = [
    ("waylode-a2a", SKILL_A2A),
    ("waylode-collisions", SKILL_COLLISIONS),
    ("waylode-commit-and-merge", SKILL_COMMIT_AND_MERGE),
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

#[cfg(unix)]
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

#[cfg(unix)]
fn shell_single_quote(raw: &str) -> String {
    format!("'{}'", raw.replace('\'', r"'\''"))
}

#[cfg(unix)]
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

#[cfg(unix)]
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

#[cfg(unix)]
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

#[cfg(unix)]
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
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => std::fs::create_dir(path)
            .map_err(|e| format!("could not create {}: {e}", path.display())),
        Err(err) => Err(format!(
            "could not inspect {}: {e}",
            path.display(),
            e = err
        )),
    }
}

#[cfg(unix)]
fn write_regular_file(path: &Path, contents: &[u8], executable: bool) -> Result<(), String> {
    if let Ok(meta) = std::fs::symlink_metadata(path) {
        if meta.file_type().is_symlink() || meta.is_dir() {
            return Err(format!(
                "refusing to overwrite non-regular entry at {}",
                path.display()
            ));
        }
    }
    std::fs::write(path, contents)
        .map_err(|e| format!("could not write {}: {e}", path.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = if executable { 0o755 } else { 0o644 };
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode))
            .map_err(|e| format!("could not chmod {}: {e}", path.display()))?;
    }
    #[cfg(not(unix))]
    let _ = executable;
    Ok(())
}

#[cfg(unix)]
fn rewrite_agy_hooks(raw_hooks_json: &str, wrapper_hook_path: &Path) -> Result<String, String> {
    let mut parsed: Value = serde_json::from_str(raw_hooks_json)
        .map_err(|e| format!("plugins/waylode/hooks.json is invalid JSON: {e}"))?;
    let quoted_hook = shell_single_quote(&wrapper_hook_path.to_string_lossy());
    let prefix = "waylode-hook ";

    let root = parsed
        .get_mut("waylode")
        .and_then(Value::as_object_mut)
        .ok_or_else(|| {
            "plugins/waylode/hooks.json missing top-level 'waylode' object".to_owned()
        })?;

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

#[cfg(unix)]
fn build_mcp_wrapper(mcp_bin: &Path) -> String {
    let quoted = shell_single_quote(&mcp_bin.to_string_lossy());
    format!(
        "#!/bin/sh\nif [ -x {quoted} ]; then\n  exec {quoted} \"$@\"\nfi\nif command -v waylode-mcp >/dev/null 2>&1; then\n  exec waylode-mcp \"$@\"\nfi\nif command -v gitpulse-mcp >/dev/null 2>&1; then\n  exec gitpulse-mcp \"$@\"\nfi\nexec waylode-mcp \"$@\"\n"
    )
}

#[cfg(unix)]
fn build_hook_wrapper(hook_bin: &Path) -> String {
    let quoted = shell_single_quote(&hook_bin.to_string_lossy());
    format!(
        "#!/bin/sh\nif [ -x {quoted} ]; then\n  exec {quoted} \"$@\"\nfi\nif command -v waylode-hook >/dev/null 2>&1; then\n  exec waylode-hook \"$@\"\nfi\nif command -v gitpulse-hook >/dev/null 2>&1; then\n  exec gitpulse-hook \"$@\"\nfi\nif [ -z \"${{WAYLODE_SESSION_ID:-}}${{WAYLODE_TERMINAL_SESSION:-}}${{GITPULSE_SESSION_ID:-}}${{GITPULSE_TERMINAL_SESSION:-}}\" ]; then\n  exit 0\nfi\nprintf '%s\\n' '{{\"decision\":\"block\",\"reason\":\"Waylode safety hook binary is missing from this terminal session.\"}}'\nexit 2\n"
    )
}

#[cfg(unix)]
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

#[cfg(unix)]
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
#[cfg(unix)]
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
#[cfg(unix)]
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
    let entries = std::fs::read_dir(dir)
        .map_err(|e| format!("could not read {}: {e}", dir.display()))?;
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

#[cfg(unix)]
fn remove_managed_bundle(plugin_dir: &Path, marker_name: &str) -> Result<(), String> {
    let exists = verify_owned_or_absent_with(plugin_dir, marker_name)?;
    if !exists {
        return Ok(());
    }
    remove_dir_tree_no_follow(plugin_dir)
}

#[cfg(unix)]
fn remove_managed_plugin(plugin_dir: &Path) -> Result<(), String> {
    remove_managed_bundle(plugin_dir, PRODUCER_MARKER)
}

#[cfg(unix)]
fn cleanup_legacy_gitpulse_plugin(plugins_dir: &Path) {
    let legacy_dir = plugins_dir.join("gitpulse");
    if let Ok(true) = verify_owned_or_absent_with(&legacy_dir, LEGACY_PRODUCER_MARKER) {
        let _ = remove_managed_bundle(&legacy_dir, LEGACY_PRODUCER_MARKER);
    }
}

/// Synchronizes `<home_root>/.gemini/config/plugins/waylode` deterministically,
/// and removes any legacy managed `<home_root>/.gemini/config/plugins/gitpulse`
/// directory marked with `.gitpulse-managed`.
#[cfg(unix)]
pub(crate) fn sync_under_home(
    home_root: &Path,
    enabled: bool,
    mcp_bin: Option<&Path>,
    hook_bin: Option<&Path>,
) -> Result<(), String> {
    let gemini_dir = home_root.join(".gemini");
    let config_dir = gemini_dir.join("config");
    let plugins_dir = config_dir.join("plugins");
    let plugin_dir = plugins_dir.join("waylode");

    for ancestor in [&gemini_dir, &config_dir, &plugins_dir] {
        if let Ok(meta) = std::fs::symlink_metadata(ancestor) {
            if meta.file_type().is_symlink() {
                return Err(format!(
                    "refusing to traverse symlinked directory {}",
                    ancestor.display()
                ));
            }
        }
    }

    cleanup_legacy_gitpulse_plugin(&plugins_dir);

    if !enabled {
        return remove_managed_plugin(&plugin_dir);
    }

    let (Some(mcp_bin), Some(hook_bin)) = (mcp_bin, hook_bin) else {
        return Err(
            "missing waylode-mcp or waylode-hook binary path for Antigravity plugin sync".into(),
        );
    };

    let _already_owned = verify_owned_or_absent(&plugin_dir)?;
    ensure_non_symlink_dir(&gemini_dir)?;
    ensure_non_symlink_dir(&config_dir)?;
    ensure_non_symlink_dir(&plugins_dir)?;
    ensure_non_symlink_dir(&plugin_dir)?;

    write_regular_file(
        &plugin_dir.join(PRODUCER_MARKER),
        PRODUCER_MARKER_BODY.as_bytes(),
        false,
    )?;

    let bin_dir = plugin_dir.join("bin");
    ensure_non_symlink_dir(&bin_dir)?;
    let wrapper_mcp = bin_dir.join("waylode-mcp");
    let wrapper_hook = bin_dir.join("waylode-hook");
    write_regular_file(&wrapper_mcp, build_mcp_wrapper(mcp_bin).as_bytes(), true)?;
    write_regular_file(&wrapper_hook, build_hook_wrapper(hook_bin).as_bytes(), true)?;

    write_regular_file(
        &plugin_dir.join("plugin.json"),
        PLUGIN_JSON.as_bytes(),
        false,
    )?;

    let mut mcp_json = serde_json::to_string_pretty(&json!({
        "mcpServers": {
            "waylode": {
                "type": "stdio",
                "command": "./bin/waylode-mcp"
            }
        }
    }))
    .map_err(|e| e.to_string())?;
    mcp_json.push('\n');
    write_regular_file(&plugin_dir.join("mcp.json"), mcp_json.as_bytes(), false)?;

    let mut mcp_config_json = serde_json::to_string_pretty(&json!({
        "mcpServers": {
            "waylode": {
                "command": "./bin/waylode-mcp"
            }
        }
    }))
    .map_err(|e| e.to_string())?;
    mcp_config_json.push('\n');
    write_regular_file(
        &plugin_dir.join("mcp_config.json"),
        mcp_config_json.as_bytes(),
        false,
    )?;

    let rewritten_hooks = rewrite_agy_hooks(HOOKS_JSON, &wrapper_hook)?;
    write_regular_file(
        &plugin_dir.join("hooks.json"),
        rewritten_hooks.as_bytes(),
        false,
    )?;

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
        write_regular_file(
            &skill_dir.join("SKILL.md"),
            for_antigravity(skill_name, skill_body).as_bytes(),
            false,
        )?;
    }
    for (skill_name, rel_path, contents) in SKILL_SUBFILES {
        let skill_dir = skills_root.join(skill_name);
        let subfile = skill_dir.join(rel_path);
        if let Some(parent) = subfile.parent() {
            if parent != skill_dir {
                ensure_non_symlink_dir(parent)?;
            }
        }
        write_regular_file(&subfile, contents.as_bytes(), false)?;
    }

    Ok(())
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

/// Applies the user's current `session_alerts` preference (`enabled && configure_agents`)
/// to `~/.gemini/config/plugins/waylode` on Unix hosts.
#[cfg(unix)]
pub(crate) fn apply_from_settings() {
    let Some(home) = std::env::var_os("HOME")
        .filter(|h| !h.is_empty())
        .map(PathBuf::from)
    else {
        return;
    };
    let settings = crate::tool_config::session_alerts();
    let enabled = settings.enabled && settings.configure_agents;
    if !enabled {
        if let Err(error) = sync_under_home(&home, false, None, None) {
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
    let caps = runtime_capabilities(None, false);
    log::debug!(
        target: "workbench",
        "Antigravity plugin sync active (gating={}, idle_wake={}, pre_tool_use_canary={})",
        caps.gating_label,
        caps.idle_wake_label,
        caps.pre_tool_use_canary.enabled
    );
    if let Err(error) = sync_under_home(&home, true, Some(&mcp), Some(&hook)) {
        log::warn!(target: "workbench", "Antigravity plugin sync did not complete: {error}");
    }
}

/// Antigravity plugin sync is Unix-only; elsewhere there is nothing to apply.
#[cfg(not(unix))]
pub(crate) fn apply_from_settings() {}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    fn make_dummy_bin(dir: &Path, name: &str) -> PathBuf {
        let p = dir.join(name);
        std::fs::write(&p, "#!/bin/sh\nexit 0\n").unwrap();
        std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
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
        assert!(
            staged
                .plugin_dir
                .ends_with(".gemini/config/plugins/waylode"),
            "{staged:?}"
        );

        // A hooks file that is a symlink does not count as staged.
        let hooks = Path::new(&staged.plugin_dir).join("hooks.json");
        std::fs::remove_file(&hooks).unwrap();
        std::os::unix::fs::symlink(tmp.path().join("elsewhere.json"), &hooks).unwrap();
        let tampered = staged_plugin_status_under_home(&home);
        assert!(!tampered.staged && !tampered.hooks_present, "{tampered:?}");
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
        assert!(plugin_dir.join("bin/waylode-mcp").is_file());
        assert!(plugin_dir.join("bin/waylode-hook").is_file());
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
            "./bin/waylode-mcp"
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
        let brief_cmd = hooks_json["waylode"]["SessionStart"][0]["command"]
            .as_str()
            .unwrap();
        assert!(
            brief_cmd.contains("bin/waylode-hook' --host=agy session-brief"),
            "unexpected hook command: {brief_cmd}"
        );
        let session_inbox_cmd = hooks_json["waylode"]["SessionStart"][1]["command"]
            .as_str()
            .unwrap();
        assert!(
            session_inbox_cmd.contains("bin/waylode-hook' --host=agy peer-inbox"),
            "missing SessionStart peer-inbox: {session_inbox_cmd}"
        );
        assert_eq!(hooks_json["waylode"]["PostToolUse"][0]["matcher"], "*");
        assert!(
            hooks_json["waylode"]["PostToolUse"][0]["hooks"][0]["command"]
                .as_str()
                .unwrap()
                .contains("bin/waylode-hook' --host=agy notify tool_finished")
        );
        assert!(hooks_json["waylode"]["PreInvocation"][0]["command"]
            .as_str()
            .unwrap()
            .contains("bin/waylode-hook' --host=agy peer-inbox"));
        assert!(hooks_json["waylode"]["PostInvocation"][0]["command"]
            .as_str()
            .unwrap()
            .contains("bin/waylode-hook' --host=agy peer-inbox"));
        assert!(hooks_json["waylode"]["Stop"][0]["command"]
            .as_str()
            .unwrap()
            .contains("bin/waylode-hook' --host=agy stop-or-notify"));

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

        let wrapper = build_mcp_wrapper(&path_mcp);
        assert!(wrapper.contains("command -v waylode-mcp"), "{wrapper}");
        assert!(wrapper.contains("command -v gitpulse-mcp"), "{wrapper}");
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
}
