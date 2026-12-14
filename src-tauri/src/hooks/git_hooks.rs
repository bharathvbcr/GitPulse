//! Local git hook modes (`git-pre-commit`, `git-commit-msg`, `git-pre-push`)
//! and non-destructive repository hook installer.
//!
//! All scanning runs 100% locally and offline in-process via `crate::leak_scan`
//! without starting the GUI or MCP server. Refusal messages never echo matched
//! secret values.

use crate::engine::git_cli::{find_git_root, git, git_captured};
use crate::leak_scan::range::{scan_range, AnnotatedTag, PushRange, RangeLimits};
use crate::leak_scan::staged::{
    guard_commit_message, guard_commit_with_index, refusal, Gate, Policy, ScanFailure,
};
use std::collections::HashSet;
use std::io::Read;
use std::path::{Path, PathBuf};

/// Subcommand names handled by `waylode-hook`.
pub const PRE_COMMIT_MODE: &str = "git-pre-commit";
pub const COMMIT_MSG_MODE: &str = "git-commit-msg";
pub const PRE_PUSH_MODE: &str = "git-pre-push";

/// Managed git hook file names installed in the repository hook directory.
pub const MANAGED_HOOKS: [&str; 3] = ["pre-commit", "commit-msg", "pre-push"];

/// Marker written into installed shims so re-installation is idempotent and
/// uninstallation never deletes user-authored hooks.
pub const SHIM_MARKER: &str = "# waylode-git-hook-managed v1";

/// Suffix appended when preserving a pre-existing user hook for chaining.
pub const CHAINED_SUFFIX: &str = ".waylode-chained";

/// Environment variable that lets a user opt out at runtime while still running
/// any chained pre-existing hook.
pub const SKIP_HOOKS_ENV: &str = "WAYLODE_SKIP_GIT_HOOKS";

/// Maximum commit message file size read by `git-commit-msg` (1 MiB).
const MAX_COMMIT_MSG_BYTES: u64 = 1024 * 1024;

/// Maximum stdin size read by `git-pre-push` (4 MiB).
const MAX_PRE_PUSH_STDIN_BYTES: u64 = 4 * 1024 * 1024;

/// All-zero SHA-1 / SHA-256 object id git passes for ref deletions or new refs.
fn is_zero_oid(oid: &str) -> bool {
    !oid.is_empty() && oid.bytes().all(|b| b == b'0')
}

/// Outcome of running a git hook mode: exit code (`0` = allow, `1` = block)
/// and an optional redacted message for stderr.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GitHookOutcome {
    pub exit_code: i32,
    pub stderr: Option<String>,
}

impl GitHookOutcome {
    fn allow() -> Self {
        Self {
            exit_code: 0,
            stderr: None,
        }
    }

    fn block(message: impl Into<String>) -> Self {
        Self {
            exit_code: 1,
            stderr: Some(message.into()),
        }
    }
}

fn parse_repo_flag(args: &[String]) -> (Option<PathBuf>, Vec<&str>) {
    let mut repo = None;
    let mut positional = Vec::new();
    let mut iter = args.iter();
    while let Some(arg) = iter.next() {
        if arg == "--repo" {
            if let Some(val) = iter.next() {
                repo = Some(PathBuf::from(val));
            }
        } else if let Some(val) = arg.strip_prefix("--repo=") {
            repo = Some(PathBuf::from(val));
        } else {
            positional.push(arg.as_str());
        }
    }
    (repo, positional)
}

fn resolve_repo(explicit: Option<PathBuf>) -> Result<PathBuf, String> {
    let base = match explicit {
        Some(path) => path,
        None => std::env::current_dir()
            .map_err(|e| format!("could not determine current directory: {e}"))?,
    };
    if let Some(root) = find_git_root(&base) {
        return Ok(root);
    }
    // Fall back to `base` itself (e.g. a bare repo or worktree root).
    Ok(base)
}

/// Runs `waylode-hook git-pre-commit [--repo <path>]`.
///
/// Scans staged diffs and binary blobs using `leak_scan::staged`. Honors
/// `GIT_INDEX_FILE` when set by git (e.g. `git commit -a` or `git commit <file>`).
pub fn run_pre_commit(args: &[String]) -> GitHookOutcome {
    let (explicit_repo, _) = parse_repo_flag(args);
    let repo = match resolve_repo(explicit_repo) {
        Ok(r) => r,
        Err(msg) => {
            let err = refusal(Gate::Commit, None, Some(&ScanFailure(msg)));
            return GitHookOutcome::block(err.into_message());
        }
    };
    let index_file = std::env::var_os("GIT_INDEX_FILE")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .map(|p| if p.is_absolute() { p } else { repo.join(p) });

    match guard_commit_with_index(&repo, &[], None, index_file.as_deref(), Policy::Enforce) {
        Ok(()) => GitHookOutcome::allow(),
        Err(err) => GitHookOutcome::block(err.into_message()),
    }
}

/// Runs `waylode-hook git-commit-msg <commit-msg-file>`.
///
/// Scans the commit message file in-process via `leak_scan::staged::guard_commit_message`.
pub fn run_commit_msg(args: &[String]) -> GitHookOutcome {
    let (_, positional) = parse_repo_flag(args);
    let Some(msg_path) = positional.first() else {
        let err = refusal(
            Gate::Commit,
            None,
            Some(&ScanFailure(
                "git-commit-msg requires the path to the commit message file".into(),
            )),
        );
        return GitHookOutcome::block(err.into_message());
    };
    let file = match std::fs::File::open(msg_path) {
        Ok(f) => f,
        Err(_) => {
            let err = refusal(
                Gate::Commit,
                None,
                Some(&ScanFailure(
                    "could not open the commit message file for secret scanning".into(),
                )),
            );
            return GitHookOutcome::block(err.into_message());
        }
    };
    let mut buf = Vec::new();
    let read_res = file
        .take(MAX_COMMIT_MSG_BYTES.saturating_add(1))
        .read_to_end(&mut buf);
    if read_res.is_err() || (buf.len() as u64) > MAX_COMMIT_MSG_BYTES {
        let err = refusal(
            Gate::Commit,
            None,
            Some(&ScanFailure(
                "commit message file could not be read within the scan size limit".into(),
            )),
        );
        return GitHookOutcome::block(err.into_message());
    }
    let text = String::from_utf8_lossy(&buf);
    match guard_commit_message(&text, Policy::Enforce) {
        Ok(()) => GitHookOutcome::allow(),
        Err(err) => GitHookOutcome::block(err.into_message()),
    }
}

/// Runs `waylode-hook git-pre-push [--repo <path>] [remote-name] [remote-url]`.
///
/// Reads git's `pre-push` stdin (`<local-ref> <local-oid> <remote-ref> <remote-oid>`)
/// and scans every pushed commit diff, binary blob, commit message, and annotated
/// tag message via `leak_scan::range::scan_range`.
pub fn run_pre_push(args: &[String], stdin: impl Read) -> GitHookOutcome {
    let (explicit_repo, positional) = parse_repo_flag(args);
    let remote_name = positional.first().copied().unwrap_or("origin");
    let repo = match resolve_repo(explicit_repo) {
        Ok(r) => r,
        Err(msg) => {
            let err = refusal(Gate::Push, None, Some(&ScanFailure(msg)));
            return GitHookOutcome::block(err.into_message());
        }
    };

    let mut raw_stdin = Vec::new();
    let read_res = stdin
        .take(MAX_PRE_PUSH_STDIN_BYTES.saturating_add(1))
        .read_to_end(&mut raw_stdin);
    if read_res.is_err() || (raw_stdin.len() as u64) > MAX_PRE_PUSH_STDIN_BYTES {
        let err = refusal(
            Gate::Push,
            None,
            Some(&ScanFailure(
                "pre-push ref list could not be read within the scan size limit".into(),
            )),
        );
        return GitHookOutcome::block(err.into_message());
    }

    let range = match build_pre_push_range(&repo, remote_name, &String::from_utf8_lossy(&raw_stdin))
    {
        Ok(range) => range,
        Err(failure) => {
            return GitHookOutcome::block(refusal(Gate::Push, None, Some(&failure)).into_message())
        }
    };

    if range.include.is_empty() && range.annotated_tags.is_empty() && range.non_commits.is_empty() {
        return GitHookOutcome::allow();
    }

    match scan_range(&repo, &range, RangeLimits::DEFAULT) {
        Ok(scan) if scan.tally.is_clean() => GitHookOutcome::allow(),
        Ok(scan) => {
            GitHookOutcome::block(refusal(Gate::Push, Some(&scan.tally), None).into_message())
        }
        Err(failure) => {
            GitHookOutcome::block(refusal(Gate::Push, None, Some(&failure)).into_message())
        }
    }
}

fn git_optional(repo: &Path, args: &[&str]) -> Result<Option<String>, ScanFailure> {
    let run = git_captured(repo, args)
        .map_err(|_| ScanFailure("git could not inspect pushed refs".into()))?;
    if run.incomplete.is_some() {
        return Err(ScanFailure(
            "git ref inspection output was truncated".into(),
        ));
    }
    match run.status_code {
        0 => Ok(Some(
            String::from_utf8_lossy(&run.stdout).trim().to_string(),
        )),
        1 => Ok(None),
        _ => Err(ScanFailure("git could not inspect pushed refs".into())),
    }
}

fn build_pre_push_range(
    repo: &Path,
    remote: &str,
    stdin_text: &str,
) -> Result<PushRange, ScanFailure> {
    let mut include = Vec::new();
    let mut exclude = Vec::new();
    let mut exclude_seen = HashSet::new();
    let mut non_commits = Vec::new();
    let mut annotated_tags = Vec::new();

    for line in stdin_text.lines() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        let parts: Vec<&str> = line.split_whitespace().collect();
        if parts.len() < 4 {
            return Err(ScanFailure(
                "git pre-push hook received a malformed ref line".into(),
            ));
        }
        let local_ref = parts[0];
        let local_oid = parts[1];
        let remote_oid = parts[3];

        if is_zero_oid(local_oid) {
            // Ref deletion: nothing new is being pushed.
            continue;
        }
        if !is_zero_oid(remote_oid) && exclude_seen.insert(remote_oid.to_string()) {
            exclude.push(remote_oid.to_string());
        }

        match git_optional(repo, &["cat-file", "-t", local_oid])?.as_deref() {
            Some("commit") => include.push(local_oid.to_string()),
            Some("tag") => {
                annotated_tags.push(AnnotatedTag {
                    name: local_ref.to_string(),
                    oid: local_oid.to_string(),
                });
                let peeled = format!("{local_oid}^{{commit}}");
                match git_optional(repo, &["rev-parse", "--verify", "--quiet", &peeled])? {
                    Some(commit) => include.push(commit),
                    None => non_commits.push(local_ref.to_string()),
                }
            }
            _ => non_commits.push(local_ref.to_string()),
        }
    }

    // Also exclude commits already recorded under `refs/remotes/<remote>/` so
    // pushing a brand-new branch does not re-scan already-published history.
    if !remote.is_empty() && !remote.contains('/') && !remote.contains('\\') {
        let tracking = format!("refs/remotes/{remote}/");
        if let Ok(out) = git(repo, &["for-each-ref", "--format=%(objectname)", &tracking]) {
            for line in String::from_utf8_lossy(&out).lines() {
                let oid = line.trim();
                if !oid.is_empty() && exclude_seen.insert(oid.to_string()) {
                    exclude.push(oid.to_string());
                }
            }
        }
    }

    Ok(PushRange {
        remote: remote.to_string(),
        include,
        exclude,
        non_commits,
        annotated_tags,
    })
}

/* ── Non-destructive git hook installer ───────────────────────────────────── */

/// Options for [`install_git_hooks`].
#[derive(Debug, Clone, Default)]
pub struct InstallOptions {
    /// Explicit path to `waylode-hook`. Defaults to `"waylode-hook"` on `PATH`.
    pub hook_binary: Option<PathBuf>,
    /// When true, exits cleanly without modifying any hook files.
    pub opt_out: bool,
}

/// Action taken for one git hook during [`install_git_hooks`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HookInstallAction {
    /// Freshly installed a managed shim.
    Installed,
    /// Updated an already-managed shim in place.
    Updated,
    /// Moved a pre-existing user hook to `<hook>.waylode-chained` and installed a chaining shim.
    ChainedExisting,
    /// Skipped because the user opted out.
    SkippedOptOut,
}

/// Summary returned by [`install_git_hooks`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InstallReport {
    pub hooks_dir: PathBuf,
    pub actions: Vec<(String, HookInstallAction)>,
}

/// Summary returned by [`uninstall_git_hooks`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UninstallReport {
    pub hooks_dir: PathBuf,
    pub removed: Vec<String>,
    pub restored: Vec<String>,
}

/// Resolves the active git hooks directory for `repo`, respecting
/// `core.hooksPath` when configured and otherwise using `git rev-parse --git-path hooks`.
pub fn resolve_hooks_dir(repo: &Path) -> Result<PathBuf, String> {
    if let Ok(run) = git_captured(repo, &["config", "--get", "core.hooksPath"]) {
        if run.status_code == 0 {
            let configured = String::from_utf8_lossy(&run.stdout).trim().to_string();
            if !configured.is_empty() {
                let path = PathBuf::from(configured);
                return Ok(if path.is_absolute() {
                    path
                } else {
                    repo.join(path)
                });
            }
        }
    }
    let raw = git(repo, &["rev-parse", "--git-path", "hooks"])
        .map_err(|e| format!("could not resolve git hooks directory: {}", e.message()))?;
    let rel = String::from_utf8_lossy(&raw).trim().to_string();
    if rel.is_empty() {
        return Err("git returned an empty hooks directory path".into());
    }
    let path = PathBuf::from(rel);
    Ok(if path.is_absolute() {
        path
    } else {
        repo.join(path)
    })
}

fn shell_single_quote(raw: &str) -> String {
    format!("'{}'", raw.replace('\'', "'\"'\"'"))
}

fn render_shim(hook_name: &str, mode: &str, hook_binary: &str) -> String {
    let bin = shell_single_quote(hook_binary);
    let chained = format!("\"$HOOK_DIR/{hook_name}{CHAINED_SUFFIX}\"");
    if hook_name == "pre-push" {
        // Buffer stdin so both `waylode-hook git-pre-push` and any chained
        // pre-existing user `pre-push` hook receive the exact same ref lines.
        format!(
            "#!/bin/sh\n\
             {SHIM_MARKER}\n\
             # Non-destructive Waylode secret-scan shim (chains pre-existing hooks).\n\
             HOOK_DIR=$(CDPATH= cd -- \"$(dirname -- \"$0\")\" && pwd)\n\
             CHAINED={chained}\n\
             TMP_STDIN=\"\"\n\
             cleanup() {{ [ -n \"$TMP_STDIN\" ] && rm -f \"$TMP_STDIN\"; }}\n\
             trap cleanup EXIT HUP INT TERM\n\
             TMP_STDIN=$(mktemp \"${{TMPDIR:-/tmp}}/waylode-pre-push.XXXXXX\") || exit 1\n\
             cat > \"$TMP_STDIN\"\n\
             if [ \"${{{SKIP_HOOKS_ENV}:-0}}\" != \"1\" ]; then\n\
               {bin} {mode} \"$@\" < \"$TMP_STDIN\"\n\
               STATUS=$?\n\
               if [ \"$STATUS\" -ne 0 ]; then\n\
                 exit \"$STATUS\"\n\
               fi\n\
             fi\n\
             if [ -x \"$CHAINED\" ]; then\n\
               \"$CHAINED\" \"$@\" < \"$TMP_STDIN\"\n\
               exit $?\n\
             fi\n\
             exit 0\n"
        )
    } else {
        format!(
            "#!/bin/sh\n\
             {SHIM_MARKER}\n\
             # Non-destructive Waylode secret-scan shim (chains pre-existing hooks).\n\
             HOOK_DIR=$(CDPATH= cd -- \"$(dirname -- \"$0\")\" && pwd)\n\
             CHAINED={chained}\n\
             if [ \"${{{SKIP_HOOKS_ENV}:-0}}\" != \"1\" ]; then\n\
               {bin} {mode} \"$@\"\n\
               STATUS=$?\n\
               if [ \"$STATUS\" -ne 0 ]; then\n\
                 exit \"$STATUS\"\n\
               fi\n\
             fi\n\
             if [ -x \"$CHAINED\" ]; then\n\
               exec \"$CHAINED\" \"$@\"\n\
             fi\n\
             exit 0\n"
        )
    }
}

fn hook_mode_for(hook_name: &str) -> &'static str {
    match hook_name {
        "pre-commit" => PRE_COMMIT_MODE,
        "commit-msg" => COMMIT_MSG_MODE,
        "pre-push" => PRE_PUSH_MODE,
        _ => PRE_COMMIT_MODE,
    }
}

fn is_managed_shim(path: &Path) -> bool {
    std::fs::read_to_string(path)
        .map(|content| content.contains(SHIM_MARKER))
        .unwrap_or(false)
}

#[cfg(unix)]
fn set_executable(path: &Path) -> Result<(), String> {
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755))
        .map_err(|e| format!("failed to mark {} executable: {e}", path.display()))
}

#[cfg(not(unix))]
fn set_executable(_path: &Path) -> Result<(), String> {
    Ok(())
}

/// Installs thin `waylode-hook` shims for `pre-commit`, `commit-msg`, and
/// `pre-push` into the repository's git hook directory without overwriting
/// existing user hooks.
pub fn install_git_hooks(repo: &Path, options: &InstallOptions) -> Result<InstallReport, String> {
    let hooks_dir = resolve_hooks_dir(repo)?;
    if options.opt_out {
        return Ok(InstallReport {
            hooks_dir,
            actions: MANAGED_HOOKS
                .iter()
                .map(|h| ((*h).to_string(), HookInstallAction::SkippedOptOut))
                .collect(),
        });
    }
    std::fs::create_dir_all(&hooks_dir).map_err(|e| {
        format!(
            "failed to create hooks directory {}: {e}",
            hooks_dir.display()
        )
    })?;

    let hook_binary = options
        .hook_binary
        .as_deref()
        .and_then(|p| p.to_str())
        .unwrap_or("waylode-hook");

    let mut actions = Vec::with_capacity(MANAGED_HOOKS.len());
    for hook_name in MANAGED_HOOKS {
        let hook_path = hooks_dir.join(hook_name);
        let chained_path = hooks_dir.join(format!("{hook_name}{CHAINED_SUFFIX}"));
        let action = if hook_path.exists() {
            if is_managed_shim(&hook_path) {
                HookInstallAction::Updated
            } else {
                if chained_path.exists() {
                    return Err(format!(
                        "refusing to overwrite existing chained hook backup {}",
                        chained_path.display()
                    ));
                }
                std::fs::rename(&hook_path, &chained_path).map_err(|e| {
                    format!(
                        "failed to preserve existing hook {} at {}: {e}",
                        hook_path.display(),
                        chained_path.display()
                    )
                })?;
                HookInstallAction::ChainedExisting
            }
        } else {
            HookInstallAction::Installed
        };

        let script = render_shim(hook_name, hook_mode_for(hook_name), hook_binary);
        std::fs::write(&hook_path, script)
            .map_err(|e| format!("failed to write hook {}: {e}", hook_path.display()))?;
        set_executable(&hook_path)?;
        actions.push((hook_name.to_string(), action));
    }

    Ok(InstallReport { hooks_dir, actions })
}

/// Removes Waylode-managed shims and restores any preserved
/// `<hook>.waylode-chained` user hooks back to their original paths.
pub fn uninstall_git_hooks(repo: &Path) -> Result<UninstallReport, String> {
    let hooks_dir = resolve_hooks_dir(repo)?;
    let mut removed = Vec::new();
    let mut restored = Vec::new();
    for hook_name in MANAGED_HOOKS {
        let hook_path = hooks_dir.join(hook_name);
        let chained_path = hooks_dir.join(format!("{hook_name}{CHAINED_SUFFIX}"));
        if hook_path.exists() && is_managed_shim(&hook_path) {
            std::fs::remove_file(&hook_path).map_err(|e| {
                format!("failed to remove managed hook {}: {e}", hook_path.display())
            })?;
            removed.push(hook_name.to_string());
            if chained_path.exists() {
                std::fs::rename(&chained_path, &hook_path).map_err(|e| {
                    format!(
                        "failed to restore chained hook {} to {}: {e}",
                        chained_path.display(),
                        hook_path.display()
                    )
                })?;
                restored.push(hook_name.to_string());
            }
        }
    }
    Ok(UninstallReport {
        hooks_dir,
        removed,
        restored,
    })
}
