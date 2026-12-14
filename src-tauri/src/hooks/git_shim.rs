//! Transparent opt-in `git` shim via `lease-bin`.
//!
//! When opted in (`tool_config::git_shim_enabled()` or `WAYLODE_GIT_SHIM_ENABLED=1`),
//! `<config>/lease-bin/git` symlinks to `waylode-hook`. Managed terminals and
//! agent sessions that prepend `lease-bin` to `PATH` route `git` invocations
//! through this shim:
//!
//! * Read-only and non-gated subcommands (`status`, `diff`, `log`, `rev-parse`,
//!   `fetch`, `branch`, etc.) bypass all scanning and immediately `exec` the
//!   real `git` binary with near-zero startup overhead.
//! * `commit`, `push`, and annotated `tag` invocations run `crate::leak_scan`
//!   (including staged diffs, `-a`/`--all` tracked working-tree diffs, commit
//!   messages, and annotated tag messages) **even when `--no-verify` is passed**
//!   before `exec`ing the real `git` binary.
//! * Recursion is prevented by `WAYLODE_GIT_SHIM_HELD=1`: if already set, the
//!   shim immediately `exec`s the real `git` binary.
//! * An explicit human-only override token (`WAYLODE_GIT_SHIM_OVERRIDE`) is
//!   honored ONLY when it matches a single-use, unexpired token file written by
//!   the desktop app under `<config>/git-shim-override/<token>.json`. Arbitrary
//!   environment values set by an autonomous agent are rejected.

use std::ffi::{OsStr, OsString};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use super::lease_env::{
    BIN_ENV, GIT_SHIM_ENABLED_ENV, GIT_SHIM_HELD_ENV, GIT_SHIM_OVERRIDE_ENV, LEGACY_BIN_ENV,
};
use super::lease_wrapper::{exec, finish, resolve_program};
use crate::engine::git_cli::{find_git_root, git};
use crate::leak_scan::range::{guard_push, PushRefs};
use crate::leak_scan::staged::{guard_commit_with_message, guard_tag_message, Policy};
use crate::leak_scan::{parse_patch, Tally};
use crate::sysload::lease;

/// Explicit subcommand invocation: `waylode-hook git-shim [--] <git args...>`.
pub const SUBCOMMAND: &str = "git-shim";

/// Directory under `<config>` storing single-use desktop-issued human override tokens.
const OVERRIDE_DIR_NAME: &str = "git-shim-override";

/// Maximum lifetime of a desktop-issued human override token (seconds).
const OVERRIDE_TTL_SECS: u64 = 120;

/// On-disk record for a single-use human override token issued by the desktop app.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HumanOverrideRecord {
    pub token: String,
    pub issued_by: String,
    pub expires_at_unix_s: u64,
}

fn unix_now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

fn is_valid_override_token_format(token: &str) -> bool {
    token.len() == 64
        && token
            .bytes()
            .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

/// Issues a single-use human override token stored under `<config>/git-shim-override/`.
///
/// Called ONLY from desktop human-confirmation UI paths — never from agent or
/// MCP tool handlers.
pub fn issue_human_override_token(config_dir: &Path) -> Result<String, String> {
    let mut raw = [0u8; 32];
    getrandom::fill(&mut raw).map_err(|e| format!("failed to generate override token: {e}"))?;
    let mut token = String::with_capacity(64);
    for b in raw {
        use std::fmt::Write as _;
        let _ = write!(&mut token, "{b:02x}");
    }
    let dir = config_dir.join(OVERRIDE_DIR_NAME);
    super::advisory_once::private_dir(&dir)?;
    let record = HumanOverrideRecord {
        token: token.clone(),
        issued_by: "desktop_human".to_string(),
        expires_at_unix_s: unix_now_secs().saturating_add(OVERRIDE_TTL_SECS),
    };
    let path = dir.join(format!("{token}.json"));
    let json = serde_json::to_vec(&record)
        .map_err(|e| format!("failed to serialize override token: {e}"))?;
    std::fs::write(&path, json).map_err(|e| format!("failed to write override token: {e}"))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600));
    }
    Ok(token)
}

/// Verifies and consumes a desktop-issued human override token. Returns `true`
/// ONLY when `token` matches an existing, unexpired, desktop-issued token file,
/// which is atomically claimed via rename before reading so concurrent callers
/// can never accept the same token twice.
pub fn consume_human_override_token(config_dir: &Path, token: &str) -> bool {
    if !is_valid_override_token_format(token) {
        return false;
    }
    let dir = config_dir.join(OVERRIDE_DIR_NAME);
    let path = dir.join(format!("{token}.json"));
    let mut nonce = [0u8; 8];
    let _ = getrandom::fill(&mut nonce);
    let claim_id = u64::from_le_bytes(nonce);
    let claimed = dir.join(format!(
        ".{token}.{}.{claim_id:016x}.claimed",
        std::process::id()
    ));
    // Atomically claim the token file so at most one concurrent invocation can read it.
    if std::fs::rename(&path, &claimed).is_err() {
        return false;
    }
    let bytes = std::fs::read(&claimed);
    let _ = std::fs::remove_file(&claimed);
    let Ok(bytes) = bytes else {
        return false;
    };
    let Ok(record) = serde_json::from_slice::<HumanOverrideRecord>(&bytes) else {
        return false;
    };
    record.token == token
        && record.issued_by == "desktop_human"
        && record.expires_at_unix_s >= unix_now_secs()
}

/// Returns `Some(args)` when this process was invoked as the `git` shim
/// (either via argv[0] basename `"git"` or `waylode-hook git-shim [--] <args>`).
pub fn invocation(argv: &[OsString]) -> Option<Vec<OsString>> {
    let name = Path::new(argv.first()?)
        .file_name()?
        .to_string_lossy()
        .into_owned();
    if name == "git" {
        return Some(argv[1..].to_vec());
    }
    if argv.get(1).map(OsString::as_os_str) != Some(OsStr::new(SUBCOMMAND)) {
        return None;
    }
    let rest = &argv[2..];
    let rest = match rest.first() {
        Some(first) if first == "--" => &rest[1..],
        _ => rest,
    };
    Some(rest.to_vec())
}

/// Parsed top-level git invocation: effective working directory (honoring `-C`),
/// optional `--git-dir` / `--work-tree`, subcommand name, and the subcommand's own arguments.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedGitInvocation {
    pub effective_dir: PathBuf,
    pub git_dir: Option<PathBuf>,
    pub work_tree: Option<PathBuf>,
    pub subcommand: Option<String>,
    pub sub_args: Vec<String>,
    pub help_or_version: bool,
}

fn resolve_dir_arg(base: &Path, dir: &str) -> PathBuf {
    let p = Path::new(dir);
    if p.is_absolute() {
        p.to_path_buf()
    } else {
        base.join(p)
    }
}

/// Parses git's global options (`-C <dir>`, `-c <k=v>`, `--git-dir <dir>`, etc.)
/// to identify the subcommand and effective working directory.
pub fn parse_git_invocation(cwd: &Path, args: &[String]) -> ParsedGitInvocation {
    let mut effective_dir = cwd.to_path_buf();
    let mut git_dir: Option<PathBuf> = None;
    let mut work_tree: Option<PathBuf> = None;
    let mut i = 0usize;
    while i < args.len() {
        let arg = args[i].as_str();
        if matches!(arg, "-h" | "--help" | "--version" | "-v") {
            return ParsedGitInvocation {
                effective_dir,
                git_dir,
                work_tree,
                subcommand: None,
                sub_args: Vec::new(),
                help_or_version: true,
            };
        }
        if arg == "-C" {
            if let Some(dir) = args.get(i + 1) {
                effective_dir = resolve_dir_arg(&effective_dir, dir);
                i += 2;
                continue;
            }
            break;
        }
        if let Some(dir) = arg.strip_prefix("-C") {
            if !dir.is_empty() {
                effective_dir = resolve_dir_arg(&effective_dir, dir);
                i += 1;
                continue;
            }
        }
        if arg == "--git-dir" {
            if let Some(dir) = args.get(i + 1) {
                git_dir = Some(resolve_dir_arg(&effective_dir, dir));
                i += 2;
                continue;
            }
            break;
        }
        if let Some(dir) = arg.strip_prefix("--git-dir=") {
            git_dir = Some(resolve_dir_arg(&effective_dir, dir));
            i += 1;
            continue;
        }
        if arg == "--work-tree" {
            if let Some(dir) = args.get(i + 1) {
                work_tree = Some(resolve_dir_arg(&effective_dir, dir));
                i += 2;
                continue;
            }
            break;
        }
        if let Some(dir) = arg.strip_prefix("--work-tree=") {
            work_tree = Some(resolve_dir_arg(&effective_dir, dir));
            i += 1;
            continue;
        }
        // Global flags taking a separate value argument.
        if matches!(
            arg,
            "-c" | "--namespace" | "--super-prefix" | "--config-env" | "--exec-path"
        ) {
            i += 2;
            continue;
        }
        if arg.starts_with('-') {
            i += 1;
            continue;
        }
        return ParsedGitInvocation {
            effective_dir,
            git_dir,
            work_tree,
            subcommand: Some(arg.to_string()),
            sub_args: args[i + 1..].to_vec(),
            help_or_version: false,
        };
    }
    ParsedGitInvocation {
        effective_dir,
        git_dir,
        work_tree,
        subcommand: None,
        sub_args: Vec::new(),
        help_or_version: false,
    }
}

/// Whether `subcommand` is one of the mutating commands the shim intercepts.
pub fn is_gated_subcommand(subcommand: Option<&str>) -> bool {
    matches!(subcommand, Some("commit" | "push" | "tag"))
}

/// Known built-in non-gated git subcommands that can fast-path directly to
/// real `git` without checking git alias config.
fn is_known_non_gated_builtin(subcommand: Option<&str>) -> bool {
    matches!(
        subcommand,
        Some(
            "add"
                | "apply"
                | "bisect"
                | "blame"
                | "branch"
                | "cat-file"
                | "check-ignore"
                | "checkout"
                | "cherry-pick"
                | "clean"
                | "clone"
                | "config"
                | "describe"
                | "diff"
                | "fetch"
                | "for-each-ref"
                | "grep"
                | "help"
                | "init"
                | "log"
                | "ls-files"
                | "ls-remote"
                | "ls-tree"
                | "merge"
                | "merge-base"
                | "mv"
                | "pull"
                | "rebase"
                | "reflog"
                | "remote"
                | "reset"
                | "restore"
                | "rev-list"
                | "rev-parse"
                | "rm"
                | "shortlog"
                | "show"
                | "stash"
                | "status"
                | "submodule"
                | "switch"
                | "symbolic-ref"
                | "version"
                | "worktree"
        )
    )
}

fn say_stderr(line: &str) {
    let _ = writeln!(std::io::stderr(), "{line}");
}

fn shim_is_opted_in() -> bool {
    // Once opted in via persisted desktop config, do not allow an untrusted
    // environment variable (`WAYLODE_GIT_SHIM_ENABLED=0`) to disable the gate.
    if crate::tool_config::git_shim_enabled() {
        return true;
    }
    if let Ok(val) = std::env::var(GIT_SHIM_ENABLED_ENV) {
        let lower = val.trim().to_ascii_lowercase();
        if matches!(lower.as_str(), "1" | "true" | "yes" | "on") {
            return true;
        }
    }
    false
}

/// Runs the `git` shim if this process was started as `git` or `waylode-hook git-shim`.
pub fn maybe_run() -> Option<i32> {
    let argv: Vec<OsString> = std::env::args_os().collect();
    let args = invocation(&argv)?;
    Some(run(&args))
}

/// Environment for the final `exec` of real `git`: strips both the single-use
/// override token and any internal held marker so child hooks (e.g.
/// `post-commit` running `git push --no-verify`) are still gated.
fn env_for_real_git() -> Vec<(OsString, OsString)> {
    std::env::vars_os()
        .filter(|(k, _)| {
            k != OsStr::new(GIT_SHIM_OVERRIDE_ENV) && k != OsStr::new(GIT_SHIM_HELD_ENV)
        })
        .collect()
}

/// Resolves the repository root for a parsed git invocation, honoring
/// `--git-dir`, `--work-tree`, `GIT_DIR`, and `-C`.
fn resolve_repo_root(parsed: &ParsedGitInvocation) -> Option<PathBuf> {
    if parsed.git_dir.is_some()
        || parsed.work_tree.is_some()
        || std::env::var_os("GIT_DIR").is_some()
    {
        let mut cmd = std::process::Command::new("git");
        cmd.current_dir(&parsed.effective_dir);
        if let Some(ref gd) = parsed.git_dir {
            cmd.arg("--git-dir").arg(gd);
        }
        if let Some(ref wt) = parsed.work_tree {
            cmd.arg("--work-tree").arg(wt);
        }
        if let Ok(out) = cmd.args(["rev-parse", "--show-toplevel"]).output() {
            if out.status.success() {
                let s = String::from_utf8_lossy(&out.stdout).trim().to_string();
                if !s.is_empty() {
                    return Some(PathBuf::from(s));
                }
            }
        }
        let mut bare_cmd = std::process::Command::new("git");
        bare_cmd.current_dir(&parsed.effective_dir);
        if let Some(ref gd) = parsed.git_dir {
            bare_cmd.arg("--git-dir").arg(gd);
        }
        if let Ok(out) = bare_cmd.args(["rev-parse", "--absolute-git-dir"]).output() {
            if out.status.success() {
                let s = String::from_utf8_lossy(&out.stdout).trim().to_string();
                if !s.is_empty() {
                    return Some(PathBuf::from(s));
                }
            }
        }
    }
    find_git_root(&parsed.effective_dir)
}

/// Looks up `alias.<subcommand>` in git config (with `lease-bin` already stripped
/// from `PATH`) and expands it if it targets a gated subcommand.
fn resolve_git_alias(parsed: &ParsedGitInvocation) -> Result<Option<ParsedGitInvocation>, String> {
    let Some(ref sub) = parsed.subcommand else {
        return Ok(None);
    };
    let key = format!("alias.{sub}");
    let Ok(out) = std::process::Command::new("git")
        .current_dir(&parsed.effective_dir)
        .args(["config", "--get", &key])
        .output()
    else {
        return Ok(None);
    };
    if !out.status.success() {
        return Ok(None);
    }
    let expansion = String::from_utf8_lossy(&out.stdout).trim().to_string();
    if expansion.is_empty() {
        return Ok(None);
    }
    if expansion.starts_with('!') {
        let lower = expansion.to_ascii_lowercase();
        if lower.contains("commit") || lower.contains("push") || lower.contains("tag") {
            return Err(format!(
                "Git alias `{sub}` runs a shell command (`!`) that may invoke commit/push/tag and cannot be scanned by the secret gate; run git directly instead."
            ));
        }
        return Ok(None);
    }
    let mut expanded_args: Vec<String> = expansion.split_whitespace().map(str::to_string).collect();
    expanded_args.extend(parsed.sub_args.iter().cloned());
    let mut reparsed = parse_git_invocation(&parsed.effective_dir, &expanded_args);
    if reparsed.git_dir.is_none() {
        reparsed.git_dir = parsed.git_dir.clone();
    }
    if reparsed.work_tree.is_none() {
        reparsed.work_tree = parsed.work_tree.clone();
    }
    Ok(Some(reparsed))
}

fn run(args: &[OsString]) -> i32 {
    let config = crate::tool_config::default_config_dir();
    let own_exe = std::env::current_exe().unwrap_or_default();
    let mut skip: Vec<PathBuf> = Vec::new();
    if let Some(config) = &config {
        skip.push(lease::bin_dir(config));
    }
    if let Some(bin) = crate::env_compat::var_os_compat(BIN_ENV, LEGACY_BIN_ENV) {
        skip.push(PathBuf::from(bin));
    }
    let real =
        std::env::var_os("PATH").and_then(|path| resolve_program("git", &path, &skip, &own_exe));
    let Some(real) = real else {
        say_stderr(
            "waylode-hook git-shim: no real `git` found on PATH (past Waylode's own link); nothing was run",
        );
        return 127;
    };

    let words: Vec<String> = args
        .iter()
        .map(|a| a.to_string_lossy().into_owned())
        .collect();
    let cwd = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
    let mut parsed = parse_git_invocation(&cwd, &words);

    // Read-only / known non-gated built-in commands (`status`, `diff`, `log`,
    // `rev-parse`, etc.) pass straight through immediately with zero overhead.
    if parsed.help_or_version || is_known_non_gated_builtin(parsed.subcommand.as_deref()) {
        return finish(exec(&real, "git", args, env_for_real_git()), &real);
    }

    // Opt-in gate: if the git shim is not enabled, pass straight through.
    if !shim_is_opted_in() {
        return finish(exec(&real, "git", args, env_for_real_git()), &real);
    }

    let original_path = std::env::var_os("PATH");
    let gate_path = original_path.as_deref().map(|p| {
        let filtered: Vec<PathBuf> = std::env::split_paths(p)
            .filter(|dir| !skip.iter().any(|s| s == dir))
            .collect();
        std::env::join_paths(filtered).unwrap_or_else(|_| p.to_os_string())
    });

    // Strip lease-bin from PATH in this process before spawning internal `git`
    // commands (alias lookup / leak_scan), so they invoke the real `git` binary
    // directly without recursing through the shim.
    // SAFETY: `waylode-hook` in git-shim mode is single-threaded before exec.
    unsafe {
        if let Some(ref p) = gate_path {
            std::env::set_var("PATH", p);
        }
    }

    // Resolve git aliases if the subcommand is not directly gated.
    if !is_gated_subcommand(parsed.subcommand.as_deref()) {
        match resolve_git_alias(&parsed) {
            Ok(Some(expanded)) if is_gated_subcommand(expanded.subcommand.as_deref()) => {
                parsed = expanded;
            }
            Ok(_) => {
                if let Some(orig) = original_path {
                    unsafe {
                        std::env::set_var("PATH", orig);
                    }
                }
                return finish(exec(&real, "git", args, env_for_real_git()), &real);
            }
            Err(reason) => {
                say_stderr(&reason);
                return 1;
            }
        }
    }

    // Human-only desktop-issued override token check.
    if let Ok(token) = std::env::var(GIT_SHIM_OVERRIDE_ENV) {
        if !token.is_empty() {
            if config
                .as_deref()
                .is_some_and(|cfg| consume_human_override_token(cfg, &token))
            {
                if let Some(orig) = original_path {
                    unsafe {
                        std::env::set_var("PATH", orig);
                    }
                }
                say_stderr(
                    "waylode git-shim: proceeding past secret scan on desktop human-approved override",
                );
                return finish(exec(&real, "git", args, env_for_real_git()), &real);
            }
            say_stderr(
                "waylode git-shim: ignoring invalid or expired override token; enforcing secret scan",
            );
        }
    }

    let sub = parsed.subcommand.as_deref().unwrap_or("");
    let gate_result = match sub {
        "commit" => gate_commit(&parsed),
        "push" => gate_push(&parsed),
        "tag" => gate_tag(&parsed.effective_dir, &parsed.sub_args),
        _ => Ok(()),
    };

    // Restore original PATH before execing real git.
    if let Some(orig) = original_path {
        unsafe {
            std::env::set_var("PATH", orig);
        }
    }

    if let Err(reason) = gate_result {
        say_stderr(&reason);
        return 1;
    }

    finish(exec(&real, "git", args, env_for_real_git()), &real)
}

#[derive(Debug, Default)]
struct CommitArgs {
    messages: Vec<String>,
    reuse_revs: Vec<String>,
    all_tracked: bool,
    include_mode: bool,
    patch_or_interactive: bool,
    dry_run: bool,
    help: bool,
    pathspecs: Vec<String>,
}

fn parse_commit_args(effective_dir: &Path, sub_args: &[String]) -> Result<CommitArgs, String> {
    let mut out = CommitArgs::default();
    let mut i = 0usize;
    let mut after_double_dash = false;
    while i < sub_args.len() {
        let arg = sub_args[i].as_str();
        if after_double_dash {
            out.pathspecs.push(arg.to_string());
            i += 1;
            continue;
        }
        if arg == "--" {
            after_double_dash = true;
            i += 1;
            continue;
        }
        if matches!(arg, "-h" | "--help") {
            out.help = true;
            return Ok(out);
        }
        if matches!(arg, "--dry-run") {
            out.dry_run = true;
            i += 1;
            continue;
        }
        if matches!(arg, "-a" | "--all") {
            out.all_tracked = true;
            i += 1;
            continue;
        }
        if matches!(arg, "-i" | "--include") {
            out.include_mode = true;
            i += 1;
            continue;
        }
        if matches!(arg, "-p" | "--patch" | "--interactive") {
            out.patch_or_interactive = true;
            i += 1;
            continue;
        }
        if matches!(arg, "-m" | "--message") {
            if let Some(msg) = sub_args.get(i + 1) {
                out.messages.push(msg.clone());
                i += 2;
                continue;
            }
        }
        if let Some(msg) = arg.strip_prefix("--message=") {
            out.messages.push(msg.to_string());
            i += 1;
            continue;
        }
        if let Some(msg) = arg.strip_prefix("-m") {
            if !msg.is_empty() {
                out.messages.push(msg.to_string());
                i += 1;
                continue;
            }
        }
        if matches!(arg, "--trailer") {
            if let Some(trailer) = sub_args.get(i + 1) {
                out.messages.push(trailer.clone());
                i += 2;
                continue;
            }
        }
        if let Some(trailer) = arg.strip_prefix("--trailer=") {
            out.messages.push(trailer.to_string());
            i += 1;
            continue;
        }
        if matches!(arg, "-c" | "-C" | "--reuse-message" | "--reedit-message") {
            if let Some(rev) = sub_args.get(i + 1) {
                out.reuse_revs.push(rev.clone());
                i += 2;
                continue;
            }
        }
        if let Some(rev) = arg
            .strip_prefix("--reuse-message=")
            .or_else(|| arg.strip_prefix("--reedit-message="))
        {
            out.reuse_revs.push(rev.to_string());
            i += 1;
            continue;
        }
        if matches!(arg, "-F" | "--file") {
            if let Some(file) = sub_args.get(i + 1) {
                if file == "-" {
                    return Err(
                        "Commit blocked by the secret scan: reading commit message from stdin (`-F -`) cannot be pre-scanned; pass `-m` or a message file instead.".to_string(),
                    );
                }
                let path = resolve_dir_arg(effective_dir, file);
                let content = std::fs::read_to_string(&path).map_err(|e| {
                    format!("Commit blocked by the secret scan: could not read message file {file}: {e}")
                })?;
                out.messages.push(content);
                i += 2;
                continue;
            }
        }
        if let Some(file) = arg.strip_prefix("--file=") {
            if file == "-" {
                return Err(
                    "Commit blocked by the secret scan: reading commit message from stdin (`--file=-`) cannot be pre-scanned; pass `-m` or a message file instead.".to_string(),
                );
            }
            let path = resolve_dir_arg(effective_dir, file);
            let content = std::fs::read_to_string(&path).map_err(|e| {
                format!(
                    "Commit blocked by the secret scan: could not read message file {file}: {e}"
                )
            })?;
            out.messages.push(content);
            i += 1;
            continue;
        }
        // Combined short flags like `-am`, `-nam`, `-anm`, `-im`
        if arg.starts_with('-') && !arg.starts_with("--") && arg.len() > 2 {
            let chars: Vec<char> = arg[1..].chars().collect();
            for (idx, &ch) in chars.iter().enumerate() {
                if ch == 'a' {
                    out.all_tracked = true;
                } else if ch == 'i' {
                    out.include_mode = true;
                } else if ch == 'p' {
                    out.patch_or_interactive = true;
                } else if ch == 'm' {
                    let rest: String = chars[idx + 1..].iter().collect();
                    if !rest.is_empty() {
                        out.messages.push(rest);
                    } else if let Some(msg) = sub_args.get(i + 1) {
                        out.messages.push(msg.clone());
                        i += 1;
                    }
                    break;
                }
            }
            i += 1;
            continue;
        }
        // Flags that take a separate value (skip their value so it's not treated as a pathspec).
        if matches!(
            arg,
            "--fixup"
                | "--squash"
                | "--author"
                | "--date"
                | "-t"
                | "--template"
                | "--cleanup"
                | "-u"
                | "--untracked-files"
                | "--pathspec-from-file"
                | "-S"
                | "--gpg-sign"
        ) {
            i += 2;
            continue;
        }
        if arg.starts_with('-') {
            i += 1;
            continue;
        }
        out.pathspecs.push(arg.to_string());
        i += 1;
    }
    Ok(out)
}

/// Resolves relative commit pathspecs against `effective_dir` into paths relative
/// to `repo_root` so subdirectory invocations scan the exact files Git commits.
fn resolve_commit_pathspecs(
    repo_root: &Path,
    effective_dir: &Path,
    pathspecs: &[String],
) -> Vec<String> {
    let canon_root = std::fs::canonicalize(repo_root).unwrap_or_else(|_| repo_root.to_path_buf());
    let canon_eff =
        std::fs::canonicalize(effective_dir).unwrap_or_else(|_| effective_dir.to_path_buf());
    let rel_prefix = canon_eff
        .strip_prefix(&canon_root)
        .ok()
        .filter(|p| !p.as_os_str().is_empty());
    let Some(prefix) = rel_prefix else {
        return pathspecs.to_vec();
    };
    pathspecs
        .iter()
        .map(|spec| {
            // Preserve git magic pathspecs like `:(top)...` or absolute paths.
            if spec.starts_with(":(") || spec.starts_with(":/") || Path::new(spec).is_absolute() {
                spec.clone()
            } else {
                prefix.join(spec).to_string_lossy().into_owned()
            }
        })
        .collect()
}

fn scan_worktree_diff(repo_root: &Path, pathspecs: &[String]) -> Result<(), String> {
    let mut args: Vec<&str> = vec![
        "diff",
        "--no-ext-diff",
        "--no-textconv",
        "--no-color",
        "--submodule=short",
        "-U0",
    ];
    if !pathspecs.is_empty() {
        args.push("--");
        args.extend(pathspecs.iter().map(String::as_str));
    }
    let patch = git(repo_root, &args).map_err(|_| {
        "Commit blocked by the secret scan: git could not diff tracked working-tree changes."
            .to_string()
    })?;
    let sections = parse_patch(&patch)
        .map_err(|e| format!("Commit blocked by the secret scan: {}", e.describe()))?;
    let mut tally = Tally::default();
    for section in &sections {
        for (line_no, range) in &section.added {
            tally.scan_line("working-tree", *line_no, &patch[range.clone()]);
        }
    }
    if !tally.is_clean() {
        let err = crate::leak_scan::staged::refusal(
            crate::leak_scan::staged::Gate::Commit,
            Some(&tally),
            None,
        );
        return Err(err.message().to_string());
    }
    Ok(())
}

fn gate_commit(inv: &ParsedGitInvocation) -> Result<(), String> {
    let mut parsed = parse_commit_args(&inv.effective_dir, &inv.sub_args)?;
    if parsed.help || parsed.dry_run {
        return Ok(());
    }
    let Some(repo_root) = resolve_repo_root(inv) else {
        // Not inside a git repo — let real git print its own error.
        return Ok(());
    };
    // Resolve reused commit messages (`-c` / `-C` / `--reuse-message` / `--reedit-message`).
    for rev in &parsed.reuse_revs {
        let msg_bytes = git(&repo_root, &["log", "-1", "--format=%B", rev]).map_err(|_| {
            format!(
                "Commit blocked by the secret scan: could not read reused commit message for {rev}"
            )
        })?;
        parsed
            .messages
            .push(String::from_utf8_lossy(&msg_bytes).into_owned());
    }
    let combined_msg = if parsed.messages.is_empty() {
        None
    } else {
        Some(parsed.messages.join("\n\n"))
    };
    let resolved_pathspecs =
        resolve_commit_pathspecs(&repo_root, &inv.effective_dir, &parsed.pathspecs);
    // `--include` commits the full existing index plus the named paths, so scan
    // the full index when `include_mode` is set.
    let staged_pathspecs: &[String] = if parsed.include_mode {
        &[]
    } else {
        &resolved_pathspecs
    };
    // Note: `--no-verify` / `-n` is intentionally NOT honored; leak_scan always runs.
    guard_commit_with_message(
        &repo_root,
        staged_pathspecs,
        combined_msg.as_deref(),
        Policy::Enforce,
    )
    .map_err(|e| e.message().to_string())?;

    // If `-a`/`--all` or `-p`/`--patch`/`--interactive` was passed, git can
    // commit unstaged tracked working-tree changes; scan the full working-tree diff.
    if parsed.all_tracked || parsed.patch_or_interactive {
        scan_worktree_diff(&repo_root, &[])?;
    } else if !resolved_pathspecs.is_empty() {
        // Positional pathspecs (`git commit foo.txt`, `--only`, `--include`)
        // commit the working-tree version of those files, so scan their worktree diff too.
        scan_worktree_diff(&repo_root, &resolved_pathspecs)?;
    }
    Ok(())
}

fn gate_push(inv: &ParsedGitInvocation) -> Result<(), String> {
    let sub_args = &inv.sub_args;
    let mut dry_run = false;
    let mut delete_only = false;
    let mut all_tags = false;
    let mut all_branches = false;
    let mut mirror = false;
    let mut follow_tags = false;
    let mut repo_flag: Option<String> = None;
    let mut positionals: Vec<String> = Vec::new();
    let mut i = 0usize;
    while i < sub_args.len() {
        let arg = sub_args[i].as_str();
        if matches!(arg, "-h" | "--help") {
            return Ok(());
        }
        if matches!(arg, "-n" | "--dry-run") {
            dry_run = true;
            i += 1;
            continue;
        }
        if matches!(arg, "-d" | "--delete") {
            delete_only = true;
            i += 1;
            continue;
        }
        if arg == "--tags" {
            all_tags = true;
            i += 1;
            continue;
        }
        if arg == "--all" {
            all_branches = true;
            i += 1;
            continue;
        }
        if arg == "--mirror" {
            mirror = true;
            i += 1;
            continue;
        }
        if arg == "--follow-tags" {
            follow_tags = true;
            i += 1;
            continue;
        }
        if arg == "--repo" {
            if let Some(dest) = sub_args.get(i + 1) {
                repo_flag = Some(dest.clone());
                i += 2;
                continue;
            }
        }
        if let Some(dest) = arg.strip_prefix("--repo=") {
            repo_flag = Some(dest.to_string());
            i += 1;
            continue;
        }
        // Note: `--signed` takes an optional value ONLY via `--signed=<val>`;
        // bare `--signed` must NOT consume the following positional remote.
        if matches!(arg, "-o" | "--push-option" | "--receive-pack" | "--exec") {
            i += 2;
            continue;
        }
        if arg == "--" {
            positionals.extend(sub_args[i + 1..].iter().cloned());
            break;
        }
        if arg.starts_with('-') {
            i += 1;
            continue;
        }
        positionals.push(arg.to_string());
        i += 1;
    }
    if dry_run || delete_only {
        return Ok(());
    }
    let Some(repo_root) = resolve_repo_root(inv) else {
        return Ok(());
    };
    let remote = positionals
        .first()
        .or(repo_flag.as_ref())
        .map(String::as_str);
    let refspecs: Vec<String> = if positionals.len() > 1 {
        positionals[1..].to_vec()
    } else {
        Vec::new()
    };
    if !follow_tags {
        if let Ok(out) = git(
            &repo_root,
            &["config", "--type=bool", "--get", "push.followTags"],
        ) {
            if String::from_utf8_lossy(&out).trim() == "true" {
                follow_tags = true;
            }
        }
    }
    // Note: `--no-verify` is intentionally NOT honored; leak_scan always runs.
    if mirror {
        return guard_push(&repo_root, remote, PushRefs::Mirror, Policy::Enforce)
            .map_err(|e| e.message().to_string());
    }
    let mut ran_primary = false;
    if all_branches {
        guard_push(&repo_root, remote, PushRefs::AllBranches, Policy::Enforce)
            .map_err(|e| e.message().to_string())?;
        ran_primary = true;
    } else if !refspecs.is_empty() {
        guard_push(
            &repo_root,
            remote,
            PushRefs::Refspecs(&refspecs),
            Policy::Enforce,
        )
        .map_err(|e| e.message().to_string())?;
        ran_primary = true;
    }
    if all_tags {
        guard_push(&repo_root, remote, PushRefs::AllTags, Policy::Enforce)
            .map_err(|e| e.message().to_string())?;
        return Ok(());
    }
    if !ran_primary {
        guard_push(&repo_root, remote, PushRefs::Branch(None), Policy::Enforce)
            .map_err(|e| e.message().to_string())?;
    }
    if follow_tags {
        guard_push(&repo_root, remote, PushRefs::AllTags, Policy::Enforce)
            .map_err(|e| e.message().to_string())?;
    }
    Ok(())
}

fn gate_tag(effective_dir: &Path, sub_args: &[String]) -> Result<(), String> {
    let mut messages: Vec<String> = Vec::new();
    let mut read_only = false;
    let mut positionals: Vec<String> = Vec::new();
    let mut i = 0usize;
    while i < sub_args.len() {
        let arg = sub_args[i].as_str();
        if matches!(
            arg,
            "-h" | "--help" | "-l" | "--list" | "-v" | "--verify" | "-d" | "--delete"
        ) {
            read_only = true;
            break;
        }
        if matches!(arg, "-m" | "--message") {
            if let Some(msg) = sub_args.get(i + 1) {
                messages.push(msg.clone());
                i += 2;
                continue;
            }
        }
        if let Some(msg) = arg.strip_prefix("--message=") {
            messages.push(msg.to_string());
            i += 1;
            continue;
        }
        if let Some(msg) = arg.strip_prefix("-m") {
            if !msg.is_empty() {
                messages.push(msg.to_string());
                i += 1;
                continue;
            }
        }
        if matches!(arg, "-F" | "--file") {
            if let Some(file) = sub_args.get(i + 1) {
                if file == "-" {
                    return Err(
                        "Tag creation blocked by the secret scan: reading tag message from stdin (`-F -`) cannot be pre-scanned; pass `-m` or a message file instead.".to_string(),
                    );
                }
                let path = resolve_dir_arg(effective_dir, file);
                let content = std::fs::read_to_string(&path).map_err(|e| {
                    format!(
                        "Tag creation blocked by the secret scan: could not read message file {file}: {e}"
                    )
                })?;
                messages.push(content);
                i += 2;
                continue;
            }
        }
        if let Some(file) = arg.strip_prefix("--file=") {
            if file == "-" {
                return Err(
                    "Tag creation blocked by the secret scan: reading tag message from stdin (`--file=-`) cannot be pre-scanned; pass `-m` or a message file instead.".to_string(),
                );
            }
            let path = resolve_dir_arg(effective_dir, file);
            let content = std::fs::read_to_string(&path).map_err(|e| {
                format!(
                    "Tag creation blocked by the secret scan: could not read message file {file}: {e}"
                )
            })?;
            messages.push(content);
            i += 1;
            continue;
        }
        if matches!(
            arg,
            "-u" | "--local-user" | "--cleanup" | "--format" | "--sort"
        ) {
            i += 2;
            continue;
        }
        if arg == "--" {
            positionals.extend(sub_args[i + 1..].iter().cloned());
            break;
        }
        if arg.starts_with('-') {
            i += 1;
            continue;
        }
        positionals.push(arg.to_string());
        i += 1;
    }
    if read_only || messages.is_empty() {
        return Ok(());
    }
    let tag_name = positionals.first().map_or("", String::as_str);
    let combined = messages.join("\n\n");
    guard_tag_message(tag_name, &combined, Policy::Enforce).map_err(|e| e.message().to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn invocation_recognizes_git_argv0_and_explicit_subcommand() {
        assert_eq!(
            invocation(&[
                OsString::from("/tmp/lease-bin/git"),
                OsString::from("status")
            ]),
            Some(vec![OsString::from("status")])
        );
        assert_eq!(
            invocation(&[
                OsString::from("waylode-hook"),
                OsString::from("git-shim"),
                OsString::from("--"),
                OsString::from("commit"),
                OsString::from("-m"),
                OsString::from("hi"),
            ]),
            Some(vec![
                OsString::from("commit"),
                OsString::from("-m"),
                OsString::from("hi"),
            ])
        );
        assert_eq!(
            invocation(&[
                OsString::from("waylode-hook"),
                OsString::from("command-gate")
            ]),
            None
        );
    }

    #[test]
    fn parse_git_invocation_handles_global_flags_and_passthrough_verbs() {
        let cwd = Path::new("/repo");
        let parsed = parse_git_invocation(
            cwd,
            &[
                "-C".into(),
                "sub".into(),
                "-c".into(),
                "user.name=Test".into(),
                "commit".into(),
                "--no-verify".into(),
                "-m".into(),
                "hello".into(),
            ],
        );
        assert_eq!(parsed.effective_dir, PathBuf::from("/repo/sub"));
        assert_eq!(parsed.subcommand.as_deref(), Some("commit"));
        assert!(is_gated_subcommand(parsed.subcommand.as_deref()));

        for ro in [
            "status",
            "diff",
            "log",
            "rev-parse",
            "fetch",
            "branch",
            "show",
        ] {
            let p = parse_git_invocation(cwd, &[ro.into()]);
            assert!(!is_gated_subcommand(p.subcommand.as_deref()), "{ro}");
        }
    }

    #[test]
    fn human_override_token_is_single_use_and_rejects_forged_values() {
        let dir = tempfile::tempdir().unwrap();
        assert!(!consume_human_override_token(dir.path(), "1"));
        assert!(!consume_human_override_token(dir.path(), "true"));
        assert!(!consume_human_override_token(dir.path(), "../escape"));
        assert!(!consume_human_override_token(dir.path(), &"a".repeat(64)));

        let tok = issue_human_override_token(dir.path()).unwrap();
        assert!(is_valid_override_token_format(&tok));
        assert!(consume_human_override_token(dir.path(), &tok));
        // Second use must fail (single-use).
        assert!(!consume_human_override_token(dir.path(), &tok));
    }

    #[test]
    fn gate_tag_blocks_secret_and_allows_clean_or_lightweight() {
        let dir = tempfile::tempdir().unwrap();
        let token = format!("{}{}", "ghp_", "0123456789abcdefghijklmnopqrstuvwxyz");
        // Annotated tag with secret is blocked.
        let err = gate_tag(
            dir.path(),
            &[
                "-a".into(),
                "v1.0".into(),
                "-m".into(),
                format!("tok={token}"),
            ],
        )
        .expect_err("secret in tag message must be blocked");
        assert!(err.contains("Tag creation blocked"), "{err}");

        // Clean annotated tag passes.
        gate_tag(
            dir.path(),
            &[
                "-a".into(),
                "v1.0".into(),
                "-m".into(),
                "release v1.0".into(),
            ],
        )
        .expect("clean annotated tag passes");

        // Lightweight tag and tag listing pass.
        gate_tag(dir.path(), &["v1.0".into()]).expect("lightweight tag passes");
        gate_tag(dir.path(), &["-l".into()]).expect("tag list passes");

        // Stdin message (`-F -` / `--file=-`) is refused fail-closed.
        assert!(gate_tag(
            dir.path(),
            &["-a".into(), "v1.0".into(), "-F".into(), "-".into()]
        )
        .is_err());
        assert!(gate_tag(dir.path(), &["-a".into(), "v1.0".into(), "--file=-".into()]).is_err());
    }

    #[test]
    fn parse_git_invocation_captures_git_dir_and_work_tree() {
        let cwd = Path::new("/tmp");
        let parsed = parse_git_invocation(
            cwd,
            &[
                "--git-dir".into(),
                "/repo/.git".into(),
                "--work-tree=/repo".into(),
                "commit".into(),
                "-m".into(),
                "ok".into(),
            ],
        );
        assert_eq!(parsed.git_dir, Some(PathBuf::from("/repo/.git")));
        assert_eq!(parsed.work_tree, Some(PathBuf::from("/repo")));
        assert_eq!(parsed.subcommand.as_deref(), Some("commit"));
    }

    #[test]
    fn parse_commit_args_tracks_include_trailer_reuse_patch_and_refuses_stdin() {
        let dir = tempfile::tempdir().unwrap();
        let parsed = parse_commit_args(
            dir.path(),
            &[
                "--include".into(),
                "--trailer".into(),
                "Signed-off-by: Alice".into(),
                "-C".into(),
                "HEAD".into(),
                "-p".into(),
                "file.txt".into(),
            ],
        )
        .expect("commit args parse");
        assert!(parsed.include_mode);
        assert!(parsed.patch_or_interactive);
        assert_eq!(parsed.reuse_revs, vec!["HEAD".to_string()]);
        assert_eq!(parsed.messages, vec!["Signed-off-by: Alice".to_string()]);
        assert_eq!(parsed.pathspecs, vec!["file.txt".to_string()]);

        assert!(parse_commit_args(dir.path(), &["-F".into(), "-".into()]).is_err());
        assert!(parse_commit_args(dir.path(), &["--file=-".into()]).is_err());
    }
}
