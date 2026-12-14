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
/// which is removed on consumption so it cannot be replayed.
pub fn consume_human_override_token(config_dir: &Path, token: &str) -> bool {
    if !is_valid_override_token_format(token) {
        return false;
    }
    let path = config_dir
        .join(OVERRIDE_DIR_NAME)
        .join(format!("{token}.json"));
    let Ok(bytes) = std::fs::read(&path) else {
        return false;
    };
    // Always remove the token file on read (single-use, even if expired/corrupt).
    let _ = std::fs::remove_file(&path);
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
/// subcommand name, and the subcommand's own arguments.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedGitInvocation {
    pub effective_dir: PathBuf,
    pub subcommand: Option<String>,
    pub sub_args: Vec<String>,
    pub help_or_version: bool,
}

/// Parses git's global options (`-C <dir>`, `-c <k=v>`, `--git-dir <dir>`, etc.)
/// to identify the subcommand and effective working directory.
pub fn parse_git_invocation(cwd: &Path, args: &[String]) -> ParsedGitInvocation {
    let mut effective_dir = cwd.to_path_buf();
    let mut i = 0usize;
    while i < args.len() {
        let arg = args[i].as_str();
        if matches!(arg, "-h" | "--help" | "--version" | "-v") {
            return ParsedGitInvocation {
                effective_dir,
                subcommand: None,
                sub_args: Vec::new(),
                help_or_version: true,
            };
        }
        if arg == "-C" {
            if let Some(dir) = args.get(i + 1) {
                let p = Path::new(dir);
                effective_dir = if p.is_absolute() {
                    p.to_path_buf()
                } else {
                    effective_dir.join(p)
                };
                i += 2;
                continue;
            }
            break;
        }
        if let Some(dir) = arg.strip_prefix("-C") {
            if !dir.is_empty() {
                let p = Path::new(dir);
                effective_dir = if p.is_absolute() {
                    p.to_path_buf()
                } else {
                    effective_dir.join(p)
                };
                i += 1;
                continue;
            }
        }
        // Global flags taking a separate value argument.
        if matches!(
            arg,
            "-c" | "--git-dir"
                | "--work-tree"
                | "--namespace"
                | "--super-prefix"
                | "--config-env"
                | "--exec-path"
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
            subcommand: Some(arg.to_string()),
            sub_args: args[i + 1..].to_vec(),
            help_or_version: false,
        };
    }
    ParsedGitInvocation {
        effective_dir,
        subcommand: None,
        sub_args: Vec::new(),
        help_or_version: false,
    }
}

/// Whether `subcommand` is one of the mutating commands the shim intercepts.
pub fn is_gated_subcommand(subcommand: Option<&str>) -> bool {
    matches!(subcommand, Some("commit" | "push" | "tag"))
}

fn say_stderr(line: &str) {
    let _ = writeln!(std::io::stderr(), "{line}");
}

fn shim_is_opted_in() -> bool {
    if let Ok(val) = std::env::var(GIT_SHIM_ENABLED_ENV) {
        let lower = val.trim().to_ascii_lowercase();
        if matches!(lower.as_str(), "1" | "true" | "yes" | "on") {
            return true;
        }
        if matches!(lower.as_str(), "0" | "false" | "no" | "off") {
            return false;
        }
    }
    crate::tool_config::git_shim_enabled()
}

/// Runs the `git` shim if this process was started as `git` or `waylode-hook git-shim`.
pub fn maybe_run() -> Option<i32> {
    let argv: Vec<OsString> = std::env::args_os().collect();
    let args = invocation(&argv)?;
    Some(run(&args))
}

fn env_with_held_and_no_override() -> Vec<(OsString, OsString)> {
    let mut env: Vec<(OsString, OsString)> = std::env::vars_os()
        .filter(|(k, _)| k != OsStr::new(GIT_SHIM_OVERRIDE_ENV))
        .collect();
    if !env.iter().any(|(k, _)| k == OsStr::new(GIT_SHIM_HELD_ENV)) {
        env.push((OsString::from(GIT_SHIM_HELD_ENV), OsString::from("1")));
    }
    env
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

    // Anti-recursion fast path: nested git invocations pass straight through.
    if std::env::var_os(GIT_SHIM_HELD_ENV).is_some() {
        return finish(
            exec(&real, "git", args, std::env::vars_os().collect()),
            &real,
        );
    }

    let words: Vec<String> = args
        .iter()
        .map(|a| a.to_string_lossy().into_owned())
        .collect();
    let cwd = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
    let parsed = parse_git_invocation(&cwd, &words);

    // Read-only / non-gated commands (`status`, `diff`, `log`, `rev-parse`, etc.)
    // pass straight through immediately without touching config or spawning git.
    if parsed.help_or_version || !is_gated_subcommand(parsed.subcommand.as_deref()) {
        return finish(
            exec(&real, "git", args, std::env::vars_os().collect()),
            &real,
        );
    }

    // Opt-in gate: if the git shim is not enabled, pass straight through.
    if !shim_is_opted_in() {
        return finish(
            exec(&real, "git", args, std::env::vars_os().collect()),
            &real,
        );
    }

    // Human-only desktop-issued override token check.
    if let Ok(token) = std::env::var(GIT_SHIM_OVERRIDE_ENV) {
        if !token.is_empty() {
            if config
                .as_deref()
                .is_some_and(|cfg| consume_human_override_token(cfg, &token))
            {
                say_stderr(
                    "waylode git-shim: proceeding past secret scan on desktop human-approved override",
                );
                return finish(
                    exec(&real, "git", args, env_with_held_and_no_override()),
                    &real,
                );
            }
            say_stderr(
                "waylode git-shim: ignoring invalid or expired override token; enforcing secret scan",
            );
        }
    }

    let original_path = std::env::var_os("PATH");
    let gate_path = original_path.as_deref().map(|p| {
        let filtered: Vec<PathBuf> = std::env::split_paths(p)
            .filter(|dir| !skip.iter().any(|s| s == dir))
            .collect();
        std::env::join_paths(filtered).unwrap_or_else(|_| p.to_os_string())
    });

    // Set anti-recursion guard and strip lease-bin from PATH in this process
    // before leak_scan spawns `git`, so internal scan commands invoke the real
    // `git` binary directly (and satisfy repository_trust::check_command).
    // SAFETY: `waylode-hook` in git-shim mode is single-threaded before exec.
    unsafe {
        std::env::set_var(GIT_SHIM_HELD_ENV, "1");
        if let Some(ref p) = gate_path {
            std::env::set_var("PATH", p);
        }
    }

    let sub = parsed.subcommand.as_deref().unwrap_or("");
    let gate_result = match sub {
        "commit" => gate_commit(&parsed.effective_dir, &parsed.sub_args),
        "push" => gate_push(&parsed.effective_dir, &parsed.sub_args),
        "tag" => gate_tag(&parsed.effective_dir, &parsed.sub_args),
        _ => Ok(()),
    };

    // Restore original PATH before execing real git (which still gets
    // WAYLODE_GIT_SHIM_HELD=1 to prevent recursion).
    if let Some(orig) = original_path {
        unsafe {
            std::env::set_var("PATH", orig);
        }
    }

    if let Err(reason) = gate_result {
        say_stderr(&reason);
        return 1;
    }

    finish(
        exec(&real, "git", args, env_with_held_and_no_override()),
        &real,
    )
}

#[derive(Debug, Default)]
struct CommitArgs {
    messages: Vec<String>,
    all_tracked: bool,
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
        if matches!(arg, "-F" | "--file") {
            if let Some(file) = sub_args.get(i + 1) {
                if file != "-" {
                    let path = if Path::new(file).is_absolute() {
                        PathBuf::from(file)
                    } else {
                        effective_dir.join(file)
                    };
                    let content = std::fs::read_to_string(&path).map_err(|e| {
                        format!("Commit blocked by the secret scan: could not read message file {file}: {e}")
                    })?;
                    out.messages.push(content);
                }
                i += 2;
                continue;
            }
        }
        if let Some(file) = arg.strip_prefix("--file=") {
            if file != "-" {
                let path = if Path::new(file).is_absolute() {
                    PathBuf::from(file)
                } else {
                    effective_dir.join(file)
                };
                let content = std::fs::read_to_string(&path).map_err(|e| {
                    format!("Commit blocked by the secret scan: could not read message file {file}: {e}")
                })?;
                out.messages.push(content);
            }
            i += 1;
            continue;
        }
        // Combined short flags like `-am`, `-nam`, `-anm`
        if arg.starts_with('-') && !arg.starts_with("--") && arg.len() > 2 {
            let chars: Vec<char> = arg[1..].chars().collect();
            let mut consumed_m = false;
            for (idx, &ch) in chars.iter().enumerate() {
                if ch == 'a' {
                    out.all_tracked = true;
                } else if ch == 'm' {
                    let rest: String = chars[idx + 1..].iter().collect();
                    if !rest.is_empty() {
                        out.messages.push(rest);
                    } else if let Some(msg) = sub_args.get(i + 1) {
                        out.messages.push(msg.clone());
                        i += 1;
                    }
                    consumed_m = true;
                    break;
                }
            }
            let _ = consumed_m;
            i += 1;
            continue;
        }
        // Flags that take a separate value (skip their value so it's not treated as a pathspec).
        if matches!(
            arg,
            "-c" | "-C"
                | "--reuse-message"
                | "--reedit-message"
                | "--fixup"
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
                | "--trailer"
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

fn gate_commit(effective_dir: &Path, sub_args: &[String]) -> Result<(), String> {
    let parsed = parse_commit_args(effective_dir, sub_args)?;
    if parsed.help || parsed.dry_run {
        return Ok(());
    }
    let Some(repo_root) = find_git_root(effective_dir) else {
        // Not inside a git repo — let real git print its own error.
        return Ok(());
    };
    let combined_msg = if parsed.messages.is_empty() {
        None
    } else {
        Some(parsed.messages.join("\n\n"))
    };
    // Note: `--no-verify` / `-n` is intentionally NOT honored; leak_scan always runs.
    guard_commit_with_message(
        &repo_root,
        &parsed.pathspecs,
        combined_msg.as_deref(),
        Policy::Enforce,
    )
    .map_err(|e| e.message().to_string())?;

    // If `-a`/`--all` was passed, git will also stage all tracked modified files.
    // Scan the tracked working-tree diff so secrets in unstaged tracked files are caught too.
    if parsed.all_tracked {
        let patch = git(
            &repo_root,
            &[
                "diff",
                "--no-ext-diff",
                "--no-textconv",
                "--no-color",
                "--submodule=short",
                "-U0",
            ],
        )
        .map_err(|_| {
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
    }
    Ok(())
}

fn gate_push(effective_dir: &Path, sub_args: &[String]) -> Result<(), String> {
    let mut dry_run = false;
    let mut delete_only = false;
    let mut all_tags = false;
    let mut all_or_mirror = false;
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
        if matches!(arg, "--all" | "--mirror") {
            all_or_mirror = true;
            i += 1;
            continue;
        }
        if matches!(
            arg,
            "--repo" | "-o" | "--push-option" | "--receive-pack" | "--exec" | "--signed"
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
    if dry_run || delete_only {
        return Ok(());
    }
    let Some(repo_root) = find_git_root(effective_dir) else {
        return Ok(());
    };
    let remote = positionals.first().map(String::as_str);
    let refspecs: Vec<String> = if positionals.len() > 1 {
        positionals[1..].to_vec()
    } else {
        Vec::new()
    };
    let matching_all = [":".to_string()];
    let refs = if all_tags {
        PushRefs::AllTags
    } else if all_or_mirror {
        PushRefs::Refspecs(&matching_all)
    } else if !refspecs.is_empty() {
        PushRefs::Refspecs(&refspecs)
    } else {
        PushRefs::Branch(None)
    };
    // Note: `--no-verify` is intentionally NOT honored; leak_scan always runs.
    guard_push(&repo_root, remote, refs, Policy::Enforce).map_err(|e| e.message().to_string())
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
                if file != "-" {
                    let path = if Path::new(file).is_absolute() {
                        PathBuf::from(file)
                    } else {
                        effective_dir.join(file)
                    };
                    let content = std::fs::read_to_string(&path).map_err(|e| {
                        format!(
                            "Tag creation blocked by the secret scan: could not read message file {file}: {e}"
                        )
                    })?;
                    messages.push(content);
                }
                i += 2;
                continue;
            }
        }
        if let Some(file) = arg.strip_prefix("--file=") {
            if file != "-" {
                let path = if Path::new(file).is_absolute() {
                    PathBuf::from(file)
                } else {
                    effective_dir.join(file)
                };
                let content = std::fs::read_to_string(&path).map_err(|e| {
                    format!(
                        "Tag creation blocked by the secret scan: could not read message file {file}: {e}"
                    )
                })?;
                messages.push(content);
            }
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
    }
}
