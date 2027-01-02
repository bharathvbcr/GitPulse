// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Step 3 Option A: Container Git Boundary.
//!
//! Containerized agents NEVER receive a read-write bind mount of the host repository's
//! `<git-common-dir>` (which houses shared `hooks/`, `config`, `objects/`, and `refs/`).
//! Instead:
//! 1. Host creates a 1-commit shallow standalone local clone inside a lane directory
//!    outside `$TMPDIR` (`default_container_lane_root`) via `prepare_isolated_shallow_clone`.
//! 2. Container works strictly inside `/workspace` on its own isolated `.git` directory.
//! 3. Host fetches the lane branch back from the isolated clone into a Waylode lane branch
//!    (`fetch_lane_back_to_host`) with `-c core.hooksPath=/dev/null` and
//!    `GIT_CONFIG_NOSYSTEM=1` (preserving `clone_dir` if fetch fails so work is never lost).
//! 4. Before the clone is deleted, `verify_lane_clone_clean` checks it for unsaved work.
//!    Its work-tree read goes through a git directory the host owns, never the clone's
//!    container-written `.git` config (see `clone_status_porcelain`).

use crate::engine::git_cli;
use crate::engine::process::{BoundedRun, DEFAULT_TIMEOUT, NETWORK_TIMEOUT};
use crate::env_compat;
use crate::ipc_error::CommandError;
use serde::{Deserialize, Serialize};
use std::ffi::OsString;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IsolatedGitLane {
    pub host_repo_root: PathBuf,
    pub clone_dir: PathBuf,
    pub lane_branch: String,
    pub base_commit: String,
    pub git_user_name: Option<String>,
    pub git_user_email: Option<String>,
}

impl IsolatedGitLane {
    /// Returns non-secret Git author/committer environment variables for the
    /// isolated container lane (`GIT_AUTHOR_NAME`, `GIT_COMMITTER_NAME`,
    /// `GIT_AUTHOR_EMAIL`, `GIT_COMMITTER_EMAIL`).
    pub fn git_identity_env(&self) -> Vec<(String, String)> {
        let mut out = Vec::new();
        if let Some(name) = self.git_user_name.as_deref() {
            out.push(("GIT_AUTHOR_NAME".to_owned(), name.to_owned()));
            out.push(("GIT_COMMITTER_NAME".to_owned(), name.to_owned()));
        }
        if let Some(email) = self.git_user_email.as_deref() {
            out.push(("GIT_AUTHOR_EMAIL".to_owned(), email.to_owned()));
            out.push(("GIT_COMMITTER_EMAIL".to_owned(), email.to_owned()));
        }
        out
    }
}

fn sanitize_lane_leaf(lane_id: &str) -> String {
    let clean: String = lane_id
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '-'
            }
        })
        .take(64)
        .collect();
    if clean.is_empty() {
        "default".to_owned()
    } else {
        clean
    }
}

/// Pure resolver for [`default_container_lane_root`] so precedence and
/// relative-path rejection can be tested without mutating global env.
///
/// Precedence:
/// 1. Explicit lane-root override (`WAYLODE_CONTAINER_LANE_ROOT` / `GITPULSE_CONTAINER_LANE_ROOT`) -> `<override>/<leaf>`
/// 2. `WAYLODE_CONFIG_DIR` / `GITPULSE_CONFIG_DIR` -> `<config_dir>/container-lanes/<leaf>`
/// 3. `WAYLODE_STATE_DIR` or `<WAYLODE_HOME>/state` ([`relocated_state_dir`]) -> `<state_dir>/container-lanes/<leaf>`
/// 4. `XDG_STATE_HOME` -> `<xdg_state>/waylode/container-lanes/<leaf>`
/// 5. `XDG_DATA_HOME` -> `<xdg_data>/waylode/container-lanes/<leaf>`
/// 6. `$HOME` (via `env_compat::xdg_base`) -> `<home>/.waylode/container-lanes/<leaf>`
/// 7. Fallback -> `/tmp/waylode-container-lanes/<leaf>`
pub(crate) fn resolve_container_lane_root(
    lane_id: &str,
    explicit_override: Option<OsString>,
    waylode_config_dir: Option<OsString>,
    waylode_state_dir: Option<OsString>,
    xdg_state_home: Option<OsString>,
    xdg_data_home: Option<OsString>,
    home: Option<OsString>,
) -> PathBuf {
    let leaf = sanitize_lane_leaf(lane_id);

    if let Some(root) = env_compat::absolute_base(explicit_override) {
        return root.join(leaf);
    }
    if let Some(cfg) = env_compat::absolute_base(waylode_config_dir) {
        return cfg.join("container-lanes").join(leaf);
    }
    if let Some(state) = env_compat::absolute_base(waylode_state_dir) {
        return state.join("container-lanes").join(leaf);
    }
    if let Some(state) = env_compat::absolute_base(xdg_state_home) {
        return state.join("waylode").join("container-lanes").join(leaf);
    }
    if let Some(data) = env_compat::absolute_base(xdg_data_home) {
        return data.join("waylode").join("container-lanes").join(leaf);
    }
    if let Some(base) = env_compat::xdg_base(None, home, ".waylode") {
        return base.join("container-lanes").join(leaf);
    }
    PathBuf::from("/tmp/waylode-container-lanes").join(leaf)
}

/// Pure resolution of a container lane directory from explicit environment
/// values so tests do not need to mutate process-global env.
///
/// Precedence:
/// 1. `WAYLODE_CONFIG_DIR` (when non-empty and absolute) -> `<dir>/container-lanes/<leaf>`
/// 2. `XDG_STATE_HOME` / `HOME` via [`crate::env_compat::xdg_base`] (`.local/state`)
///    -> `<state>/waylode/container-lanes/<leaf>`
/// 3. Fallback `/tmp/waylode-container-lanes/<leaf>`
pub fn container_lane_root_from_env(
    lane_id: &str,
    waylode_config_dir: Option<std::ffi::OsString>,
    xdg_state_home: Option<std::ffi::OsString>,
    home: Option<std::ffi::OsString>,
) -> PathBuf {
    let leaf = sanitize_lane_leaf(lane_id);
    if let Some(cfg_dir) = crate::env_compat::absolute_base(waylode_config_dir) {
        return cfg_dir.join("container-lanes").join(leaf);
    }
    if let Some(state_dir) = crate::env_compat::xdg_base(xdg_state_home, home, ".local/state") {
        return state_dir.join("waylode").join("container-lanes").join(leaf);
    }
    PathBuf::from("/tmp/waylode-container-lanes").join(leaf)
}

/// The state directory, when the environment moves it. Without that the lanes stay where
/// they have always been, since those already made would not be found anywhere else.
fn relocated_state_dir() -> Option<PathBuf> {
    [
        crate::path_layout::WAYLODE_STATE_DIR_ENV,
        crate::path_layout::WAYLODE_HOME_ENV,
    ]
    .into_iter()
    .any(|var| std::env::var_os(var).is_some_and(|value| !value.is_empty()))
    .then(crate::path_layout::state_dir)
    .flatten()
}

/// Returns a container lane directory outside `$TMPDIR` (`/private/var/folders`) so
/// container workspace clones do not sit inside sandboxed temp paths, respecting
/// Waylode and XDG base directory overrides.
pub fn default_container_lane_root(lane_id: &str) -> PathBuf {
    resolve_container_lane_root(
        lane_id,
        env_compat::var_os_compat(
            "WAYLODE_CONTAINER_LANE_ROOT",
            "GITPULSE_CONTAINER_LANE_ROOT",
        ),
        env_compat::var_os_compat("WAYLODE_CONFIG_DIR", "GITPULSE_CONFIG_DIR"),
        relocated_state_dir().map(PathBuf::into_os_string),
        std::env::var_os("XDG_STATE_HOME"),
        std::env::var_os("XDG_DATA_HOME"),
        std::env::var_os("HOME"),
    )
}

/// Validates container bind mounts, explicitly refusing any RW bind mount that
/// overlaps, equals, or contains `<git-common-dir>` or `.git/hooks` / `.git/config`.
pub fn validate_container_mounts(
    mounts: &[String],
    git_common_dir: Option<&Path>,
) -> Result<(), String> {
    let common_norm = git_common_dir.map(|p| {
        p.canonicalize()
            .unwrap_or_else(|_| p.to_path_buf())
            .to_string_lossy()
            .into_owned()
    });

    for spec in mounts {
        let (src, is_ro) = parse_bind_mount_source_and_ro(spec);
        if is_ro {
            continue;
        }
        let src_norm = Path::new(&src)
            .canonicalize()
            .unwrap_or_else(|_| PathBuf::from(&src))
            .to_string_lossy()
            .into_owned();

        let src_lower = src_norm.to_ascii_lowercase();
        if src_lower.ends_with("/.git")
            || src_lower.contains("/.git/hooks")
            || src_lower.contains("/.git/config")
        {
            return Err(format!(
                "Refusing RW container bind mount touching git admin path: {spec}"
            ));
        }

        if let Some(common) = &common_norm {
            if src_norm == *common
                || path_is_ancestor(Path::new(&src_norm), Path::new(common))
                || path_is_ancestor(Path::new(common), Path::new(&src_norm))
            {
                return Err(format!(
                    "Refusing RW container bind mount of <git-common-dir> ('{common}'): {spec}"
                ));
            }
        }
    }
    Ok(())
}

fn path_is_ancestor(parent: &Path, child: &Path) -> bool {
    child.starts_with(parent)
}

fn parse_bind_mount_source_and_ro(spec: &str) -> (String, bool) {
    if spec.contains("source=") || spec.contains("src=") {
        let mut src = String::new();
        let mut ro = false;
        for part in spec.split(',') {
            let trimmed = part.trim();
            if trimmed.eq_ignore_ascii_case("readonly") || trimmed.eq_ignore_ascii_case("ro") {
                ro = true;
            } else if let Some((k, v)) = trimmed.split_once('=') {
                let k_low = k.trim().to_ascii_lowercase();
                let v_low = v.trim().to_ascii_lowercase();
                if k_low == "source" || k_low == "src" {
                    src = v.trim().to_owned();
                } else if (k_low == "readonly" || k_low == "ro") && v_low == "true" {
                    ro = true;
                }
            }
        }
        return (src, ro);
    }

    let parts: Vec<&str> = spec.split(':').collect();
    let src = parts.first().copied().unwrap_or_default().trim().to_owned();
    let ro = parts
        .get(2)
        .is_some_and(|opts| opts.split(',').any(|o| o.trim().eq_ignore_ascii_case("ro")));
    (src, ro)
}

/// Strictly validates lane branch names so refspec metacharacters and protected trunk
/// branches (`main`, `master`, `HEAD`) can never be targeted.
pub fn is_safe_lane_branch(name: &str) -> bool {
    if name.is_empty()
        || name.len() > 128
        || name.starts_with('-')
        || name.starts_with('/')
        || name.ends_with('/')
        || name.ends_with('.')
        || name.ends_with(".lock")
        || name.contains("..")
        || name.contains("//")
        || name.contains("@{")
        || name.contains('\0')
        || name.chars().any(|c| {
            c.is_whitespace()
                || c.is_control()
                || matches!(c, '*' | ':' | '?' | '[' | '\\' | '~' | '^')
        })
    {
        return false;
    }
    let lower = name.to_ascii_lowercase();
    !matches!(lower.as_str(), "main" | "master" | "head")
}

/// Environment every boundary git command runs with, on top of what the git seam
/// pins (`GIT_TERMINAL_PROMPT=0` among it): no system or global config is read
/// and partial-clone lazy fetches are disabled.
const BOUNDARY_ENV: &[(&str, &str)] = &[
    ("GIT_CONFIG_NOSYSTEM", "1"),
    ("GIT_CONFIG_GLOBAL", EMPTY_CONFIG_FILE),
    ("GIT_NO_LAZY_FETCH", "1"),
];

/// One finished boundary git command as text, or why it is not an answer: a
/// spawn the seam refused, output cut at a cap, a cancel, or a non-zero exit.
/// `failed` words the non-zero exit from git's stderr.
fn finished(
    run: Result<BoundedRun, CommandError>,
    what: &str,
    failed: impl FnOnce(&str) -> String,
) -> Result<String, String> {
    let run = run.map_err(|e| format!("failed to run {what}: {}", e.message()))?;
    if run.cancelled {
        return Err(format!("{what} was cancelled"));
    }
    let run = run
        .require_complete(what)
        .map_err(|e| e.message().to_owned())?;
    if !run.success {
        return Err(failed(String::from_utf8_lossy(&run.stderr).trim()));
    }
    Ok(String::from_utf8_lossy(&run.stdout).into_owned())
}

/// A path git is handed as an argument: absolute, because the repository-less
/// seam runs git from a neutral directory, and UTF-8, because the seam takes
/// `&str` arguments.
fn path_arg(path: &Path) -> Result<String, String> {
    let absolute =
        std::path::absolute(path).map_err(|e| format!("cannot resolve {}: {e}", path.display()))?;
    absolute
        .to_str()
        .map(str::to_owned)
        .ok_or_else(|| format!("path is not valid UTF-8: {}", absolute.display()))
}

/// The `file://` URL `git clone --depth` reads the host repository through
/// (a plain path would be a local clone, which ignores `--depth`).
///
/// `host_canon` comes from [`canonicalize_plain`](crate::engine::process::canonicalize_plain),
/// so on Windows it is `C:\...` rather than the verbatim `\\?\C:\...` that
/// `canonicalize` returns: git reads `file://\\?\C:\repo` as the path
/// `//\\?\C:\repo` and answers "does not appear to be a git repository".
///
/// Git percent-decodes the whole URL before it splits out the path (connect.c
/// `parse_connect_url` calls `url_decode`, which turns `%` and two hex digits
/// into that byte), so a `%` in the path is written `%25`: a repository at
/// `/src/host%41` would otherwise be cloned from `/src/hostA`.
fn host_file_url(host_canon: &Path) -> Result<String, String> {
    let text = host_canon
        .to_str()
        .ok_or_else(|| format!("path is not valid UTF-8: {}", host_canon.display()))?;
    #[cfg(windows)]
    let url = windows_file_url(text)?;
    #[cfg(not(windows))]
    let url = format!("file://{}", url_path_text(text));
    Ok(url)
}

/// `path` as it survives git's URL decoding: only `%` is escaped, because
/// `url_decode` changes nothing else (it does not decode `+` in a path).
fn url_path_text(path: &str) -> String {
    path.replace('%', "%25")
}

/// A Windows path as the `file://` URL git takes for it: `file://C:/dir`, the
/// shape git's own URL parser keeps for a drive (`"file://$(pwd)" may be
/// "file://C:/projects/repo"`, connect.c). Any other spelling (a verbatim path
/// that kept its prefix because it is past the legacy length limit, a UNC
/// share) has no form git is known to read, so it is refused by name rather
/// than handed to git to fail on.
///
/// String logic, so the rules are tested on every host.
#[cfg(any(windows, test))]
fn windows_file_url(path: &str) -> Result<String, String> {
    let bytes = path.as_bytes();
    let is_drive_path = bytes.first().is_some_and(u8::is_ascii_alphabetic)
        && bytes.get(1) == Some(&b':')
        && bytes.get(2) == Some(&b'\\');
    if !is_drive_path {
        return Err(format!(
            "cannot clone from {path}: git reads a file:// URL only for a drive-letter path"
        ));
    }
    Ok(format!(
        "file://{}",
        url_path_text(&path.replace('\\', "/"))
    ))
}

/// Git inside an isolated clone, through the repository-less seam with
/// `-C <clone>`. The clone is container-written and never joins the trust
/// store, so it is not run as a trusted repository: hooks are pointed at
/// `/dev/null`, system config is skipped, and the seam's pinned config
/// (`core.fsmonitor=false` among it) still applies. The clone's own config is
/// still read, so only commands that run no config-named program belong here:
/// a work-tree read (`status`) goes through [`clone_status_porcelain`].
fn git_in_clone(
    clone_dir: &Path,
    args: &[&str],
    timeout: Duration,
) -> Result<BoundedRun, CommandError> {
    let clone = path_arg(clone_dir)?;
    let mut argv = vec!["-c", "core.hooksPath=/dev/null", "-C", clone.as_str()];
    argv.extend_from_slice(args);
    git_cli::git_global_observed_with_env(&argv, timeout, &mut (), BOUNDARY_ENV)
}

/// Creates a 1-commit shallow standalone clone of `host_repo_root` inside `clone_dir`
/// for Option A container isolation (never sharing host `<git-common-dir>`).
pub fn prepare_isolated_shallow_clone(
    host_repo_root: &Path,
    clone_dir: &Path,
    lane_branch: &str,
) -> Result<IsolatedGitLane, String> {
    // Validate branch BEFORE touching the filesystem.
    if !is_safe_lane_branch(lane_branch) {
        return Err(format!("invalid lane branch name: '{lane_branch}'"));
    }
    if clone_dir.exists() {
        return Err(format!(
            "isolated clone destination already exists: {}",
            clone_dir.display()
        ));
    }

    let host_canon = crate::engine::process::canonicalize_plain(host_repo_root)
        .map_err(|e| format!("failed to canonicalize host repo: {e}"))?;

    let base_commit = finished(
        git_cli::git_captured_with_env(
            &host_canon,
            &["rev-parse", "HEAD"],
            DEFAULT_TIMEOUT,
            BOUNDARY_ENV,
        ),
        "git rev-parse HEAD",
        |err| format!("git rev-parse HEAD failed: {err}"),
    )?
    .trim()
    .to_owned();

    let file_url = host_file_url(&host_canon)?;
    let clone_arg = path_arg(clone_dir)?;
    finished(
        git_cli::git_global_observed_with_env(
            &[
                "clone",
                "--depth",
                "1",
                "--no-hardlinks",
                &file_url,
                &clone_arg,
            ],
            NETWORK_TIMEOUT,
            &mut (),
            BOUNDARY_ENV,
        ),
        "git clone --depth 1",
        |err| format!("isolated shallow clone failed: {err}"),
    )?;

    if !clone_dir.join(".git").is_dir() {
        return Err("isolated clone did not produce a standalone .git directory".into());
    }

    // Honor resolved `base_commit` explicitly when creating the lane branch.
    finished(
        git_in_clone(
            clone_dir,
            &["checkout", "-B", lane_branch, &base_commit],
            NETWORK_TIMEOUT,
        ),
        "git checkout -B",
        |err| format!("failed to create lane branch '{lane_branch}': {err}"),
    )?;

    // Block direct remote pushes from inside the isolated container lane.
    finished(
        git_in_clone(
            clone_dir,
            &["config", "--local", "remote.origin.pushurl", "no_push"],
            DEFAULT_TIMEOUT,
        ),
        "git config remote.origin.pushurl",
        |err| format!("failed to set remote.origin.pushurl=no_push: {err}"),
    )?;

    // Allow unsigned local commits inside the isolated lane without host signing keys.
    finished(
        git_in_clone(
            clone_dir,
            &["config", "--local", "commit.gpgsign", "false"],
            DEFAULT_TIMEOUT,
        ),
        "git config commit.gpgsign",
        |err| format!("failed to set commit.gpgsign=false: {err}"),
    )?;

    // Propagate ONLY non-secret user.name and user.email from the host repo context.
    let (git_user_name, git_user_email) = read_host_git_identity(&host_canon);
    if let Some(ref name) = git_user_name {
        finished(
            git_in_clone(
                clone_dir,
                &["config", "--local", "user.name", name],
                DEFAULT_TIMEOUT,
            ),
            "git config user.name",
            |err| format!("failed to write isolated lane user.name: {err}"),
        )?;
    }
    if let Some(ref email) = git_user_email {
        finished(
            git_in_clone(
                clone_dir,
                &["config", "--local", "user.email", email],
                DEFAULT_TIMEOUT,
            ),
            "git config user.email",
            |err| format!("failed to write isolated lane user.email: {err}"),
        )?;
    }

    Ok(IsolatedGitLane {
        host_repo_root: host_canon,
        clone_dir: clone_dir.to_path_buf(),
        lane_branch: lane_branch.to_owned(),
        base_commit,
        git_user_name,
        git_user_email,
    })
}

const MAX_GIT_IDENTITY_LEN: usize = 256;

fn sanitize_git_identity_value(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || trimmed.len() > MAX_GIT_IDENTITY_LEN
        || trimmed.chars().any(char::is_control)
    {
        return None;
    }
    Some(trimmed.to_owned())
}

/// Reads non-secret `user.name` and `user.email` from the host repository's
/// effective Git config (including the user's host Git config; never reading
/// credentials or signing keys).
pub fn read_host_git_identity(host_repo_root: &Path) -> (Option<String>, Option<String>) {
    let read_key = |key: &str| -> Option<String> {
        let run = git_cli::git_captured(host_repo_root, &["config", "--get", key]).ok()?;
        if !run.success || run.cancelled {
            return None;
        }
        let text = String::from_utf8_lossy(&run.stdout);
        sanitize_git_identity_value(&text)
    };
    (read_key("user.name"), read_key("user.email"))
}

/// Whether git on this computer would sign in `host_repo_root`, from that
/// repository's effective settings. A lane's clone has none of them, so a lane
/// with signing on is handed these. One that cannot be read counts as asking
/// for a signature: a commit then fails rather than come out unsigned.
pub fn read_host_sign_settings(host_repo_root: &Path) -> Vec<(&'static str, &'static str)> {
    ["commit.gpgsign", "tag.gpgsign", "tag.forceSignAnnotated"]
        .into_iter()
        .map(|key| {
            let asked =
                git_cli::git_captured(host_repo_root, &["config", "--type=bool", "--get", key]);
            let signs = match asked {
                Ok(run) if run.success && !run.cancelled => {
                    String::from_utf8_lossy(&run.stdout).trim() != "false"
                }
                // 1 is git's answer for a setting that is not there.
                Ok(run) => run.cancelled || run.status_code != 1,
                Err(_) => true,
            };
            (key, if signs { "true" } else { "false" })
        })
        .collect()
}

/// Host-side fetch of `lane.lane_branch` from the container's isolated clone back to
/// `refs/heads/<lane_branch>` on the host repository.
///
/// Runs with `-c core.hooksPath=/dev/null` and `GIT_CONFIG_NOSYSTEM=1` so no hook
/// can execute during fetch, and NEVER deletes `lane.clone_dir` on failure.
pub fn fetch_lane_back_to_host(lane: &IsolatedGitLane) -> Result<String, String> {
    if !is_safe_lane_branch(&lane.lane_branch) {
        return Err(format!("invalid lane branch name: '{}'", lane.lane_branch));
    }
    let refspec = format!(
        "+refs/heads/{}:refs/heads/{}",
        lane.lane_branch, lane.lane_branch
    );
    let clone_arg = path_arg(&lane.clone_dir)?;
    finished(
        git_cli::git_captured_with_env(
            &lane.host_repo_root,
            &[
                "-c",
                "core.hooksPath=/dev/null",
                "fetch",
                "--no-tags",
                &clone_arg,
                &refspec,
            ],
            NETWORK_TIMEOUT,
            BOUNDARY_ENV,
        ),
        "host git fetch",
        |err| {
            format!(
                "host git fetch failed (preserving {}): {err}",
                lane.clone_dir.display()
            )
        },
    )?;

    let lane_ref = format!("refs/heads/{}", lane.lane_branch);
    let sha = finished(
        git_cli::git_captured_with_env(
            &lane.host_repo_root,
            &["rev-parse", &lane_ref],
            DEFAULT_TIMEOUT,
            BOUNDARY_ENV,
        ),
        "git rev-parse lane branch",
        |_| "failed to resolve fetched lane branch SHA".to_owned(),
    )?;
    Ok(sha.trim().to_owned())
}

/// Request for host-side post-fetch re-signing and optional remote push of a
/// lane branch. Executed strictly on the host using the user's host Git
/// environment (SSH agent / GPG agent never enter the sandbox).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HostResignPushRequest {
    pub host_repo_root: PathBuf,
    pub lane_branch: String,
    /// Optional base commit/revision bounding the commits to re-sign. When
    /// `None`, re-signs commits in `HEAD..refs/heads/<lane_branch>`.
    pub base_commit: Option<String>,
    /// Optional remote name to push the re-signed lane branch to (e.g. `origin`).
    /// When `None`, re-signs locally on the host without pushing.
    pub remote: Option<String>,
    /// Optional destination branch name on the remote (defaults to `lane_branch`).
    pub remote_branch: Option<String>,
    /// When true, re-signs commits on the host with `git rebase --force-rebase --gpg-sign`.
    pub sign_commits: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HostResignPushResult {
    pub lane_branch: String,
    pub previous_sha: String,
    pub resigned_sha: String,
    pub commits_resigned: u64,
    pub pushed_remote: Option<String>,
    pub pushed_ref: Option<String>,
}

fn is_safe_remote_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 128
        && !name.starts_with('-')
        && !name.chars().any(|c| {
            c.is_whitespace() || c.is_control() || matches!(c, ':' | '?' | '*' | '[' | '\\')
        })
}

fn is_safe_revision(rev: &str) -> bool {
    !rev.is_empty()
        && rev.len() <= 256
        && !rev.starts_with('-')
        && !rev.contains("..")
        && !rev
            .chars()
            .any(|c| c.is_whitespace() || c.is_control() || matches!(c, '?' | '*' | '[' | '\\'))
}

/// Re-signs commits on `request.lane_branch` (after `fetch_lane_back_to_host`
/// or OS-sandboxed local commits) strictly on the host using the user's host
/// Git environment, and optionally pushes to a remote.
///
/// Uses a temporary detached worktree so the user's active working tree is
/// never disturbed, and updates `refs/heads/<lane_branch>` with an atomic
/// compare-and-swap (`git update-ref`).
pub fn resign_and_push_lane_on_host(
    request: &HostResignPushRequest,
) -> Result<HostResignPushResult, String> {
    if !is_safe_lane_branch(&request.lane_branch) {
        return Err(format!(
            "invalid lane branch name: '{}'",
            request.lane_branch
        ));
    }
    if let Some(ref base) = request.base_commit {
        if !is_safe_revision(base) {
            return Err(format!("invalid base revision: '{base}'"));
        }
    }
    if let Some(ref remote) = request.remote {
        if !is_safe_remote_name(remote) {
            return Err(format!("invalid remote name: '{remote}'"));
        }
    }
    let target_remote_branch = match request.remote_branch.as_deref() {
        Some(branch) => {
            if !is_safe_lane_branch(branch) {
                return Err(format!("invalid remote branch name: '{branch}'"));
            }
            branch.to_owned()
        }
        None => request.lane_branch.clone(),
    };

    let host_canon = crate::engine::process::canonicalize_plain(&request.host_repo_root)
        .map_err(|e| format!("failed to canonicalize host repo: {e}"))?;
    let lane_ref = format!("refs/heads/{}", request.lane_branch);

    let previous_sha = finished(
        git_cli::git_captured(&host_canon, &["rev-parse", "--verify", &lane_ref]),
        "git rev-parse lane branch",
        |err| {
            format!(
                "lane branch '{}' not found on host: {err}",
                request.lane_branch
            )
        },
    )?
    .trim()
    .to_owned();

    let base_rev = match request.base_commit.as_deref() {
        Some(base) => finished(
            git_cli::git_captured(&host_canon, &["rev-parse", "--verify", base]),
            "git rev-parse base",
            |err| format!("invalid base commit '{base}': {err}"),
        )?
        .trim()
        .to_owned(),
        None => finished(
            git_cli::git_captured(&host_canon, &["merge-base", "HEAD", &lane_ref]),
            "git merge-base",
            |err| {
                format!(
                    "could not determine base commit for '{}': {err}",
                    request.lane_branch
                )
            },
        )?
        .trim()
        .to_owned(),
    };

    let range = format!("{base_rev}..{previous_sha}");
    let commit_count: u64 = finished(
        git_cli::git_captured(&host_canon, &["rev-list", "--count", &range]),
        "git rev-list --count",
        |err| {
            format!(
                "failed to count commits on '{}': {err}",
                request.lane_branch
            )
        },
    )?
    .trim()
    .parse::<u64>()
    .unwrap_or(0);

    let mut resigned_sha = previous_sha.clone();
    let mut commits_resigned = 0u64;

    if request.sign_commits && commit_count > 0 {
        let temp_holder = HostStatusGitDir::create()?;
        let temp_wt = temp_holder.0.join("resign-wt");
        let temp_wt_arg = path_arg(&temp_wt)?;

        let mut add_args: Vec<&str> = vec!["worktree", "add"];
        if git_cli::git_supports(git_cli::WORKTREE_RELATIVE_PATHS) {
            add_args.push("--relative-paths");
        }
        add_args.extend_from_slice(&["--detach", &temp_wt_arg, &previous_sha]);
        finished(
            git_cli::git_captured(&host_canon, &add_args),
            "git worktree add (host resign)",
            |err| format!("failed to create temporary host worktree for re-signing: {err}"),
        )?;

        let rebase_result = (|| -> Result<String, String> {
            finished(
                git_cli::git_captured(
                    &temp_wt,
                    &[
                        "-c",
                        "commit.gpgsign=true",
                        "rebase",
                        "--force-rebase",
                        "--gpg-sign",
                        &base_rev,
                    ],
                ),
                "host git rebase --gpg-sign",
                |err| format!("host commit re-signing failed: {err}"),
            )?;
            let tip = finished(
                git_cli::git_captured(&temp_wt, &["rev-parse", "--verify", "HEAD"]),
                "git rev-parse HEAD",
                |err| format!("failed to read re-signed tip SHA: {err}"),
            )?;
            Ok(tip.trim().to_owned())
        })();

        // Always remove the temporary worktree cleanly before returning.
        let _ = git_cli::git_captured(
            &host_canon,
            &["worktree", "remove", "--force", &temp_wt_arg],
        );

        let new_tip = rebase_result?;
        finished(
            git_cli::git_captured(
                &host_canon,
                &["update-ref", &lane_ref, &new_tip, &previous_sha],
            ),
            "git update-ref",
            |err| {
                format!(
                    "failed to update '{}' to re-signed commit: {err}",
                    request.lane_branch
                )
            },
        )?;
        resigned_sha = new_tip;
        commits_resigned = commit_count;
    }

    let (pushed_remote, pushed_ref) = if let Some(ref remote) = request.remote {
        let push_refspec = format!("{lane_ref}:refs/heads/{target_remote_branch}");
        finished(
            git_cli::git_captured_with_env(
                &host_canon,
                &["push", "--", remote, &push_refspec],
                NETWORK_TIMEOUT,
                &[],
            ),
            "host git push",
            |err| format!("host git push to '{remote}' failed: {err}"),
        )?;
        (
            Some(remote.clone()),
            Some(format!("refs/heads/{target_remote_branch}")),
        )
    } else {
        (None, None)
    };

    Ok(HostResignPushResult {
        lane_branch: request.lane_branch.clone(),
        previous_sha,
        resigned_sha,
        commits_resigned,
        pushed_remote,
        pushed_ref,
    })
}

/// Report produced by [`verify_lane_clone_clean`] before deleting a container lane checkout.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CloneCleanReport {
    pub clean: bool,
    pub dirty_entries: Vec<String>,
    pub stash_entries: Vec<String>,
    pub extra_branches: Vec<String>,
}

/// Most bytes of the clone's index [`clone_status_porcelain`] copies. An index
/// is a few MB per hundred thousand files; a larger one is refused (and the
/// clone kept) rather than copied onto the host's disk.
const MAX_LANE_INDEX_BYTES: u64 = 512 * 1024 * 1024;

/// What the clone status reads as its global config: nothing, so the user's own
/// filter drivers (git-lfs's required `clean` among them) do not run on files a
/// container wrote either.
const EMPTY_CONFIG_FILE: &str = if cfg!(windows) { "NUL" } else { "/dev/null" };

/// Attempts at an unused name for a [`HostStatusGitDir`].
const STATUS_DIR_NAME_ATTEMPTS: u32 = 8;

static STATUS_DIR_SEQUENCE: AtomicU64 = AtomicU64::new(0);

/// A git directory the host creates (owner-only on Unix) for one clone status,
/// removed when dropped.
struct HostStatusGitDir(PathBuf);

impl HostStatusGitDir {
    fn create() -> Result<Self, String> {
        let base = std::env::temp_dir();
        let mut last = String::new();
        for _ in 0..STATUS_DIR_NAME_ATTEMPTS {
            let nanos = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or(Duration::ZERO)
                .as_nanos();
            let path = base.join(format!(
                "waylode-lane-status-{}-{}-{nanos}",
                std::process::id(),
                STATUS_DIR_SEQUENCE.fetch_add(1, Ordering::Relaxed)
            ));
            let builder = std::fs::DirBuilder::new();
            #[cfg(unix)]
            let builder = {
                let mut builder = builder;
                std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
                builder
            };
            match builder.create(&path) {
                Ok(()) => return Ok(Self(path)),
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => last = e.to_string(),
                Err(e) => return Err(format!("cannot create {}: {e}", path.display())),
            }
        }
        Err(format!(
            "no unused status directory name in {} after {STATUS_DIR_NAME_ATTEMPTS} attempts: {last}",
            base.display()
        ))
    }
}

impl Drop for HostStatusGitDir {
    fn drop(&mut self) {
        if let Err(e) = std::fs::remove_dir_all(&self.0) {
            log::warn!(
                target: "isolation",
                "could not remove lane status git dir {}: {e}",
                self.0.display()
            );
        }
    }
}

/// Copies the clone's index into the host's status git directory. A missing
/// index is left missing (status then reports every file, which reads as
/// unsaved work); one that is not a regular file, or is over
/// [`MAX_LANE_INDEX_BYTES`], is refused. On Unix the open refuses a symlink
/// itself, so a swap after any check cannot redirect the read.
///
/// The copy keeps the source's modification time. Git re-hashes an entry whose
/// mtime is not older than the index file's (the racy-clean rule); a copy
/// stamped with the time of the copy would switch that re-check off, and a
/// same-size edit made in the checkout's timestamp tick would read as clean.
/// If the time cannot be read or set the copy is refused, never left fresh.
fn copy_clone_index(from: &Path, to: &Path) -> Result<(), String> {
    let mut options = std::fs::OpenOptions::new();
    options.read(true);
    // O_NONBLOCK keeps a FIFO planted as the index from blocking the open.
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::custom_flags(
        &mut options,
        libc::O_NOFOLLOW | libc::O_NONBLOCK,
    );
    #[cfg(not(unix))]
    match std::fs::symlink_metadata(from) {
        Ok(meta) if !meta.is_file() => {
            return Err(format!(
                "clone index {} is not a regular file",
                from.display()
            ))
        }
        _ => {}
    }
    let source = match options.open(from) {
        Ok(file) => file,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(format!("cannot open clone index {}: {e}", from.display())),
    };
    let meta = source
        .metadata()
        .map_err(|e| format!("cannot read clone index {}: {e}", from.display()))?;
    if !meta.is_file() {
        return Err(format!(
            "clone index {} is not a regular file",
            from.display()
        ));
    }
    let source_mtime = meta
        .modified()
        .map_err(|e| format!("cannot read mtime of clone index {}: {e}", from.display()))?;
    let too_large = || {
        format!(
            "clone index {} is over {MAX_LANE_INDEX_BYTES} bytes",
            from.display()
        )
    };
    if meta.len() > MAX_LANE_INDEX_BYTES {
        return Err(too_large());
    }
    let mut dest = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(to)
        .map_err(|e| format!("cannot create {}: {e}", to.display()))?;
    let copied = std::io::copy(&mut source.take(MAX_LANE_INDEX_BYTES + 1), &mut dest)
        .map_err(|e| format!("cannot copy clone index {}: {e}", from.display()))?;
    if copied > MAX_LANE_INDEX_BYTES {
        return Err(too_large());
    }
    dest.set_modified(source_mtime)
        .map_err(|e| format!("cannot set mtime of {}: {e}", to.display()))
}

/// Fills a fresh [`HostStatusGitDir`]: a config this function writes, `HEAD`
/// detached at the clone's HEAD commit, empty `refs/` and `objects/` (objects
/// are read from the clone through `GIT_OBJECT_DIRECTORY`), and a copy of the
/// clone's index.
fn write_status_git_dir(dir: &Path, head: &str, clone_index: &Path) -> Result<(), String> {
    let config = match head.len() {
        40 => "[core]\n\trepositoryformatversion = 0\n\tbare = false\n",
        64 => {
            "[core]\n\trepositoryformatversion = 1\n\tbare = false\n\
             [extensions]\n\tobjectformat = sha256\n"
        }
        _ => return Err(format!("clone HEAD is not an object name: {head:?}")),
    };
    if !head.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(format!("clone HEAD is not an object name: {head:?}"));
    }
    let write = |name: &str, bytes: &[u8]| {
        std::fs::write(dir.join(name), bytes)
            .map_err(|e| format!("cannot write {}: {e}", dir.join(name).display()))
    };
    write("config", config.as_bytes())?;
    write("HEAD", format!("{head}\n").as_bytes())?;
    for sub in ["refs", "objects"] {
        std::fs::create_dir(dir.join(sub))
            .map_err(|e| format!("cannot create {}: {e}", dir.join(sub).display()))?;
    }
    copy_clone_index(clone_index, &dir.join("index"))
}

/// `git status --porcelain` of the clone's work tree, read through a git
/// directory the host owns instead of the clone's own `.git`.
///
/// Status reads the work tree, and reading it with the clone's config would run
/// what that container-written config names: a `filter.<driver>.clean` or
/// `.process` program (bound by `.git/info/attributes` or a `.gitattributes`,
/// under a driver name the container picks, so no `-c` can blank it), a
/// submodule's own config once status enters it, and a `core.worktree` that
/// points the walk at any host directory. The host's git directory has none of
/// that config, system and global config are skipped (so no filter driver is
/// defined at all), and submodules are not entered; the seam's
/// `GIT_OPTIONAL_LOCKS=0` keeps the index from being written back. Objects are
/// read from the clone's store, which is only data.
fn clone_status_porcelain(clone_dir: &Path, head: &str) -> Result<String, String> {
    let objects = clone_dir.join(".git").join("objects");
    match std::fs::symlink_metadata(&objects) {
        Ok(meta) if meta.is_dir() => {}
        Ok(_) => {
            return Err(format!(
                "{} is not a plain directory; refusing to read objects through it",
                objects.display()
            ))
        }
        Err(e) => return Err(format!("cannot read {}: {e}", objects.display())),
    }
    let git_dir = HostStatusGitDir::create()?;
    write_status_git_dir(&git_dir.0, head, &clone_dir.join(".git").join("index"))?;
    let git_dir_arg = path_arg(&git_dir.0)?;
    let work_tree = path_arg(clone_dir)?;
    let objects_arg = path_arg(&objects)?;
    let env = [
        ("GIT_CONFIG_NOSYSTEM", "1"),
        ("GIT_CONFIG_GLOBAL", EMPTY_CONFIG_FILE),
        ("GIT_OBJECT_DIRECTORY", objects_arg.as_str()),
    ];
    finished(
        git_cli::git_global_observed_with_env(
            &[
                "-c",
                "core.hooksPath=/dev/null",
                "--git-dir",
                &git_dir_arg,
                "--work-tree",
                &work_tree,
                "status",
                "--porcelain",
                "--ignore-submodules=all",
            ],
            DEFAULT_TIMEOUT,
            &mut (),
            &env,
        ),
        "git status",
        |err| format!("git status of the lane clone failed: {err}"),
    )
}

/// Verifies that an isolated container clone has NO uncommitted/untracked files,
/// NO stashes, and NO unmerged commits on local branches other than `lane_branch`
/// before `lane_root` may be deleted.
///
/// The clone is container-written: its `.git` must be a plain directory (a
/// pointer file would send every check into another repository), the
/// work-tree read goes through [`clone_status_porcelain`], and the rest only
/// read refs and commits, which run no config-named program. Any refusal is an
/// `Err`, and the caller keeps the clone.
pub fn verify_lane_clone_clean(
    clone_dir: &Path,
    lane_branch: &str,
) -> Result<CloneCleanReport, String> {
    if !is_safe_lane_branch(lane_branch) {
        return Err(format!("invalid lane branch name: '{lane_branch}'"));
    }
    let clone_git = clone_dir.join(".git");
    match std::fs::symlink_metadata(&clone_git) {
        Ok(meta) if meta.is_dir() => {}
        Ok(_) => {
            return Err(format!(
                "{} is not a plain directory; refusing to run git through it",
                clone_git.display()
            ))
        }
        Err(e) => return Err(format!("cannot read {}: {e}", clone_git.display())),
    }

    let git_ro = |args: &[&str]| -> Result<String, String> {
        let what = format!("git {args:?}");
        finished(
            git_in_clone(clone_dir, args, DEFAULT_TIMEOUT),
            &what,
            |err| format!("{what} failed: {err}"),
        )
    };

    let head = git_ro(&["rev-parse", "--verify", "HEAD^{commit}"])?;
    let status_out = clone_status_porcelain(clone_dir, head.trim())?;
    let dirty_entries: Vec<String> = status_out
        .lines()
        .filter(|l| !l.trim().is_empty())
        .map(str::to_owned)
        .collect();

    let stash_out = git_ro(&["stash", "list"])?;
    let stash_entries: Vec<String> = stash_out
        .lines()
        .filter(|l| !l.trim().is_empty())
        .map(str::to_owned)
        .collect();

    let branches_out = git_ro(&["for-each-ref", "--format=%(refname:short)", "refs/heads"])?;
    let mut extra_branches = Vec::new();
    let target_ref = format!("refs/heads/{lane_branch}");
    for branch in branches_out
        .lines()
        .map(str::trim)
        .filter(|b| !b.is_empty())
    {
        if branch == lane_branch {
            continue;
        }
        let other_ref = format!("refs/heads/{branch}");
        let range = format!("{target_ref}..{other_ref}");
        match git_ro(&["rev-list", "--count", &range]) {
            Ok(count_str) => {
                let count = count_str.trim().parse::<u64>().unwrap_or(1);
                if count > 0 {
                    extra_branches.push(format!("{branch} ({count} unmerged commits)"));
                }
            }
            Err(_) => {
                extra_branches.push(branch.to_owned());
            }
        }
    }

    let clean = dirty_entries.is_empty() && stash_entries.is_empty() && extra_branches.is_empty();
    Ok(CloneCleanReport {
        clean,
        dirty_entries,
        stash_entries,
        extra_branches,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::procguard::LockedSpawn;
    use crate::test_support::git_in;

    #[test]
    fn refuses_rw_bind_mount_of_git_common_dir() {
        let common = Path::new("/tmp/main-repo/.git");
        let mounts = vec![
            "/tmp/workspace:/workspace:rw".to_owned(),
            "/tmp/main-repo/.git:/workspace/.git".to_owned(),
        ];
        let err = validate_container_mounts(&mounts, Some(common)).unwrap_err();
        assert!(err.contains("git-common-dir") || err.contains("git admin"));

        let ro_mounts = vec![
            "/tmp/isolated-lane:/workspace:rw".to_owned(),
            "/tmp/other:/readonly:ro".to_owned(),
        ];
        assert!(validate_container_mounts(&ro_mounts, Some(common)).is_ok());
    }

    #[test]
    fn rejects_unsafe_lane_branch_names_and_protected_trunks() {
        for bad in [
            "",
            "main",
            "master",
            "HEAD",
            "-upload-pack=evil",
            "lane..escape",
            "lane:refs/heads/main",
            "lane*",
            "lane?",
            "lane[0]",
            "lane.lock",
        ] {
            assert!(!is_safe_lane_branch(bad), "{bad:?} must be rejected");
        }
        assert!(is_safe_lane_branch("waylode-lane/term-1"));
    }

    #[test]
    fn default_container_lane_root_avoids_var_folders_tmpdir() {
        let p = default_container_lane_root("term-123");
        let s = p.to_string_lossy();
        assert!(!s.contains("/var/folders/"));
        assert!(s.ends_with("term-123"));
    }

    /// The clone source as git reads it on Windows. On Windows CI (run 46832361744) the URL was built
    /// from `canonicalize`'s `\\?\C:\...`, which git took as the path
    /// `//\\?\C:\...` and refused; a drive path becomes `file://C:/...`, and a
    /// spelling git has no URL for is refused here, before git runs.
    #[test]
    fn a_windows_host_path_becomes_the_file_url_git_reads() {
        assert_eq!(
            windows_file_url(r"C:\Users\runneradmin\AppData\Local\Temp\host-repo").unwrap(),
            "file://C:/Users/runneradmin/AppData/Local/Temp/host-repo"
        );
        assert_eq!(windows_file_url(r"d:\r").unwrap(), "file://d:/r");
        assert_eq!(
            windows_file_url(r"C:\src\host%41").unwrap(),
            "file://C:/src/host%2541"
        );
        for unreadable in [
            r"\\?\C:\Users\runneradmin\host-repo",
            r"\\server\share\host-repo",
            r"\\?\UNC\server\share\host-repo",
            "C:host-repo",
            "/tmp/host-repo",
            "",
        ] {
            let refused = windows_file_url(unreadable).unwrap_err();
            assert!(
                refused.contains("drive-letter"),
                "{unreadable:?}: {refused}"
            );
        }
    }

    /// Git percent-decodes a `file://` URL, so a host repository whose path
    /// holds `%41` was cloned from the path with `A` there instead. Here that
    /// other directory is a real repository with other content, so a clone of
    /// the wrong one cannot pass for the right one.
    #[test]
    fn a_host_path_with_a_percent_sign_clones_that_repository() {
        let tmp = tempfile::tempdir().unwrap();
        let commit = |dir: &Path, text: &str| {
            std::fs::create_dir_all(dir).unwrap();
            git_in(dir, &["init"]);
            std::fs::write(dir.join("README.md"), text).unwrap();
            git_in(dir, &["add", "README.md"]);
            git_in(dir, &["commit", "-m", "initial"]);
        };
        let host = tmp.path().join("host%41repo");
        commit(&host, "the percent repository\n");
        commit(&tmp.path().join("hostArepo"), "the decoded namesake\n");

        let clone_dir = tmp.path().join("lane-clone");
        prepare_isolated_shallow_clone(&host, &clone_dir, "lane/percent-1").unwrap();
        assert_eq!(
            std::fs::read_to_string(clone_dir.join("README.md")).unwrap(),
            "the percent repository\n"
        );
    }

    #[test]
    fn option_a_shallow_clone_and_host_fetch_roundtrip_preserves_clone_on_failure() {
        let tmp = tempfile::tempdir().unwrap();
        let host_repo = tmp.path().join("host-repo");
        std::fs::create_dir_all(&host_repo).unwrap();

        git_in(&host_repo, &["init"]);
        std::fs::write(host_repo.join("README.md"), "base\n").unwrap();
        git_in(&host_repo, &["add", "README.md"]);
        git_in(&host_repo, &["commit", "-m", "initial"]);

        let clone_dir = tmp.path().join("lane-clone");
        let lane = prepare_isolated_shallow_clone(&host_repo, &clone_dir, "lane/test-1").unwrap();
        assert!(clone_dir.join(".git").is_dir());

        std::fs::write(clone_dir.join("work.txt"), "isolated work\n").unwrap();
        git_in(&clone_dir, &["add", "work.txt"]);
        git_in(&clone_dir, &["commit", "-m", "lane work"]);

        let fetched_sha = fetch_lane_back_to_host(&lane).unwrap();
        assert!(!fetched_sha.is_empty());
        assert_ne!(fetched_sha, lane.base_commit);

        // If fetch fails (e.g. missing target branch), clone_dir MUST still exist on disk.
        let mut missing_branch = lane.clone();
        missing_branch.lane_branch = "lane/does-not-exist".into();
        assert!(fetch_lane_back_to_host(&missing_branch).is_err());
        assert!(clone_dir.exists());
    }

    #[test]
    fn verify_lane_clone_clean_detects_dirty_files_stashes_and_unmerged_extra_branches() {
        let tmp = tempfile::tempdir().unwrap();
        let host_repo = tmp.path().join("host-repo");
        std::fs::create_dir_all(&host_repo).unwrap();

        git_in(&host_repo, &["init"]);
        std::fs::write(host_repo.join("README.md"), "base\n").unwrap();
        git_in(&host_repo, &["add", "README.md"]);
        git_in(&host_repo, &["commit", "-m", "initial"]);

        let clone_dir = tmp.path().join("lane-clone");
        let lane = prepare_isolated_shallow_clone(&host_repo, &clone_dir, "lane/clean-1").unwrap();
        assert!(
            verify_lane_clone_clean(&clone_dir, &lane.lane_branch)
                .unwrap()
                .clean
        );

        // 1. Untracked file -> unclean.
        std::fs::write(clone_dir.join("untracked.txt"), "wip\n").unwrap();
        let rep_dirty = verify_lane_clone_clean(&clone_dir, &lane.lane_branch).unwrap();
        assert!(!rep_dirty.clean);
        assert!(!rep_dirty.dirty_entries.is_empty());
        std::fs::remove_file(clone_dir.join("untracked.txt")).unwrap();

        // 2. Stashed change -> unclean.
        std::fs::write(clone_dir.join("README.md"), "stashed\n").unwrap();
        git_in(&clone_dir, &["stash", "push", "-m", "wip-stash"]);
        let rep_stash = verify_lane_clone_clean(&clone_dir, &lane.lane_branch).unwrap();
        assert!(!rep_stash.clean);
        assert!(!rep_stash.stash_entries.is_empty());
        git_in(&clone_dir, &["stash", "drop"]);

        // 3. Extra local branch with unmerged commit -> unclean.
        git_in(&clone_dir, &["checkout", "-b", "lane/extra-side"]);
        std::fs::write(clone_dir.join("side.txt"), "side\n").unwrap();
        git_in(&clone_dir, &["add", "side.txt"]);
        git_in(&clone_dir, &["commit", "-m", "side commit"]);
        git_in(&clone_dir, &["checkout", &lane.lane_branch]);
        let rep_branch = verify_lane_clone_clean(&clone_dir, &lane.lane_branch).unwrap();
        assert!(!rep_branch.clean);
        assert!(!rep_branch.extra_branches.is_empty());
    }

    /// Git re-hashes an index entry only when the entry's mtime is not older
    /// than the index file's own mtime (the racy-clean rule). The status git
    /// directory's copy must therefore keep the clone index's mtime: a copy
    /// stamped "now" would switch that re-check off.
    #[test]
    fn copy_clone_index_keeps_the_source_index_mtime() {
        let tmp = tempfile::tempdir().unwrap();
        let from = tmp.path().join("clone-index");
        let to = tmp.path().join("status-index");
        std::fs::write(&from, b"index bytes").unwrap();
        let past = SystemTime::now() - Duration::from_secs(3600);
        std::fs::File::options()
            .write(true)
            .open(&from)
            .unwrap()
            .set_modified(past)
            .unwrap();

        copy_clone_index(&from, &to).unwrap();

        assert_eq!(std::fs::read(&to).unwrap(), b"index bytes");
        assert_eq!(
            std::fs::metadata(&to).unwrap().modified().unwrap(),
            std::fs::metadata(&from).unwrap().modified().unwrap(),
            "the copied index must carry the source index's mtime"
        );
    }

    /// A same-size edit made in the timestamp tick of the checkout is invisible
    /// to a stat-only comparison, so git hashes the file only when the entry is
    /// racy against the index. Here the clone's index and its entry share one
    /// mtime (racy by git's rule) and the edit restores that mtime and keeps
    /// the length; the copy used for status must still report the file dirty.
    /// Forced with set_modified instead of timing; unix only because the
    /// forced state also needs the edit's ctime second to match the entry's.
    #[cfg(unix)]
    #[test]
    fn verify_lane_clone_clean_reports_a_same_size_edit_inside_the_racy_window() {
        use std::os::unix::fs::MetadataExt;
        let tmp = tempfile::tempdir().unwrap();
        let (_host, lane) = planted_lane(tmp.path(), "lane/racy-1");
        let clone_dir = &lane.clone_dir;
        let file = clone_dir.join("README.md");
        let index = clone_dir.join(".git").join("index");
        let set_mtime = |path: &Path, time: SystemTime| {
            std::fs::File::options()
                .write(true)
                .open(path)
                .unwrap()
                .set_modified(time)
                .unwrap();
        };
        let entry_mtime = SystemTime::now() - Duration::from_secs(30);

        // Record the entry's stat data at `entry_mtime`, then make the index
        // file carry that same mtime, so the entry is racy in the clone's own
        // index. Retry if the clock second turns between the refresh and the
        // edit (the edit's ctime must share the entry's second).
        let mut raced = false;
        for _ in 0..20 {
            std::fs::write(&file, "base\n").unwrap();
            set_mtime(&file, entry_mtime);
            git_in(clone_dir, &["update-index", "--refresh"]);
            set_mtime(&index, entry_mtime);
            let before = std::fs::metadata(&file).unwrap().ctime();

            std::fs::write(&file, "bxse\n").unwrap();
            set_mtime(&file, entry_mtime);
            if std::fs::metadata(&file).unwrap().ctime() == before {
                raced = true;
                break;
            }
        }
        assert!(raced, "could not stage an edit in the entry's ctime second");

        let report = verify_lane_clone_clean(clone_dir, &lane.lane_branch).unwrap();
        assert!(
            !report.clean && !report.dirty_entries.is_empty(),
            "a same-size edit inside the racy window read as clean: {report:?}"
        );
    }

    /// `path` as text a git config value carries: git reads a `\\` in a value
    /// as an escape, so a Windows path written as it displays (`C:\Users\...`)
    /// is a "bad config line" and git refuses the whole file. Windows takes `/`
    /// as a separator, so the planted value still names the same directory;
    /// elsewhere a `\\` is a filename character and the path is left alone.
    fn config_path(path: &Path) -> String {
        let text = path.display().to_string();
        if cfg!(windows) {
            text.replace('\\', "/")
        } else {
            text
        }
    }

    fn append(path: &Path, text: &str) {
        use std::io::Write;
        std::fs::OpenOptions::new()
            .append(true)
            .open(path)
            .unwrap()
            .write_all(text.as_bytes())
            .unwrap();
    }

    fn planted_lane(tmp: &Path, branch: &str) -> (PathBuf, IsolatedGitLane) {
        let host_repo = tmp.join("host-repo");
        std::fs::create_dir_all(&host_repo).unwrap();
        git_in(&host_repo, &["init"]);
        std::fs::write(host_repo.join("README.md"), "base\n").unwrap();
        git_in(&host_repo, &["add", "README.md"]);
        git_in(&host_repo, &["commit", "-m", "initial"]);
        let clone_dir = tmp.join("lane-clone");
        let lane = prepare_isolated_shallow_clone(&host_repo, &clone_dir, branch).unwrap();
        (host_repo, lane)
    }

    /// The clone's `.git` is container-written, so the cleanliness check, which
    /// runs on the host, must run no program that `.git` names. On 040ead0d5
    /// `git status` read the clone's own config: the planted filter ran, and
    /// status entered the planted submodule and ran that repository's filter.
    #[test]
    fn verify_lane_clone_clean_runs_no_program_the_clone_names() {
        let tmp = tempfile::tempdir().unwrap();
        let (_host, lane) = planted_lane(tmp.path(), "lane/planted-1");
        let clone_dir = lane.clone_dir.clone();

        // A nested repository the clone's index records as a submodule.
        let sub = clone_dir.join("sub");
        std::fs::create_dir_all(&sub).unwrap();
        git_in(&sub, &["init"]);
        std::fs::write(sub.join("f.txt"), "x\n").unwrap();
        git_in(&sub, &["add", "f.txt"]);
        git_in(&sub, &["commit", "-m", "sub"]);
        git_in(&clone_dir, &["add", "sub"]);

        // What the container plants. Written as files, because running git
        // here would run them.
        // `core.worktree` is planted in its own test: here it would point
        // status away from the edited files, so no filter would get the chance
        // to run and this test could pass on the code it guards against.
        let markers = tmp.path().join("markers");
        std::fs::create_dir_all(&markers).unwrap();
        // Double-quoted, as `git config` writes them: unquoted, the `;` would
        // start a config comment, git would run a truncated command that fails
        // before touching its marker, and the test would pass on the bug.
        let markers_text = config_path(&markers);
        let filter = |name: &str| format!("\"sh -c 'touch {markers_text}/{name}; cat'\"");
        let program = |name: &str| format!("\"sh -c 'touch {markers_text}/{name}; exit 1'\"");
        append(
            &clone_dir.join(".git/config"),
            &format!(
                "[filter \"evil\"]\n\tclean = {}\n\tprocess = {}\n\
                 [core]\n\tfsmonitor = {}\n\
                 [log]\n\tshowSignature = true\n[gpg]\n\tprogram = {}\n",
                filter("clean"),
                filter("process"),
                program("fsmonitor"),
                program("gpg"),
            ),
        );
        std::fs::create_dir_all(clone_dir.join(".git/info")).unwrap();
        std::fs::write(clone_dir.join(".git/info/attributes"), "* filter=evil\n").unwrap();
        std::fs::write(clone_dir.join(".gitattributes"), "* filter=evil\n").unwrap();
        append(
            &sub.join(".git/config"),
            &format!(
                "[filter \"evil\"]\n\tclean = {}\n",
                filter("submodule-clean")
            ),
        );
        std::fs::create_dir_all(sub.join(".git/info")).unwrap();
        std::fs::write(sub.join(".git/info/attributes"), "* filter=evil\n").unwrap();

        // Same-size edits, so git has to hash the files to see the change.
        std::fs::write(clone_dir.join("README.md"), "bAse\n").unwrap();
        std::fs::write(sub.join("f.txt"), "y\n").unwrap();

        let report = verify_lane_clone_clean(&clone_dir, &lane.lane_branch).unwrap();
        let ran: Vec<_> = std::fs::read_dir(&markers)
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .collect();
        assert!(ran.is_empty(), "planted programs ran on the host: {ran:?}");
        assert!(!report.clean);
        assert!(
            report.dirty_entries.iter().any(|e| e == " M README.md"),
            "status must read the clone's own work tree: {:?}",
            report.dirty_entries
        );
    }

    /// A `core.worktree` planted in the clone's config would point the host's
    /// status walk at any directory (on 040ead0d5, `/Users` stalled it past two
    /// minutes). The check reads the clone's own work tree whatever it says.
    #[test]
    fn verify_lane_clone_clean_reads_the_clone_work_tree_whatever_its_config_says() {
        let tmp = tempfile::tempdir().unwrap();
        let (_host, lane) = planted_lane(tmp.path(), "lane/worktree-1");
        let clone_dir = lane.clone_dir.clone();
        let decoy = tmp.path().join("decoy");
        std::fs::create_dir_all(&decoy).unwrap();
        append(
            &clone_dir.join(".git/config"),
            &format!("[core]\n\tworktree = {}\n", config_path(&decoy)),
        );
        // A different length, not only different bytes: a same-size rewrite in the
        // same timestamp tick as the checkout is invisible to Git's stat check
        // (racy-clean), which made this test flaky on Windows CI.
        std::fs::write(clone_dir.join("README.md"), "base, then edited\n").unwrap();

        let report = verify_lane_clone_clean(&clone_dir, &lane.lane_branch).unwrap();
        assert_eq!(
            report.dirty_entries,
            vec![" M README.md".to_owned()],
            "status must read the clone's own work tree"
        );
    }

    /// An index the container swapped for a symlink would be read from
    /// wherever it points: here, the host repository's own valid index, which
    /// 040ead0d5 read without complaint. It is refused, so the clone is kept.
    #[cfg(unix)]
    #[test]
    fn verify_lane_clone_clean_refuses_a_symlinked_index() {
        let tmp = tempfile::tempdir().unwrap();
        let (host_repo, lane) = planted_lane(tmp.path(), "lane/redirect-index");
        let index = lane.clone_dir.join(".git/index");
        std::fs::remove_file(&index).unwrap();
        std::os::unix::fs::symlink(host_repo.join(".git/index"), &index).unwrap();
        let err = verify_lane_clone_clean(&lane.clone_dir, &lane.lane_branch).unwrap_err();
        assert!(err.contains("index"), "{err}");
    }

    /// A `.git` the container swapped for a pointer file would send every
    /// check into another repository. It is refused, so the clone is kept.
    #[test]
    fn verify_lane_clone_clean_refuses_a_git_pointer_file() {
        let tmp = tempfile::tempdir().unwrap();
        let (host_repo, lane) = planted_lane(tmp.path(), "lane/redirect-gitdir");
        let clone_dir = lane.clone_dir.clone();
        std::fs::rename(clone_dir.join(".git"), tmp.path().join("moved-git")).unwrap();
        std::fs::write(
            clone_dir.join(".git"),
            format!("gitdir: {}\n", host_repo.join(".git").display()),
        )
        .unwrap();
        let err = verify_lane_clone_clean(&clone_dir, &lane.lane_branch).unwrap_err();
        assert!(err.contains("not a plain directory"), "{err}");
    }

    #[cfg(unix)]
    #[test]
    fn resolve_container_lane_root_respects_override_waylode_and_xdg_precedence() {
        let os = |s: &str| Some(OsString::from(s));
        // 1. Explicit override wins over everything.
        assert_eq!(
            resolve_container_lane_root(
                "lane-1",
                os("/custom/lanes"),
                os("/cfg/waylode"),
                os("/state/waylode"),
                os("/xdg/state"),
                os("/xdg/data"),
                os("/home/u"),
            ),
            PathBuf::from("/custom/lanes/lane-1")
        );
        // 2. WAYLODE_CONFIG_DIR wins over state_dir, XDG, and HOME.
        assert_eq!(
            resolve_container_lane_root(
                "lane-1",
                os("relative/ignored"),
                os("/cfg/waylode"),
                os("/state/waylode"),
                os("/xdg/state"),
                os("/xdg/data"),
                os("/home/u"),
            ),
            PathBuf::from("/cfg/waylode/container-lanes/lane-1")
        );
        // 3. A relocated state directory wins over XDG and HOME.
        assert_eq!(
            resolve_container_lane_root(
                "lane-1",
                None,
                os("rel-cfg"),
                os("/state/waylode"),
                os("/xdg/state"),
                os("/xdg/data"),
                os("/home/u"),
            ),
            PathBuf::from("/state/waylode/container-lanes/lane-1")
        );
        // 4. XDG_STATE_HOME wins over XDG_DATA_HOME and HOME.
        assert_eq!(
            resolve_container_lane_root(
                "lane-1",
                None,
                os("rel-cfg"),
                os("rel-state"),
                os("/xdg/state"),
                os("/xdg/data"),
                os("/home/u"),
            ),
            PathBuf::from("/xdg/state/waylode/container-lanes/lane-1")
        );
        // 5. XDG_DATA_HOME wins over HOME.
        assert_eq!(
            resolve_container_lane_root(
                "lane-1",
                None,
                None,
                None,
                os("rel-state"),
                os("/xdg/data"),
                os("/home/u"),
            ),
            PathBuf::from("/xdg/data/waylode/container-lanes/lane-1")
        );
        // 6. HOME fallback.
        assert_eq!(
            resolve_container_lane_root("lane-1", None, None, None, None, None, os("/home/u")),
            PathBuf::from("/home/u/.waylode/container-lanes/lane-1")
        );
        // 7. Relative/empty HOME falls back to /tmp/waylode-container-lanes.
        assert_eq!(
            resolve_container_lane_root("lane-1", None, None, None, None, None, os("rel-home")),
            PathBuf::from("/tmp/waylode-container-lanes/lane-1")
        );
    }

    #[test]
    fn default_container_lane_root_honors_waylode_home_and_state_dir() {
        use crate::test_support::env::{bind_env, env_serial};
        let serial = env_serial();
        let root = tempfile::tempdir().expect("tempdir");
        let wl_home = root.path().join("wl-home");
        let wl_state = root.path().join("wl-state");
        let wl_cfg = root.path().join("wl-cfg");
        let wl_lanes = root.path().join("wl-lanes");
        let host = root.path().join("host-sentinel");

        // With neither, the lanes made before stay where they are found.
        {
            let _env = bind_env(&serial)
                .remove(crate::path_layout::WAYLODE_HOME_ENV)
                .remove(crate::path_layout::WAYLODE_STATE_DIR_ENV)
                .remove("WAYLODE_CONTAINER_LANE_ROOT")
                .remove("GITPULSE_CONTAINER_LANE_ROOT")
                .remove("WAYLODE_CONFIG_DIR")
                .remove("GITPULSE_CONFIG_DIR")
                .remove("XDG_STATE_HOME")
                .remove("XDG_DATA_HOME")
                .set("HOME", &host);
            assert_eq!(
                default_container_lane_root("lane-a"),
                host.join(".waylode").join("container-lanes").join("lane-a")
            );
        }

        // WAYLODE_HOME alone routes to <WAYLODE_HOME>/state/container-lanes/<leaf>.
        {
            let _env = bind_env(&serial)
                .set(crate::path_layout::WAYLODE_HOME_ENV, &wl_home)
                .remove("WAYLODE_CONTAINER_LANE_ROOT")
                .remove("GITPULSE_CONTAINER_LANE_ROOT")
                .remove("WAYLODE_CONFIG_DIR")
                .remove("GITPULSE_CONFIG_DIR")
                .remove(crate::path_layout::WAYLODE_STATE_DIR_ENV)
                .set("HOME", &host)
                .set("XDG_STATE_HOME", host.join("xdg-state"))
                .set("XDG_DATA_HOME", host.join("xdg-data"));
            assert_eq!(
                default_container_lane_root("lane-a"),
                wl_home.join("state").join("container-lanes").join("lane-a")
            );
        }

        // WAYLODE_STATE_DIR overrides WAYLODE_HOME.
        {
            let _env = bind_env(&serial)
                .set(crate::path_layout::WAYLODE_HOME_ENV, &wl_home)
                .set(crate::path_layout::WAYLODE_STATE_DIR_ENV, &wl_state)
                .remove("WAYLODE_CONTAINER_LANE_ROOT")
                .remove("GITPULSE_CONTAINER_LANE_ROOT")
                .remove("WAYLODE_CONFIG_DIR")
                .remove("GITPULSE_CONFIG_DIR");
            assert_eq!(
                default_container_lane_root("lane-a"),
                wl_state.join("container-lanes").join("lane-a")
            );
        }

        // WAYLODE_CONFIG_DIR wins over WAYLODE_STATE_DIR, and explicit lane root wins over all.
        {
            let _env = bind_env(&serial)
                .set(crate::path_layout::WAYLODE_HOME_ENV, &wl_home)
                .set(crate::path_layout::WAYLODE_STATE_DIR_ENV, &wl_state)
                .set("WAYLODE_CONFIG_DIR", &wl_cfg)
                .remove("WAYLODE_CONTAINER_LANE_ROOT")
                .remove("GITPULSE_CONTAINER_LANE_ROOT");
            assert_eq!(
                default_container_lane_root("lane-a"),
                wl_cfg.join("container-lanes").join("lane-a")
            );
        }
        {
            let _env = bind_env(&serial)
                .set(crate::path_layout::WAYLODE_HOME_ENV, &wl_home)
                .set("WAYLODE_CONFIG_DIR", &wl_cfg)
                .set("WAYLODE_CONTAINER_LANE_ROOT", &wl_lanes);
            assert_eq!(
                default_container_lane_root("lane-a"),
                wl_lanes.join("lane-a")
            );
        }
    }

    #[cfg(unix)]
    #[test]
    fn container_lane_root_honors_waylode_config_dir_and_xdg_state_home() {
        let os = |s: &str| Some(std::ffi::OsString::from(s));
        // WAYLODE_CONFIG_DIR takes highest precedence when absolute.
        assert_eq!(
            container_lane_root_from_env(
                "lane-1",
                os("/custom/waylode"),
                os("/custom/state"),
                os("/home/user")
            ),
            PathBuf::from("/custom/waylode/container-lanes/lane-1")
        );
        // Relative WAYLODE_CONFIG_DIR is ignored; absolute XDG_STATE_HOME wins next.
        assert_eq!(
            container_lane_root_from_env(
                "lane-2",
                os("relative/cfg"),
                os("/custom/state"),
                os("/home/user")
            ),
            PathBuf::from("/custom/state/waylode/container-lanes/lane-2")
        );
        // Relative XDG_STATE_HOME falls through to HOME/.local/state.
        assert_eq!(
            container_lane_root_from_env("lane-3", None, os(".state"), os("/home/user")),
            PathBuf::from("/home/user/.local/state/waylode/container-lanes/lane-3")
        );
        // Unusable HOME falls back to /tmp/waylode-container-lanes.
        assert_eq!(
            container_lane_root_from_env("lane-4", None, None, os("rel-home")),
            PathBuf::from("/tmp/waylode-container-lanes/lane-4")
        );
    }

    #[test]
    fn prepare_isolated_shallow_clone_propagates_identity_disables_gpgsign_and_blocks_push() {
        let tmp = tempfile::tempdir().unwrap();
        let host_repo = tmp.path().join("host-repo");
        std::fs::create_dir_all(&host_repo).unwrap();
        git_in(&host_repo, &["init"]);
        git_in(&host_repo, &["config", "user.name", "Ada Lovelace"]);
        git_in(&host_repo, &["config", "user.email", "ada@example.com"]);
        std::fs::write(host_repo.join("README.md"), "base\n").unwrap();
        git_in(&host_repo, &["add", "README.md"]);
        git_in(&host_repo, &["commit", "-m", "initial"]);

        let clone_dir = tmp.path().join("lane-clone");
        let _lane = prepare_isolated_shallow_clone(&host_repo, &clone_dir, "lane/id-1").unwrap();

        // Verify local config inside the isolated clone.
        let cfg = std::fs::read_to_string(clone_dir.join(".git/config")).unwrap();
        assert!(cfg.contains("pushurl = no_push"), "missing no_push:\n{cfg}");
        assert!(
            cfg.contains("gpgsign = false"),
            "missing gpgsign=false:\n{cfg}"
        );
        assert!(
            cfg.contains("name = Ada Lovelace"),
            "missing user.name:\n{cfg}"
        );
        assert!(
            cfg.contains("email = ada@example.com"),
            "missing user.email:\n{cfg}"
        );

        // Commit inside isolated clone WITHOUT passing GIT_AUTHOR_*/GIT_COMMITTER_* env,
        // and with a global config that names no one either.
        let no_identity = tmp.path().join("no-identity.gitconfig");
        crate::test_support::env::write_git_config(&no_identity, "").unwrap();
        std::fs::write(clone_dir.join("work.txt"), "hello\n").unwrap();
        let add = std::process::Command::new("git")
            .current_dir(&clone_dir)
            .args(["add", "work.txt"])
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", &no_identity)
            .output_locked()
            .unwrap();
        assert!(add.status.success());

        let commit = std::process::Command::new("git")
            .current_dir(&clone_dir)
            .args(["commit", "-m", "isolated commit"])
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", &no_identity)
            .env_remove("GIT_AUTHOR_NAME")
            .env_remove("GIT_AUTHOR_EMAIL")
            .env_remove("GIT_COMMITTER_NAME")
            .env_remove("GIT_COMMITTER_EMAIL")
            .output_locked()
            .unwrap();
        assert!(
            commit.status.success(),
            "isolated commit should succeed with propagated identity: {}",
            String::from_utf8_lossy(&commit.stderr)
        );

        let log_out = std::process::Command::new("git")
            .current_dir(&clone_dir)
            .args(["log", "-1", "--format=%an <%ae>"])
            .output_locked()
            .unwrap();
        assert_eq!(
            String::from_utf8_lossy(&log_out.stdout).trim(),
            "Ada Lovelace <ada@example.com>"
        );

        // Direct git push MUST fail because remote.origin.pushurl=no_push.
        let push = std::process::Command::new("git")
            .current_dir(&clone_dir)
            .args(["push", "origin", "HEAD"])
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", &no_identity)
            .output_locked()
            .unwrap();
        assert!(
            !push.status.success(),
            "direct git push from isolated clone must be blocked by no_push"
        );
    }

    #[test]
    fn host_resign_and_push_roundtrip_pushes_fetched_lane_and_rejects_unsafe_refs() {
        let tmp = tempfile::tempdir().unwrap();
        let remote_bare = tmp.path().join("remote.git");
        std::fs::create_dir_all(&remote_bare).unwrap();
        git_in(&remote_bare, &["init", "--bare"]);

        let host_repo = tmp.path().join("host-repo");
        std::fs::create_dir_all(&host_repo).unwrap();
        git_in(&host_repo, &["init", "-b", "main"]);
        git_in(&host_repo, &["config", "user.name", "Host User"]);
        git_in(&host_repo, &["config", "user.email", "host@example.com"]);
        git_in(
            &host_repo,
            &["remote", "add", "origin", remote_bare.to_str().unwrap()],
        );
        std::fs::write(host_repo.join("README.md"), "base\n").unwrap();
        git_in(&host_repo, &["add", "README.md"]);
        git_in(&host_repo, &["commit", "-m", "initial"]);

        let clone_dir = tmp.path().join("lane-clone");
        let lane =
            prepare_isolated_shallow_clone(&host_repo, &clone_dir, "waylode-lane/sign-1").unwrap();
        std::fs::write(clone_dir.join("feat.txt"), "unsigned sandbox work\n").unwrap();
        git_in(&clone_dir, &["add", "feat.txt"]);
        git_in(&clone_dir, &["commit", "-m", "unsigned local commit"]);

        let fetched_sha = fetch_lane_back_to_host(&lane).unwrap();
        assert_ne!(fetched_sha, lane.base_commit);

        // Protected branch names and option-like remotes must be rejected.
        for bad_branch in ["main", "master", "HEAD", "-evil"] {
            let err = resign_and_push_lane_on_host(&HostResignPushRequest {
                host_repo_root: host_repo.clone(),
                lane_branch: bad_branch.into(),
                base_commit: Some(lane.base_commit.clone()),
                remote: Some("origin".into()),
                remote_branch: None,
                sign_commits: false,
            })
            .unwrap_err();
            assert!(err.contains("invalid lane branch"), "{bad_branch}: {err}");
        }
        let bad_remote_err = resign_and_push_lane_on_host(&HostResignPushRequest {
            host_repo_root: host_repo.clone(),
            lane_branch: lane.lane_branch.clone(),
            base_commit: Some(lane.base_commit.clone()),
            remote: Some("--upload-pack=evil".into()),
            remote_branch: None,
            sign_commits: false,
        })
        .unwrap_err();
        assert!(
            bad_remote_err.contains("invalid remote"),
            "{bad_remote_err}"
        );

        // Host-side push to local bare remote succeeds strictly on the host.
        let res = resign_and_push_lane_on_host(&HostResignPushRequest {
            host_repo_root: host_repo.clone(),
            lane_branch: lane.lane_branch.clone(),
            base_commit: Some(lane.base_commit.clone()),
            remote: Some("origin".into()),
            remote_branch: None,
            sign_commits: false,
        })
        .unwrap();
        assert_eq!(res.previous_sha, fetched_sha);
        assert_eq!(res.pushed_remote.as_deref(), Some("origin"));
        assert_eq!(
            res.pushed_ref.as_deref(),
            Some("refs/heads/waylode-lane/sign-1")
        );

        let remote_sha = std::process::Command::new("git")
            .current_dir(&remote_bare)
            .args(["rev-parse", "--verify", "refs/heads/waylode-lane/sign-1"])
            .output_locked()
            .unwrap();
        assert!(remote_sha.status.success());
        assert_eq!(
            String::from_utf8_lossy(&remote_sha.stdout).trim(),
            res.resigned_sha
        );
    }

    #[test]
    fn prepare_isolated_shallow_clone_propagates_git_identity_and_blocks_push() {
        let tmp = tempfile::tempdir().unwrap();
        let host_repo = tmp.path().join("host");
        std::fs::create_dir_all(&host_repo).unwrap();
        crate::test_support::git_in(&host_repo, &["init", "-b", "main"]);
        crate::test_support::git_in(&host_repo, &["config", "user.name", "Lane Author"]);
        crate::test_support::git_in(&host_repo, &["config", "user.email", "lane@example.com"]);
        std::fs::write(host_repo.join("README.md"), "hello\n").unwrap();
        crate::test_support::git_in(&host_repo, &["add", "README.md"]);
        crate::test_support::git_in(&host_repo, &["commit", "-m", "initial"]);

        // The config writes below land in the clone this makes and nowhere else:
        // `tests/git_config_posture.rs` exempts them on that ground.
        let host_config = host_repo.join(".git").join("config");
        let untouched = std::fs::read(&host_config).unwrap();

        let clone_dir = tmp.path().join("lane-clone");
        let lane =
            prepare_isolated_shallow_clone(&host_repo, &clone_dir, "waylode-lane/id-test").unwrap();
        assert_eq!(std::fs::read(&host_config).unwrap(), untouched);
        let own_config = std::fs::read_to_string(clone_dir.join(".git/config")).unwrap();
        assert!(own_config.contains("no_push"), "{own_config}");

        // An existing directory is refused before any git runs, so the user's
        // repository can never be the "clone", by its path or through a link.
        #[cfg(not(unix))]
        let existing = [host_repo.clone()];
        #[cfg(unix)]
        let existing = {
            let link = tmp.path().join("link-to-host");
            std::os::unix::fs::symlink(&host_repo, &link).unwrap();
            [host_repo.clone(), link]
        };
        for dir in existing {
            let refused =
                prepare_isolated_shallow_clone(&host_repo, &dir, "waylode-lane/id-test-2")
                    .expect_err("an existing repository was taken for a clone");
            assert!(refused.contains("already exists"), "{refused}");
            assert_eq!(std::fs::read(&host_config).unwrap(), untouched);
        }
        assert_eq!(lane.git_user_name.as_deref(), Some("Lane Author"));
        assert_eq!(lane.git_user_email.as_deref(), Some("lane@example.com"));
        let env = lane.git_identity_env();
        assert!(env.contains(&("GIT_AUTHOR_NAME".to_owned(), "Lane Author".to_owned())));
        assert!(env.contains(&(
            "GIT_COMMITTER_EMAIL".to_owned(),
            "lane@example.com".to_owned()
        )));

        let pushurl = git_in_clone(
            &clone_dir,
            &["config", "--get", "remote.origin.pushurl"],
            DEFAULT_TIMEOUT,
        )
        .unwrap();
        assert_eq!(String::from_utf8_lossy(&pushurl.stdout).trim(), "no_push");

        let clone_name = git_in_clone(
            &clone_dir,
            &["config", "--get", "user.name"],
            DEFAULT_TIMEOUT,
        )
        .unwrap();
        assert_eq!(
            String::from_utf8_lossy(&clone_name.stdout).trim(),
            "Lane Author"
        );
    }

    /// The person's global `commit.gpgsign` is not in a lane's clone, which
    /// says `false` itself. With signing on the lane is handed what the host
    /// would do, so a signer that cannot sign fails the commit.
    #[cfg(unix)]
    #[test]
    fn a_lane_with_signing_on_signs_when_the_host_would() {
        use crate::isolation::git_signing_broker::{
            refusing_signer_env, with_git_settings, write_refusing_signer,
        };
        let serial = crate::test_support::env::env_serial();
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        let home = root.join("home");
        std::fs::create_dir_all(&home).unwrap();
        let _env = crate::test_support::env::bind_env(&serial)
            .set("HOME", home.to_str().unwrap())
            .set("XDG_CONFIG_HOME", home.join("xdg").to_str().unwrap());
        let host = root.join("host");
        std::fs::create_dir_all(&host).unwrap();
        git_in(&host, &["init", "-q", "-b", "main"]);
        git_in(&host, &["commit", "-q", "--allow-empty", "-m", "base"]);
        // Fixtures are pinned to unsigned; this repository has no such word.
        git_in(&host, &["config", "--unset", "commit.gpgsign"]);
        let program = write_refusing_signer(&root.join("signing"), "cannot sign here").unwrap();
        let lane = |name: &str| {
            let clone = root.join(name);
            prepare_isolated_shallow_clone(&host, &clone, "waylode-lane/t").unwrap();
            clone
        };
        let commit = |clone: &Path, settings: &[(&str, &str)]| {
            std::process::Command::new("git")
                .current_dir(clone)
                .env(
                    "GIT_CONFIG_GLOBAL",
                    crate::test_support::env::hermetic::pinned_git_config(),
                )
                .env("GIT_CONFIG_NOSYSTEM", "1")
                .env("GIT_AUTHOR_NAME", "a")
                .env("GIT_AUTHOR_EMAIL", "a@b.invalid")
                .env("GIT_COMMITTER_NAME", "a")
                .env("GIT_COMMITTER_EMAIL", "a@b.invalid")
                .envs(with_git_settings(
                    refusing_signer_env(program.to_str().unwrap()),
                    settings,
                ))
                .args(["commit", "-q", "--allow-empty", "-m", "x"])
                .output_locked()
                .unwrap()
        };

        // Nothing on the host asks for signatures.
        let unsigned = lane("lane-off");
        assert!(commit(&unsigned, &read_host_sign_settings(&host))
            .status
            .success());

        std::fs::write(home.join(".gitconfig"), "[commit]\n\tgpgsign = yes\n").unwrap();
        let signed = lane("lane-on");
        // The clone alone would have committed unsigned.
        assert!(commit(&signed, &[]).status.success());
        let refused = commit(&signed, &read_host_sign_settings(&host));
        assert!(!refused.status.success());
        assert!(String::from_utf8_lossy(&refused.stderr).contains("cannot sign here"));

        // The repository's own word wins, as it does on the host.
        git_in(&host, &["config", "commit.gpgsign", "false"]);
        assert!(read_host_sign_settings(&host).contains(&("commit.gpgsign", "false")));
    }
}
