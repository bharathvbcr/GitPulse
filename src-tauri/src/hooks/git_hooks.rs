//! Waylode-managed Git hooks (`pre-commit` and `pre-push`) and safe hook chaining.
//!
//! Waylode injects a managed hooks directory into every spawned agent terminal
//! and worktree session via Git's environment configuration variables
//! (`GIT_CONFIG_COUNT`, `GIT_CONFIG_KEY_0=core.hooksPath`,
//! `GIT_CONFIG_VALUE_0=<managed_hooks_dir>`), without mutating repository files
//! or `~/.gitconfig`.
//!
//! Each managed hook script invokes `waylode-hook git-hook <event> "$@"`:
//! - `pre-commit` enforces `leak_scan::staged::guard_commit_with_index` with
//!   `Policy::Enforce` (respecting `GIT_INDEX_FILE` for `git commit -a` /
//!   `git commit <file>`).
//! - `pre-push` buffers Git's ref-tuple stdin, builds a `PushRange`, and
//!   enforces `leak_scan::range::scan_range` with `RangeLimits::DEFAULT`.
//! - Only after `leak_scan` passes AND `repository_trust::require` approves the
//!   repository does `waylode-hook` chain execution to any pre-existing user or
//!   repository hook (replaying buffered stdin for `pre-push`).
//!
//! Every error path fails closed (non-zero exit code) and never prints raw
//! secret values or offending source lines.

use std::collections::HashSet;
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use crate::engine::git_cli::{
    find_git_root, git_captured, resolve_git_common_dir, without_lazy_fetch,
};
use crate::leak_scan::range::{scan_range, PushRange, RangeLimits};
use crate::leak_scan::staged::{guard_commit_with_index, refusal, Gate, Policy, ScanFailure};

/// Top-level subcommand handled by `waylode-hook`.
pub const SUBCOMMAND: &str = "git-hook";

/// Subdirectory under Waylode's config directory holding managed hook wrappers.
pub const HOOKS_DIR_NAME: &str = "git-hooks";

/// Environment variable recording a pre-existing `core.hooksPath` discovered
/// before Waylode applied its managed `core.hooksPath` override.
pub const CHAIN_HOOKS_PATH_ENV: &str = "WAYLODE_CHAIN_HOOKS_PATH";

/// Optional environment variable naming the active Waylode managed hooks
/// directory (used by tests and `active_commit_hooks`).
pub const MANAGED_HOOKS_DIR_ENV: &str = "WAYLODE_MANAGED_HOOKS_DIR";

/// Hook events managed by Waylode.
pub const HOOK_EVENTS: [&str; 2] = ["pre-commit", "pre-push"];

/// `<config>/git-hooks`: the managed hooks directory injected into spawned terminals.
pub fn managed_hooks_dir(config_dir: &Path) -> PathBuf {
    config_dir.join(HOOKS_DIR_NAME)
}

/// Whether `dir` currently holds usable executable `pre-commit` and `pre-push` wrappers.
pub fn hooks_dir_usable(dir: &Path) -> bool {
    HOOK_EVENTS
        .iter()
        .all(|event| is_executable_file(&dir.join(event)))
}

/// Returns the default managed hooks directory if it exists and is usable.
pub fn default_usable_hooks_dir() -> Option<PathBuf> {
    if let Ok(explicit) = std::env::var(MANAGED_HOOKS_DIR_ENV) {
        let trimmed = explicit.trim();
        if !trimmed.is_empty() {
            let path = PathBuf::from(trimmed);
            if hooks_dir_usable(&path) {
                return Some(path);
            }
        }
    }
    let dir = crate::tool_config::default_config_dir().map(|c| managed_hooks_dir(&c))?;
    hooks_dir_usable(&dir).then_some(dir)
}

/// Returns `true` if `dir` resolves to Waylode's own managed hooks directory.
/// Never trusts marker files inside arbitrary repositories.
pub fn is_managed_hooks_dir(dir: &Path) -> bool {
    if let Ok(explicit) = std::env::var(MANAGED_HOOKS_DIR_ENV) {
        let trimmed = explicit.trim();
        if !trimmed.is_empty() && same_directory(dir, Path::new(trimmed)) {
            return true;
        }
    }
    if let Some(default_dir) =
        crate::tool_config::default_config_dir().map(|c| managed_hooks_dir(&c))
    {
        if same_directory(dir, &default_dir) {
            return true;
        }
    }
    false
}

/// Returns `true` when `a` and `b` point to the same directory (canonicalized when possible).
pub fn same_directory(a: &Path, b: &Path) -> bool {
    let ca = std::fs::canonicalize(a).unwrap_or_else(|_| a.to_path_buf());
    let cb = std::fs::canonicalize(b).unwrap_or_else(|_| b.to_path_buf());
    ca == cb
}

/// POSIX single-quote escaping for embedding a binary path in a `#!/bin/sh` wrapper.
fn sh_single_quote(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('\'');
    for ch in s.chars() {
        if ch == '\'' {
            out.push_str("'\\''");
        } else {
            out.push(ch);
        }
    }
    out.push('\'');
    out
}

/// Renders the thin POSIX shell wrapper for `event` invoking `hook_bin`.
pub fn wrapper_script(hook_bin: &Path, event: &str) -> Result<String, String> {
    let bin = hook_bin.to_str().ok_or_else(|| {
        format!(
            "waylode-hook path is not valid UTF-8: {}",
            hook_bin.display()
        )
    })?;
    Ok(format!(
        "#!/bin/sh\nexec {} {} {} \"$@\"\n",
        sh_single_quote(bin),
        SUBCOMMAND,
        event
    ))
}

/// Creates or atomically updates `<config_dir>/git-hooks/{pre-commit,pre-push}`
/// pointing at `hook_bin`.
pub fn ensure_hooks_dir(config_dir: &Path, hook_bin: &Path) -> Result<PathBuf, String> {
    let dir = managed_hooks_dir(config_dir);
    std::fs::create_dir_all(config_dir)
        .map_err(|e| format!("cannot create {}: {e}", config_dir.display()))?;
    #[cfg(unix)]
    crate::hooks::advisory_once::private_dir(&dir)
        .map_err(|why| format!("cannot use {}: {why}", dir.display()))?;
    #[cfg(not(unix))]
    std::fs::create_dir_all(&dir).map_err(|e| format!("cannot create {}: {e}", dir.display()))?;

    for event in HOOK_EVENTS {
        let content = wrapper_script(hook_bin, event)?;
        let target = dir.join(event);
        let unchanged = std::fs::read_to_string(&target)
            .ok()
            .is_some_and(|existing| existing == content)
            && is_executable_file(&target);
        if unchanged {
            continue;
        }
        let tmp = dir.join(format!(".{event}.tmp.{}", std::process::id()));
        std::fs::write(&tmp, content.as_bytes())
            .map_err(|e| format!("cannot write {}: {e}", tmp.display()))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o755))
                .map_err(|e| format!("cannot chmod {}: {e}", tmp.display()))?;
        }
        std::fs::rename(&tmp, &target).map_err(|e| {
            let _ = std::fs::remove_file(&tmp);
            format!("cannot install {}: {e}", target.display())
        })?;
    }
    Ok(dir)
}

/// Checks if `path` is a regular file with execute permission (on Unix).
pub fn is_executable_file(path: &Path) -> bool {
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

/// Extracts any `core.hooksPath` value configured in `GIT_CONFIG_COUNT` /
/// `GIT_CONFIG_KEY_<i>` / `GIT_CONFIG_VALUE_<i>` pairs (last occurrence wins).
pub fn extract_env_hooks_path(env_pairs: &[(String, String)]) -> Option<String> {
    let count: usize = env_pairs
        .iter()
        .find(|(k, _)| k == "GIT_CONFIG_COUNT")
        .and_then(|(_, v)| v.trim().parse().ok())?;
    let mut found: Option<String> = None;
    for i in 0..count {
        let key_name = format!("GIT_CONFIG_KEY_{i}");
        let val_name = format!("GIT_CONFIG_VALUE_{i}");
        let key = env_pairs
            .iter()
            .find(|(k, _)| k == &key_name)
            .map(|(_, v)| v.as_str());
        if key.is_some_and(|k| k.eq_ignore_ascii_case("core.hooksPath")) {
            let val = env_pairs
                .iter()
                .find(|(k, _)| k == &val_name)
                .map(|(_, v)| v.trim().to_string())
                .unwrap_or_default();
            if val.is_empty() {
                found = None;
            } else {
                found = Some(val);
            }
        }
    }
    found
}

/// Resolves any pre-existing `core.hooksPath` before Waylode injects its own
/// managed hooks directory.
///
/// Order:
/// 1. Existing `WAYLODE_CHAIN_HOOKS_PATH` in `env_pairs` (if non-empty and not `managed_dir`).
/// 2. Existing `core.hooksPath` in `GIT_CONFIG_*` in `env_pairs` (if non-empty and not `managed_dir`).
/// 3. `git config --get core.hooksPath` in `cwd` (reads repo/global/system config without
///    Waylode's env override), if `cwd` is an existing directory.
pub fn discover_prior_hooks_path(
    cwd: &Path,
    env_pairs: &[(String, String)],
    managed_dir: &Path,
) -> Option<String> {
    let resolve_candidate = |raw: &str| -> Option<String> {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return None;
        }
        let path = Path::new(trimmed);
        let abs = if path.is_absolute() {
            path.to_path_buf()
        } else {
            cwd.join(path)
        };
        if same_directory(&abs, managed_dir) {
            return None;
        }
        Some(trimmed.to_string())
    };

    if let Some((_, existing)) = env_pairs.iter().find(|(k, _)| k == CHAIN_HOOKS_PATH_ENV) {
        if let Some(valid) = resolve_candidate(existing) {
            return Some(valid);
        }
    }
    if let Some(env_hooks) = extract_env_hooks_path(env_pairs) {
        if let Some(valid) = resolve_candidate(&env_hooks) {
            return Some(valid);
        }
    }
    if cwd.is_dir() {
        if let Ok(run) = git_captured(cwd, &["config", "--get", "core.hooksPath"]) {
            if run.success {
                let text = String::from_utf8_lossy(&run.stdout);
                if let Some(valid) = resolve_candidate(&text) {
                    return Some(valid);
                }
            }
        }
    }
    None
}

/// Resolves the underlying hooks directory for `repo` (ignoring `managed_dir`),
/// used both for hook chaining and for `merge_tree::active_commit_hooks`.
pub fn underlying_hooks_dir(
    repo: &Path,
    chain_env: Option<&str>,
    managed_dir: Option<&Path>,
) -> Option<PathBuf> {
    let is_managed = |candidate: &Path| {
        managed_dir.is_some_and(|m| same_directory(candidate, m)) || is_managed_hooks_dir(candidate)
    };
    let resolve_path = |raw: &str| -> Option<PathBuf> {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return None;
        }
        let p = Path::new(trimmed);
        let abs = if p.is_absolute() {
            p.to_path_buf()
        } else {
            repo.join(p)
        };
        if is_managed(&abs) {
            return None;
        }
        Some(abs)
    };

    if let Some(chain) = chain_env {
        if let Some(dir) = resolve_path(chain) {
            return Some(dir);
        }
    }

    if let Ok(run) = git_captured(repo, &["config", "--get", "core.hooksPath"]) {
        if run.success {
            let text = String::from_utf8_lossy(&run.stdout);
            if let Some(dir) = resolve_path(&text) {
                return Some(dir);
            }
        }
    }

    resolve_git_common_dir(repo)
        .ok()
        .map(|common| common.join("hooks"))
        .filter(|dir| !is_managed(dir))
}

/// Resolves the downstream hook executable for `event` (`pre-commit` or `pre-push`),
/// if one exists and is not inside Waylode's managed hooks directory.
pub fn resolve_chained_hook(
    repo: &Path,
    event: &str,
    chain_env: Option<&str>,
    managed_dir: Option<&Path>,
) -> Option<PathBuf> {
    let dir = underlying_hooks_dir(repo, chain_env, managed_dir)?;
    let hook = dir.join(event);
    is_executable_file(&hook).then_some(hook)
}

/// Entry point for `waylode-hook git-hook <pre-commit|pre-push> [hook-args...]`.
pub fn run_cli(args: &[String]) -> i32 {
    let Some(event) = args.first().map(String::as_str) else {
        let _ = writeln!(
            io::stderr(),
            "waylode-hook git-hook: missing hook event (expected pre-commit or pre-push)"
        );
        return 1;
    };
    let hook_args = &args[1..];
    match event {
        "pre-commit" => run_pre_commit_from_env(hook_args),
        "pre-push" => run_pre_push_from_env(hook_args),
        other => {
            let _ = writeln!(
                io::stderr(),
                "waylode-hook git-hook: unsupported hook event {other:?}"
            );
            1
        }
    }
}

fn resolve_hook_repo() -> Result<(PathBuf, PathBuf), ScanFailure> {
    let cwd = std::env::current_dir()
        .map_err(|_| ScanFailure("could not determine current directory for git hook".into()))?;
    let start = std::env::var_os("GIT_WORK_TREE")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .map(|p| if p.is_absolute() { p } else { cwd.join(p) })
        .unwrap_or_else(|| cwd.clone());
    let repo = find_git_root(&start).unwrap_or(start);
    let canonical = std::fs::canonicalize(&repo).unwrap_or(repo);
    Ok((canonical, cwd))
}

fn resolve_git_index_file(cwd: &Path) -> Option<PathBuf> {
    let raw = std::env::var_os("GIT_INDEX_FILE")?;
    if raw.is_empty() {
        return None;
    }
    let path = PathBuf::from(raw);
    Some(if path.is_absolute() {
        path
    } else {
        cwd.join(path)
    })
}

fn run_pre_commit_from_env(hook_args: &[String]) -> i32 {
    let (repo, cwd) = match resolve_hook_repo() {
        Ok(pair) => pair,
        Err(failure) => {
            let err = refusal(Gate::Commit, None, Some(&failure));
            let _ = writeln!(io::stderr(), "{}", err.message());
            return 1;
        }
    };
    let index_file = resolve_git_index_file(&cwd);
    let chain_env = std::env::var(CHAIN_HOOKS_PATH_ENV).ok();
    let managed_env = std::env::var(MANAGED_HOOKS_DIR_ENV).ok().map(PathBuf::from);
    let mut stderr = io::stderr();
    run_pre_commit(
        &repo,
        index_file.as_deref(),
        hook_args,
        chain_env.as_deref(),
        managed_env.as_deref(),
        &mut stderr,
    )
}

/// Runs the managed `pre-commit` gate and, on a clean scan, chains any trusted
/// downstream `pre-commit` hook.
pub fn run_pre_commit(
    repo: &Path,
    index_file: Option<&Path>,
    hook_args: &[String],
    chain_env: Option<&str>,
    managed_dir: Option<&Path>,
    stderr: &mut dyn Write,
) -> i32 {
    if let Err(err) = guard_commit_with_index(repo, &[], index_file, Policy::Enforce) {
        let _ = writeln!(stderr, "{}", err.message());
        return 1;
    }
    chain_downstream_hook(
        repo,
        "pre-commit",
        hook_args,
        None,
        chain_env,
        managed_dir,
        stderr,
    )
}

fn run_pre_push_from_env(hook_args: &[String]) -> i32 {
    let (repo, _cwd) = match resolve_hook_repo() {
        Ok(pair) => pair,
        Err(failure) => {
            let err = refusal(Gate::Push, None, Some(&failure));
            let _ = writeln!(io::stderr(), "{}", err.message());
            return 1;
        }
    };
    let mut stdin_bytes = Vec::new();
    if io::stdin().read_to_end(&mut stdin_bytes).is_err() {
        let failure = ScanFailure("could not read pre-push ref list from stdin".into());
        let err = refusal(Gate::Push, None, Some(&failure));
        let _ = writeln!(io::stderr(), "{}", err.message());
        return 1;
    }
    let chain_env = std::env::var(CHAIN_HOOKS_PATH_ENV).ok();
    let managed_env = std::env::var(MANAGED_HOOKS_DIR_ENV).ok().map(PathBuf::from);
    let mut stderr = io::stderr();
    run_pre_push(
        &repo,
        hook_args,
        &stdin_bytes,
        chain_env.as_deref(),
        managed_env.as_deref(),
        &mut stderr,
    )
}

/// Runs the managed `pre-push` gate over buffered Git stdin ref tuples and, on
/// a clean scan, chains any trusted downstream `pre-push` hook with the exact
/// buffered stdin replayed.
pub fn run_pre_push(
    repo: &Path,
    hook_args: &[String],
    stdin_bytes: &[u8],
    chain_env: Option<&str>,
    managed_dir: Option<&Path>,
    stderr: &mut dyn Write,
) -> i32 {
    let remote_name = hook_args.first().map(String::as_str).unwrap_or("");
    let range = match parse_pre_push_stdin(repo, remote_name, stdin_bytes) {
        Ok(Some(range)) => range,
        Ok(None) => {
            // Pure deletion or empty push: zero objects transferred.
            return chain_downstream_hook(
                repo,
                "pre-push",
                hook_args,
                Some(stdin_bytes),
                chain_env,
                managed_dir,
                stderr,
            );
        }
        Err(failure) => {
            let err = refusal(Gate::Push, None, Some(&failure));
            let _ = writeln!(stderr, "{}", err.message());
            return 1;
        }
    };

    match scan_range(repo, &range, RangeLimits::DEFAULT) {
        Ok(scan) if scan.tally.is_clean() => {
            log::info!(
                target: "leak_scan",
                "pre-push scanned clean: {} commits, {} inputs, {} lines, {} bytes in {} ms",
                scan.commits_scanned,
                scan.tally.inputs_scanned,
                scan.tally.lines_scanned,
                scan.tally.bytes_scanned,
                scan.duration_ms
            );
            chain_downstream_hook(
                repo,
                "pre-push",
                hook_args,
                Some(stdin_bytes),
                chain_env,
                managed_dir,
                stderr,
            )
        }
        Ok(scan) => {
            let err = refusal(Gate::Push, Some(&scan.tally), None);
            let _ = writeln!(stderr, "{}", err.message());
            1
        }
        Err(failure) => {
            let err = refusal(Gate::Push, None, Some(&failure));
            let _ = writeln!(stderr, "{}", err.message());
            1
        }
    }
}

fn is_hex_oid(oid: &str) -> bool {
    matches!(oid.len(), 40 | 64) && oid.bytes().all(|b| b.is_ascii_hexdigit())
}

fn is_zero_oid(oid: &str) -> bool {
    !oid.is_empty() && oid.bytes().all(|b| b == b'0')
}

/// Parses Git's `pre-push` stdin (`<local-ref> <local-oid> <remote-ref> <remote-oid>`)
/// into a [`PushRange`]. Returns `Ok(None)` when the push deletes refs only or
/// sends no objects. Fails closed on malformed input or unresolvable objects.
pub fn parse_pre_push_stdin(
    repo: &Path,
    remote_name: &str,
    stdin_bytes: &[u8],
) -> Result<Option<PushRange>, ScanFailure> {
    let text = std::str::from_utf8(stdin_bytes)
        .map_err(|_| ScanFailure("pre-push ref list was not valid UTF-8".into()))?;

    let mut include = Vec::new();
    let mut include_seen = HashSet::new();
    let mut exclude = Vec::new();
    let mut exclude_seen = HashSet::new();
    let mut non_commits = Vec::new();

    for raw_line in text.lines() {
        let line = raw_line.trim_end_matches('\r').trim();
        if line.is_empty() {
            continue;
        }
        let parts: Vec<&str> = line.split_whitespace().collect();
        if parts.len() != 4 {
            return Err(ScanFailure(
                "pre-push ref list was not in the expected form".into(),
            ));
        }
        let (local_ref, local_oid, _remote_ref, remote_oid) =
            (parts[0], parts[1], parts[2], parts[3]);
        if !is_hex_oid(local_oid) || !is_hex_oid(remote_oid) {
            return Err(ScanFailure(
                "pre-push ref list contained an invalid object id".into(),
            ));
        }
        if is_zero_oid(local_oid) {
            // Deletion on remote: no objects are sent.
            continue;
        }

        // Peel tags/commits to commit OID; non-commit objects are recorded as
        // `non_commits` so `scan_range` skips and refuses them fail-closed.
        let peel_spec = format!("{local_oid}^{{commit}}");
        let peeled =
            without_lazy_fetch(|| git_captured(repo, &["rev-parse", "--verify", &peel_spec]))
                .map_err(|_| {
                    ScanFailure("git could not resolve an object the push would send".into())
                })?;
        if peeled.success {
            let oid = String::from_utf8_lossy(&peeled.stdout).trim().to_string();
            if is_hex_oid(&oid) {
                if include_seen.insert(oid.clone()) {
                    include.push(oid);
                }
            } else {
                return Err(ScanFailure(
                    "git returned an unexpected commit id for a pushed ref".into(),
                ));
            }
        } else {
            let exists = without_lazy_fetch(|| git_captured(repo, &["cat-file", "-e", local_oid]))
                .map_err(|_| {
                    ScanFailure("git could not inspect an object the push would send".into())
                })?;
            if exists.success {
                non_commits.push(local_ref.to_string());
            } else {
                return Err(ScanFailure(
                    "a pushed object could not be found in the local repository".into(),
                ));
            }
        }

        if !is_zero_oid(remote_oid) && !exclude_seen.contains(remote_oid) {
            let remote_spec = format!("{remote_oid}^{{commit}}");
            if let Ok(run) =
                without_lazy_fetch(|| git_captured(repo, &["rev-parse", "--verify", &remote_spec]))
            {
                if run.success {
                    let oid = String::from_utf8_lossy(&run.stdout).trim().to_string();
                    if is_hex_oid(&oid) && exclude_seen.insert(oid.clone()) {
                        exclude.push(oid);
                    }
                }
            }
        }
    }

    if include.is_empty() && non_commits.is_empty() {
        return Ok(None);
    }

    // Also exclude commits already reachable from remote-tracking refs for this
    // remote so pushing a brand-new branch does not rescan the entire history.
    if !remote_name.is_empty()
        && !remote_name.contains('/')
        && !remote_name.contains('\\')
        && !remote_name.contains(':')
    {
        let prefix = format!("refs/remotes/{remote_name}/");
        if let Ok(run) = without_lazy_fetch(|| {
            git_captured(repo, &["for-each-ref", "--format=%(objectname)", &prefix])
        }) {
            if run.success {
                for line in String::from_utf8_lossy(&run.stdout).lines() {
                    let oid = line.trim();
                    if is_hex_oid(oid) && exclude_seen.insert(oid.to_string()) {
                        exclude.push(oid.to_string());
                    }
                }
            }
        }
    }

    Ok(Some(PushRange {
        remote: remote_name.to_string(),
        include,
        exclude,
        non_commits,
    }))
}

fn chain_downstream_hook(
    repo: &Path,
    event: &str,
    hook_args: &[String],
    stdin_bytes: Option<&[u8]>,
    chain_env: Option<&str>,
    managed_dir: Option<&Path>,
    stderr: &mut dyn Write,
) -> i32 {
    let Some(downstream) = resolve_chained_hook(repo, event, chain_env, managed_dir) else {
        return 0;
    };

    // Respect repository trust rules: untrusted repositories must never
    // execute arbitrary hooks through Waylode's hook chaining.
    if let Err(err) = crate::repository_trust::require(repo) {
        let _ = writeln!(
            stderr,
            "waylode-hook git-hook {event}: refusing to execute chained hook {} in untrusted repository: {}",
            downstream.display(),
            err.message()
        );
        return 1;
    }

    let mut cmd = Command::new(&downstream);
    cmd.args(hook_args)
        .stdout(Stdio::inherit())
        .stderr(Stdio::inherit());
    if stdin_bytes.is_some() {
        cmd.stdin(Stdio::piped());
    } else {
        cmd.stdin(Stdio::inherit());
    }

    let mut child = match cmd.spawn() {
        Ok(child) => child,
        Err(err) => {
            let _ = writeln!(
                stderr,
                "waylode-hook git-hook {event}: failed to execute chained hook {}: {err}",
                downstream.display()
            );
            return 1;
        }
    };

    if let Some(bytes) = stdin_bytes {
        if let Some(mut child_stdin) = child.stdin.take() {
            // Ignore BrokenPipe in case the downstream hook exited early without reading stdin.
            if let Err(err) = child_stdin.write_all(bytes) {
                if err.kind() != io::ErrorKind::BrokenPipe {
                    let _ = writeln!(
                        stderr,
                        "waylode-hook git-hook {event}: failed to replay stdin to chained hook {}: {err}",
                        downstream.display()
                    );
                    let _ = child.kill();
                    let _ = child.wait();
                    return 1;
                }
            }
        }
    }

    match child.wait() {
        Ok(status) => status.code().unwrap_or(1),
        Err(err) => {
            let _ = writeln!(
                stderr,
                "waylode-hook git-hook {event}: failed waiting for chained hook {}: {err}",
                downstream.display()
            );
            1
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sh_single_quote_escapes_embedded_quotes_and_spaces() {
        assert_eq!(
            sh_single_quote("/tmp/a b/waylode-hook"),
            "'/tmp/a b/waylode-hook'"
        );
        assert_eq!(
            sh_single_quote("/tmp/it's/waylode-hook"),
            "'/tmp/it'\\''s/waylode-hook'"
        );
    }

    #[test]
    fn ensure_hooks_dir_installs_executable_wrappers() {
        let dir = tempfile::tempdir().unwrap();
        let fake_bin = dir.path().join("waylode-hook");
        std::fs::write(&fake_bin, "#!/bin/sh\nexit 0\n").unwrap();

        let hooks_dir = ensure_hooks_dir(dir.path(), &fake_bin).unwrap();
        assert_eq!(hooks_dir, dir.path().join(HOOKS_DIR_NAME));
        assert!(hooks_dir_usable(&hooks_dir));

        for event in HOOK_EVENTS {
            let script = std::fs::read_to_string(hooks_dir.join(event)).unwrap();
            assert!(script.starts_with("#!/bin/sh\n"));
            assert!(script.contains(&format!("git-hook {event} \"$@\"")));
            assert!(is_executable_file(&hooks_dir.join(event)));
        }
    }

    #[test]
    fn extract_env_hooks_path_reads_last_occurrence_case_insensitively() {
        let env = vec![
            ("GIT_CONFIG_COUNT".into(), "3".into()),
            ("GIT_CONFIG_KEY_0".into(), "core.hookspath".into()),
            ("GIT_CONFIG_VALUE_0".into(), "/first".into()),
            ("GIT_CONFIG_KEY_1".into(), "user.name".into()),
            ("GIT_CONFIG_VALUE_1".into(), "Alice".into()),
            ("GIT_CONFIG_KEY_2".into(), "CORE.HOOKSPATH".into()),
            ("GIT_CONFIG_VALUE_2".into(), "/second".into()),
        ];
        assert_eq!(extract_env_hooks_path(&env), Some("/second".into()));
    }

    #[test]
    fn parse_pre_push_stdin_rejects_malformed_lines() {
        let dir = tempfile::tempdir().unwrap();
        let err = parse_pre_push_stdin(dir.path(), "origin", b"only two\n").unwrap_err();
        assert!(err.0.contains("expected form"), "got: {}", err.0);

        let err = parse_pre_push_stdin(
            dir.path(),
            "origin",
            b"refs/heads/main notanoid refs/heads/main 0000000000000000000000000000000000000000\n",
        )
        .unwrap_err();
        assert!(err.0.contains("invalid object id"), "got: {}", err.0);
    }

    #[test]
    fn parse_pre_push_stdin_skips_pure_deletions() {
        let dir = tempfile::tempdir().unwrap();
        let zero = "0".repeat(40);
        let one = "1".repeat(40);
        let input = format!("(delete) {zero} refs/heads/old {one}\n");
        let range = parse_pre_push_stdin(dir.path(), "origin", input.as_bytes()).unwrap();
        assert!(range.is_none());
    }

    fn init_test_repo(dir: &Path) {
        crate::test_support::git_in(dir, &["init", "-q", "-b", "main", "."]);
        crate::test_support::git_in(dir, &["config", "user.email", "test@waylode.local"]);
        crate::test_support::git_in(dir, &["config", "user.name", "Waylode Tester"]);
        std::fs::write(dir.join("README.md"), "hello\n").unwrap();
        crate::test_support::git_in(dir, &["add", "README.md"]);
        crate::test_support::git_in(dir, &["commit", "-q", "-m", "initial"]);
    }

    fn synthetic_github_pat() -> String {
        format!("ghp_{}", "1234567890abcdef1234567890abcdef1234")
    }

    #[test]
    fn pre_commit_blocks_staged_secret_with_redacted_stderr() {
        let dir = tempfile::tempdir().unwrap();
        init_test_repo(dir.path());
        crate::test_support::trust_repo(dir.path());

        let secret = synthetic_github_pat();
        std::fs::write(
            dir.path().join("creds.txt"),
            format!("token = \"{secret}\"\n"),
        )
        .unwrap();
        crate::test_support::git_in(dir.path(), &["add", "creds.txt"]);

        let mut stderr = Vec::new();
        let code = run_pre_commit(dir.path(), None, &[], None, None, &mut stderr);
        assert_ne!(code, 0, "staged credential must be blocked");
        let msg = String::from_utf8_lossy(&stderr);
        assert!(msg.contains("Commit blocked by the secret scan"), "{msg}");
        assert!(msg.contains("creds.txt:1"), "{msg}");
        assert!(
            !msg.contains(&secret),
            "stderr must never echo raw secret: {msg}"
        );
    }

    #[test]
    fn pre_push_blocks_committed_secret_with_redacted_stderr() {
        let dir = tempfile::tempdir().unwrap();
        init_test_repo(dir.path());
        crate::test_support::trust_repo(dir.path());

        let base = crate::engine::git_cli::git_text(dir.path(), &["rev-parse", "HEAD"])
            .unwrap()
            .trim()
            .to_string();
        let secret = synthetic_github_pat();
        std::fs::write(
            dir.path().join("leaked.txt"),
            format!("key = \"{secret}\"\n"),
        )
        .unwrap();
        crate::test_support::git_in(dir.path(), &["add", "leaked.txt"]);
        crate::test_support::git_in(dir.path(), &["commit", "-q", "--no-verify", "-m", "leak"]);
        let head = crate::engine::git_cli::git_text(dir.path(), &["rev-parse", "HEAD"])
            .unwrap()
            .trim()
            .to_string();

        let stdin = format!("refs/heads/main {head} refs/heads/main {base}\n");
        let args = vec![
            "origin".to_string(),
            "https://example.invalid/repo.git".to_string(),
        ];
        let mut stderr = Vec::new();
        let code = run_pre_push(dir.path(), &args, stdin.as_bytes(), None, None, &mut stderr);
        assert_ne!(code, 0, "committed credential must be blocked on pre-push");
        let msg = String::from_utf8_lossy(&stderr);
        assert!(msg.contains("Push blocked by the secret scan"), "{msg}");
        assert!(msg.contains("leaked.txt:1"), "{msg}");
        assert!(
            !msg.contains(&secret),
            "stderr must never echo raw secret: {msg}"
        );
    }

    #[cfg(unix)]
    #[test]
    fn pre_commit_chains_repo_hook_only_when_clean_and_trusted() {
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::tempdir().unwrap();
        init_test_repo(dir.path());
        crate::test_support::trust_repo(dir.path());

        let marker = dir.path().join("hook-ran.txt");
        let repo_hooks = dir.path().join(".git").join("hooks");
        std::fs::create_dir_all(&repo_hooks).unwrap();
        let hook_path = repo_hooks.join("pre-commit");
        std::fs::write(
            &hook_path,
            format!("#!/bin/sh\necho chained > '{}'\nexit 0\n", marker.display()),
        )
        .unwrap();
        std::fs::set_permissions(&hook_path, std::fs::Permissions::from_mode(0o755)).unwrap();

        // Dirty staged secret: leak_scan blocks BEFORE downstream hook runs.
        let secret = synthetic_github_pat();
        std::fs::write(dir.path().join("bad.txt"), format!("{secret}\n")).unwrap();
        crate::test_support::git_in(dir.path(), &["add", "bad.txt"]);
        let mut stderr = Vec::new();
        let code = run_pre_commit(dir.path(), None, &[], None, None, &mut stderr);
        assert_ne!(code, 0);
        assert!(
            !marker.exists(),
            "downstream hook must not run when leak_scan blocks"
        );

        // Clean staged change: leak_scan passes and chains to downstream hook.
        crate::test_support::git_in(dir.path(), &["reset", "-q", "HEAD", "--", "bad.txt"]);
        std::fs::remove_file(dir.path().join("bad.txt")).unwrap();
        std::fs::write(dir.path().join("good.txt"), "safe content\n").unwrap();
        crate::test_support::git_in(dir.path(), &["add", "good.txt"]);
        let mut stderr = Vec::new();
        let code = run_pre_commit(dir.path(), None, &[], None, None, &mut stderr);
        assert_eq!(
            code,
            0,
            "clean commit should succeed: {}",
            String::from_utf8_lossy(&stderr)
        );
        assert_eq!(std::fs::read_to_string(&marker).unwrap().trim(), "chained");
    }

    #[cfg(unix)]
    #[test]
    fn pre_push_chains_hook_and_replays_stdin_when_clean_and_trusted() {
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::tempdir().unwrap();
        init_test_repo(dir.path());
        crate::test_support::trust_repo(dir.path());

        let base = crate::engine::git_cli::git_text(dir.path(), &["rev-parse", "HEAD"])
            .unwrap()
            .trim()
            .to_string();
        std::fs::write(dir.path().join("clean.txt"), "nothing secret here\n").unwrap();
        crate::test_support::git_in(dir.path(), &["add", "clean.txt"]);
        crate::test_support::git_in(dir.path(), &["commit", "-q", "-m", "clean"]);
        let head = crate::engine::git_cli::git_text(dir.path(), &["rev-parse", "HEAD"])
            .unwrap()
            .trim()
            .to_string();

        let custom_hooks = dir.path().join("custom-hooks");
        std::fs::create_dir_all(&custom_hooks).unwrap();
        let captured = dir.path().join("captured-stdin.txt");
        let hook_path = custom_hooks.join("pre-push");
        std::fs::write(
            &hook_path,
            format!("#!/bin/sh\ncat > '{}'\nexit 0\n", captured.display()),
        )
        .unwrap();
        std::fs::set_permissions(&hook_path, std::fs::Permissions::from_mode(0o755)).unwrap();

        let stdin = format!("refs/heads/main {head} refs/heads/main {base}\n");
        let args = vec![
            "origin".to_string(),
            "https://example.invalid/repo.git".to_string(),
        ];
        let mut stderr = Vec::new();
        let code = run_pre_push(
            dir.path(),
            &args,
            stdin.as_bytes(),
            Some(custom_hooks.to_str().unwrap()),
            None,
            &mut stderr,
        );
        assert_eq!(
            code,
            0,
            "clean push should succeed: {}",
            String::from_utf8_lossy(&stderr)
        );
        assert_eq!(
            std::fs::read_to_string(&captured).unwrap(),
            stdin,
            "downstream pre-push hook must receive the exact buffered stdin"
        );
    }

    #[cfg(unix)]
    #[test]
    fn hook_chaining_refuses_untrusted_repository() {
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::tempdir().unwrap();
        // Initialize directly with `git` rather than `test_support::git_in`,
        // because `test_support::git_in` automatically marks initialized repos
        // as trusted.
        let status = Command::new("git")
            .args(["init", "-q", "-b", "main", "."])
            .current_dir(dir.path())
            .status()
            .unwrap();
        assert!(status.success(), "git init failed");

        let custom_hooks = dir.path().join("untrusted-hooks");
        std::fs::create_dir_all(&custom_hooks).unwrap();
        let marker = dir.path().join("should-not-run.txt");
        let hook_path = custom_hooks.join("pre-commit");
        std::fs::write(
            &hook_path,
            format!("#!/bin/sh\necho pwned > '{}'\nexit 0\n", marker.display()),
        )
        .unwrap();
        std::fs::set_permissions(&hook_path, std::fs::Permissions::from_mode(0o755)).unwrap();

        let mut stderr = Vec::new();
        let code = chain_downstream_hook(
            dir.path(),
            "pre-commit",
            &[],
            None,
            Some(custom_hooks.to_str().unwrap()),
            None,
            &mut stderr,
        );
        assert_ne!(code, 0, "untrusted repo must not execute chained hook");
        assert!(
            !marker.exists(),
            "chained hook must never execute in untrusted repo"
        );
        let msg = String::from_utf8_lossy(&stderr);
        assert!(msg.contains("untrusted repository"), "{msg}");
    }
}
