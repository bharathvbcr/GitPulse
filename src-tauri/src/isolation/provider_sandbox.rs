// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Step 1: Provider-first containment strategy resolver.
//!
//! Avoids double-sandboxing and macOS Keychain lockouts by delegating to each
//! provider's native sandbox when available while reporting capabilities honestly:
//! - `codex`: native `--sandbox` only (does NOT enforce Waylode `deny_read` or egress allowlists).
//! - `agy`: native `--sandbox` enforces terminal restrictions only (NOT filesystem/network isolation).
//! - `claude`: lane-scoped `--settings` JSON enabling BOTH Claude's Bash sandbox
//!   (`sandbox.enabled`, `failIfUnavailable`, `sandbox.filesystem.denyRead`/`denyWrite`,
//!   `sandbox.network.allowedDomains`) AND `permissions.deny` (`Read(...)`, `Edit(...)`,
//!   `Write(...)`, `WebFetch`) + `permissions.disableBypassPermissionsMode: "disable"`
//!   to cover non-Bash built-in tools (`Read`/`Edit`/`Write`/`WebFetch`), while keeping
//!   the outer `claude` process unsandboxed so macOS Keychain OAuth access remains intact.
//! - `grok` & raw shells: routed to Waylode's OS sandbox (`os_sandbox.rs`).

use crate::isolation::policy::{
    expand_protected_git_paths, expand_protected_home_paths, protected_record_dirs,
    resolve_git_toplevel, EgressMode, EgressPolicy, IsolationPolicy, IsolationPosture,
    IsolationSpawnSpec, SandboxOwner,
};
use crate::isolation::repo_env;
use serde_json::{json, Value};
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

/// Resolved Contained-posture launch strategy for a provider or login shell.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ContainedStrategy {
    pub owner: SandboxOwner,
    /// Extra CLI flags to append (or merge for `--settings`), excluding flags
    /// `terminal_command` already added for the chosen permission mode.
    pub extra_args: Vec<String>,
    /// When `owner == SandboxOwner::ProviderClaude`, holds the serialized JSON
    /// object suitable for `--settings` (containing both `"sandbox"` and `"permissions"`).
    pub claude_settings_json: Option<String>,
    /// Structured `"sandbox"` value for merging into an existing `--settings` JSON object.
    pub claude_sandbox_value: Option<Value>,
    /// Structured `"permissions"` value (`deny` + `disableBypassPermissionsMode: "disable"`).
    pub claude_permissions_value: Option<Value>,
    /// True ONLY for sandbox-less providers (`grok`) and raw shells.
    pub needs_os_sandbox: bool,
    /// Truthful note when the selected provider sandbox does not enforce all policy fields.
    pub degraded_reason: Option<String>,
    /// Spec handed to `SpawnRequest.isolation` for `terminal::mod` / `host::server`.
    pub spawn_spec: IsolationSpawnSpec,
}

impl ContainedStrategy {
    /// Returns all `--settings` key/value pairs to merge into a Claude launch's `--settings` object.
    pub fn claude_settings_entries(&self) -> Vec<(&'static str, Value)> {
        let mut out = Vec::new();
        if let Some(sb) = &self.claude_sandbox_value {
            out.push(("sandbox", sb.clone()));
        }
        if let Some(perms) = &self.claude_permissions_value {
            out.push(("permissions", perms.clone()));
        }
        out
    }
}

/// Normalizes a launcher/program path or name to its lowercase binary basename.
pub fn normalize_provider_name(program: Option<&str>) -> String {
    let raw = program.map(str::trim).unwrap_or_default();
    if raw.is_empty() {
        return "shell".to_owned();
    }
    Path::new(raw)
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or(raw)
        .to_ascii_lowercase()
}

fn collect_deny_read(policy: &IsolationPolicy, home_dir: Option<&Path>) -> Vec<String> {
    let mut deny_read = Vec::new();
    if let Some(home) = home_dir {
        for p in expand_protected_home_paths(home) {
            deny_read.push(p.to_string_lossy().into_owned());
        }
    } else {
        for rel in crate::isolation::policy::default_protected_home_rel_paths() {
            deny_read.push(format!("~/{rel}"));
        }
    }
    deny_read.extend(policy.deny_read.iter().cloned());
    dedup_strings(&mut deny_read);
    deny_read
}

fn collect_deny_write(
    repo_root: &Path,
    git_common_dir: Option<&Path>,
    policy: &IsolationPolicy,
) -> Result<Vec<String>, String> {
    let writable: Vec<PathBuf> = collect_allow_write(repo_root, policy)
        .iter()
        .map(PathBuf::from)
        .collect();
    let included = crate::isolation::git_guard::named_by_settings(repo_root, &writable)?;
    let mut deny_write: Vec<String> = expand_protected_git_paths(repo_root, git_common_dir)
        .into_iter()
        .chain(protected_record_dirs(Some(repo_root), git_common_dir))
        .chain(included.files)
        .chain(included.hooks)
        .map(|p| p.to_string_lossy().into_owned())
        .collect();
    deny_write.extend(policy.deny_write.iter().cloned());
    dedup_strings(&mut deny_write);
    Ok(deny_write)
}

pub(crate) fn collect_allow_write(repo_root: &Path, policy: &IsolationPolicy) -> Vec<String> {
    let mut allow_write = vec![repo_root.to_string_lossy().into_owned()];
    allow_write.extend(policy.writable_roots.iter().cloned());
    dedup_strings(&mut allow_write);
    allow_write
}

/// Builds Claude Code's `--settings` JSON object (`sandbox` + `permissions`).
///
/// Fails when a protected path has no deny-rule spelling Claude Code matches
/// (see [`build_claude_permissions_value`]).
pub fn build_claude_sandbox_settings(
    repo_root: &Path,
    git_common_dir: Option<&Path>,
    policy: &IsolationPolicy,
    home_dir: Option<&Path>,
) -> Result<Value, String> {
    let sandbox_value = build_claude_sandbox_value(repo_root, git_common_dir, policy, home_dir)?;
    let permissions_value =
        build_claude_permissions_value(repo_root, git_common_dir, policy, home_dir)?;
    Ok(json!({
        "sandbox": sandbox_value,
        "permissions": permissions_value,
    }))
}

/// Builds only the `"sandbox"` sub-object for Claude Code's `--settings`.
pub fn build_claude_sandbox_value(
    repo_root: &Path,
    git_common_dir: Option<&Path>,
    policy: &IsolationPolicy,
    home_dir: Option<&Path>,
) -> Result<Value, String> {
    let deny_read = collect_deny_read(policy, home_dir);
    let deny_write = collect_deny_write(repo_root, git_common_dir, policy)?;
    let allow_write = collect_allow_write(repo_root, policy);

    let allowed_domains: Vec<String> = match policy.egress.mode {
        EgressMode::DenyAll => Vec::new(),
        EgressMode::Allowlist => policy.egress.allowed_domains.clone(),
        EgressMode::Open => {
            if policy.egress.allowed_domains.is_empty() {
                vec!["*".to_owned()]
            } else {
                policy.egress.allowed_domains.clone()
            }
        }
    };

    Ok(json!({
        "enabled": true,
        "failIfUnavailable": true,
        "allowUnsandboxedCommands": false,
        "filesystem": {
            "denyRead": deny_read,
            "denyWrite": deny_write,
            "allowWrite": allow_write,
        },
        "network": {
            "allowedDomains": allowed_domains,
        }
    }))
}

fn claude_permission_path_pattern(path: &str) -> String {
    let norm = path.trim().trim_end_matches('/');
    if norm.starts_with('/') {
        // Per Claude Code permissions docs, a single leading `/` is relative to the
        // settings file; absolute filesystem paths require double leading `//`.
        format!("/{norm}")
    } else {
        norm.to_owned()
    }
}

/// `path` in the form Claude Code matches a permission rule against.
///
/// Claude Code's permissions documentation (code.claude.com/docs/en/permissions,
/// "How path patterns match"): "On Windows, paths are normalized to POSIX form
/// before matching. `C:\Users\alice` becomes `/c/Users/alice`". A rule written in
/// the native spelling does not start with `/`, so Claude Code reads it as
/// relative to the current directory: `Edit(C:\repo\.git\hooks/**)` denied
/// nothing at `C:\repo\.git\hooks`. Elsewhere the path is only trimmed, because
/// a `\\` is a filename character there.
///
/// An `Err` names a path that has no rule spelling Claude Code is documented to
/// match (see [`windows_rule_path`]); the caller refuses the lane rather than
/// emit a rule that protects nothing.
fn claude_rule_path(path: &str) -> Result<String, String> {
    let trimmed = path.trim();
    #[cfg(windows)]
    {
        windows_rule_path(trimmed)
    }
    #[cfg(not(windows))]
    {
        Ok(trimmed.to_owned())
    }
}

/// A Windows path in Claude Code's POSIX form: separators as `/`, and a drive
/// `C:` as `/c`. Anything without a drive (`~/.ssh`, a relative rule a policy
/// names) keeps its shape with `/` separators.
///
/// A verbatim `\\?\C:\...` (what `canonicalize` answers on Windows) is the same
/// drive path, so it loses the prefix whatever its length: a rule is text
/// Claude Code matches, not a path anything opens, so the legacy length limit
/// that keeps [`plain_path_text`](crate::engine::process::plain_path_text) from
/// dropping it does not apply.
///
/// Refused, because no documented rule spelling reaches them: a network share
/// (`\\server\share`, `\\?\UNC\...`), any other verbatim or device path
/// (`\\?\Volume{...}`, `\\.\...`), and the two paths that depend on a current
/// drive or directory: a drive-relative `C:dir`, and a rooted path with no
/// drive (`\Users\alice`, `/tmp`), which names that folder on whatever drive
/// is current. Written as they are, each would be a deny rule that matches
/// nothing (Claude Code spells every Windows path it checks with its drive),
/// so the lane would run believing it was protected.
///
/// String logic, so the rules are tested on every host.
#[cfg(any(windows, test))]
fn windows_rule_path(path: &str) -> Result<String, String> {
    let slashed = path.replace('\\', "/");
    let slashed = match slashed.strip_prefix("//?/") {
        Some(rest)
            if rest.as_bytes().first().is_some_and(u8::is_ascii_alphabetic)
                && rest.as_bytes().get(1) == Some(&b':')
                && matches!(rest.as_bytes().get(2), None | Some(b'/')) =>
        {
            rest.to_owned()
        }
        _ => slashed,
    };
    match slashed.as_bytes() {
        [drive, b':'] if drive.is_ascii_alphabetic() => {
            Ok(format!("/{}", drive.to_ascii_lowercase() as char))
        }
        [drive, b':', b'/', ..] if drive.is_ascii_alphabetic() => Ok(format!(
            "/{}{}",
            drive.to_ascii_lowercase() as char,
            &slashed[2..]
        )),
        [drive, b':', ..] if drive.is_ascii_alphabetic() => Err(format!(
            "{path} is relative to the current directory of drive {}:, which a Claude Code rule cannot name",
            drive.to_ascii_uppercase() as char
        )),
        [b'/', b'/', ..] => Err(format!(
            "{path} is a network or device path, which no Claude Code permission rule can name"
        )),
        [b'/', ..] => Err(format!(
            "{path} has no drive, so it names that folder on whichever drive is current, \
             which a Claude Code rule cannot name"
        )),
        _ => Ok(slashed),
    }
}

/// `dir` as the start of a Claude Code rule's path: `Read(/x)` meant from `dir`
/// is `Read(<this>/x)`.
///
/// An `Err` says why no rule can name the folder. A character that is part of
/// the pattern syntax would make the rule name something else.
pub(crate) fn claude_rule_folder(dir: &Path) -> Result<String, String> {
    let unusable = |why: &str| format!("the folder {} {why}", dir.display());
    let text = dir
        .to_str()
        .ok_or_else(|| unusable("has a name that is not Unicode text"))?;
    let path = claude_rule_path(text)?;
    if text.trim() != text
        || path.contains(['*', '?', '[', '\\'])
        || path.contains(char::is_control)
    {
        return Err(unusable(
            "has a character in its name that means something else in a Claude Code rule",
        ));
    }
    let pattern = claude_permission_path_pattern(&path);
    // The root itself: the rule's own `/` makes the second one.
    Ok(if pattern.is_empty() {
        "/".to_owned()
    } else {
        pattern
    })
}

/// Whether a deny rule also names `norm` itself (a file), not only what is
/// under it. `norm` is the rule's spelling; `native` is the path as the host
/// spells it, the one a filesystem check can open.
fn looks_like_file_path(norm: &str, native: &str) -> bool {
    norm.rsplit('/')
        .next()
        .is_some_and(repo_env::is_protected_dotenv_name)
        || norm.ends_with("/config")
        || norm.ends_with("/.git")
        || norm.ends_with("/commondir")
        || norm.ends_with("/config.worktree")
        || norm.ends_with("/.netrc")
        || norm.ends_with("/.git-credentials")
        || norm.ends_with("/.npmrc")
        || norm.ends_with("/.pypirc")
        || norm.ends_with("/config.json")
        || norm.ends_with("/credentials.toml")
        || norm.ends_with("/auth.json")
        || Path::new(native.trim().trim_end_matches('/')).is_file()
}

/// Builds the `"permissions"` sub-object for Claude Code's `--settings` so built-in
/// tools (`Read`, `Edit`, `Write`, `WebFetch`) outside the Bash sandbox are also
/// restricted and bypass mode cannot be activated inside a `Contained` lane.
///
/// Absolute filesystem paths use `//` prefix per Claude Code's permissions rule syntax
/// (whereas `sandbox.filesystem` uses single-slash absolute paths).
///
/// Fails closed: a protected path with no rule spelling Claude Code matches
/// (a network share on Windows, say) refuses the whole object, because a lane
/// started with that rule written anyway would be reported as contained while
/// the path stayed open.
pub fn build_claude_permissions_value(
    repo_root: &Path,
    git_common_dir: Option<&Path>,
    policy: &IsolationPolicy,
    home_dir: Option<&Path>,
) -> Result<Value, String> {
    let unspellable = |why: String| {
        format!(
            "Contained isolation cannot write a Claude Code deny rule: {why}. \
             The lane is refused rather than started with a rule that protects nothing."
        )
    };
    let deny_read = collect_deny_read(policy, home_dir);
    let deny_write = collect_deny_write(repo_root, git_common_dir, policy)?;
    let mut deny_rules = Vec::new();

    for path in &deny_read {
        let rule_path = claude_rule_path(path).map_err(unspellable)?;
        let norm = rule_path.trim_end_matches('/');
        if norm.is_empty() {
            continue;
        }
        let pat = claude_permission_path_pattern(norm);
        deny_rules.push(format!("Read({pat}/**)"));
        deny_rules.push(format!("Edit({pat}/**)"));
        deny_rules.push(format!("Write({pat}/**)"));
        if looks_like_file_path(norm, path) {
            deny_rules.push(format!("Read({pat})"));
            deny_rules.push(format!("Edit({pat})"));
            deny_rules.push(format!("Write({pat})"));
        }
    }

    for path in &deny_write {
        let rule_path = claude_rule_path(path).map_err(unspellable)?;
        let norm = rule_path.trim_end_matches('/');
        if norm.is_empty() {
            continue;
        }
        let pat = claude_permission_path_pattern(norm);
        deny_rules.push(format!("Edit({pat}/**)"));
        deny_rules.push(format!("Write({pat}/**)"));
        if looks_like_file_path(norm, path) {
            deny_rules.push(format!("Edit({pat})"));
            deny_rules.push(format!("Write({pat})"));
        }
    }

    if policy.egress.mode != EgressMode::Open {
        deny_rules.push("WebFetch".to_owned());
    }

    dedup_strings(&mut deny_rules);

    Ok(json!({
        "deny": deny_rules,
        "disableBypassPermissionsMode": "disable",
    }))
}

/// Scans raw caller-supplied CLI arguments for permission/sandbox bypass flags
/// (including Codex `danger-full-access` / `sandbox_mode=danger-full-access`, Claude
/// `--dangerously-skip-permissions` / `--permission-mode bypassPermissions`, and `--yolo`)
/// and refuses them under both `Contained` and `Container` postures.
pub fn reject_bypass_args(args: &[String]) -> Result<(), String> {
    let mut iter = args.iter().peekable();
    while let Some(arg) = iter.next() {
        let trimmed = arg.trim();
        let lower = trimmed.to_ascii_lowercase();
        if lower == "--" {
            break;
        }
        if matches!(
            lower.as_str(),
            "--dangerously-bypass-approvals-and-sandbox"
                | "--dangerously-skip-permissions"
                | "--yolo"
                | "--permission-mode=bypasspermissions"
        ) {
            return Err(format!(
                "Refusing bypass flag '{trimmed}' under isolated posture."
            ));
        }
        if lower == "--permission-mode" {
            if let Some(next) = iter.peek() {
                if next.trim().eq_ignore_ascii_case("bypasspermissions") {
                    return Err(
                        "Refusing '--permission-mode bypassPermissions' under isolated posture."
                            .into(),
                    );
                }
            }
        }
        if lower == "--sandbox" || lower == "-s" {
            if let Some(next) = iter.peek() {
                if is_danger_full_access_value(next) {
                    return Err(format!(
                        "Refusing '{trimmed} {}' under isolated posture.",
                        next.trim()
                    ));
                }
            }
        }
        if let Some(rest) = lower
            .strip_prefix("--sandbox=")
            .or_else(|| {
                lower
                    .strip_prefix("-s")
                    .map(|r| r.strip_prefix('=').unwrap_or(r))
            })
            .filter(|r| !r.is_empty())
        {
            if is_danger_full_access_value(rest) {
                return Err(format!(
                    "Refusing bypass flag '{trimmed}' under isolated posture."
                ));
            }
        }
        if let Some(rest) = lower
            .strip_prefix("--config=")
            .or_else(|| {
                lower
                    .strip_prefix("-c")
                    .map(|r| r.strip_prefix('=').unwrap_or(r))
            })
            .filter(|r| !r.is_empty())
        {
            if is_danger_full_access_config(rest) {
                return Err(format!(
                    "Refusing bypass config '{trimmed}' under isolated posture."
                ));
            }
        }
        if lower == "-c" || lower == "--config" {
            if let Some(next) = iter.peek() {
                if is_danger_full_access_config(next) {
                    return Err(format!(
                        "Refusing bypass config '{trimmed} {}' under isolated posture.",
                        next.trim()
                    ));
                }
            }
        }
    }
    Ok(())
}

fn is_danger_full_access_value(val: &str) -> bool {
    val.trim()
        .trim_matches(|c| matches!(c, '"' | '\''))
        .trim()
        .eq_ignore_ascii_case("danger-full-access")
}

fn is_danger_full_access_config(expr: &str) -> bool {
    let clean = expr.trim();
    let Some((k, v)) = clean.split_once('=') else {
        return false;
    };
    let key = k.trim().to_ascii_lowercase();
    let val = v
        .trim()
        .trim_matches('"')
        .trim_matches('\'')
        .to_ascii_lowercase();
    key == "sandbox_mode" && val == "danger-full-access"
}

/// Resolves the [`ContainedStrategy`] for launching `provider` under `Contained` posture.
///
/// Refuses `"bypass"` permission mode under `Contained` posture so an agent cannot
/// bypass its own sandbox while Waylode reports the session as Contained.
pub fn resolve_contained_strategy(
    provider: Option<&str>,
    permission_mode: Option<&str>,
    repo_root: &Path,
    git_common_dir: Option<&Path>,
    policy: &IsolationPolicy,
    home_dir: Option<&Path>,
) -> Result<ContainedStrategy, String> {
    let norm = normalize_provider_name(provider);
    let mode = permission_mode.map(str::trim).unwrap_or_default();

    if mode == "bypass" {
        return Err(
            "Permission mode 'bypass' cannot be combined with Contained isolation posture.".into(),
        );
    }
    if let Some(refusal) = claude_sandbox_unavailable(cfg!(windows), &norm) {
        return Err(refusal);
    }

    let effective_root = resolve_git_toplevel(repo_root).unwrap_or_else(|| repo_root.to_path_buf());
    let repo_root = effective_root.as_path();
    let repo_str = repo_root.to_string_lossy().into_owned();
    let common_str = git_common_dir.map(|p| p.to_string_lossy().into_owned());
    let env_gap = if repo_env::applies(policy, git_common_dir) {
        repo_env::NOT_HIDDEN_BY_PROVIDER
    } else {
        ""
    };

    match norm.as_str() {
        "codex" => {
            let extra_args = if matches!(mode, "inspect" | "ask" | "edit" | "preapproved") {
                Vec::new()
            } else {
                vec!["--sandbox".into(), "workspace-write".into()]
            };
            let degraded = Some(format!(
                "codex --sandbox enforces workspace-write containment only; custom deny_read and egress domain allowlists are not enforced by codex{env_gap}"
            ));
            Ok(ContainedStrategy {
                owner: SandboxOwner::ProviderCodex,
                extra_args,
                claude_settings_json: None,
                claude_sandbox_value: None,
                claude_permissions_value: None,
                needs_os_sandbox: false,
                degraded_reason: degraded.clone(),
                spawn_spec: IsolationSpawnSpec {
                    posture: IsolationPosture::Contained,
                    owner: SandboxOwner::ProviderCodex,
                    runtime: policy.runtime,
                    egress: EgressPolicy {
                        mode: EgressMode::Open,
                        ..Default::default()
                    },
                    limits: policy.limits.clone(),
                    repo_root: Some(repo_str),
                    git_common_dir: common_str,
                    deny_read: Vec::new(),
                    deny_write: Vec::new(),
                    allow_write: Vec::new(),
                    claude_settings_json: None,
                    devcontainer_path: None,
                    lane_id: None,
                    provider: Some(norm),
                    egress_proxy_addr: None,
                    egress_proxy_bridge_socket: None,
                    degraded_reason: degraded,
                    slirp4netns_verified: false,
                    scoped_git_signing: policy.scoped_git_signing,
                    signing_broker_endpoint: None,
                    scrub_agent_credentials: policy.scrub_agent_credentials,
                },
            })
        }
        "agy" => {
            let extra_args = if matches!(mode, "auto_review" | "preapproved") {
                Vec::new()
            } else {
                vec!["--sandbox".into()]
            };
            let degraded = Some(format!(
                "agy --sandbox enforces terminal restrictions only; filesystem deny_read/deny_write and egress domain allowlists are not enforced by agy{env_gap}"
            ));
            Ok(ContainedStrategy {
                owner: SandboxOwner::ProviderAgy,
                extra_args,
                claude_settings_json: None,
                claude_sandbox_value: None,
                claude_permissions_value: None,
                needs_os_sandbox: false,
                degraded_reason: degraded.clone(),
                spawn_spec: IsolationSpawnSpec {
                    posture: IsolationPosture::Contained,
                    owner: SandboxOwner::ProviderAgy,
                    runtime: policy.runtime,
                    egress: EgressPolicy {
                        mode: EgressMode::Open,
                        ..Default::default()
                    },
                    limits: policy.limits.clone(),
                    repo_root: Some(repo_str),
                    git_common_dir: common_str,
                    deny_read: Vec::new(),
                    deny_write: Vec::new(),
                    allow_write: Vec::new(),
                    claude_settings_json: None,
                    devcontainer_path: None,
                    lane_id: None,
                    provider: Some(norm),
                    egress_proxy_addr: None,
                    egress_proxy_bridge_socket: None,
                    degraded_reason: degraded,
                    slirp4netns_verified: false,
                    scoped_git_signing: policy.scoped_git_signing,
                    signing_broker_endpoint: None,
                    scrub_agent_credentials: policy.scrub_agent_credentials,
                },
            })
        }
        name if is_claude_provider(name, cfg!(windows)) => {
            let (hidden, env_note) = repo_env::with_hidden_env(policy, repo_root, git_common_dir);
            let policy = hidden.as_ref();
            let deny_read = collect_deny_read(policy, home_dir);
            let deny_write = collect_deny_write(repo_root, git_common_dir, policy)?;
            let allow_write = collect_allow_write(repo_root, policy);
            let sandbox_value =
                build_claude_sandbox_value(repo_root, git_common_dir, policy, home_dir)?;
            let permissions_value =
                build_claude_permissions_value(repo_root, git_common_dir, policy, home_dir)?;
            let settings_obj = json!({
                "sandbox": sandbox_value.clone(),
                "permissions": permissions_value.clone(),
            });
            let settings_json = settings_obj.to_string();
            Ok(ContainedStrategy {
                owner: SandboxOwner::ProviderClaude,
                extra_args: vec!["--settings".into(), settings_json.clone()],
                claude_settings_json: Some(settings_json.clone()),
                claude_sandbox_value: Some(sandbox_value),
                claude_permissions_value: Some(permissions_value),
                needs_os_sandbox: false,
                degraded_reason: env_note.clone(),
                spawn_spec: IsolationSpawnSpec {
                    posture: IsolationPosture::Contained,
                    owner: SandboxOwner::ProviderClaude,
                    runtime: policy.runtime,
                    egress: policy.egress.clone(),
                    limits: policy.limits.clone(),
                    repo_root: Some(repo_str),
                    git_common_dir: common_str,
                    deny_read,
                    deny_write,
                    allow_write,
                    claude_settings_json: Some(settings_json),
                    devcontainer_path: None,
                    lane_id: None,
                    provider: Some(norm),
                    egress_proxy_addr: None,
                    egress_proxy_bridge_socket: None,
                    degraded_reason: env_note,
                    slirp4netns_verified: false,
                    scoped_git_signing: policy.scoped_git_signing,
                    signing_broker_endpoint: None,
                    scrub_agent_credentials: policy.scrub_agent_credentials,
                },
            })
        }
        // `grok` and raw login shells have no provider-owned Bash sandbox -> Waylode OS sandbox.
        _ => {
            let (hidden, env_note) = repo_env::with_hidden_env(policy, repo_root, git_common_dir);
            let policy = hidden.as_ref();
            let deny_read = collect_deny_read(policy, home_dir);
            let deny_write = collect_deny_write(repo_root, git_common_dir, policy)?;
            let allow_write = collect_allow_write(repo_root, policy);
            let os_owner = platform_os_sandbox_owner()?;
            Ok(ContainedStrategy {
                owner: os_owner,
                extra_args: Vec::new(),
                claude_settings_json: None,
                claude_sandbox_value: None,
                claude_permissions_value: None,
                needs_os_sandbox: true,
                degraded_reason: env_note.clone(),
                spawn_spec: IsolationSpawnSpec {
                    posture: IsolationPosture::Contained,
                    owner: os_owner,
                    runtime: policy.runtime,
                    egress: policy.egress.clone(),
                    limits: policy.limits.clone(),
                    repo_root: Some(repo_str),
                    git_common_dir: common_str,
                    deny_read,
                    deny_write,
                    allow_write,
                    claude_settings_json: None,
                    devcontainer_path: None,
                    lane_id: None,
                    provider: Some(norm),
                    egress_proxy_addr: None,
                    egress_proxy_bridge_socket: None,
                    degraded_reason: env_note,
                    slirp4netns_verified: false,
                    scoped_git_signing: policy.scoped_git_signing,
                    signing_broker_endpoint: None,
                    scrub_agent_credentials: policy.scrub_agent_credentials,
                },
            })
        }
    }
}

/// Why Waylode refuses a Contained Claude lane on native Windows, said before
/// Claude Code starts.
///
/// The Claude strategy hands Claude Code `sandbox.failIfUnavailable: true`
/// ([`build_claude_sandbox_value`]), and Claude Code's sandboxing page says
/// "The sandbox runs on macOS, Linux, and WSL2. On native Windows, Claude Code
/// runs commands unsandboxed." and "with `failIfUnavailable` set, Claude Code
/// exits at startup on those machines". Launching it there only moved the
/// refusal into Claude Code's own exit. Waylode keeps the setting and does not
/// fall back to an unsandboxed Claude: it refuses here, so the lane is never
/// started and the person reads why.
pub(crate) const NATIVE_WINDOWS_CLAUDE_REFUSAL: &str =
    "Claude Code's sandbox does not run on native Windows (it runs only on macOS, Linux \
     and WSL2), and this lane's Contained isolation posture requires it, so Waylode did \
     not start the lane. To run it, start Waylode inside WSL2, where Claude Code's \
     sandbox is available, or change Waylode's isolation posture to Container (the lane \
     runs in a local container runtime such as Docker) or Native (no containment: only \
     Waylode's command and hook gates apply).";

/// Whether `provider` names Claude Code: `claude`, and on Windows also the
/// launcher names `claude.exe` / `.cmd` / `.bat` / `.ps1`. The one predicate
/// that both selects the Claude strategy in [`resolve_contained_strategy`] and
/// decides the native-Windows refusal, so a name cannot reach one and miss the
/// other.
///
/// It does not rely on its callers having normalized: it takes the file name
/// itself (after the last `/`, and on Windows also `\\`, where both separate
/// path components) and compares it lowercased, as [`normalize_provider_name`]
/// does, so a full program path in any case is recognised the same way.
fn is_claude_provider(provider: &str, windows: bool) -> bool {
    let file_name = provider
        .rsplit(|c: char| c == '/' || (windows && c == '\\'))
        .next()
        .unwrap_or(provider)
        .to_ascii_lowercase();
    if file_name == "claude" {
        return true;
    }
    if !windows {
        return false;
    }
    file_name
        .rsplit_once('.')
        .is_some_and(|(stem, ext)| stem == "claude" && matches!(ext, "exe" | "cmd" | "bat" | "ps1"))
}

/// The refusal for a Contained `provider` (as [`normalize_provider_name`]
/// spells it) when Claude Code's sandbox cannot run: on native Windows, for
/// every name [`is_claude_provider`] takes for Claude Code there.
///
/// `native_windows` is a parameter so the decision is tested on every host;
/// production passes `cfg!(windows)` (a Linux build under WSL2 is not native
/// Windows, and its Claude Code sandbox runs).
fn claude_sandbox_unavailable(native_windows: bool, provider: &str) -> Option<String> {
    (native_windows && is_claude_provider(provider, true))
        .then(|| NATIVE_WINDOWS_CLAUDE_REFUSAL.to_owned())
}

fn platform_os_sandbox_owner() -> Result<SandboxOwner, String> {
    if cfg!(target_os = "macos") {
        Ok(SandboxOwner::WaylodeSeatbelt)
    } else if cfg!(target_os = "linux") {
        Ok(SandboxOwner::WaylodeBwrap)
    } else {
        Err("OS-level Contained sandbox is unsupported on this operating system (use Container posture).".into())
    }
}

fn dedup_strings(items: &mut Vec<String>) {
    let mut seen = BTreeSet::new();
    items.retain(|item| !item.is_empty() && seen.insert(item.clone()));
}

/// Resolves `<git-common-dir>` from a repository, worktree, or subdirectory root without
/// shelling out when `.git` is a gitdir pointer file, falling back to `<toplevel>/.git`.
pub fn detect_git_common_dir_best_effort(repo_root: &Path) -> Option<PathBuf> {
    let toplevel = resolve_git_toplevel(repo_root).unwrap_or_else(|| repo_root.to_path_buf());
    let dot_git = toplevel.join(".git");
    if dot_git.is_dir() {
        return Some(dot_git);
    }
    if dot_git.is_file() {
        let content = std::fs::read_to_string(&dot_git).ok()?;
        let gitdir_raw = content.strip_prefix("gitdir:")?.trim();
        let gitdir = if Path::new(gitdir_raw).is_absolute() {
            PathBuf::from(gitdir_raw)
        } else {
            toplevel.join(gitdir_raw)
        };
        let commondir_file = gitdir.join("commondir");
        if commondir_file.is_file() {
            let rel = std::fs::read_to_string(&commondir_file).ok()?;
            let rel = rel.trim();
            let joined = if Path::new(rel).is_absolute() {
                PathBuf::from(rel)
            } else {
                gitdir.join(rel)
            };
            return Some(crate::engine::process::canonicalize_plain(&joined).unwrap_or(joined));
        }
        return Some(gitdir);
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::isolation::policy::EgressPolicy;

    #[test]
    fn provider_first_never_nests_os_sandbox_on_codex_claude_or_agy() {
        let repo = Path::new("/tmp/repo");
        let common = Path::new("/tmp/main-repo/.git");
        let policy = IsolationPolicy {
            posture: IsolationPosture::Contained,
            ..Default::default()
        };

        for provider in ["codex", "claude", "agy", "/usr/local/bin/codex"] {
            let resolved = resolve_contained_strategy(
                Some(provider),
                Some("edit"),
                repo,
                Some(common),
                &policy,
                Some(Path::new("/Users/test")),
            );
            // Native Windows refuses Claude before any strategy exists: its
            // sandbox does not run there.
            if cfg!(windows) && provider == "claude" {
                assert_eq!(
                    resolved.err().as_deref(),
                    Some(NATIVE_WINDOWS_CLAUDE_REFUSAL)
                );
                continue;
            }
            let strategy = resolved.expect("provider strategy");
            assert!(
                strategy.owner.is_provider_owned(),
                "{provider} should be provider-owned, got {:?}",
                strategy.owner
            );
            assert!(
                !strategy.needs_os_sandbox,
                "{provider} must never nest outer OS sandbox"
            );
        }

        if cfg!(any(target_os = "macos", target_os = "linux")) {
            for target in [Some("grok"), Some("/bin/zsh"), None] {
                let strategy = resolve_contained_strategy(
                    target,
                    None,
                    repo,
                    Some(common),
                    &policy,
                    Some(Path::new("/Users/test")),
                )
                .expect("os sandbox strategy");
                assert!(strategy.owner.is_waylode_os_sandbox());
                assert!(strategy.needs_os_sandbox);
            }
        }
    }

    #[test]
    fn codex_and_agy_do_not_overreport_unenforced_fs_or_egress_isolation() {
        let repo = Path::new("/tmp/repo");
        let common = Path::new("/tmp/main-repo/.git");
        let policy = IsolationPolicy {
            posture: IsolationPosture::Contained,
            egress: EgressPolicy {
                mode: EgressMode::Allowlist,
                allowed_domains: vec!["api.openai.com".into()],
                ..Default::default()
            },
            deny_read: vec!["/Users/test/.corporate-secret".into()],
            ..Default::default()
        };

        for provider in ["codex", "agy"] {
            let strategy = resolve_contained_strategy(
                Some(provider),
                Some("edit"),
                repo,
                Some(common),
                &policy,
                Some(Path::new("/Users/test")),
            )
            .unwrap();
            assert!(strategy.spawn_spec.deny_read.is_empty());
            assert!(strategy.spawn_spec.deny_write.is_empty());
            assert!(strategy.spawn_spec.allow_write.is_empty());
            assert_eq!(strategy.spawn_spec.egress.mode, EgressMode::Open);
            assert!(strategy.degraded_reason.is_some());
            assert!(strategy.spawn_spec.effective().degraded_reason.is_some());
        }
    }

    #[test]
    fn claude_settings_json_enforces_bash_sandbox_and_permissions_deny_without_keychain_block() {
        // Windows paths on Windows: a drive-less `/tmp/...` is relative to the
        // current drive there, and no rule can name it (windows_rule_path).
        #[cfg(not(windows))]
        let (repo, common, home) = (
            Path::new("/tmp/wt-lane"),
            Path::new("/tmp/main-repo/.git"),
            Path::new("/Users/alice"),
        );
        #[cfg(windows)]
        let (repo, common, home) = (
            Path::new(r"C:\tmp\wt-lane"),
            Path::new(r"C:\tmp\main-repo\.git"),
            Path::new(r"C:\Users\alice"),
        );
        let policy = IsolationPolicy {
            posture: IsolationPosture::Contained,
            egress: EgressPolicy {
                mode: EgressMode::Allowlist,
                allowed_domains: vec!["api.anthropic.com".into(), "crates.io".into()],
                ..Default::default()
            },
            ..Default::default()
        };

        let resolved = resolve_contained_strategy(
            Some("claude"),
            Some("edit"),
            repo,
            Some(common),
            &policy,
            Some(home),
        );
        #[cfg(not(windows))]
        let parsed: Value = {
            let strategy = resolved.expect("claude strategy");
            assert_eq!(strategy.owner, SandboxOwner::ProviderClaude);
            let raw = strategy
                .claude_settings_json
                .as_deref()
                .expect("settings json");
            serde_json::from_str(raw).expect("valid json")
        };
        // Native Windows refuses the lane before Claude Code starts. The
        // settings it would carry are still built by the same function, so the
        // rule spelling below is checked there too.
        #[cfg(windows)]
        let parsed: Value = {
            assert_eq!(
                resolved.err().as_deref(),
                Some(NATIVE_WINDOWS_CLAUDE_REFUSAL)
            );
            build_claude_sandbox_settings(repo, Some(common), &policy, Some(home))
                .expect("settings")
        };
        assert_eq!(parsed["sandbox"]["enabled"], true);
        assert_eq!(parsed["sandbox"]["failIfUnavailable"], true);
        assert_eq!(parsed["sandbox"]["allowUnsandboxedCommands"], false);

        // Built-in tool permissions.deny (double leading `//` for absolute paths!) + disableBypassPermissionsMode
        assert_eq!(
            parsed["permissions"]["disableBypassPermissionsMode"],
            "disable"
        );
        let perm_deny: Vec<&str> = parsed["permissions"]["deny"]
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v.as_str().unwrap())
            .collect();
        // On Windows in Claude Code's POSIX form: `C:\Users\alice` is `/c/Users/alice`.
        #[cfg(not(windows))]
        let (home_rule, wt_rule, main_rule) = ("//Users/alice", "//tmp/wt-lane", "//tmp/main-repo");
        #[cfg(windows)]
        let (home_rule, wt_rule, main_rule) =
            ("//c/Users/alice", "//c/tmp/wt-lane", "//c/tmp/main-repo");
        for rule in [
            format!("Read({home_rule}/.ssh/**)"),
            format!("Edit({home_rule}/.ssh/**)"),
            format!("Write({home_rule}/.ssh/**)"),
            format!("Edit({wt_rule}/.git/hooks/**)"),
            format!("Write({wt_rule}/.git/hooks/**)"),
            format!("Edit({main_rule}/.git/config)"),
            format!("Write({main_rule}/.git/config)"),
        ] {
            assert!(perm_deny.contains(&rule.as_str()), "{rule}: {perm_deny:?}");
        }
        assert!(perm_deny.contains(&"WebFetch"));
        assert!(
            !perm_deny.iter().any(|r| {
                r.starts_with("Read(/Users/")
                    || r.starts_with("Edit(/tmp/")
                    || r.starts_with("Write(/tmp/")
            }),
            "single-slash absolute paths must never be emitted in permissions.deny: {perm_deny:?}"
        );

        // The sandbox block keeps the host's own spelling. Claude Code's
        // sandboxing page: "The sandbox runs on macOS, Linux, and WSL2. On native
        // Windows, Claude Code runs commands unsandboxed." So there is no
        // Windows form to write.
        #[cfg(not(windows))]
        let (wt_hooks, wt_config, main_hooks, main_config, ssh) = (
            "/tmp/wt-lane/.git/hooks",
            "/tmp/wt-lane/.git/config",
            "/tmp/main-repo/.git/hooks",
            "/tmp/main-repo/.git/config",
            "/Users/alice/.ssh",
        );
        #[cfg(windows)]
        let (wt_hooks, wt_config, main_hooks, main_config, ssh) = (
            r"C:\tmp\wt-lane\.git\hooks",
            r"C:\tmp\wt-lane\.git\config",
            r"C:\tmp\main-repo\.git\hooks",
            r"C:\tmp\main-repo\.git\config",
            r"C:\Users\alice\.ssh",
        );
        let deny_write: Vec<&str> = parsed["sandbox"]["filesystem"]["denyWrite"]
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v.as_str().unwrap())
            .collect();
        assert!(deny_write.contains(&wt_hooks), "{deny_write:?}");
        assert!(deny_write.contains(&wt_config), "{deny_write:?}");
        assert!(deny_write.contains(&main_hooks), "{deny_write:?}");
        assert!(deny_write.contains(&main_config), "{deny_write:?}");

        let deny_read: Vec<&str> = parsed["sandbox"]["filesystem"]["denyRead"]
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v.as_str().unwrap())
            .collect();
        assert!(deny_read.contains(&ssh), "{deny_read:?}");
        assert!(!deny_read.iter().any(|p| p.contains("Keychain")));

        let domains: Vec<&str> = parsed["sandbox"]["network"]["allowedDomains"]
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v.as_str().unwrap())
            .collect();
        assert_eq!(domains, vec!["api.anthropic.com", "crates.io"]);
    }

    /// Claude Code matches a permission rule against a POSIX form of the path
    /// on Windows (`C:\Users\alice` becomes `/c/Users/alice`). Before this, the
    /// deny rules carried `C:\Users\alice\.ssh/**`, which Claude Code reads as
    /// relative to the current directory, so they denied nothing.
    #[test]
    fn a_windows_path_is_written_in_the_form_claude_code_matches() {
        let rule = |path: &str| windows_rule_path(path).unwrap();
        assert_eq!(rule(r"C:\Users\alice\.ssh"), "/c/Users/alice/.ssh");
        assert_eq!(
            claude_permission_path_pattern(&rule(r"D:\repo\.git\hooks")),
            "//d/repo/.git/hooks"
        );
        assert_eq!(rule("C:"), "/c");
        assert_eq!(rule(r"c:\"), "/c/");
        // Paths that are not rooted keep their shape, with `/` separators.
        assert_eq!(rule(r"~\.aws"), "~/.aws");
        assert_eq!(rule("~/.aws"), "~/.aws");
        assert_eq!(rule("secrets"), "secrets");
        // The spelling `canonicalize` answers is the same drive path, at any
        // length.
        assert_eq!(rule(r"\\?\C:\Users\alice\.ssh"), "/c/Users/alice/.ssh");
        let long = format!(r"\\?\C:\{}", "d".repeat(300));
        assert_eq!(rule(&long), format!("/c/{}", "d".repeat(300)));
    }

    /// A path no documented rule spelling reaches is refused, not written as a
    /// rule that matches nothing. Before this, `\\?\Volume{...}` became the dead
    /// rule `//?/Volume{...}` and a share `\\server\share` became `///server/share`.
    #[test]
    fn a_windows_path_no_rule_can_name_is_refused() {
        for path in [
            r"\\server\share\repo\.git\hooks",
            r"\\?\UNC\server\share\repo",
            r"\\?\Volume{0123}\repo",
            r"\\.\pipe\x",
            "//server/share/repo",
            "C:repo",
            r"\Users\alice\.ssh",
            r"/Users/alice\.ssh",
            "/tmp/wt-lane/.git/hooks",
        ] {
            let refused = windows_rule_path(path).unwrap_err();
            assert!(refused.contains(path), "{path}: {refused}");
        }
    }

    /// On Windows, settings whose protected paths have no rule spelling are
    /// refused whole: their deny rules could protect nothing. A volume-GUID path
    /// stands in for a share, so the test never waits on a network lookup.
    #[cfg(windows)]
    #[test]
    fn claude_settings_with_a_path_no_rule_can_name_are_refused() {
        let repo = r"\\?\Volume{00000000-0000-0000-0000-000000000000}\repo";
        let policy = IsolationPolicy {
            posture: IsolationPosture::Contained,
            ..Default::default()
        };
        let refused = build_claude_permissions_value(
            Path::new(repo),
            None,
            &policy,
            Some(Path::new(r"C:\Users\alice")),
        )
        .unwrap_err();
        assert!(
            refused.contains("cannot write a Claude Code deny rule"),
            "{refused}"
        );
        assert!(refused.contains(repo), "{refused}");
        // The settings object the Claude strategy hands over refuses the same
        // way, rather than carrying the permissions it could not write.
        let whole = build_claude_sandbox_settings(
            Path::new(repo),
            None,
            &policy,
            Some(Path::new(r"C:\Users\alice")),
        )
        .unwrap_err();
        assert_eq!(whole, refused);
        // A rooted path with no drive is refused the same way.
        let driveless = build_claude_permissions_value(
            Path::new(r"C:\repo"),
            None,
            &IsolationPolicy {
                deny_read: vec![r"\Users\alice\.ssh".to_owned()],
                ..policy.clone()
            },
            Some(Path::new(r"C:\Users\alice")),
        )
        .unwrap_err();
        assert!(driveless.contains("has no drive"), "{driveless}");
    }

    /// Claude Code's sandbox does not run on native Windows and the Claude
    /// strategy requires it (`failIfUnavailable`), so Waylode refuses there,
    /// under every name Windows launches Claude Code by, and nowhere else.
    #[test]
    fn a_contained_claude_lane_is_refused_by_waylode_on_native_windows_only() {
        for name in [
            "claude",
            "claude.exe",
            "claude.cmd",
            "claude.bat",
            "claude.ps1",
        ] {
            assert_eq!(
                claude_sandbox_unavailable(true, name).as_deref(),
                Some(NATIVE_WINDOWS_CLAUDE_REFUSAL),
                "{name}"
            );
            assert_eq!(claude_sandbox_unavailable(false, name), None, "{name}");
        }
        for other in [
            "codex",
            "codex.exe",
            "agy",
            "grok",
            "shell",
            "claude-dev",
            "claude.sh",
        ] {
            assert_eq!(claude_sandbox_unavailable(true, other), None, "{other}");
        }
        // The provider is normalized first: any case, any directory, with or
        // without a launcher extension.
        for program in [
            "CLAUDE.EXE",
            "Claude",
            "/opt/bin/Claude.Cmd",
            "/usr/local/bin/claude",
        ] {
            let provider = normalize_provider_name(Some(program));
            assert_eq!(
                claude_sandbox_unavailable(true, &provider).as_deref(),
                Some(NATIVE_WINDOWS_CLAUDE_REFUSAL),
                "{program}"
            );
        }
        // One predicate: every name the refusal takes is a name that selects
        // the Claude strategy on Windows, and off Windows only `claude` does.
        for name in [
            "claude",
            "claude.exe",
            "claude.cmd",
            "claude.bat",
            "claude.ps1",
        ] {
            assert!(is_claude_provider(name, true), "{name}");
            assert_eq!(is_claude_provider(name, false), name == "claude", "{name}");
        }
        // Un-normalized program paths are recognised too: the predicate takes
        // the file name itself. Before this, `rsplit_once('.')` ran on the whole
        // string and missed `C:\...\bin\claude.exe`.
        for path in [
            r"C:\Users\alice\.local\bin\claude.exe",
            r"C:\Users\alice\.local\bin\Claude.EXE",
            r"C:\Users\alice\.local\bin\claude",
            "C:/tools/claude.cmd",
        ] {
            assert!(is_claude_provider(path, true), "{path}");
            assert_eq!(
                claude_sandbox_unavailable(true, path).as_deref(),
                Some(NATIVE_WINDOWS_CLAUDE_REFUSAL),
                "{path}"
            );
        }
        assert!(is_claude_provider("/usr/local/bin/Claude", false));
        // Off Windows a backslash is part of the file name, and no extension
        // names Claude Code.
        assert!(!is_claude_provider(r"C:\bin\claude", false));
        assert!(!is_claude_provider("/usr/local/bin/claude.exe", false));
        assert!(!is_claude_provider(r"C:\bin\claude-dev.exe", true));
        for said in [
            "Claude Code's sandbox does not run on native Windows",
            "only on macOS, Linux and WSL2",
            "Contained isolation posture requires it",
            "Waylode did not start the lane",
            "start Waylode inside WSL2",
            "Container",
            "Native (no containment",
        ] {
            assert!(NATIVE_WINDOWS_CLAUDE_REFUSAL.contains(said), "{said}");
        }
    }

    /// On native Windows the refusal comes from Waylode, before Claude Code is
    /// launched, whether the provider is named or given as a program path.
    /// Before this the strategy was built with `failIfUnavailable` and Claude
    /// Code exited at startup.
    #[cfg(windows)]
    #[test]
    fn a_contained_claude_lane_is_not_started_on_native_windows() {
        let policy = IsolationPolicy {
            posture: IsolationPosture::Contained,
            ..Default::default()
        };
        for provider in [
            "claude",
            "Claude",
            r"C:\Users\alice\.local\bin\claude.exe",
            r"C:\Users\alice\.local\bin\CLAUDE.EXE",
            r"C:\Users\alice\.local\bin\claude",
            r"C:\Users\alice\AppData\Roaming\npm\claude.cmd",
        ] {
            let refused = resolve_contained_strategy(
                Some(provider),
                Some("edit"),
                Path::new(r"C:\repo"),
                None,
                &policy,
                Some(Path::new(r"C:\Users\alice")),
            )
            .err();
            assert_eq!(
                refused.as_deref(),
                Some(NATIVE_WINDOWS_CLAUDE_REFUSAL),
                "{provider}"
            );
        }
    }

    /// Off Windows a rule path is the policy's path, trimmed: a `\\` there is a
    /// filename character and `C:` a directory name.
    #[cfg(not(windows))]
    #[test]
    fn a_rule_path_is_the_host_path_off_windows() {
        for path in [
            "/Users/alice/.ssh",
            r"/tmp/odd\name",
            "C:/x",
            "~/.aws",
            "//net/x",
        ] {
            assert_eq!(claude_rule_path(path).unwrap(), path);
        }
        assert_eq!(claude_rule_path("  /tmp/x  ").unwrap(), "/tmp/x");
    }

    /// `.env` files reach every rule list only when the switch is on, and a
    /// provider that cannot hide them says so.
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    #[test]
    fn dotenv_files_are_hidden_only_when_asked_and_the_gap_is_said() {
        let tmp = tempfile::tempdir().unwrap();
        let repo = tmp.path().canonicalize().unwrap().join("repo");
        std::fs::create_dir_all(repo.join("api")).unwrap();
        crate::test_support::git_in(&repo, &["init", "-q"]);
        std::fs::write(repo.join("api/.env.local"), "A=1\n").unwrap();
        let common = repo.join(".git");
        let resolve = |provider: &str, policy: &IsolationPolicy| {
            resolve_contained_strategy(
                Some(provider),
                Some("edit"),
                &repo,
                Some(&common),
                policy,
                Some(tmp.path()),
            )
            .unwrap()
        };
        let off = IsolationPolicy {
            posture: IsolationPosture::Contained,
            ..Default::default()
        };
        let on = IsolationPolicy {
            protect_repo_env: true,
            scrub_agent_credentials: true,
            ..off.clone()
        };
        let excepted = IsolationPolicy {
            repo_env_readable: vec![common.to_string_lossy().into_owned()],
            ..on.clone()
        };
        // The first is not there yet, and still has a rule.
        let files = [repo.join(".env"), repo.join("api/.env.local")];
        for (policy, hidden) in [(&off, false), (&on, true), (&excepted, false)] {
            let claude = resolve("claude", policy);
            let settings: Value =
                serde_json::from_str(claude.claude_settings_json.as_deref().unwrap()).unwrap();
            let has = |list: &Value, item: &str| list.as_array().unwrap().iter().any(|v| v == item);
            let grok = resolve("grok", policy).spawn_spec;
            for file in &files {
                let file = file.to_string_lossy().into_owned();
                let denied = &settings["sandbox"]["filesystem"]["denyRead"];
                assert_eq!(has(denied, &file), hidden, "{file}");
                let rules = &settings["permissions"]["deny"];
                assert_eq!(has(rules, &format!("Read(/{file})")), hidden, "{file}");
                assert_eq!(grok.deny_read.contains(&file), hidden, "{file}");
            }
            for provider in ["codex", "agy"] {
                let strategy = resolve(provider, policy);
                let said = strategy.degraded_reason.unwrap();
                assert_eq!(said.contains(".env"), hidden, "{said}");
                assert_eq!(
                    strategy.spawn_spec.scrub_agent_credentials,
                    policy.scrub_agent_credentials
                );
            }
            assert_eq!(claude.degraded_reason, None);
        }
    }

    #[test]
    fn bypass_mode_and_raw_bypass_flags_are_refused() {
        let policy = IsolationPolicy {
            posture: IsolationPosture::Contained,
            ..Default::default()
        };
        let err = resolve_contained_strategy(
            Some("claude"),
            Some("bypass"),
            Path::new("/tmp/repo"),
            None,
            &policy,
            None,
        )
        .unwrap_err();
        assert!(err.contains("bypass"));

        for flag_list in [
            vec!["--dangerously-bypass-approvals-and-sandbox".to_owned()],
            vec!["--dangerously-skip-permissions".to_owned()],
            vec![
                "--permission-mode".to_owned(),
                "bypassPermissions".to_owned(),
            ],
            vec!["--permission-mode=bypassPermissions".to_owned()],
            vec!["--sandbox".to_owned(), "danger-full-access".to_owned()],
            vec!["--sandbox=danger-full-access".to_owned()],
            vec!["-s".to_owned(), "danger-full-access".to_owned()],
            vec!["-s=danger-full-access".to_owned()],
            vec!["-sdanger-full-access".to_owned()],
            vec!["--sandbox=\"danger-full-access\"".to_owned()],
            vec!["--sandbox".to_owned(), "'danger-full-access'".to_owned()],
            vec!["-s".to_owned(), "DANGER-FULL-ACCESS".to_owned()],
            vec!["-s=\"danger-full-access\"".to_owned()],
            vec![
                "-c".to_owned(),
                "sandbox_mode=danger-full-access".to_owned(),
            ],
            vec!["-c=sandbox_mode=danger-full-access".to_owned()],
            vec!["-c=sandbox_mode=\"danger-full-access\"".to_owned()],
            vec![
                "--config".to_owned(),
                "sandbox_mode=\"danger-full-access\"".to_owned(),
            ],
            vec!["--config=sandbox_mode=danger-full-access".to_owned()],
            vec!["--yolo".to_owned()],
        ] {
            assert!(
                reject_bypass_args(&flag_list).is_err(),
                "expected refusal for {flag_list:?}"
            );
        }
        assert!(reject_bypass_args(&["--permission-mode".into(), "acceptEdits".into()]).is_ok());
        assert!(reject_bypass_args(&["-s".into(), "workspace-write".into()]).is_ok());
        assert!(reject_bypass_args(&["--sandbox=\"read-only\"".into()]).is_ok());
        assert!(reject_bypass_args(&["-s".into(), "workspace-write".into()]).is_ok());
        assert!(reject_bypass_args(&["-s=read-only".into()]).is_ok());
        assert!(reject_bypass_args(&["--settings".into(), "foo".into()]).is_ok());
        assert!(reject_bypass_args(&["--ask-for-approval".into(), "never".into()]).is_ok());
        assert!(
            reject_bypass_args(&["--".into(), "-s".into(), "danger-full-access".into()]).is_ok()
        );
    }

    /// A `~` path reaches each sandbox as the absolute path, in the spelling it
    /// matches: Seatbelt a plain path, Claude Code's rules a `//` one.
    #[cfg(unix)]
    #[test]
    fn expanded_policy_paths_reach_the_os_sandbox_and_claude_rules() {
        let home = tempfile::tempdir().unwrap();
        let home = home.path().canonicalize().unwrap();
        let repo = tempfile::tempdir().unwrap();
        // A file whose name says nothing: the rule for the file itself needs the
        // expanded path, which is the one that can be looked at.
        std::fs::write(home.join("corp-token"), "").unwrap();
        let mut policy = IsolationPolicy {
            posture: IsolationPosture::Contained,
            deny_read: vec!["~/corp-token".into()],
            deny_write: vec!["~/ro".into()],
            writable_roots: vec!["~/work".into()],
            ..Default::default()
        };
        crate::isolation::policy::expand_policy_paths(&mut policy, Some(&home)).unwrap();

        let resolve = |provider: &str| {
            resolve_contained_strategy(
                Some(provider),
                Some("edit"),
                repo.path(),
                None,
                &policy,
                Some(&home),
            )
            .unwrap()
        };
        let token = home.join("corp-token").to_string_lossy().into_owned();
        let ro = home.join("ro").to_string_lossy().into_owned();
        let work = home.join("work").to_string_lossy().into_owned();

        let spec = resolve("grok").spawn_spec;
        let profile = crate::isolation::os_sandbox::build_macos_sbpl_profile(&spec).unwrap();
        for path in [&token, &ro, &work] {
            assert!(profile.contains(&format!("(subpath \"{path}\")")), "{path}");
        }
        assert!(!profile.contains('~'), "{profile}");

        let claude = resolve("claude");
        let settings = claude.claude_settings_json.unwrap();
        let settings: Value = serde_json::from_str(&settings).unwrap();
        let has = |list: &Value, item: &str| list.as_array().unwrap().iter().any(|v| v == item);
        let files = &settings["sandbox"]["filesystem"];
        assert!(has(&files["denyRead"], &token), "{files}");
        assert!(has(&files["denyWrite"], &ro), "{files}");
        assert!(has(&files["allowWrite"], &work), "{files}");
        let deny = &settings["permissions"]["deny"];
        assert!(has(deny, &format!("Read(/{token})")), "{deny}");
        assert!(has(deny, &format!("Edit(/{ro}/**)")), "{deny}");
    }
}
