//! Cross-platform `PATH` `git` shim backed by `waylode-hook`.
//!
//! When Waylode spawns an agent or worktree terminal, it prepends its shim
//! directory (`lease-bin`) to `PATH` containing a `git` link/binary pointing to
//! `waylode-hook`. This module intercepts `git commit` and `git push`
//! invocations (including `--no-verify` / `-n`, `-a` / `--all`, combined short
//! flags, explicit file pathspecs, and `--all` / `--tags` / `--mirror` /
//! multi-refspec pushes), runs Waylode's secret scanner (`leak_scan`), records
//! any refusal in the audit ledger, and fails closed on scan errors or
//! unsupported alias indirections.
//!
//! Non-`commit`/non-`push` commands (`git status`, `git diff`, `git rev-parse`,
//! etc.) take a zero-spawn fast path directly to the real `git` binary via
//! `execve` on Unix (with `SIGPIPE` restored to `SIG_DFL`) or inherited-stdio
//! spawn-and-forward on Windows.
//!
//! Repository `core.hooksPath` and `pre-commit` / `pre-push` hooks are never
//! modified; once the secret gate passes, real `git` runs untouched with
//! `WAYLODE_GIT_SHIM_HELD=1` so nested `git` calls never recurse.

use std::ffi::{OsStr, OsString};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use super::lease_env::{
    BIN_ENV, GIT_SHIM_BIN_ENV, GIT_SHIM_HELD_ENV, LEGACY_BIN_ENV, LEGACY_GIT_SHIM_BIN_ENV,
    LEGACY_GIT_SHIM_HELD_ENV,
};
use crate::ipc_error::{CommandError, IpcErrorKind};
use crate::leak_scan::staged::Policy;

/// Explicit subcommand form: `waylode-hook git-shim [--] <git-args...>`.
pub const SUBCOMMAND: &str = "git-shim";

/// Returns the forwarded `git` arguments when this process was invoked as the
/// `git` shim: either via `argv[0]` named `git` / `git.exe`, or via
/// `waylode-hook git-shim [--] <args...>`.
pub fn invocation(argv: &[OsString]) -> Option<Vec<OsString>> {
    let first = argv.first()?;
    if is_git_argv0(first) {
        return Some(argv[1..].to_vec());
    }
    if argv.get(1).map(OsString::as_os_str) != Some(OsStr::new(SUBCOMMAND)) {
        return None;
    }
    let rest = &argv[2..];
    let rest = match rest.first() {
        Some(arg) if arg == "--" => &rest[1..],
        _ => rest,
    };
    Some(rest.to_vec())
}

fn is_git_argv0(argv0: &OsStr) -> bool {
    let Some(name) = Path::new(argv0).file_name().and_then(OsStr::to_str) else {
        return false;
    };
    #[cfg(windows)]
    {
        name.eq_ignore_ascii_case("git") || name.eq_ignore_ascii_case("git.exe")
    }
    #[cfg(not(windows))]
    {
        name == "git" || name == "git.exe"
    }
}

/// Entry point called from `waylode-hook`'s `main` before hook deadlines or
/// signal handlers are installed. Returns `Some(exit_code)` when this process
/// was invoked as the `git` shim, or `None` for normal hook/lease invocations.
pub fn maybe_run() -> Option<i32> {
    let argv: Vec<OsString> = std::env::args_os().collect();
    let args = invocation(&argv)?;
    Some(run_shim(&args))
}

/// Global git options extracted before the subcommand.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct GlobalGitOpts {
    /// `-C <dir>` arguments in order.
    pub chdirs: Vec<PathBuf>,
    /// `--git-dir` override, if passed.
    pub git_dir: Option<PathBuf>,
    /// `--work-tree` override, if passed.
    pub work_tree: Option<PathBuf>,
    /// Raw global args (everything before the subcommand) for alias lookups.
    pub raw_prefix: Vec<OsString>,
}

/// Parsed `git commit` options relevant to secret scanning.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CommitOpts {
    /// `-a` or `--all` was specified.
    pub all: bool,
    /// `-i` or `--include` was specified alongside pathspecs.
    pub include: bool,
    /// `--pathspec-from-file` was specified (cannot be safely expanded here).
    pub pathspec_from_file: bool,
    /// A pathspec contained non-UTF-8 bytes (fail closed rather than scanning a lossy path).
    pub has_non_utf8_selector: bool,
    /// Explicit file pathspecs passed on the command line.
    pub pathspecs: Vec<String>,
}

/// Parsed `git push` options relevant to secret scanning.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PushOpts {
    pub remote: Option<String>,
    pub refspecs: Vec<String>,
    pub push_all: bool,
    pub push_tags: bool,
    pub push_mirror: bool,
    pub delete_only: bool,
    /// A remote or refspec contained non-UTF-8 bytes (fail closed rather than scanning a lossy ref).
    pub has_non_utf8_selector: bool,
}

/// Classification of a `git` CLI invocation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GitAction {
    /// Known non-commit/non-push built-in or help/version flag: immediate exec.
    Passthrough,
    /// `git commit` invocation that must pass the secret gate.
    Commit(CommitOpts),
    /// `git push` invocation that must pass the secret gate.
    Push(PushOpts),
    /// Unknown subcommand that might be a configured Git alias.
    CheckAlias {
        subcommand: String,
        rest: Vec<OsString>,
    },
}

/// Result of parsing a `git` invocation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedGitInvocation {
    pub global: GlobalGitOpts,
    pub action: GitAction,
}

/// Well-known built-in git subcommands that never commit or push.
/// Matching here avoids spawning an extra `git config --get alias.<cmd>` on the
/// fast path so `git status`, `git diff`, `git rev-parse`, etc. stay < 10 ms.
const FAST_PATH_SUBCOMMANDS: &[&str] = &[
    "add",
    "am",
    "apply",
    "archive",
    "bisect",
    "blame",
    "branch",
    "bundle",
    "cat-file",
    "check-attr",
    "check-ignore",
    "check-mailmap",
    "check-ref-format",
    "checkout",
    "cherry",
    "cherry-pick",
    "clean",
    "clone",
    "column",
    "commit-graph",
    "commit-tree",
    "config",
    "count-objects",
    "credential",
    "daemon",
    "describe",
    "diff",
    "diff-files",
    "diff-index",
    "diff-tree",
    "difftool",
    "fast-export",
    "fast-import",
    "fetch",
    "fetch-pack",
    "filter-branch",
    "fmt-merge-msg",
    "for-each-ref",
    "format-patch",
    "fsck",
    "gc",
    "grep",
    "hash-object",
    "help",
    "http-backend",
    "index-pack",
    "init",
    "instaweb",
    "interpret-trailers",
    "lfs",
    "log",
    "ls-files",
    "ls-remote",
    "ls-tree",
    "mailinfo",
    "mailsplit",
    "maintenance",
    "merge",
    "merge-base",
    "merge-file",
    "merge-index",
    "merge-one-file",
    "merge-tree",
    "mergetool",
    "mktag",
    "mktree",
    "multi-pack-index",
    "mv",
    "name-rev",
    "notes",
    "p4",
    "pack-objects",
    "pack-redundant",
    "pack-refs",
    "patch-id",
    "prune",
    "prune-packed",
    "pull",
    "range-diff",
    "read-tree",
    "rebase",
    "receive-pack",
    "reflog",
    "remote",
    "repack",
    "replace",
    "request-pull",
    "rerere",
    "reset",
    "restore",
    "rev-list",
    "rev-parse",
    "revert",
    "rm",
    "send-email",
    "send-pack",
    "shortlog",
    "show",
    "show-branch",
    "show-index",
    "show-ref",
    "sparse-checkout",
    "stage",
    "stash",
    "status",
    "stripspace",
    "submodule",
    "svn",
    "switch",
    "symbolic-ref",
    "tag",
    "unpack-file",
    "unpack-objects",
    "update-index",
    "update-ref",
    "update-server-info",
    "upload-archive",
    "upload-pack",
    "var",
    "verify-commit",
    "verify-pack",
    "verify-tag",
    "version",
    "whatchanged",
    "worktree",
    "write-tree",
];

/// Parses `git` command-line arguments into global options and the classified
/// action. Pure function; never spawns a subprocess.
pub fn parse_git_invocation(args: &[OsString]) -> ParsedGitInvocation {
    let mut global = GlobalGitOpts::default();
    let mut i = 0;

    while i < args.len() {
        let raw = &args[i];
        let s = raw.to_string_lossy();
        match s.as_ref() {
            "-h" | "--help" | "-v" | "--version" | "--html-path" | "--man-path" | "--info-path"
            | "--exec-path" => {
                return ParsedGitInvocation {
                    global,
                    action: GitAction::Passthrough,
                };
            }
            "-C" => {
                global.raw_prefix.push(raw.clone());
                if let Some(dir) = args.get(i + 1) {
                    global.chdirs.push(PathBuf::from(dir));
                    global.raw_prefix.push(dir.clone());
                    i += 2;
                } else {
                    i += 1;
                }
            }
            "-c" | "--config-env" | "--namespace" | "--super-prefix" => {
                global.raw_prefix.push(raw.clone());
                if let Some(val) = args.get(i + 1) {
                    global.raw_prefix.push(val.clone());
                    i += 2;
                } else {
                    i += 1;
                }
            }
            "--git-dir" => {
                global.raw_prefix.push(raw.clone());
                if let Some(dir) = args.get(i + 1) {
                    global.git_dir = Some(PathBuf::from(dir));
                    global.raw_prefix.push(dir.clone());
                    i += 2;
                } else {
                    i += 1;
                }
            }
            "--work-tree" => {
                global.raw_prefix.push(raw.clone());
                if let Some(dir) = args.get(i + 1) {
                    global.work_tree = Some(PathBuf::from(dir));
                    global.raw_prefix.push(dir.clone());
                    i += 2;
                } else {
                    i += 1;
                }
            }
            "--" => {
                return ParsedGitInvocation {
                    global,
                    action: GitAction::Passthrough,
                };
            }
            other if other.starts_with("--git-dir=") => {
                global.git_dir = Some(PathBuf::from(&other["--git-dir=".len()..]));
                global.raw_prefix.push(raw.clone());
                i += 1;
            }
            other if other.starts_with("--work-tree=") => {
                global.work_tree = Some(PathBuf::from(&other["--work-tree=".len()..]));
                global.raw_prefix.push(raw.clone());
                i += 1;
            }
            other if other.starts_with("-C") && other.len() > 2 => {
                global.chdirs.push(PathBuf::from(&other[2..]));
                global.raw_prefix.push(raw.clone());
                i += 1;
            }
            other if other.starts_with('-') => {
                global.raw_prefix.push(raw.clone());
                i += 1;
            }
            subcmd => {
                let rest = &args[i + 1..];
                let action = match subcmd {
                    "commit" => parse_commit_args(rest),
                    "push" => parse_push_args(rest),
                    name if FAST_PATH_SUBCOMMANDS.binary_search(&name).is_ok() => {
                        GitAction::Passthrough
                    }
                    name => GitAction::CheckAlias {
                        subcommand: name.to_string(),
                        rest: rest.to_vec(),
                    },
                };
                return ParsedGitInvocation { global, action };
            }
        }
    }

    ParsedGitInvocation {
        global,
        action: GitAction::Passthrough,
    }
}

fn parse_commit_args(args: &[OsString]) -> GitAction {
    let mut opts = CommitOpts::default();
    let mut i = 0;
    let mut after_double_dash = false;

    while i < args.len() {
        let raw = &args[i];
        let s = raw.to_string_lossy();
        if after_double_dash {
            if let Some(valid) = raw.to_str() {
                opts.pathspecs.push(valid.to_string());
            } else {
                opts.has_non_utf8_selector = true;
            }
            i += 1;
            continue;
        }
        match s.as_ref() {
            "-h" | "--help" => return GitAction::Passthrough,
            "--" => {
                after_double_dash = true;
                i += 1;
            }
            "-a" | "--all" => {
                opts.all = true;
                i += 1;
            }
            "-i" | "--include" => {
                opts.include = true;
                i += 1;
            }
            "--pathspec-from-file" => {
                opts.pathspec_from_file = true;
                i += 2;
            }
            other if other.starts_with("--pathspec-from-file=") => {
                opts.pathspec_from_file = true;
                i += 1;
            }
            // Value-taking long/short options that consume the next argument.
            "-m" | "--message" | "-F" | "--file" | "-C" | "--reuse-message" | "-c"
            | "--reedit-message" | "--fixup" | "--squash" | "--author" | "--date" | "-t"
            | "--template" | "--cleanup" | "-u" | "--untracked-files" | "--trailer" => {
                i += 2;
            }
            other if other.starts_with("--") => {
                i += 1;
            }
            other if other.starts_with('-') && other.len() > 1 => {
                // Combined short flags such as `-am`, `-anm`, `-am"msg"`.
                let mut chars = other[1..].chars();
                let mut consumes_next = false;
                while let Some(ch) = chars.next() {
                    match ch {
                        'a' => opts.all = true,
                        'i' => opts.include = true,
                        'm' | 'F' | 'C' | 'c' | 't' | 'u' => {
                            if chars.as_str().is_empty() {
                                consumes_next = true;
                            }
                            break;
                        }
                        'S' => {
                            // `-S` takes an optional keyid only when attached.
                            break;
                        }
                        _ => {}
                    }
                }
                i += if consumes_next { 2 } else { 1 };
            }
            positional => {
                if raw.to_str().is_some() {
                    opts.pathspecs.push(positional.to_string());
                } else {
                    opts.has_non_utf8_selector = true;
                }
                i += 1;
            }
        }
    }

    GitAction::Commit(opts)
}

fn parse_push_args(args: &[OsString]) -> GitAction {
    let mut opts = PushOpts::default();
    let mut repo_opt: Option<String> = None;
    let mut positionals: Vec<String> = Vec::new();
    let mut i = 0;
    let mut after_double_dash = false;

    while i < args.len() {
        let raw = &args[i];
        let s = raw.to_string_lossy();
        if after_double_dash {
            if let Some(valid) = raw.to_str() {
                positionals.push(valid.to_string());
            } else {
                opts.has_non_utf8_selector = true;
            }
            i += 1;
            continue;
        }
        match s.as_ref() {
            "-h" | "--help" => return GitAction::Passthrough,
            "--" => {
                after_double_dash = true;
                i += 1;
            }
            "--all" | "--branches" => {
                opts.push_all = true;
                i += 1;
            }
            "--tags" | "--follow-tags" => {
                opts.push_tags = true;
                i += 1;
            }
            "--mirror" => {
                opts.push_mirror = true;
                i += 1;
            }
            "-d" | "--delete" => {
                opts.delete_only = true;
                i += 1;
            }
            "--repo" => {
                if let Some(val) = args.get(i + 1) {
                    if let Some(valid) = val.to_str() {
                        repo_opt = Some(valid.to_string());
                    } else {
                        opts.has_non_utf8_selector = true;
                    }
                    i += 2;
                } else {
                    i += 1;
                }
            }
            other if other.starts_with("--repo=") => {
                if raw.to_str().is_some() {
                    repo_opt = Some(other["--repo=".len()..].to_string());
                } else {
                    opts.has_non_utf8_selector = true;
                }
                i += 1;
            }
            "--receive-pack" | "--exec" | "-o" | "--push-option" => {
                i += 2;
            }
            other if other.starts_with("--") => {
                i += 1;
            }
            other if other.starts_with('-') && other.len() > 1 => {
                let mut chars = other[1..].chars();
                let mut consumes_next = false;
                while let Some(ch) = chars.next() {
                    match ch {
                        'd' => opts.delete_only = true,
                        'o' => {
                            if chars.as_str().is_empty() {
                                consumes_next = true;
                            }
                            break;
                        }
                        _ => {}
                    }
                }
                i += if consumes_next { 2 } else { 1 };
            }
            positional => {
                if raw.to_str().is_some() {
                    positionals.push(positional.to_string());
                } else {
                    opts.has_non_utf8_selector = true;
                }
                i += 1;
            }
        }
    }

    if let Some(repo) = repo_opt {
        opts.remote = Some(repo);
        opts.refspecs = positionals;
    } else if let Some((first, rest)) = positionals.split_first() {
        opts.remote = Some(first.clone());
        opts.refspecs = rest.to_vec();
    }

    GitAction::Push(opts)
}

/// Directories that must be skipped when resolving the real `git` binary so
/// neither the shim nor internal `git_cli` calls can recurse into `waylode-hook`.
pub fn shim_skip_dirs() -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    for env_name in [
        GIT_SHIM_BIN_ENV,
        LEGACY_GIT_SHIM_BIN_ENV,
        BIN_ENV,
        LEGACY_BIN_ENV,
    ] {
        if let Some(val) = std::env::var_os(env_name) {
            if !val.is_empty() {
                dirs.push(PathBuf::from(val));
            }
        }
    }
    if let Some(config) = crate::tool_config::default_config_dir() {
        dirs.push(crate::sysload::lease::bin_dir(&config));
    }
    dirs
}

/// Whether `candidate` resolves to `waylode-hook` / `gitpulse-hook` (or
/// `own_exe`), and therefore must never be executed as the real `git`.
pub fn is_waylode_hook_binary(candidate: &Path, own_exe: Option<&Path>) -> bool {
    let canon = std::fs::canonicalize(candidate).unwrap_or_else(|_| candidate.to_path_buf());
    if let Some(own) = own_exe {
        let own_canon = std::fs::canonicalize(own).unwrap_or_else(|_| own.to_path_buf());
        if canon == own_canon {
            return true;
        }
    }
    canon
        .file_name()
        .and_then(OsStr::to_str)
        .is_some_and(|name| {
            let lower = name.to_ascii_lowercase();
            lower.starts_with("waylode-hook") || lower.starts_with("gitpulse-hook")
        })
}

/// Finds the first real `git` executable on `path`, skipping `skip_dirs` and
/// any entry that resolves to `own_exe` or `waylode-hook` / `gitpulse-hook`.
pub fn resolve_real_git(
    path: &OsStr,
    skip_dirs: &[PathBuf],
    own_exe: Option<&Path>,
) -> Option<PathBuf> {
    let skip_canon: Vec<PathBuf> = skip_dirs
        .iter()
        .map(|d| std::fs::canonicalize(d).unwrap_or_else(|_| d.clone()))
        .collect();

    #[cfg(windows)]
    const CANDIDATES: &[&str] = &["git.exe", "git.cmd", "git.bat"];
    #[cfg(not(windows))]
    const CANDIDATES: &[&str] = &["git"];

    for dir in std::env::split_paths(path) {
        if dir.as_os_str().is_empty() {
            continue;
        }
        let dir_canon = std::fs::canonicalize(&dir).unwrap_or_else(|_| dir.clone());
        if skip_dirs.iter().any(|s| s == &dir) || skip_canon.iter().any(|s| s == &dir_canon) {
            continue;
        }
        for name in CANDIDATES {
            let candidate = dir.join(name);
            if !is_executable_file(&candidate) {
                continue;
            }
            if is_waylode_hook_binary(&candidate, own_exe) {
                continue;
            }
            return Some(candidate);
        }
    }
    None
}

fn is_executable_file(path: &Path) -> bool {
    let Ok(meta) = std::fs::metadata(path) else {
        return false;
    };
    if !meta.is_file() {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        meta.permissions().mode() & 0o111 != 0
    }
    #[cfg(not(unix))]
    {
        true
    }
}

fn is_shim_held() -> bool {
    for name in [GIT_SHIM_HELD_ENV, LEGACY_GIT_SHIM_HELD_ENV] {
        if let Some(val) = std::env::var_os(name) {
            let s = val.to_string_lossy();
            if !s.is_empty() && s != "0" {
                return true;
            }
        }
    }
    false
}

fn find_real_git_from_env() -> Option<PathBuf> {
    let path = std::env::var_os("PATH")?;
    let skip = shim_skip_dirs();
    let own = std::env::current_exe().ok();
    resolve_real_git(&path, &skip, own.as_deref())
}

fn effective_repo_dir(global: &GlobalGitOpts) -> PathBuf {
    let mut dir = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
    for chdir in &global.chdirs {
        dir = dir.join(chdir);
    }
    if let Some(wt) = &global.work_tree {
        return if wt.is_absolute() {
            wt.clone()
        } else {
            dir.join(wt)
        };
    }
    if let Some(gd) = &global.git_dir {
        return if gd.is_absolute() {
            gd.clone()
        } else {
            dir.join(gd)
        };
    }
    dir
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
        .unwrap_or(0)
}

fn current_session_id() -> Option<String> {
    crate::env_compat::var_compat(
        crate::terminal::TERMINAL_SESSION_ENV,
        crate::terminal::LEGACY_TERMINAL_SESSION_ENV,
    )
}

fn fail_closed_refusal(repo: &Path, gate: &str, command: &str, err: &CommandError) -> i32 {
    let _ = writeln!(std::io::stderr(), "{}", err.message());
    let repo_str = repo.to_string_lossy();
    let session = current_session_id();
    let _ = crate::ledger::record_secret_gate_refusal(
        &repo_str,
        "waylode-git-shim",
        gate,
        command,
        err,
        session.as_deref(),
        now_ms(),
    );
    1
}

fn run_shim(args: &[OsString]) -> i32 {
    let Some(real_git) = find_real_git_from_env() else {
        let _ = writeln!(
            std::io::stderr(),
            "waylode git-shim: could not locate the real `git` executable on PATH"
        );
        return 127;
    };

    if is_shim_held() {
        return exec_or_spawn_real_git(&real_git, args);
    }

    let parsed = parse_git_invocation(args);
    match parsed.action {
        GitAction::Passthrough => exec_or_spawn_real_git(&real_git, args),
        GitAction::Commit(opts) => {
            let repo = effective_repo_dir(&parsed.global);
            if let Err(err) = check_commit(&repo, &parsed.global, &opts) {
                return fail_closed_refusal(&repo, "commit", "git commit", &err);
            }
            exec_or_spawn_real_git(&real_git, args)
        }
        GitAction::Push(opts) => {
            let repo = effective_repo_dir(&parsed.global);
            if let Err(err) = check_push(&repo, &parsed.global, &opts) {
                return fail_closed_refusal(&repo, "push", "git push", &err);
            }
            exec_or_spawn_real_git(&real_git, args)
        }
        GitAction::CheckAlias { subcommand, rest } => {
            let repo = effective_repo_dir(&parsed.global);
            match resolve_alias(&real_git, &parsed.global, &subcommand, &rest) {
                AliasDecision::Passthrough => exec_or_spawn_real_git(&real_git, args),
                AliasDecision::Commit(opts) => {
                    if let Err(err) = check_commit(&repo, &parsed.global, &opts) {
                        return fail_closed_refusal(
                            &repo,
                            "commit",
                            &format!("git {subcommand}"),
                            &err,
                        );
                    }
                    exec_or_spawn_real_git(&real_git, args)
                }
                AliasDecision::Push(opts) => {
                    if let Err(err) = check_push(&repo, &parsed.global, &opts) {
                        return fail_closed_refusal(
                            &repo,
                            "push",
                            &format!("git {subcommand}"),
                            &err,
                        );
                    }
                    exec_or_spawn_real_git(&real_git, args)
                }
                AliasDecision::Refuse(err) => {
                    fail_closed_refusal(&repo, "alias", &format!("git {subcommand}"), &err)
                }
            }
        }
    }
}

fn has_non_empty_env(name: &str) -> bool {
    std::env::var_os(name).is_some_and(|v| !v.is_empty())
}

fn check_git_context_mismatch(
    gate: &str,
    global: &GlobalGitOpts,
    check_index_file: bool,
) -> Result<(), CommandError> {
    if check_index_file && has_non_empty_env("GIT_INDEX_FILE") {
        return Err(CommandError::typed_with_detail(
            IpcErrorKind::SecretScanBlocked,
            "Commit blocked by the secret scan. Nothing was committed.\n\
             `GIT_INDEX_FILE` override cannot be verified by the git shim; unset `GIT_INDEX_FILE` and retry.",
            serde_json::json!({
                "gate": gate,
                "engine": crate::leak_scan::ENGINE,
                "hits_total": 0,
                "skipped_total": 0,
                "failure": "unsupported GIT_INDEX_FILE override",
            }),
        ));
    }
    if global.git_dir.is_some()
        || global.work_tree.is_some()
        || has_non_empty_env("GIT_DIR")
        || has_non_empty_env("GIT_WORK_TREE")
        || has_non_empty_env("GIT_OBJECT_DIRECTORY")
        || has_non_empty_env("GIT_ALTERNATE_OBJECT_DIRECTORIES")
    {
        let verb = if gate == "push" { "Push" } else { "Commit" };
        let noun = if gate == "push" {
            "pushed"
        } else {
            "committed"
        };
        return Err(CommandError::typed_with_detail(
            IpcErrorKind::SecretScanBlocked,
            format!(
                "{verb} blocked by the secret scan. Nothing was {noun}.\n\
                 Custom Git directory/work-tree overrides (`--git-dir`, `--work-tree`, `GIT_DIR`, `GIT_WORK_TREE`, or alternate object dirs) cannot be safely verified by the git shim; run inside the repository or use `-C <dir>` instead."
            ),
            serde_json::json!({
                "gate": gate,
                "engine": crate::leak_scan::ENGINE,
                "hits_total": 0,
                "skipped_total": 0,
                "failure": "unsupported git directory/work-tree override",
            }),
        ));
    }
    Ok(())
}

fn check_commit(
    repo: &Path,
    global: &GlobalGitOpts,
    opts: &CommitOpts,
) -> Result<(), CommandError> {
    check_git_context_mismatch("commit", global, true)?;
    if opts.has_non_utf8_selector {
        return Err(CommandError::typed_with_detail(
            IpcErrorKind::SecretScanBlocked,
            "Commit blocked by the secret scan. Nothing was committed.\n\
             Non-UTF-8 pathspecs cannot be verified by the git shim; stage the files explicitly and commit without pathspecs.",
            serde_json::json!({
                "gate": "commit",
                "engine": crate::leak_scan::ENGINE,
                "hits_total": 0,
                "skipped_total": 0,
                "failure": "unsupported non-UTF-8 pathspec",
            }),
        ));
    }
    if opts.pathspec_from_file {
        return Err(CommandError::typed_with_detail(
            IpcErrorKind::SecretScanBlocked,
            "Commit blocked by the secret scan. Nothing was committed.\n\
             `--pathspec-from-file` cannot be verified by the git shim; stage the files explicitly and commit again.",
            serde_json::json!({
                "gate": "commit",
                "engine": crate::leak_scan::ENGINE,
                "hits_total": 0,
                "skipped_total": 0,
                "failure": "unsupported --pathspec-from-file",
            }),
        ));
    }

    if opts.all {
        crate::leak_scan::staged::guard_commit(repo, &[], Policy::Enforce)?;
        crate::leak_scan::staged::guard_commit_worktree(repo, &[], Policy::Enforce)?;
    } else if !opts.pathspecs.is_empty() {
        let staged_specs: &[String] = if opts.include { &[] } else { &opts.pathspecs };
        crate::leak_scan::staged::guard_commit(repo, staged_specs, Policy::Enforce)?;
        crate::leak_scan::staged::guard_commit_worktree(repo, &opts.pathspecs, Policy::Enforce)?;
    } else {
        crate::leak_scan::staged::guard_commit(repo, &[], Policy::Enforce)?;
    }
    Ok(())
}

fn check_push(repo: &Path, global: &GlobalGitOpts, opts: &PushOpts) -> Result<(), CommandError> {
    check_git_context_mismatch("push", global, false)?;
    if opts.has_non_utf8_selector {
        return Err(CommandError::typed_with_detail(
            IpcErrorKind::SecretScanBlocked,
            "Push blocked by the secret scan. Nothing was pushed.\n\
             Non-UTF-8 remote or refspec arguments cannot be verified by the git shim.",
            serde_json::json!({
                "gate": "push",
                "engine": crate::leak_scan::ENGINE,
                "hits_total": 0,
                "skipped_total": 0,
                "failure": "unsupported non-UTF-8 push selector",
            }),
        ));
    }
    if opts.delete_only && !opts.push_all && !opts.push_tags && !opts.push_mirror {
        return Ok(());
    }
    crate::leak_scan::range::guard_push_specs(
        repo,
        opts.remote.as_deref(),
        &opts.refspecs,
        opts.push_all,
        opts.push_tags,
        opts.push_mirror,
        Policy::Enforce,
    )
}

enum AliasDecision {
    Passthrough,
    Commit(CommitOpts),
    Push(PushOpts),
    Refuse(CommandError),
}

fn resolve_alias(
    real_git: &Path,
    global: &GlobalGitOpts,
    subcommand: &str,
    rest: &[OsString],
) -> AliasDecision {
    let mut cmd = std::process::Command::new(real_git);
    cmd.args(&global.raw_prefix)
        .args(["config", "--get", &format!("alias.{subcommand}")])
        .env(GIT_SHIM_HELD_ENV, "1")
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null());

    let output = match crate::procguard::LockedSpawn::output_locked(&mut cmd) {
        Ok(out) => out,
        Err(_) => {
            return AliasDecision::Refuse(alias_refusal(
                subcommand,
                "could not inspect Git alias configuration",
            ));
        }
    };

    if !output.status.success() {
        // Exit code 1 means the config key is not set (not an alias).
        return AliasDecision::Passthrough;
    }

    let value = String::from_utf8_lossy(&output.stdout).trim().to_string();
    if value.is_empty() {
        return AliasDecision::Passthrough;
    }

    if let Some(shell_cmd) = value.strip_prefix('!') {
        let lower = shell_cmd.to_ascii_lowercase();
        if lower.contains("commit") || lower.contains("push") {
            return AliasDecision::Refuse(alias_refusal(
                subcommand,
                "shell alias invoking commit/push cannot be safely verified by the secret gate",
            ));
        }
        return AliasDecision::Passthrough;
    }

    let Some(expanded_words) = split_alias_words(&value) else {
        return AliasDecision::Refuse(alias_refusal(
            subcommand,
            "Git alias has unparseable quoting and cannot be verified by the secret gate",
        ));
    };
    let mut full: Vec<OsString> = expanded_words.into_iter().map(OsString::from).collect();
    full.extend_from_slice(rest);

    match parse_git_invocation(&full).action {
        GitAction::Commit(opts) => AliasDecision::Commit(opts),
        GitAction::Push(opts) => AliasDecision::Push(opts),
        GitAction::Passthrough => AliasDecision::Passthrough,
        GitAction::CheckAlias { .. } => AliasDecision::Refuse(alias_refusal(
            subcommand,
            "chained or unsupported Git alias indirection cannot be verified by the secret gate",
        )),
    }
}

fn alias_refusal(subcommand: &str, detail: &str) -> CommandError {
    CommandError::typed_with_detail(
        IpcErrorKind::SecretScanBlocked,
        format!(
            "Command blocked by the secret scan (`git {subcommand}`).\n\
             {detail}. Invoke `git commit` or `git push` directly so Waylode can scan it."
        ),
        serde_json::json!({
            "gate": "alias",
            "engine": crate::leak_scan::ENGINE,
            "hits_total": 0,
            "skipped_total": 0,
            "failure": detail,
        }),
    )
}

fn split_alias_words(input: &str) -> Option<Vec<String>> {
    let mut words = Vec::new();
    let mut current = String::new();
    let mut in_single = false;
    let mut in_double = false;
    let mut escaped = false;

    for ch in input.chars() {
        if escaped {
            current.push(ch);
            escaped = false;
            continue;
        }
        if in_single {
            if ch == '\'' {
                in_single = false;
            } else {
                current.push(ch);
            }
            continue;
        }
        if in_double {
            match ch {
                '"' => in_double = false,
                '\\' => escaped = true,
                _ => current.push(ch),
            }
            continue;
        }
        match ch {
            '\'' => in_single = true,
            '"' => in_double = true,
            '\\' => escaped = true,
            c if c.is_whitespace() => {
                if !current.is_empty() {
                    words.push(std::mem::take(&mut current));
                }
            }
            _ => current.push(ch),
        }
    }
    if in_single || in_double || escaped {
        return None;
    }
    if !current.is_empty() {
        words.push(current);
    }
    Some(words)
}

#[cfg(unix)]
fn exec_or_spawn_real_git(real_git: &Path, args: &[OsString]) -> i32 {
    use std::ffi::CString;
    use std::os::unix::ffi::{OsStrExt, OsStringExt};

    let Ok(path_c) = CString::new(real_git.as_os_str().as_bytes()) else {
        let _ = writeln!(std::io::stderr(), "waylode git-shim: invalid git path");
        return 126;
    };

    let mut argv: Vec<CString> = Vec::with_capacity(args.len() + 1);
    for word in std::iter::once(OsStr::new("git")).chain(args.iter().map(OsString::as_os_str)) {
        match CString::new(word.as_bytes()) {
            Ok(c) => argv.push(c),
            Err(_) => {
                let _ = writeln!(std::io::stderr(), "waylode git-shim: invalid argument");
                return 126;
            }
        }
    }

    let mut envp: Vec<CString> = Vec::new();
    for (name, value) in std::env::vars_os() {
        if name == OsStr::new(GIT_SHIM_HELD_ENV) || name == OsStr::new(LEGACY_GIT_SHIM_HELD_ENV) {
            continue;
        }
        let mut pair = name.into_vec();
        pair.push(b'=');
        pair.extend(value.into_vec());
        if let Ok(c) = CString::new(pair) {
            envp.push(c);
        }
    }
    if let Ok(held) = CString::new(format!("{GIT_SHIM_HELD_ENV}=1")) {
        envp.push(held);
    }

    let argv_ptrs: Vec<*const libc::c_char> = argv
        .iter()
        .map(|c| c.as_ptr())
        .chain(std::iter::once(std::ptr::null()))
        .collect();
    let env_ptrs: Vec<*const libc::c_char> = envp
        .iter()
        .map(|c| c.as_ptr())
        .chain(std::iter::once(std::ptr::null()))
        .collect();

    // SAFETY: `path_c`, every `argv` and `envp` entry are NUL-terminated and
    // outlive the call, and both pointer arrays end in a null pointer. Restore
    // SIGPIPE to SIG_DFL so piped git output (`git log | head`) behaves
    // identically to direct git invocation.
    unsafe {
        libc::signal(libc::SIGPIPE, libc::SIG_DFL);
        libc::execve(path_c.as_ptr(), argv_ptrs.as_ptr(), env_ptrs.as_ptr());
    }
    let err = std::io::Error::last_os_error();
    let _ = writeln!(
        std::io::stderr(),
        "waylode git-shim: failed to exec {}: {err}",
        real_git.display()
    );
    if err.kind() == std::io::ErrorKind::NotFound {
        127
    } else {
        126
    }
}

#[cfg(not(unix))]
fn exec_or_spawn_real_git(real_git: &Path, args: &[OsString]) -> i32 {
    use std::process::{Command, Stdio};

    let mut cmd = Command::new(real_git);
    cmd.args(args)
        .env(GIT_SHIM_HELD_ENV, "1")
        .stdin(Stdio::inherit())
        .stdout(Stdio::inherit())
        .stderr(Stdio::inherit());
    let status = crate::procguard::LockedSpawn::status_locked(&mut cmd);

    match status {
        Ok(s) => s.code().unwrap_or(1),
        Err(err) => {
            let _ = writeln!(
                std::io::stderr(),
                "waylode git-shim: failed to launch {}: {err}",
                real_git.display()
            );
            if err.kind() == std::io::ErrorKind::NotFound {
                127
            } else {
                126
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn os(items: &[&str]) -> Vec<OsString> {
        items.iter().map(OsString::from).collect()
    }

    #[test]
    fn invocation_matches_git_argv0_and_explicit_subcommand() {
        assert_eq!(
            invocation(&os(&["git", "status", "-s"])),
            Some(os(&["status", "-s"]))
        );
        assert_eq!(
            invocation(&os(&["/tmp/lease-bin/git", "commit", "--no-verify"])),
            Some(os(&["commit", "--no-verify"]))
        );
        assert_eq!(
            invocation(&os(&["waylode-hook", "git-shim", "--", "push", "origin"])),
            Some(os(&["push", "origin"]))
        );
        assert_eq!(
            invocation(&os(&["waylode-hook", "git-shim", "status"])),
            Some(os(&["status"]))
        );
        assert_eq!(invocation(&os(&["waylode-hook", "command-gate"])), None);
        assert_eq!(invocation(&os(&["cargo", "build"])), None);
    }

    #[test]
    fn fast_path_subcommands_are_sorted_and_passthrough() {
        for pair in FAST_PATH_SUBCOMMANDS.windows(2) {
            assert!(
                pair[0] < pair[1],
                "FAST_PATH_SUBCOMMANDS must stay sorted: {} >= {}",
                pair[0],
                pair[1]
            );
        }
        for cmd in ["status", "diff", "rev-parse", "log", "branch", "add"] {
            let parsed = parse_git_invocation(&os(&[cmd]));
            assert_eq!(parsed.action, GitAction::Passthrough, "cmd={cmd}");
        }
        assert_eq!(
            parse_git_invocation(&os(&["--version"])).action,
            GitAction::Passthrough
        );
        assert_eq!(
            parse_git_invocation(&os(&["-C", "/repo", "status"])).action,
            GitAction::Passthrough
        );
    }

    #[test]
    fn parses_commit_global_options_combined_flags_and_pathspecs() {
        let parsed = parse_git_invocation(&os(&[
            "-C",
            "/repo",
            "-c",
            "user.name=Test",
            "commit",
            "-anm",
            "msg",
            "--",
            "src/a.rs",
        ]));
        assert_eq!(parsed.global.chdirs, vec![PathBuf::from("/repo")]);
        assert_eq!(
            parsed.action,
            GitAction::Commit(CommitOpts {
                all: true,
                include: false,
                pathspec_from_file: false,
                has_non_utf8_selector: false,
                pathspecs: vec!["src/a.rs".into()],
            })
        );

        let attached = parse_git_invocation(&os(&["commit", "-amhello", "file.txt"]));
        assert_eq!(
            attached.action,
            GitAction::Commit(CommitOpts {
                all: true,
                include: false,
                pathspec_from_file: false,
                has_non_utf8_selector: false,
                pathspecs: vec!["file.txt".into()],
            })
        );

        let from_file = parse_git_invocation(&os(&["commit", "--pathspec-from-file=list.txt"]));
        assert_eq!(
            from_file.action,
            GitAction::Commit(CommitOpts {
                all: false,
                include: false,
                pathspec_from_file: true,
                has_non_utf8_selector: false,
                pathspecs: vec![],
            })
        );
    }

    #[test]
    fn parses_push_flags_remotes_and_refspecs() {
        let parsed = parse_git_invocation(&os(&[
            "push",
            "--no-verify",
            "--tags",
            "origin",
            "main:main",
            "feat",
        ]));
        assert_eq!(
            parsed.action,
            GitAction::Push(PushOpts {
                remote: Some("origin".into()),
                refspecs: vec!["main:main".into(), "feat".into()],
                push_all: false,
                push_tags: true,
                push_mirror: false,
                delete_only: false,
                has_non_utf8_selector: false,
            })
        );

        let mirror = parse_git_invocation(&os(&["push", "--mirror", "--repo=upstream"]));
        assert_eq!(
            mirror.action,
            GitAction::Push(PushOpts {
                remote: Some("upstream".into()),
                refspecs: vec![],
                push_all: false,
                push_tags: false,
                push_mirror: true,
                delete_only: false,
                has_non_utf8_selector: false,
            })
        );

        let delete = parse_git_invocation(&os(&["push", "-d", "origin", "old-branch"]));
        assert_eq!(
            delete.action,
            GitAction::Push(PushOpts {
                remote: Some("origin".into()),
                refspecs: vec!["old-branch".into()],
                push_all: false,
                push_tags: false,
                push_mirror: false,
                delete_only: true,
                has_non_utf8_selector: false,
            })
        );
    }

    #[test]
    fn unknown_subcommand_routes_to_alias_check() {
        let parsed = parse_git_invocation(&os(&["ci", "-am", "hello"]));
        assert_eq!(
            parsed.action,
            GitAction::CheckAlias {
                subcommand: "ci".into(),
                rest: os(&["-am", "hello"]),
            }
        );
    }

    #[test]
    fn split_alias_words_handles_quotes_and_rejects_unterminated() {
        assert_eq!(
            split_alias_words("commit -m 'hello world' --no-verify"),
            Some(vec![
                "commit".into(),
                "-m".into(),
                "hello world".into(),
                "--no-verify".into()
            ])
        );
        assert_eq!(split_alias_words("commit -m 'unterminated"), None);
    }

    #[cfg(unix)]
    #[test]
    fn resolve_real_git_skips_shim_dir_and_own_exe() {
        use std::os::unix::fs::PermissionsExt;

        let temp = tempfile::tempdir().unwrap();
        let shim_dir = temp.path().join("lease-bin");
        let real_dir = temp.path().join("usr-bin");
        std::fs::create_dir_all(&shim_dir).unwrap();
        std::fs::create_dir_all(&real_dir).unwrap();

        let own = temp.path().join("waylode-hook");
        std::fs::write(&own, b"#!/bin/sh\n").unwrap();
        std::fs::set_permissions(&own, std::fs::Permissions::from_mode(0o755)).unwrap();

        std::os::unix::fs::symlink(&own, shim_dir.join("git")).unwrap();

        let real_git = real_dir.join("git");
        std::fs::write(&real_git, b"#!/bin/sh\n").unwrap();
        std::fs::set_permissions(&real_git, std::fs::Permissions::from_mode(0o755)).unwrap();

        let path = std::env::join_paths([&shim_dir, &real_dir]).unwrap();
        let found = resolve_real_git(&path, std::slice::from_ref(&shim_dir), Some(&own));
        assert_eq!(found, Some(real_git.clone()));

        // Even if shim_dir was not in skip_dirs, own_exe match still skips it.
        let found_without_skip = resolve_real_git(&path, &[], Some(&own));
        assert_eq!(found_without_skip, Some(real_git));
    }
}
