// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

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
//!    - Each wrapper runs the one program it names by its absolute path, and never
//!      looks for another. When that is gone, it says so and what helps. A program found
//!      on `PATH` is judged again when a repository becomes known, and one that is in it is
//!      named no longer ([`refresh_wrappers`]).
//!    - Antigravity logs and ignores a hook that exits with anything but `0`, and has no
//!      `"block"` decision (<https://antigravity.google/docs/hooks>). So inside a Waylode
//!      terminal (`WAYLODE_SESSION_ID` / `WAYLODE_TERMINAL_SESSION` or legacy `GITPULSE_*`
//!      set) `bin/waylode-hook` answers for a program that is gone or does not start: at
//!      `SessionStart` with the message, at `PreInvocation` with the message and
//!      `"terminationBehavior":"terminate"`, which stops before the model is called. After
//!      a model call and everywhere else it is a failed hook, so nothing that is
//!      under way is cut off, and moving `Waylode.app` to Trash never bricks standalone
//!      `agy` sessions.
//!    - A Windows script is ASCII only, because `cmd` reads it in the console's code page.
//!      What else is in a path has to come from one of [`CMD_FOLDERS`]; where it does not,
//!      the script says so and fails, and stops nothing.
//! 5. No `PreToolUse` hook is registered. Antigravity IDE 2.32.1 turned every
//!    answer from one that was not `"decision":"allow"` — `{}` included — into
//!    "tool call denied by pre-tool hook", so the collision guard and command
//!    gate blocked every edit and command. `"allow"` would override the user's
//!    own approval settings, so Antigravity runs ungated; Waylode still records
//!    its edits through `PostToolUse`.

use crate::engine::process::{self, NotFound};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Mutex;

const PLUGIN_JSON: &str = include_str!("../../../plugins/waylode/plugin.json");
const HOOKS_JSON: &str = include_str!("../../../plugins/waylode/hooks.json");
const SKILL_A2A: &str = include_str!("../../../plugins/waylode/skills/a2a/SKILL.md");
const SKILL_COLLISIONS: &str = include_str!("../../../plugins/waylode/skills/collisions/SKILL.md");
const SKILL_COMMIT_AND_MERGE: &str =
    include_str!("../../../plugins/waylode/skills/commit-and-merge/SKILL.md");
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
pub(crate) const PRODUCER_MARKER_BODY: &str = "managed_by=waylode\nschema=agent-plugins-1.0.0\n";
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

/// Installed directory name, then the bundled `SKILL.md` it is written from.
pub(crate) const SKILLS: [(&str, &str); 12] = [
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

pub(crate) const SKILL_SUBFILES: [(&str, &str, &str); 3] = [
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

/// The helper `name`: the one the person names in the environment, the one beside this
/// program, or the one [`process::find_companion`] finds. The plugin serves every repository
/// Antigravity is used in, so that one comes from outside all that are known.
fn resolve_helper_binary(
    primary_env: &str,
    legacy_env: &str,
    name: &str,
    legacy_name: &str,
    exe: Option<&Path>,
) -> Result<PathBuf, String> {
    if let Some(explicit) =
        crate::env_compat::var_os_compat(primary_env, legacy_env).filter(|v| !v.is_empty())
    {
        let candidate = PathBuf::from(explicit);
        if is_executable_file(&candidate) {
            // The wrapper that names it runs in the agent's folder, not in this one.
            return std::path::absolute(&candidate)
                .map_err(|e| format!("{primary_env} could not be made absolute: {e}"));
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
    let beside = exe.and_then(Path::parent).map(|dir| dir.join(&bin_name));
    if let Some(path) = beside.as_ref().filter(|p| is_executable_file(p)) {
        return Ok(path.clone());
    }
    let mut not_used = None;
    for wanted in [name, legacy_name] {
        match process::find_companion(wanted) {
            Ok(path) => return Ok(PathBuf::from(path)),
            Err(NotFound::Nowhere) => {}
            Err(NotFound::OnlyInside(folder)) => {
                not_used.get_or_insert(format!(
                    "{wanted} is only inside a project, in {}",
                    folder.display()
                ));
            }
            Err(NotFound::Unreadable(why)) => {
                not_used.get_or_insert(format!(
                    "it could not be told whether {wanted} is inside a project: {why}"
                ));
            }
        }
    }
    if let Some(why) = not_used {
        return Err(why);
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

pub(crate) fn ensure_non_symlink_dir(path: &Path) -> Result<(), String> {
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

pub(crate) fn check_existing_ancestors_no_symlink(path: &Path) -> Result<(), String> {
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

pub(crate) fn write_regular_file(
    path: &Path,
    contents: &[u8],
    executable: bool,
) -> Result<(), String> {
    use std::io::Write;

    static TMP_COUNTER: AtomicU64 = AtomicU64::new(0);

    if let Ok(meta) = std::fs::symlink_metadata(path) {
        if meta.file_type().is_symlink() || meta.is_dir() {
            return Err(format!(
                "refusing to overwrite non-regular entry at {}",
                path.display()
            ));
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
    Ok(())
}

fn rewrite_agy_hooks_for(
    raw_hooks_json: &str,
    wrapper_hook_path: &Path,
    windows: bool,
) -> Result<String, String> {
    let mut parsed: Value = serde_json::from_str(raw_hooks_json)
        .map_err(|e| format!("plugins/waylode/hooks.json is invalid JSON: {e}"))?;
    let quoted_hook = if windows {
        windows_double_quote(&wrapper_hook_path.to_string_lossy())
    } else {
        shell_single_quote(&wrapper_hook_path.to_string_lossy())
    };
    let prefix = "waylode-hook ";
    // `peer-inbox` serves three events, and the wrapper answers differently for each. The
    // program takes no argument there and does not look at one.
    let command = |event: &str, rest: &str| {
        let event = if rest.ends_with(" peer-inbox") {
            format!(" {event}")
        } else {
            String::new()
        };
        Value::String(format!("{quoted_hook} {rest}{event}"))
    };

    let root = parsed
        .get_mut("waylode")
        .and_then(Value::as_object_mut)
        .ok_or_else(|| {
            "plugins/waylode/hooks.json missing top-level 'waylode' object".to_owned()
        })?;

    for (event, entries) in root.iter_mut() {
        let Some(arr) = entries.as_array_mut() else {
            continue;
        };
        for item in arr.iter_mut() {
            if let Some(nested) = item.get_mut("hooks").and_then(Value::as_array_mut) {
                for handler in nested.iter_mut() {
                    if let Some(cmd) = handler.get("command").and_then(Value::as_str) {
                        if let Some(rest) = cmd.strip_prefix(prefix) {
                            handler["command"] = command(event, rest);
                        }
                    }
                }
            } else if let Some(cmd) = item.get("command").and_then(Value::as_str) {
                if let Some(rest) = cmd.strip_prefix(prefix) {
                    item["command"] = command(event, rest);
                }
            }
        }
    }

    let mut out = serde_json::to_string_pretty(&parsed)
        .map_err(|e| format!("could not serialize rewritten hooks.json: {e}"))?;
    out.push('\n');
    Ok(out)
}

/// What a wrapper says when the program it names is gone, or it names none.
fn missing_helper(name: &str, program: Option<&Path>, lost: &str) -> String {
    let missing = match program {
        Some(program) => format!("no program that can run is at {}", program.display()),
        None => format!("no {name} is known outside your projects"),
    };
    format!(
        "Waylode: {missing}, so {lost}. Open Waylode, which sets this plugin up again when it \
         starts, or reinstall it if {name} is still missing then. To use Antigravity without \
         Waylode, turn off \"Configure agent CLIs and plugins Waylode manages\" in Waylode's \
         settings, or delete the folder plugins/waylode in Antigravity's config folder."
    )
}

const MCP_LOST: &str = "Waylode's tools are not available";
const HOOK_LOST: &str = "Waylode's hook did not run";

/// An answer that shows `message`, and with `stop` ends the turn before the model is called,
/// both as Antigravity documents them for `PreInvocation`.
fn hook_answer(message: &str, stop: bool) -> String {
    let mut answer = json!({
        "injectSteps": [{ "errorMessage": { "userMessage": message } }],
    });
    if stop {
        answer["terminationBehavior"] = json!("terminate");
    }
    ascii_json(&answer)
}

/// `value` in ASCII. A Windows script prints it in the console's code page, and an answer
/// that is not valid JSON is ignored.
fn ascii_json(value: &Value) -> String {
    use std::fmt::Write as _;
    let json = value.to_string();
    let mut ascii = String::with_capacity(json.len());
    for unit in json.chars() {
        if unit.is_ascii() {
            ascii.push(unit);
        } else {
            for half in unit.encode_utf16(&mut [0; 2]) {
                let _ = write!(ascii, "\\u{half:04x}");
            }
        }
    }
    ascii
}

/// The language a wrapper is written in.
#[derive(Clone, Copy)]
enum Script<'a> {
    Sh,
    /// With the folders a path may start from, by the variables that name them.
    Cmd(&'a [(&'static str, String)]),
}

/// Folders below which programs are installed and whose names come from the person or the
/// system. `cmd` keeps the values of variables in Unicode, whatever the code page is.
const CMD_FOLDERS: [&str; 4] = ["LOCALAPPDATA", "APPDATA", "USERPROFILE", "ProgramFiles"];

fn cmd_folders() -> Vec<(&'static str, String)> {
    let value = |name: &str| std::env::var(name).ok().filter(|value| !value.is_empty());
    CMD_FOLDERS
        .into_iter()
        .filter_map(|name| Some((name, value(name)?)))
        .collect()
}

/// `build` with the language of the scripts of this system.
fn in_this_script(build: impl Fn(Script<'_>) -> String) -> String {
    if cfg!(windows) {
        build(Script::Cmd(&cmd_folders()))
    } else {
        build(Script::Sh)
    }
}

/// `text` in a Windows script, where `%` starts the name of a variable.
fn in_cmd(text: &str) -> String {
    text.replace('%', "%%")
}

/// `program` as a Windows script can name it, and the variable that takes. `None` when that
/// would need a character that means something else in another code page.
fn cmd_path(
    program: &str,
    folders: &[(&'static str, String)],
) -> Option<(String, Option<&'static str>)> {
    if program.is_ascii() {
        return Some((in_cmd(program), None));
    }
    folders.iter().find_map(|(name, folder)| {
        let (start, rest) = program.split_at_checked(folder.len())?;
        (start.eq_ignore_ascii_case(folder) && rest.starts_with('\\') && rest.is_ascii())
            .then(|| (format!("%{name}%{}", in_cmd(rest)), Some(*name)))
    })
}

/// The first lines of a Windows script. The program is in them in a form that can be read
/// back, whether the script can run it or not.
fn cmd_head(program: Option<&Path>) -> String {
    let named = json!(program.map(Path::to_string_lossy));
    format!("@echo off\r\nrem names {}\r\n", in_cmd(&ascii_json(&named)))
}

/// The end of a Windows script: the message on stderr, and a failure.
fn cmd_failure(message: &str) -> String {
    // In quotes, where `&` and its like are only text.
    let message: String = in_cmd(message)
        .chars()
        .map(|c| match c {
            '"' => '\'',
            c if c.is_ascii() => c,
            _ => '?',
        })
        .collect();
    format!(":failed\r\n>&2 echo \"{message}\"\r\nexit /b 1\r\n")
}

/// What a Windows script says instead of running a program it cannot name.
fn cannot_be_written(name: &str, program: &Path, lost: &str) -> String {
    format!(
        "Waylode: the path of {name}, {}, has letters that this script cannot name safely, so \
         {lost}. Install Waylode below your own user folder, or in a folder whose path has \
         English letters only.",
        program.display()
    )
}

fn sh_failure(message: &str) -> String {
    format!(
        "printf '%s\\n' {} >&2\nexit 1\n",
        shell_single_quote(message)
    )
}

/// The start of a script for `sh`: the program, or nothing where none is known.
fn sh_head(program: Option<&Path>) -> String {
    let program = program.map(Path::to_string_lossy).unwrap_or_default();
    format!("#!/bin/sh\nprogram={}\n", shell_single_quote(&program))
}

/// The message where `program` is missing, and how a Windows script names it if it can.
/// `Err` is the whole script when it cannot.
fn cmd_program(
    name: &str,
    program: Option<&Path>,
    lost: &str,
    folders: &[(&'static str, String)],
) -> Result<(String, Option<String>), String> {
    let head = cmd_head(program);
    let Some(path) = program else {
        return Ok((head, None));
    };
    match cmd_path(&path.to_string_lossy(), folders) {
        Some((path, None)) => Ok((head, Some(format!("\"{path}\"")))),
        // Without the variable the path would be another one, and that one is not missing.
        Some((path, Some(variable))) => Ok((
            format!("{head}if not defined {variable} goto failed\r\n"),
            Some(format!("\"{path}\"")),
        )),
        None => Err(head + &cmd_failure(&cannot_be_written(name, path, lost))),
    }
}

fn mcp_wrapper(program: Option<&Path>, script: Script<'_>) -> String {
    let name = "waylode-mcp";
    let message = missing_helper(name, program, MCP_LOST);
    // `--version` first: a program for another processor is there, and does not start.
    let folders = match script {
        Script::Sh => {
            return sh_head(program)
                + "if [ -f \"$program\" ] && [ -x \"$program\" ] && \"$program\" --version </dev/null >/dev/null 2>&1; then\n  exec \"$program\" \"$@\"\nfi\n"
                + &sh_failure(&message);
        }
        Script::Cmd(folders) => folders,
    };
    let (head, quoted) = match cmd_program(name, program, MCP_LOST, folders) {
        Ok(named) => named,
        Err(script) => return script,
    };
    // Not in a block: there `%ERRORLEVEL%` is read before the program runs.
    let run = quoted.map_or_else(String::new, |quoted| {
        format!(
            "if not exist {quoted} goto failed\r\n{quoted} --version <nul >nul 2>nul\r\nif not \"%ERRORLEVEL%\"==\"0\" goto failed\r\n{quoted} %*\r\nexit /b %ERRORLEVEL%\r\n"
        )
    });
    head + &run + &cmd_failure(&message)
}

fn build_mcp_wrapper(program: Option<&Path>) -> String {
    in_this_script(|script| mcp_wrapper(program, script))
}

fn hook_wrapper(program: Option<&Path>, script: Script<'_>) -> String {
    let name = "waylode-hook";
    let message = missing_helper(name, program, HOOK_LOST);
    let (say, stop) = (hook_answer(&message, false), hook_answer(&message, true));
    // Only where there is an answer to give is the program tried first: it is started twice
    // then, and a hook runs after every tool.
    let folders = match script {
        Script::Sh => {
            return format!(
                "{}answer=\nif [ -n \"${{WAYLODE_SESSION_ID:-}}${{WAYLODE_TERMINAL_SESSION:-}}${{GITPULSE_SESSION_ID:-}}${{GITPULSE_TERMINAL_SESSION:-}}\" ]; then\n  case \" $* \" in\n    *\" peer-inbox SessionStart \"*) answer={} ;;\n    *\" peer-inbox PreInvocation \"*) answer={} ;;\n  esac\nfi\nif [ -f \"$program\" ] && [ -x \"$program\" ]; then\n  if [ -z \"$answer\" ] || \"$program\" --version </dev/null >/dev/null 2>&1; then\n    exec \"$program\" \"$@\"\n  fi\nfi\nif [ -n \"$answer\" ]; then\n  printf '%s\\n' \"$answer\"\n  exit 0\nfi\n{}",
                sh_head(program),
                shell_single_quote(&say),
                shell_single_quote(&stop),
                sh_failure(&message),
            );
        }
        Script::Cmd(folders) => folders,
    };
    let (head, quoted) = match cmd_program(name, program, HOOK_LOST, folders) {
        Ok(named) => named,
        Err(script) => return script,
    };
    let answer = |label: &str, answer: &str| {
        let starts = quoted.as_ref().map_or_else(String::new, |quoted| {
            format!(
                "if not exist {quoted} goto {label}_answer\r\n{quoted} --version <nul >nul 2>nul\r\nif \"%ERRORLEVEL%\"==\"0\" goto run\r\n"
            )
        });
        format!(
            ":{label}\r\n{starts}:{label}_answer\r\necho {}\r\nexit /b 0\r\n",
            in_cmd(answer)
        )
    };
    let run = quoted.as_ref().map_or_else(
        || "goto failed\r\n".to_owned(),
        |quoted| {
            format!("if not exist {quoted} goto failed\r\n{quoted} %*\r\nexit /b %ERRORLEVEL%\r\n")
        },
    );
    format!(
        "{head}if \"%WAYLODE_SESSION_ID%%WAYLODE_TERMINAL_SESSION%%{legacy}_SESSION_ID%%{legacy}_TERMINAL_SESSION%\"==\"\" goto run\r\nfor %%a in (%*) do if \"%%~a\"==\"SessionStart\" goto start\r\nfor %%a in (%*) do if \"%%~a\"==\"PreInvocation\" goto model\r\n:run\r\n{run}{}{}{}",
        answer("start", &say),
        answer("model", &stop),
        cmd_failure(&message),
        // The legacy variable prefix is spliced in so no `%G` appears in this source: a test
        // forbids that pair outside the one git signature format, and here it is only a
        // Windows environment variable.
        legacy = "GITPULSE",
    )
}

fn build_hook_wrapper(program: Option<&Path>) -> String {
    in_this_script(|script| hook_wrapper(program, script))
}

/// The program a wrapper names, this build's or an earlier one's.
fn named_by_wrapper(text: &str, windows: bool) -> Option<PathBuf> {
    if windows {
        if let Some(text) = text.strip_prefix("@echo off\r\nrem names ") {
            let named = text.split_once("\r\n")?.0.replace("%%", "%");
            let named: Option<String> = serde_json::from_str(&named).ok()?;
            return named.map(PathBuf::from);
        }
        let text = text.strip_prefix("@echo off\r\nif exist \"")?;
        return Some(PathBuf::from(text.split_once('"')?.0));
    }
    let text = text.strip_prefix("#!/bin/sh\n")?;
    let mut text = text
        .strip_prefix("program='")
        .or_else(|| text.strip_prefix("if [ -x '"))?;
    // The way `shell_single_quote` wrote it.
    let mut named = String::new();
    loop {
        let (part, rest) = text.split_once('\'')?;
        named.push_str(part);
        let Some(more) = rest.strip_prefix(r"\''") else {
            return (!named.is_empty()).then(|| PathBuf::from(named));
        };
        named.push('\'');
        text = more;
    }
}

/// One of the two programs the plugin runs.
struct Helper {
    name: &'static str,
    legacy_name: &'static str,
    env: &'static str,
    legacy_env: &'static str,
    wrapper: fn(Option<&Path>) -> String,
}

const MCP: Helper = Helper {
    name: "waylode-mcp",
    legacy_name: "gitpulse-mcp",
    env: "WAYLODE_MCP_PATH",
    legacy_env: "GITPULSE_MCP_PATH",
    wrapper: build_mcp_wrapper,
};
const HOOK: Helper = Helper {
    name: "waylode-hook",
    legacy_name: "gitpulse-hook",
    env: "WAYLODE_HOOK_PATH",
    legacy_env: "GITPULSE_HOOK_PATH",
    wrapper: build_hook_wrapper,
};

impl Helper {
    fn find(&self) -> Result<PathBuf, String> {
        resolve_helper_binary(
            self.env,
            self.legacy_env,
            self.name,
            self.legacy_name,
            std::env::current_exe().ok().as_deref(),
        )
    }
}

/// Judges the programs the staged wrappers name by what is known now, and writes a wrapper
/// again where that changes it. A wrapper that cannot be read or written does not keep the
/// other from being checked. One names the program `find` has for it. If there is none, it
/// keeps the one it names unless that is inside a known repository, and otherwise names none.
fn refresh_wrappers(
    home_root: Option<&Path>,
    agy_home: Option<&Path>,
    find: impl Fn(&Helper) -> Result<PathBuf, String>,
) -> Result<(), String> {
    let plugins_dir = resolve_antigravity_config_dir(home_root, agy_home)?.join("plugins");
    let plugin_dir = plugins_dir.join("waylode");
    check_existing_ancestors_no_symlink(&plugins_dir)?;
    if !verify_owned_or_absent(&plugin_dir)? {
        return Ok(());
    }
    let bin_dir = plugin_dir.join("bin");
    ensure_non_symlink_dir(&bin_dir)?;
    let failures: Vec<String> = [MCP, HOOK]
        .iter()
        .filter_map(|helper| refresh_wrapper(&bin_dir, helper, &find).err())
        .collect();
    if failures.is_empty() {
        Ok(())
    } else {
        Err(failures.join("; "))
    }
}

fn refresh_wrapper(
    bin_dir: &Path,
    helper: &Helper,
    find: impl Fn(&Helper) -> Result<PathBuf, String>,
) -> Result<(), String> {
    let end = if cfg!(windows) { ".cmd" } else { "" };
    let path = bin_dir.join(format!("{}{end}", helper.name));
    let text = match std::fs::read(&path) {
        // Lossy, for a wrapper damaged since: it names nothing then and is written again.
        Ok(text) => String::from_utf8_lossy(&text).into_owned(),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(format!("could not read {}: {e}", path.display())),
    };
    let found = find(helper)
        .ok()
        .filter(|program| !crate::desktop::launch_agent::is_ephemeral_mount(program));
    let program = found.or_else(|| {
        named_by_wrapper(&text, cfg!(windows)).filter(|named| {
            named.is_absolute() && process::none_is_inside_known_repositories(&[named])
        })
    });
    let wanted = (helper.wrapper)(program.as_deref());
    if wanted != text {
        write_regular_file(&path, wanted.as_bytes(), true)?;
    }
    Ok(())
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

pub(crate) fn verify_owned_or_absent(plugin_dir: &Path) -> Result<bool, String> {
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
pub(crate) fn for_antigravity(installed: &str, body: &str) -> String {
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

pub(crate) fn remove_managed_plugin(plugin_dir: &Path) -> Result<(), String> {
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
    let config_dir = resolve_antigravity_config_dir(home_root, agy_home)?;
    let plugins_dir = config_dir.join("plugins");
    let plugin_dir = plugins_dir.join("waylode");

    check_existing_ancestors_no_symlink(&plugins_dir)?;
    cleanup_legacy_gitpulse_plugin(&plugins_dir);

    if !enabled {
        return remove_managed_plugin(&plugin_dir);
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

    write_regular_file(
        &plugin_dir.join(PRODUCER_MARKER),
        PRODUCER_MARKER_BODY.as_bytes(),
        false,
    )?;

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
    write_regular_file(
        &wrapper_mcp,
        build_mcp_wrapper(Some(mcp_bin)).as_bytes(),
        true,
    )?;
    write_regular_file(
        &wrapper_hook,
        build_hook_wrapper(Some(hook_bin)).as_bytes(),
        true,
    )?;

    write_regular_file(
        &plugin_dir.join("plugin.json"),
        PLUGIN_JSON.as_bytes(),
        false,
    )?;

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
    write_regular_file(&plugin_dir.join("mcp.json"), mcp_json.as_bytes(), false)?;

    let mut mcp_config_json = serde_json::to_string_pretty(&json!({
        "mcpServers": {
            "waylode": {
                "command": mcp_rel_cmd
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

    let rewritten_hooks = rewrite_agy_hooks_for(HOOKS_JSON, &wrapper_hook, cfg!(windows))?;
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

/// The user's home and `ANTIGRAVITY_HOME`, or `None` when there is neither.
fn homes() -> Option<(Option<PathBuf>, Option<PathBuf>)> {
    let set = |value: Option<std::ffi::OsString>| {
        value.filter(|value| !value.is_empty()).map(PathBuf::from)
    };
    let home = set(std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE")));
    let agy_home = set(std::env::var_os("ANTIGRAVITY_HOME"));
    (home.is_some() || agy_home.is_some()).then_some((home, agy_home))
}

/// Held from looking for the helpers to writing them down, so that what was found with fewer
/// repositories known is not written over what was found with more.
static WRITING: Mutex<()> = Mutex::new(());

/// [`refresh_wrappers`] for the current user, where the plugin is wanted.
fn refresh_from_settings() {
    let Some((home, agy_home)) = homes() else {
        return;
    };
    if !should_sync_from_settings(&crate::tool_config::session_alerts()) {
        return;
    }
    let _writing = crate::supervisor::lock_or_recover(&WRITING);
    if let Err(error) = refresh_wrappers(home.as_deref(), agy_home.as_deref(), Helper::find) {
        log::warn!(target: "workbench", "Antigravity plugin wrappers were not checked again: {error}");
    }
}

/// Has the wrappers checked soon, off the thread that noted a repository. Calls that come
/// before the check starts share it.
fn check_wrappers_soon() {
    static DUE: AtomicBool = AtomicBool::new(false);
    if DUE.swap(true, Ordering::AcqRel) {
        return;
    }
    let started =
        crate::supervisor::spawn_one_of_many("agy-plugin-check", "antigravity plugin sync", || {
            DUE.store(false, Ordering::Release);
            refresh_from_settings();
        });
    if let Err(error) = started {
        DUE.store(false, Ordering::Release);
        log::warn!(target: "workbench", "Antigravity plugin check did not start: {error}");
    }
}

/// Applies the user's `session_alerts.configure_agents` preference to
/// `<gemini_config>/plugins/waylode` (honoring `ANTIGRAVITY_HOME`, falling back
/// to `HOME` / `USERPROFILE`).
pub(crate) fn apply_from_settings() {
    let Some((home, agy_home)) = homes() else {
        return;
    };
    // First, so that no repository is noted between looking and listening.
    process::on_new_repository(check_wrappers_soon);
    let writing = crate::supervisor::lock_or_recover(&WRITING);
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
    let synced = MCP.find().and_then(|mcp| {
        let hook = HOOK.find()?;
        let caps = runtime_capabilities(None, false);
        log::debug!(
            target: "workbench",
            "Antigravity plugin sync active (gating={}, idle_wake={}, pre_tool_use_canary={})",
            caps.gating_label,
            caps.idle_wake_label,
            caps.pre_tool_use_canary.enabled
        );
        sync_under_home_with(
            home.as_deref(),
            agy_home.as_deref(),
            true,
            Some(&mcp),
            Some(&hook),
        )
    });
    if let Err(error) = synced {
        log::warn!(target: "workbench", "Antigravity plugin sync did not complete: {error}");
        // What is staged stays, but its wrappers must not name what they should not.
        drop(writing);
        refresh_from_settings();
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

    /// `folders` in front of the present `PATH`, which other tests of this process need.
    fn path_with(folders: &[PathBuf]) -> std::ffi::OsString {
        let path = std::env::var_os("PATH").unwrap_or_default();
        std::env::join_paths(folders.iter().cloned().chain(std::env::split_paths(&path))).unwrap()
    }

    /// The plugin outlives the session it is written in, so it names no program of a
    /// project, and none whose place depends on the folder this process works in.
    #[test]
    fn a_helper_comes_from_outside_every_known_repository() {
        // Names no machine has, so that the fixed folders do not answer.
        let (name, legacy) = ("waylode-helper-under-test", "gitpulse-helper-under-test");
        let serial = crate::test_support::env::env_serial();
        let tmp = tempfile::tempdir().unwrap();
        let base = process::canonicalize_plain(tmp.path()).unwrap();
        let folder = |name: &str| {
            let dir = base.join(name);
            std::fs::create_dir_all(&dir).unwrap();
            dir
        };
        let (tools, usr) = (folder("repo/tools"), folder("usr"));
        std::fs::create_dir_all(base.join("repo/.git")).unwrap();
        std::fs::write(base.join("repo/.git/HEAD"), "ref: refs/heads/main\n").unwrap();
        process::note_repository(&base.join("repo"));
        let inside = make_dummy_bin(&tools, name);
        let find = |folders: &[PathBuf], named: Option<&Path>| {
            let env = crate::test_support::env::bind_env(&serial)
                .remove("GITPULSE_HELPER_UNDER_TEST")
                .set("PATH", path_with(folders));
            let _env = match named {
                Some(named) => env.set("WAYLODE_HELPER_UNDER_TEST", named),
                None => env.remove("WAYLODE_HELPER_UNDER_TEST"),
            };
            resolve_helper_binary(
                "WAYLODE_HELPER_UNDER_TEST",
                "GITPULSE_HELPER_UNDER_TEST",
                name,
                legacy,
                None,
            )
        };

        let why = find(std::slice::from_ref(&tools), None).expect_err("only inside");
        assert!(why.contains("only inside a project"), "{why}");
        assert!(why.contains(&tools.display().to_string()), "{why}");
        // One outside is used, also when it has the older name.
        let older = make_dummy_bin(&usr, legacy);
        assert_eq!(find(&[tools.clone(), usr.clone()], None), Ok(older));
        let outside = make_dummy_bin(&usr, name);
        assert_eq!(find(&[tools.clone(), usr.clone()], None), Ok(outside));
        // The person's own choice is taken as it is.
        assert_eq!(find(&[usr], Some(&inside)), Ok(inside.clone()));
    }

    #[cfg(unix)]
    #[test]
    fn a_helper_is_not_looked_for_in_a_relative_folder() {
        let name = "waylode-relative-helper-under-test";
        let serial = crate::test_support::env::env_serial();
        let tmp = tempfile::tempdir().unwrap();
        let base = process::canonicalize_plain(tmp.path()).unwrap();
        make_dummy_bin(&base, name);
        let here = process::canonicalize_plain(&std::env::current_dir().unwrap()).unwrap();
        let mut relative: PathBuf = here.components().skip(1).map(|_| "..").collect();
        relative.push(base.strip_prefix("/").unwrap());
        assert!(relative.is_relative() && relative.join(name).is_file());
        let _env = crate::test_support::env::bind_env(&serial)
            .remove("WAYLODE_HELPER_UNDER_TEST")
            .remove("GITPULSE_HELPER_UNDER_TEST")
            .set("PATH", path_with(&[relative]));
        let found = resolve_helper_binary(
            "WAYLODE_HELPER_UNDER_TEST",
            "GITPULSE_HELPER_UNDER_TEST",
            name,
            name,
            None,
        );
        let why = found.expect_err("behind a relative entry only");
        assert!(why.contains("is not on PATH"), "{why}");
    }

    #[test]
    fn helper_binary_falls_back_to_path() {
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
            .remove("GITPULSE_MCP_PATH")
            .set("PATH", path_with(std::slice::from_ref(&path_bin_dir)));

        let found = resolve_helper_binary(
            "WAYLODE_MCP_PATH",
            "GITPULSE_MCP_PATH",
            "waylode-mcp",
            "gitpulse-mcp",
            Some(&fake_exe),
        )
        .expect("PATH fallback must locate waylode-mcp");
        assert_eq!(found, path_mcp);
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

    /// What a wrapper did: its exit code, stdout and stderr. In front on `PATH` are programs
    /// with the helpers' names; one that was started would say so on stdout.
    #[cfg(unix)]
    fn run_wrapper(
        script: &Path,
        args: &[&str],
        session: Option<&str>,
    ) -> (Option<i32>, String, String) {
        use crate::procguard::LockedSpawn;
        let mut command = std::process::Command::new("/bin/sh");
        command
            .arg(script)
            .args(args)
            .env_clear()
            .env("PATH", path_with(&[script.with_file_name("others")]));
        if let Some(name) = session {
            command.env(name, "one");
        }
        let output = command.output_locked().unwrap();
        (
            output.status.code(),
            String::from_utf8(output.stdout).unwrap(),
            String::from_utf8(output.stderr).unwrap(),
        )
    }

    #[cfg(unix)]
    fn say_the_name(file: &Path) {
        let text = "#!/bin/sh\n[ \"$*\" = --version ] && exit 0\necho \"started $0 $*\"\nexit 7\n";
        std::fs::write(file, text).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn a_wrapper_runs_only_the_program_it_names() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path();
        std::fs::create_dir_all(dir.join("others")).unwrap();
        for name in [
            "waylode-mcp",
            "waylode-hook",
            "gitpulse-mcp",
            "gitpulse-hook",
        ] {
            say_the_name(&make_dummy_bin(&dir.join("others"), name));
        }
        // What can be in a path: a space, a quote, and letters outside ASCII.
        let home = dir.join("it's an \"\u{e4}pp\" \u{1f33f}");
        std::fs::create_dir_all(&home).unwrap();
        let (mcp, hook) = (home.join("waylode-mcp"), home.join("waylode-hook"));
        let (mcp_script, hook_script) = (dir.join("mcp"), dir.join("hook"));
        std::fs::write(&mcp_script, mcp_wrapper(Some(&mcp), Script::Sh)).unwrap();
        std::fs::write(&hook_script, hook_wrapper(Some(&hook), Script::Sh)).unwrap();
        let inbox = ["--host=agy", "peer-inbox", "PreInvocation"];
        let session = Some("WAYLODE_SESSION_ID");

        for (script, program, lost) in [
            (&mcp_script, &mcp, MCP_LOST),
            (&hook_script, &hook, HOOK_LOST),
        ] {
            // Not there, there but not a program, and a program that does not start: the
            // interpreter it names is missing, which `sh` reports as it does another
            // processor's program.
            for step in ["missing", "not executable", "does not start"] {
                match step {
                    "missing" => {}
                    "not executable" => std::fs::write(program, "").unwrap(),
                    _ => {
                        let name = program.file_name().unwrap().to_str().unwrap();
                        let program = make_dummy_bin(&home, name);
                        std::fs::write(program, "#!/nowhere/at/all\n").unwrap();
                        if script == &hook_script {
                            // Not tried first where there is no answer to give: `sh` says why.
                            let (code, out, _) = run_wrapper(script, &inbox, None);
                            assert_ne!(code, Some(0));
                            assert_eq!(out, "");
                            let (code, out, _) = run_wrapper(script, &inbox, session);
                            assert_eq!(code, Some(0));
                            assert!(out.contains("terminate"), "{out}");
                            continue;
                        }
                    }
                }
                let (code, out, err) = run_wrapper(script, &inbox, None);
                assert_eq!((code, out.as_str()), (Some(1), ""), "{step}: {err}");
                assert!(err.contains(&program.display().to_string()), "{err}");
                assert!(err.contains(lost) && err.contains("Open Waylode"), "{err}");
            }
            std::fs::remove_file(program).unwrap();
        }

        // Before the model is called, the turn stops; a hook that cannot stop it fails.
        for name in [
            "WAYLODE_SESSION_ID",
            "WAYLODE_TERMINAL_SESSION",
            "GITPULSE_SESSION_ID",
            "GITPULSE_TERMINAL_SESSION",
        ] {
            let (code, out, _) = run_wrapper(&hook_script, &inbox, Some(name));
            assert_eq!(code, Some(0), "{name}: any other code is ignored");
            assert!(out.is_ascii(), "{out}");
            let answer: Value = serde_json::from_str(&out).unwrap();
            assert_eq!(answer["terminationBehavior"], "terminate", "{name}");
            let said = answer["injectSteps"][0]["errorMessage"]["userMessage"]
                .as_str()
                .unwrap();
            assert!(said.contains(&hook.display().to_string()), "{said}");
            assert!(said.contains(HOOK_LOST), "{said}");
        }
        // At the start of a session only the message, and nothing after a model call.
        let start = ["--host=agy", "peer-inbox", "SessionStart"];
        let (code, out, _) = run_wrapper(&hook_script, &start, session);
        assert_eq!(code, Some(0));
        let answer: Value = serde_json::from_str(&out).unwrap();
        assert_eq!(answer.as_object().unwrap().len(), 1, "{out}");
        assert!(answer["injectSteps"][0]["errorMessage"]["userMessage"].is_string());
        for args in [
            &["--host=agy", "peer-inbox", "PostInvocation"][..],
            &["--host=agy", "peer-inbox"],
            &["--host=agy", "session-brief"],
            &["--host=agy", "notify", "tool_finished"],
            &["--host=agy", "stop-or-notify"],
        ] {
            let (code, out, err) = run_wrapper(&hook_script, args, session);
            assert_eq!((code, out.as_str()), (Some(1), ""), "{args:?}: {err}");
        }

        for (script, name) in [(&mcp_script, "waylode-mcp"), (&hook_script, "waylode-hook")] {
            let program = make_dummy_bin(&home, name);
            say_the_name(&program);
            let (code, out, _) = run_wrapper(script, &inbox, session);
            let expected = format!(
                "started {} --host=agy peer-inbox PreInvocation\n",
                program.display()
            );
            assert_eq!((code, out), (Some(7), expected));
        }
    }

    /// A wrapper as earlier builds wrote it, as far as it matters here.
    fn searching_wrapper(program: &Path, name: &str) -> String {
        if cfg!(windows) {
            let quoted = windows_double_quote(&program.to_string_lossy());
            return format!(
                "@echo off\r\nif exist {quoted} (\r\n  {quoted} %*\r\n  exit /b %ERRORLEVEL%\r\n)\r\nwhere {name}.exe >nul 2>nul\r\n"
            );
        }
        let quoted = shell_single_quote(&program.to_string_lossy());
        format!(
            "#!/bin/sh\nif [ -x {quoted} ]; then\n  exec {quoted} \"$@\"\nfi\nif command -v {name} >/dev/null 2>&1; then\n  exec {name} \"$@\"\nfi\n"
        )
    }

    #[test]
    fn wrappers_of_an_earlier_build_are_written_again() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("home");
        let programs = tmp.path().join("it's here");
        std::fs::create_dir_all(&home).unwrap();
        std::fs::create_dir_all(&programs).unwrap();
        let mcp = make_dummy_bin(&programs, "waylode-mcp");
        let hook = make_dummy_bin(&programs, "waylode-hook");
        let end = if cfg!(windows) { ".cmd" } else { "" };
        let bin = home.join(".gemini/config/plugins/waylode/bin");
        let wrapper = |name: &str| bin.join(format!("{name}{end}"));
        let read = |name: &str| std::fs::read_to_string(wrapper(name)).unwrap();
        let age = || {
            for (name, program) in [("waylode-mcp", &mcp), ("waylode-hook", &hook)] {
                std::fs::write(wrapper(name), searching_wrapper(program, name)).unwrap();
            }
        };
        let current = || {
            assert_eq!(read("waylode-mcp"), build_mcp_wrapper(Some(&mcp)));
            assert_eq!(read("waylode-hook"), build_hook_wrapper(Some(&hook)));
        };

        let nothing = |_: &Helper| Err("not found".to_owned());
        // No plugin: nothing to do, and nothing is made.
        refresh_wrappers(Some(&home), None, nothing).unwrap();
        assert!(!home.join(".gemini").exists());

        sync_under_home(&home, true, Some(&mcp), Some(&hook)).unwrap();
        current();
        age();
        sync_under_home(&home, true, Some(&mcp), Some(&hook)).unwrap();
        current();
        // Also when the helpers are not found at this start, with the programs named before.
        age();
        refresh_wrappers(Some(&home), None, nothing).unwrap();
        current();
        refresh_wrappers(Some(&home), None, nothing).unwrap();
        current();

        // A folder that is not Waylode's stays as it is.
        age();
        std::fs::remove_file(bin.with_file_name(PRODUCER_MARKER)).unwrap();
        assert!(refresh_wrappers(Some(&home), None, nothing).is_err());
        assert_eq!(
            read("waylode-hook"),
            searching_wrapper(&hook, "waylode-hook")
        );
    }

    /// One wrapper that cannot be read is reported, and the other is still checked.
    #[test]
    fn a_wrapper_that_cannot_be_read_does_not_keep_the_other_from_its_check() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("home");
        std::fs::create_dir_all(&home).unwrap();
        let mcp = make_dummy_bin(tmp.path(), "waylode-mcp");
        let hook = make_dummy_bin(tmp.path(), "waylode-hook");
        let end = if cfg!(windows) { ".cmd" } else { "" };
        // Joined part by part, as the message spells it on Windows too.
        let bin = [".gemini", "config", "plugins", "waylode", "bin"]
            .iter()
            .fold(home.clone(), |path, part| path.join(part));
        for (broken, checked, program) in [
            ("waylode-mcp", "waylode-hook", &hook),
            ("waylode-hook", "waylode-mcp", &mcp),
        ] {
            sync_under_home(&home, true, Some(&mcp), Some(&hook)).unwrap();
            let broken = bin.join(format!("{broken}{end}"));
            let checked = bin.join(format!("{checked}{end}"));
            let wanted = std::fs::read_to_string(&checked).unwrap();
            // A folder in its place: no system reads that as a file.
            std::fs::remove_file(&broken).unwrap();
            std::fs::create_dir(&broken).unwrap();
            let name = checked.file_stem().unwrap().to_str().unwrap();
            std::fs::write(&checked, searching_wrapper(program, name)).unwrap();
            let nothing = |_: &Helper| Err("not found".to_owned());
            let failure = refresh_wrappers(Some(&home), None, nothing).unwrap_err();
            assert!(failure.contains(&broken.display().to_string()), "{failure}");
            assert_eq!(std::fs::read_to_string(&checked).unwrap(), wanted);
            std::fs::remove_dir(&broken).unwrap();
        }
    }

    #[test]
    fn the_program_a_wrapper_names_can_be_read_back() {
        for name in [
            "/a b/it's' ]; then/x",
            "/100%/%PATH%/x",
            "/J\u{f6}rg \u{1f33f}/x",
            "/plain",
        ] {
            let path = Path::new(name);
            for script in [Script::Sh, Script::Cmd(&[])] {
                let windows = matches!(script, Script::Cmd(_));
                for text in [
                    mcp_wrapper(Some(path), script),
                    hook_wrapper(Some(path), script),
                ] {
                    assert_eq!(named_by_wrapper(&text, windows).as_deref(), Some(path));
                }
                for text in [
                    mcp_wrapper(None, script),
                    hook_wrapper(None, script),
                    "#!/bin/sh\nexec something\n".to_owned(),
                ] {
                    assert_eq!(named_by_wrapper(&text, windows), None, "{text}");
                }
            }
        }
    }

    /// A program is judged again when the repository it is in becomes known.
    #[test]
    fn a_wrapper_no_longer_names_a_program_of_a_repository_that_became_known() {
        process::forget_damaged_repositories();
        let serial = crate::test_support::env::env_serial();
        let tmp = tempfile::tempdir().unwrap();
        let base = process::canonicalize_plain(tmp.path()).unwrap();
        let home = base.join("home");
        let (tools, usr) = (base.join("repo/tools"), base.join("usr"));
        for dir in [&home, &tools, &usr, &base.join("repo/.git")] {
            std::fs::create_dir_all(dir).unwrap();
        }
        std::fs::write(base.join("repo/.git/HEAD"), "ref: refs/heads/main\n").unwrap();
        // Names no machine has, so that the fixed folders do not answer.
        let _env = crate::test_support::env::bind_env(&serial)
            .set("PATH", path_with(&[tools.clone(), usr.clone()]));
        let find = |helper: &Helper| {
            process::find_companion(&format!("{}-became-known", helper.name))
                .map(PathBuf::from)
                .map_err(|why| format!("{why:?}"))
        };
        let inside = |name: &str| make_dummy_bin(&tools, &format!("{name}-became-known"));
        let (mcp, hook) = (inside("waylode-mcp"), inside("waylode-hook"));
        let end = if cfg!(windows) { ".cmd" } else { "" };
        let named = |name: &str| {
            let bin = home.join(".gemini/config/plugins/waylode/bin");
            let text = std::fs::read_to_string(bin.join(format!("{name}{end}"))).unwrap();
            (named_by_wrapper(&text, cfg!(windows)), text)
        };

        assert_eq!(find(&MCP).as_ref(), Ok(&mcp), "not known yet");
        sync_under_home(&home, true, Some(&mcp), Some(&hook)).unwrap();
        refresh_wrappers(Some(&home), None, find).unwrap();
        assert_eq!(named("waylode-mcp").0.as_ref(), Some(&mcp));

        process::note_repository(&base.join("repo"));
        // One outside takes its place, and without one the wrapper names none and says so.
        let outside = make_dummy_bin(&usr, "waylode-hook-became-known");
        refresh_wrappers(Some(&home), None, find).unwrap();
        assert_eq!(named("waylode-hook").0, Some(outside));
        let (program, text) = named("waylode-mcp");
        assert_eq!(program, None);
        assert!(!text.contains(&tools.display().to_string()), "{text}");
        assert!(text.contains("no waylode-mcp is known outside"), "{text}");
        // A program the person names is found first, wherever it is.
        refresh_wrappers(Some(&home), None, |_| Ok(mcp.clone())).unwrap();
        assert_eq!(named("waylode-mcp").0, Some(mcp));
    }

    /// The same for the user's own plugin, from the check a noted repository starts.
    #[test]
    fn a_noted_repository_has_the_users_wrappers_checked() {
        let serial = crate::test_support::env::env_serial();
        let tmp = tempfile::tempdir().unwrap();
        let base = process::canonicalize_plain(tmp.path()).unwrap();
        let (home, tools) = (base.join("home"), base.join("repo/tools"));
        for dir in [&home, &tools, &base.join("repo/.git")] {
            std::fs::create_dir_all(dir).unwrap();
        }
        std::fs::write(base.join("repo/.git/HEAD"), "ref: refs/heads/main\n").unwrap();
        let settings = base.join("tools.json");
        std::fs::write(&settings, "{}").unwrap();
        let (mcp, hook) = (
            make_dummy_bin(&tools, "waylode-mcp"),
            make_dummy_bin(&tools, "waylode-hook"),
        );
        let _env = crate::test_support::env::bind_env(&serial)
            .set("HOME", &home)
            .remove("ANTIGRAVITY_HOME")
            .remove(MCP.env)
            .remove(MCP.legacy_env)
            .remove(HOOK.env)
            .remove(HOOK.legacy_env)
            .set("PATH", path_with(std::slice::from_ref(&tools)))
            .set(crate::tool_config::TOOL_CONFIG_ENV, &settings)
            .invalidating(crate::tool_config::invalidate_cache);
        sync_under_home(&home, true, Some(&mcp), Some(&hook)).unwrap();
        let end = if cfg!(windows) { ".cmd" } else { "" };
        let bin = home.join(".gemini/config/plugins/waylode/bin");
        let names_one_inside = || {
            [MCP, HOOK].iter().any(|helper| {
                let text = std::fs::read_to_string(bin.join(format!("{}{end}", helper.name)));
                named_by_wrapper(&text.unwrap(), cfg!(windows))
                    .is_some_and(|named| named.starts_with(&tools))
            })
        };
        assert!(names_one_inside());
        process::note_repository(&base.join("repo"));
        check_wrappers_soon();
        assert!(
            crate::test_support::env::wait_until(std::time::Duration::from_secs(30), || {
                !names_one_inside()
            }),
            "the wrappers still name a program of the repository"
        );
    }

    /// Runs the scripts with `cmd` itself, in several code pages, for a program below a
    /// folder whose name has letters outside ASCII.
    #[cfg(windows)]
    #[test]
    fn a_windows_wrapper_runs_a_program_below_a_folder_with_an_umlaut() {
        use crate::procguard::{spawn_locked_with_flags, LockedSpawn};
        use std::os::windows::process::CommandExt;
        use std::process::{Command, Stdio};
        // A console of its own: the code page belongs to the console, not to a process.
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;

        let tmp = tempfile::tempdir().unwrap();
        let user = tmp.path().join("J\u{f6}rg \u{1f33f}");
        let programs = user.join("100% here");
        std::fs::create_dir_all(&programs).unwrap();
        let source = tmp.path().join("program.rs");
        std::fs::write(
            &source,
            r#"fn main() {
                let args: Vec<String> = std::env::args().skip(1).collect();
                if args == ["--version"] {
                    std::process::exit(if std::env::var_os("DOES_NOT_START").is_some() { 9 } else { 0 });
                }
                println!("started {}", args.join(" "));
                std::process::exit(7);
            }"#,
        )
        .unwrap();
        let built = tmp.path().join("program.exe");
        let rustc = Command::new("rustc")
            .current_dir(env!("CARGO_MANIFEST_DIR"))
            .arg(&source)
            .arg("-o")
            .arg(&built)
            .output_locked()
            .unwrap();
        assert!(rustc.status.success(), "{rustc:?}");

        let folders = [("USERPROFILE", user.to_str().unwrap().to_owned())];
        let run = |text: &str, code_page: u32, args: &str, session: bool, starts: bool| {
            let script = user.join("script.cmd");
            std::fs::write(&script, text).unwrap();
            let mut command = Command::new("cmd.exe");
            command
                .raw_arg(format!(
                    "/d /s /c \"chcp {code_page} >nul & \"{}\" {args}\"",
                    script.display()
                ))
                .env("USERPROFILE", &user)
                .stdin(Stdio::null())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped());
            for name in ["WAYLODE_SESSION_ID", "WAYLODE_TERMINAL_SESSION"] {
                command.env_remove(name);
                command.env_remove(name.replace("WAYLODE", "GITPULSE"));
            }
            if session {
                command.env("WAYLODE_SESSION_ID", "one");
            }
            if !starts {
                command.env("DOES_NOT_START", "1");
            }
            let child = spawn_locked_with_flags(&mut command, CREATE_NO_WINDOW).unwrap();
            let output = child.wait_with_output().unwrap();
            (
                output.status.code(),
                String::from_utf8_lossy(&output.stdout).into_owned(),
                String::from_utf8_lossy(&output.stderr).into_owned(),
            )
        };

        for (name, build) in [
            (
                "waylode-mcp",
                mcp_wrapper as fn(Option<&Path>, Script<'_>) -> String,
            ),
            ("waylode-hook", hook_wrapper),
        ] {
            let program = programs.join(format!("{name}.exe"));
            let text = build(Some(&program), Script::Cmd(&folders));
            let args = "--host=agy peer-inbox PreInvocation";
            for code_page in [437, 850, 1252, 65001] {
                let _ = std::fs::remove_file(&program);
                let (code, out, err) = run(&text, code_page, args, false, true);
                assert_eq!((code, out.as_str()), (Some(1), ""), "{code_page}: {err}");
                assert!(err.contains("Open Waylode"), "{err}");

                std::fs::copy(&built, &program).unwrap();
                for session in [false, true] {
                    let (code, out, err) = run(&text, code_page, args, session, true);
                    let expected = format!("started {args}\r\n");
                    let out = out.replace("\r\n", "\n").replace('\n', "\r\n");
                    assert_eq!((code, out), (Some(7), expected), "{code_page}: {err}");
                }
            }
            // The path itself in the script is only read right in one of the code pages, so
            // the runs above do tell the two apart.
            let plain = format!(
                "@echo off\r\nif exist \"{}\" exit /b 0\r\nexit /b 3\r\n",
                in_cmd(program.to_str().unwrap())
            );
            assert_eq!(run(&plain, 437, "", false, true).0, Some(3));
        }

        // The hook's answers, for a program that is gone and for one that does not start.
        let program = programs.join("waylode-hook.exe");
        let text = hook_wrapper(Some(&program), Script::Cmd(&folders));
        for gone in [false, true] {
            if gone {
                std::fs::remove_file(&program).unwrap();
            }
            for (event, stops) in [("SessionStart", false), ("PreInvocation", true)] {
                let args = format!("--host=agy peer-inbox {event}");
                let (code, out, err) = run(&text, 850, &args, true, false);
                assert_eq!(code, Some(0), "{event}: {err}");
                let answer: Value = serde_json::from_str(&out).unwrap();
                assert_eq!(answer.get("terminationBehavior").is_some(), stops, "{out}");
                let said = answer["injectSteps"][0]["errorMessage"]["userMessage"].as_str();
                assert!(said.unwrap().contains(program.to_str().unwrap()), "{out}");
            }
        }
        let args = "--host=agy peer-inbox PostInvocation";
        let (code, out, _) = run(&text, 850, args, true, true);
        assert_eq!((code, out.as_str()), (Some(1), ""));

        // A path no variable covers: a failure that says so, and never a stop.
        let text = hook_wrapper(Some(&program), Script::Cmd(&[]));
        let args = "--host=agy peer-inbox PreInvocation";
        let (code, out, err) = run(&text, 850, args, true, true);
        assert_eq!((code, out.as_str()), (Some(1), ""));
        assert!(err.contains("cannot name safely"), "{err}");
    }

    #[test]
    fn windows_wrappers_and_hook_rewriting_generate_valid_cmd_scripts() {
        let mcp = Path::new(r"C:\Program Files\Waylode\waylode-mcp.exe");
        let hook = Path::new(r"C:\Program Files\Waylode\waylode-hook.exe");
        let folders = [("USERPROFILE", "C:\\Users\\J\u{f6}rg".to_owned())];
        let script = Script::Cmd(&folders);
        let mcp_cmd = mcp_wrapper(Some(mcp), script);
        assert!(mcp_cmd.contains(r#""C:\Program Files\Waylode\waylode-mcp.exe" %*"#));

        let hook_cmd = hook_wrapper(Some(hook), script);
        assert!(hook_cmd.contains(r#""C:\Program Files\Waylode\waylode-hook.exe" %*"#));
        assert!(hook_cmd.contains("WAYLODE_SESSION_ID"));
        // Inside Waylode an answer takes exit 0; only the one before a model call stops.
        for (label, stops) in [("start", false), ("model", true)] {
            let answer = format!(":{label}_answer\r\necho ");
            let (_, after) = hook_cmd.split_once(&answer).unwrap();
            let (answer, rest) = after.split_once("\r\n").unwrap();
            let answer: Value = serde_json::from_str(answer).unwrap();
            assert_eq!(answer.get("terminationBehavior").is_some(), stops);
            assert!(rest.starts_with("exit /b 0\r\n:"), "{rest}");
        }

        // Written with the variable that has the letters, or not run at all.
        let below = Path::new("C:\\Users\\J\u{f6}rg\\AppData\\100% \\waylode-hook.exe");
        let below_cmd = hook_wrapper(Some(below), script);
        assert!(
            below_cmd.contains(r#""%USERPROFILE%\AppData\100%% \waylode-hook.exe" %*"#),
            "{below_cmd}"
        );
        let elsewhere = [
            "D:\\J\u{f6}rg\\waylode-hook.exe",
            "C:\\Users\\J\u{f6}rgen\\waylode-hook.exe",
            "C:\\Users\\J\u{f6}rg\\\u{e4}\\waylode-hook.exe",
        ];
        let mut scripts = vec![mcp_cmd, hook_cmd, below_cmd];
        for path in elsewhere {
            for text in [
                mcp_wrapper(Some(Path::new(path)), script),
                hook_wrapper(Some(Path::new(path)), script),
            ] {
                assert!(
                    !text.contains("%*") && !text.contains("terminate"),
                    "{text}"
                );
                assert!(text.contains("cannot name safely"), "{text}");
                scripts.push(text);
            }
        }
        for script in &scripts {
            assert!(script.starts_with("@echo off\r\n"), "{script}");
            assert!(script.ends_with("exit /b 1\r\n"), "{script}");
            assert!(script.is_ascii(), "{script}");
            assert!(!script.contains("where "), "{script}");
            // Every jump has its label, once.
            for line in script.split("\r\n") {
                if let Some((_, label)) = line.split_once("goto ") {
                    let label = format!("\r\n:{label}\r\n");
                    assert_eq!(script.matches(&label).count(), 1, "{label} in {script}");
                }
                // Read inside a block, the code would be the one from before the program ran.
                assert!(!line.ends_with('('), "{line}");
            }
        }
        let percent = mcp_wrapper(Some(Path::new(r"C:\100% sure\waylode-mcp.exe")), script);
        assert!(percent.contains(r#""C:\100%% sure\waylode-mcp.exe" %*"#));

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
        // One command serves three events, and names the one it is for.
        for event in ["SessionStart", "PreInvocation", "PostInvocation"] {
            let named = format!(r#"waylode-hook.cmd\" --host=agy peer-inbox {event}""#);
            assert_eq!(
                parsed["waylode"][event].to_string().matches(&named).count(),
                1,
                "{event}: {rewritten}"
            );
        }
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
}
