//! Step 3 Option A: Container Git Boundary.
//!
//! Containerized agents NEVER receive a read-write bind mount of the host repository's
//! `<git-common-dir>` (which houses shared `hooks/`, `config`, `objects/`, and `refs/`).
//! Instead:
//! 1. Host creates a 1-commit shallow standalone local clone inside a lane directory
//!    outside `$TMPDIR` (`default_container_lane_root`) via `prepare_isolated_shallow_clone`.
//! 2. Container works strictly inside `/workspace` on its own isolated `.git` directory.
//! 3. Host fetches the lane branch back from the isolated clone into a Waylode lane branch
//!    (`fetch_lane_back_to_host`) through a host-owned staging git directory with
//!    `-c core.hooksPath=/dev/null`, `GIT_CONFIG_NOSYSTEM=1`, `GIT_CONFIG_GLOBAL=/dev/null`,
//!    and `GIT_NO_LAZY_FETCH=1` (preserving `clone_dir` if fetch fails so work is never lost).
//! 4. Before the clone is deleted, `verify_lane_clone_clean` checks it for unsaved work.
//!    All host-side inspection reads go through a git directory the host owns, never the
//!    clone's container-written `.git/config`.

use crate::engine::git_cli;
use crate::engine::process::{BoundedRun, DEFAULT_TIMEOUT, NETWORK_TIMEOUT};
use crate::ipc_error::CommandError;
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
}

/// Returns a container lane directory outside `$TMPDIR` (`/private/var/folders`) so
/// container workspace clones do not sit inside sandboxed temp paths.
pub fn default_container_lane_root(lane_id: &str) -> PathBuf {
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
    let leaf = if clean.is_empty() {
        "default".to_owned()
    } else {
        clean
    };
    if let Some(home) = std::env::var_os("HOME").filter(|v| !v.is_empty()) {
        return PathBuf::from(home)
            .join(".waylode")
            .join("container-lanes")
            .join(leaf);
    }
    PathBuf::from("/tmp/waylode-container-lanes").join(leaf)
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

/// Global config path for boundary git commands: nothing, so user-level filter
/// drivers (such as git-lfs `clean`) and other config-named programs never run
/// on container-written files.
const EMPTY_CONFIG_FILE: &str = if cfg!(windows) { "NUL" } else { "/dev/null" };

/// Environment every boundary git command runs with, on top of what the git seam
/// pins (`GIT_TERMINAL_PROMPT=0` among it): system and global config are skipped
/// and lazy promisor fetches are disabled as defense in depth.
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

/// Git inside a freshly created isolated clone, through the repository-less seam
/// with `-C <clone>`.
///
/// Restricted to trusted pre-container setup ([`prepare_isolated_shallow_clone`]):
/// after a container has had write access to `clone_dir`, host-side teardown
/// (`fetch_lane_back_to_host` and `verify_lane_clone_clean`) MUST NOT call this
/// helper and instead stages a host-owned [`HostCloneGitDir`] so the clone's
/// container-writable `.git/config` is never read.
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

    Ok(IsolatedGitLane {
        host_repo_root: host_canon,
        clone_dir: clone_dir.to_path_buf(),
        lane_branch: lane_branch.to_owned(),
        base_commit,
    })
}

/// Host-side fetch of `lane.lane_branch` from the container's isolated clone back to
/// `refs/heads/<lane_branch>` on the host repository.
///
/// Validates `<clone_dir>/.git` and stages a host-owned git directory without reading
/// or copying the clone's `.git/config`, so `git-upload-pack` never relies on untrusted
/// container config settings. Runs with `-c core.hooksPath=/dev/null`,
/// `GIT_CONFIG_NOSYSTEM=1`, `GIT_CONFIG_GLOBAL=/dev/null`, and `GIT_NO_LAZY_FETCH=1`,
/// and NEVER deletes `lane.clone_dir` on failure.
pub fn fetch_lane_back_to_host(lane: &IsolatedGitLane) -> Result<String, String> {
    if !is_safe_lane_branch(&lane.lane_branch) {
        return Err(format!("invalid lane branch name: '{}'", lane.lane_branch));
    }
    let staged = HostCloneGitDir::stage_from_clone(
        &lane.clone_dir,
        false,
        true,
        Some(lane.base_commit.as_str()),
    )?;
    let refspec = format!(
        "+refs/heads/{}:refs/heads/{}",
        lane.lane_branch, lane.lane_branch
    );
    let staged_arg = path_arg(&staged.path)?;
    finished(
        git_cli::git_captured_with_env(
            &lane.host_repo_root,
            &[
                "-c",
                "core.hooksPath=/dev/null",
                "fetch",
                "--no-tags",
                &staged_arg,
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

/// Report produced by [`verify_lane_clone_clean`] before deleting a container lane checkout.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CloneCleanReport {
    pub clean: bool,
    pub dirty_entries: Vec<String>,
    pub stash_entries: Vec<String>,
    pub extra_branches: Vec<String>,
}

/// Most bytes of the clone's index [`copy_clone_index`] copies. An index
/// is a few MB per hundred thousand files; a larger one is refused (and the
/// clone kept) rather than copied onto the host's disk.
const MAX_LANE_INDEX_BYTES: u64 = 512 * 1024 * 1024;

/// Maximum bytes for a single copied clone metadata file (`HEAD`, `packed-refs`,
/// `shallow`, `logs/refs/stash`, or a loose ref).
const MAX_LANE_METADATA_FILE_BYTES: u64 = 16 * 1024 * 1024;

/// Maximum total bytes copied across `.git/refs/`.
const MAX_LANE_REFS_TOTAL_BYTES: u64 = 16 * 1024 * 1024;

/// Maximum number of loose ref files copied from `.git/refs/`.
const MAX_LANE_REFS_FILES: usize = 10_000;

/// Maximum directory nesting depth under `.git/refs/`.
const MAX_LANE_REFS_DEPTH: usize = 32;

/// Maximum directory nesting depth under `.git/objects/`.
const MAX_LANE_OBJECTS_DEPTH: usize = 8;

/// Attempts at an unused name for a [`HostCloneGitDir`].
const STATUS_DIR_NAME_ATTEMPTS: u32 = 8;

static STATUS_DIR_SEQUENCE: AtomicU64 = AtomicU64::new(0);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ObjectFormat {
    Sha1,
    Sha256,
}

/// A git directory the host creates (owner-only on Unix) for inspecting or
/// fetching from an untrusted container clone without reading its `.git/config`.
/// Removed when dropped.
struct HostCloneGitDir {
    path: PathBuf,
    clone_objects: PathBuf,
}

impl HostCloneGitDir {
    fn create_empty(clone_objects: PathBuf) -> Result<Self, String> {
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
                Ok(()) => {
                    return Ok(Self {
                        path,
                        clone_objects,
                    })
                }
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => last = e.to_string(),
                Err(e) => return Err(format!("cannot create {}: {e}", path.display())),
            }
        }
        Err(format!(
            "no unused status directory name in {} after {STATUS_DIR_NAME_ATTEMPTS} attempts: {last}",
            base.display()
        ))
    }

    /// Stages a host-owned git directory from `clone_dir/.git` without ever
    /// reading or copying `clone_dir/.git/config`.
    fn stage_from_clone(
        clone_dir: &Path,
        include_worktree_state: bool,
        attach_objects_alternate: bool,
        fallback_oid: Option<&str>,
    ) -> Result<Self, String> {
        let clone_git = clone_dir.join(".git");
        require_plain_dir(&clone_git, "clone .git")?;

        let clone_objects = clone_git.join("objects");
        validate_clone_objects_dir(&clone_objects)?;

        let staged = Self::create_empty(clone_objects)?;

        // Copy HEAD (required regular file).
        copy_regular_file_bounded(
            &clone_git.join("HEAD"),
            &staged.path.join("HEAD"),
            MAX_LANE_METADATA_FILE_BYTES,
            true,
            false,
            "clone HEAD",
        )?;

        // Copy loose refs (optional directory, regular files only) and packed-refs / shallow.
        let staged_refs = staged.path.join("refs");
        std::fs::create_dir(&staged_refs)
            .map_err(|e| format!("cannot create {}: {e}", staged_refs.display()))?;
        let clone_refs = clone_git.join("refs");
        match std::fs::symlink_metadata(&clone_refs) {
            Ok(meta) if meta.is_dir() => {
                let mut files_copied = 0usize;
                let mut bytes_copied = 0u64;
                copy_refs_tree(
                    &clone_refs,
                    &staged_refs,
                    0,
                    &mut files_copied,
                    &mut bytes_copied,
                )?;
            }
            Ok(_) => {
                return Err(format!(
                    "{} is not a plain directory; refusing to read refs through it",
                    clone_refs.display()
                ))
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(format!("cannot read {}: {e}", clone_refs.display())),
        }

        copy_regular_file_bounded(
            &clone_git.join("packed-refs"),
            &staged.path.join("packed-refs"),
            MAX_LANE_METADATA_FILE_BYTES,
            false,
            false,
            "clone packed-refs",
        )?;
        copy_regular_file_bounded(
            &clone_git.join("shallow"),
            &staged.path.join("shallow"),
            MAX_LANE_METADATA_FILE_BYTES,
            false,
            false,
            "clone shallow",
        )?;

        if include_worktree_state {
            copy_stash_reflog(&clone_git, &staged.path)?;
            copy_clone_index(&clone_git.join("index"), &staged.path.join("index"))?;
        }

        let format = detect_object_format(&staged.path, fallback_oid);
        let config = match format {
            ObjectFormat::Sha1 => "[core]\n\trepositoryformatversion = 0\n\tbare = false\n",
            ObjectFormat::Sha256 => {
                "[core]\n\trepositoryformatversion = 1\n\tbare = false\n\
                 [extensions]\n\tobjectformat = sha256\n"
            }
        };
        std::fs::write(staged.path.join("config"), config.as_bytes())
            .map_err(|e| format!("cannot write {}: {e}", staged.path.join("config").display()))?;

        let staged_objects = staged.path.join("objects");
        std::fs::create_dir(&staged_objects)
            .map_err(|e| format!("cannot create {}: {e}", staged_objects.display()))?;

        if attach_objects_alternate {
            let objects_arg = path_arg(&staged.clone_objects)?;
            if objects_arg.is_empty()
                || objects_arg.starts_with('#')
                || objects_arg.starts_with('"')
                || objects_arg.contains(['\n', '\r', '\0'])
            {
                return Err(format!(
                    "refusing unsafe objects directory path in alternates: {}",
                    staged.clone_objects.display()
                ));
            }
            let info_dir = staged_objects.join("info");
            std::fs::create_dir(&info_dir)
                .map_err(|e| format!("cannot create {}: {e}", info_dir.display()))?;
            std::fs::write(info_dir.join("alternates"), format!("{objects_arg}\n")).map_err(
                |e| {
                    format!(
                        "cannot write {}: {e}",
                        info_dir.join("alternates").display()
                    )
                },
            )?;
        }

        Ok(staged)
    }
}

impl Drop for HostCloneGitDir {
    fn drop(&mut self) {
        if let Err(e) = std::fs::remove_dir_all(&self.path) {
            log::warn!(
                target: "isolation",
                "could not remove lane status git dir {}: {e}",
                self.path.display()
            );
        }
    }
}

/// Ensures `path` exists as a plain directory (not a symlink or pointer file).
fn require_plain_dir(path: &Path, label: &str) -> Result<(), String> {
    match std::fs::symlink_metadata(path) {
        Ok(meta) if meta.is_dir() => Ok(()),
        Ok(_) => Err(format!(
            "{} is not a plain directory; refusing to run git through {label}",
            path.display()
        )),
        Err(e) => Err(format!("cannot read {label} {}: {e}", path.display())),
    }
}

/// Validates that `<clone_dir>/.git/objects` is a plain directory containing no
/// alternates files and no symlinks or special files anywhere within it.
fn validate_clone_objects_dir(objects_dir: &Path) -> Result<(), String> {
    require_plain_dir(objects_dir, "clone objects")?;
    for alt in ["alternates", "http-alternates"] {
        let alt_path = objects_dir.join("info").join(alt);
        match std::fs::symlink_metadata(&alt_path) {
            Ok(_) => {
                return Err(format!(
                    "refusing container-written objects alternate {}",
                    alt_path.display()
                ));
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(format!("cannot inspect {}: {e}", alt_path.display())),
        }
    }
    validate_plain_tree(objects_dir, 0, MAX_LANE_OBJECTS_DEPTH, "clone objects")
}

fn validate_plain_tree(
    dir: &Path,
    depth: usize,
    max_depth: usize,
    label: &str,
) -> Result<(), String> {
    if depth > max_depth {
        return Err(format!(
            "{label} directory nesting exceeds limit ({max_depth}) at {}",
            dir.display()
        ));
    }
    let entries = std::fs::read_dir(dir)
        .map_err(|e| format!("cannot read {label} directory {}: {e}", dir.display()))?;
    for entry in entries {
        let entry =
            entry.map_err(|e| format!("cannot inspect {label} entry in {}: {e}", dir.display()))?;
        let path = entry.path();
        let ft = entry
            .file_type()
            .map_err(|e| format!("cannot inspect file type of {}: {e}", path.display()))?;
        if ft.is_symlink() {
            return Err(format!("refusing symlink in {label}: {}", path.display()));
        }
        if ft.is_dir() {
            validate_plain_tree(&path, depth + 1, max_depth, label)?;
        } else if !ft.is_file() {
            return Err(format!(
                "refusing non-regular file in {label}: {}",
                path.display()
            ));
        }
    }
    Ok(())
}

/// Copies a regular file from `from` to `to` without following symlinks and
/// refusing non-regular files or files over `max_bytes`.
fn copy_regular_file_bounded(
    from: &Path,
    to: &Path,
    max_bytes: u64,
    required: bool,
    preserve_mtime: bool,
    label: &str,
) -> Result<u64, String> {
    let mut options = std::fs::OpenOptions::new();
    options.read(true);
    // O_NONBLOCK keeps a FIFO planted at `from` from blocking the open.
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::custom_flags(
        &mut options,
        libc::O_NOFOLLOW | libc::O_NONBLOCK,
    );
    #[cfg(not(unix))]
    match std::fs::symlink_metadata(from) {
        Ok(meta) if !meta.is_file() => {
            return Err(format!("{label} {} is not a regular file", from.display()))
        }
        _ => {}
    }
    let source = match options.open(from) {
        Ok(file) => file,
        Err(e) if !required && e.kind() == std::io::ErrorKind::NotFound => return Ok(0),
        Err(e) => return Err(format!("cannot open {label} {}: {e}", from.display())),
    };
    let meta = source
        .metadata()
        .map_err(|e| format!("cannot read {label} {}: {e}", from.display()))?;
    if !meta.is_file() {
        return Err(format!("{label} {} is not a regular file", from.display()));
    }
    let source_mtime = if preserve_mtime {
        Some(
            meta.modified()
                .map_err(|e| format!("cannot read mtime of {label} {}: {e}", from.display()))?,
        )
    } else {
        None
    };
    let too_large = || format!("{label} {} is over {max_bytes} bytes", from.display());
    if meta.len() > max_bytes {
        return Err(too_large());
    }
    let mut dest = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(to)
        .map_err(|e| format!("cannot create {}: {e}", to.display()))?;
    let copied = std::io::copy(&mut source.take(max_bytes + 1), &mut dest)
        .map_err(|e| format!("cannot copy {label} {}: {e}", from.display()))?;
    if copied > max_bytes {
        return Err(too_large());
    }
    if let Some(mtime) = source_mtime {
        dest.set_modified(mtime)
            .map_err(|e| format!("cannot set mtime of {}: {e}", to.display()))?;
    }
    Ok(copied)
}

/// Recursively copies `.git/refs/` regular files into the host-owned git directory,
/// refusing symlinks, non-regular files, excessive depth, file count, or byte volume.
fn copy_refs_tree(
    from: &Path,
    to: &Path,
    depth: usize,
    files_copied: &mut usize,
    bytes_copied: &mut u64,
) -> Result<(), String> {
    if depth > MAX_LANE_REFS_DEPTH {
        return Err(format!(
            "clone refs directory nesting exceeds limit ({MAX_LANE_REFS_DEPTH}) at {}",
            from.display()
        ));
    }
    let entries = std::fs::read_dir(from)
        .map_err(|e| format!("cannot read clone refs {}: {e}", from.display()))?;
    for entry in entries {
        let entry =
            entry.map_err(|e| format!("cannot inspect clone ref in {}: {e}", from.display()))?;
        let src = entry.path();
        let ft = entry
            .file_type()
            .map_err(|e| format!("cannot inspect file type of {}: {e}", src.display()))?;
        if ft.is_symlink() {
            return Err(format!("refusing symlink in clone refs: {}", src.display()));
        }
        let dst = to.join(entry.file_name());
        if ft.is_dir() {
            std::fs::create_dir(&dst)
                .map_err(|e| format!("cannot create {}: {e}", dst.display()))?;
            copy_refs_tree(&src, &dst, depth + 1, files_copied, bytes_copied)?;
        } else if ft.is_file() {
            *files_copied += 1;
            if *files_copied > MAX_LANE_REFS_FILES {
                return Err(format!(
                    "clone refs exceeds file count limit ({MAX_LANE_REFS_FILES})"
                ));
            }
            let remaining = MAX_LANE_REFS_TOTAL_BYTES.saturating_sub(*bytes_copied);
            let max_this = remaining.min(MAX_LANE_METADATA_FILE_BYTES);
            let n = copy_regular_file_bounded(&src, &dst, max_this, true, false, "clone ref")?;
            *bytes_copied = bytes_copied.saturating_add(n);
            if *bytes_copied > MAX_LANE_REFS_TOTAL_BYTES {
                return Err(format!(
                    "clone refs exceeds total size limit ({MAX_LANE_REFS_TOTAL_BYTES} bytes)"
                ));
            }
        } else {
            return Err(format!(
                "refusing non-regular file in clone refs: {}",
                src.display()
            ));
        }
    }
    Ok(())
}

/// Copies `.git/logs/refs/stash` if present, refusing symlinks at any path component.
fn copy_stash_reflog(clone_git: &Path, staged_git: &Path) -> Result<(), String> {
    let logs = clone_git.join("logs");
    match std::fs::symlink_metadata(&logs) {
        Ok(meta) if meta.is_dir() => {}
        Ok(_) => {
            return Err(format!(
                "{} is not a plain directory; refusing to read stash log through it",
                logs.display()
            ))
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(format!("cannot read {}: {e}", logs.display())),
    }
    let logs_refs = logs.join("refs");
    match std::fs::symlink_metadata(&logs_refs) {
        Ok(meta) if meta.is_dir() => {}
        Ok(_) => {
            return Err(format!(
                "{} is not a plain directory; refusing to read stash log through it",
                logs_refs.display()
            ))
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(format!("cannot read {}: {e}", logs_refs.display())),
    }
    let stash_log = logs_refs.join("stash");
    match std::fs::symlink_metadata(&stash_log) {
        Ok(_) => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(format!("cannot read {}: {e}", stash_log.display())),
    }
    let dest_dir = staged_git.join("logs").join("refs");
    std::fs::create_dir_all(&dest_dir)
        .map_err(|e| format!("cannot create {}: {e}", dest_dir.display()))?;
    copy_regular_file_bounded(
        &stash_log,
        &dest_dir.join("stash"),
        MAX_LANE_METADATA_FILE_BYTES,
        true,
        false,
        "clone stash reflog",
    )?;
    Ok(())
}

fn oid_format(token: &str) -> Option<ObjectFormat> {
    if !token.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    match token.len() {
        40 => Some(ObjectFormat::Sha1),
        64 => Some(ObjectFormat::Sha256),
        _ => None,
    }
}

fn is_safe_relative_ref_path(rel: &str) -> bool {
    let p = Path::new(rel);
    !p.is_absolute()
        && p.components()
            .all(|c| matches!(c, std::path::Component::Normal(_)))
}

fn detect_format_in_refs_dir(dir: &Path) -> Option<ObjectFormat> {
    let entries = std::fs::read_dir(dir).ok()?;
    for entry in entries.flatten() {
        let path = entry.path();
        let Ok(ft) = entry.file_type() else {
            continue;
        };
        if ft.is_dir() {
            if let Some(fmt) = detect_format_in_refs_dir(&path) {
                return Some(fmt);
            }
        } else if ft.is_file() {
            if let Ok(text) = std::fs::read_to_string(&path) {
                if let Some(fmt) = oid_format(text.trim()) {
                    return Some(fmt);
                }
            }
        }
    }
    None
}

/// Infers SHA-1 vs SHA-256 strictly from the already-staged host files (`HEAD`,
/// `packed-refs`, `refs/`, `shallow`, and optional fallback OID) without ever
/// reading the clone's `.git/config`.
fn detect_object_format(staged_git: &Path, fallback_oid: Option<&str>) -> ObjectFormat {
    if let Ok(head_raw) = std::fs::read_to_string(staged_git.join("HEAD")) {
        let head = head_raw.trim();
        if let Some(fmt) = oid_format(head) {
            return fmt;
        }
        if let Some(target) = head.strip_prefix("ref:").map(str::trim) {
            if is_safe_relative_ref_path(target) {
                if let Ok(target_raw) = std::fs::read_to_string(staged_git.join(target)) {
                    if let Some(fmt) = oid_format(target_raw.trim()) {
                        return fmt;
                    }
                }
            }
        }
    }
    if let Ok(packed) = std::fs::read_to_string(staged_git.join("packed-refs")) {
        for line in packed.lines() {
            let trimmed = line.trim();
            if trimmed.is_empty() || trimmed.starts_with('#') || trimmed.starts_with('^') {
                continue;
            }
            if let Some(oid) = trimmed.split_whitespace().next() {
                if let Some(fmt) = oid_format(oid) {
                    return fmt;
                }
            }
        }
    }
    if let Some(fmt) = detect_format_in_refs_dir(&staged_git.join("refs")) {
        return fmt;
    }
    if let Ok(shallow) = std::fs::read_to_string(staged_git.join("shallow")) {
        for line in shallow.lines() {
            if let Some(fmt) = oid_format(line.trim()) {
                return fmt;
            }
        }
    }
    if let Some(fmt) = fallback_oid.and_then(|oid| oid_format(oid.trim())) {
        return fmt;
    }
    ObjectFormat::Sha1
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
    copy_regular_file_bounded(from, to, MAX_LANE_INDEX_BYTES, false, true, "clone index")?;
    Ok(())
}

/// Runs a read-only git command against a host-owned [`HostCloneGitDir`], reading
/// objects from the validated clone object store via `GIT_OBJECT_DIRECTORY` and
/// never reading the clone's `.git/config`.
fn git_in_staged_dir(
    staged: &HostCloneGitDir,
    work_tree: Option<&Path>,
    args: &[&str],
) -> Result<String, String> {
    let git_dir_arg = path_arg(&staged.path)?;
    let objects_arg = path_arg(&staged.clone_objects)?;
    let work_tree_arg = work_tree.map(path_arg).transpose()?;
    let env = [
        ("GIT_CONFIG_NOSYSTEM", "1"),
        ("GIT_CONFIG_GLOBAL", EMPTY_CONFIG_FILE),
        ("GIT_NO_LAZY_FETCH", "1"),
        ("GIT_OBJECT_DIRECTORY", objects_arg.as_str()),
    ];
    let mut argv = vec![
        "-c",
        "core.hooksPath=/dev/null",
        "--git-dir",
        git_dir_arg.as_str(),
    ];
    if let Some(wt) = work_tree_arg.as_deref() {
        argv.push("--work-tree");
        argv.push(wt);
    }
    argv.extend_from_slice(args);
    let what = format!("git {args:?}");
    finished(
        git_cli::git_global_observed_with_env(&argv, DEFAULT_TIMEOUT, &mut (), &env),
        &what,
        |err| format!("{what} failed: {err}"),
    )
}

/// Verifies that an isolated container clone has NO uncommitted/untracked files,
/// NO stashes, and NO unmerged commits on local branches other than `lane_branch`
/// before `lane_root` may be deleted.
///
/// The clone is container-written: its `.git` must be a plain directory (a
/// pointer file or symlink would send checks into another repository), and every
/// git inspection runs against a host-owned [`HostCloneGitDir`] without ever
/// reading the clone's `.git/config` (so planted filters, fsmonitor, `core.worktree`,
/// or partial-clone promisor `uploadpack` commands cannot execute on the host).
/// Any refusal is an `Err`, and the caller keeps the clone.
pub fn verify_lane_clone_clean(
    clone_dir: &Path,
    lane_branch: &str,
) -> Result<CloneCleanReport, String> {
    if !is_safe_lane_branch(lane_branch) {
        return Err(format!("invalid lane branch name: '{lane_branch}'"));
    }
    let staged = HostCloneGitDir::stage_from_clone(clone_dir, true, false, None)?;

    let _head = git_in_staged_dir(&staged, None, &["rev-parse", "--verify", "HEAD^{commit}"])?;
    let status_out = git_in_staged_dir(
        &staged,
        Some(clone_dir),
        &["status", "--porcelain", "--ignore-submodules=all"],
    )?;
    let dirty_entries: Vec<String> = status_out
        .lines()
        .filter(|l| !l.trim().is_empty())
        .map(str::to_owned)
        .collect();

    let stash_out = git_in_staged_dir(&staged, None, &["stash", "list"])?;
    let stash_entries: Vec<String> = stash_out
        .lines()
        .filter(|l| !l.trim().is_empty())
        .map(str::to_owned)
        .collect();

    let branches_out = git_in_staged_dir(
        &staged,
        None,
        &["for-each-ref", "--format=%(refname:short)", "refs/heads"],
    )?;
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
        match git_in_staged_dir(&staged, None, &["rev-list", "--count", &range]) {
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

        // Create an extra branch pointing to a deleted commit object so
        // `git rev-list` hits a missing object and would trigger a lazy
        // promisor fetch if `.git/config` were read.
        git_in(&clone_dir, &["checkout", "-b", "lane/missing-obj"]);
        std::fs::write(clone_dir.join("ephemeral.txt"), "gone\n").unwrap();
        git_in(&clone_dir, &["add", "ephemeral.txt"]);
        git_in(&clone_dir, &["commit", "-m", "ephemeral"]);
        let missing_sha =
            std::fs::read_to_string(clone_dir.join(".git/refs/heads/lane/missing-obj"))
                .unwrap()
                .trim()
                .to_owned();
        git_in(&clone_dir, &["checkout", &lane.lane_branch]);
        let missing_obj_path = clone_dir
            .join(".git/objects")
            .join(&missing_sha[..2])
            .join(&missing_sha[2..]);
        std::fs::remove_file(&missing_obj_path).unwrap();

        // What the container plants. Written as files, because running git
        // here would run them.
        // `core.worktree` is planted in its own test: here it would point
        // status away from the edited files, so no filter would get the chance
        // to run and this test could pass on the code it guards against.
        let markers = tmp.path().join("markers");
        std::fs::create_dir_all(&markers).unwrap();
        let dummy_remote = tmp.path().join("dummy-promisor");
        std::fs::create_dir_all(&dummy_remote).unwrap();
        // Double-quoted, as `git config` writes them: unquoted, the `;` would
        // start a config comment, git would run a truncated command that fails
        // before touching its marker, and the test would pass on the bug.
        let markers_text = config_path(&markers);
        let dummy_remote_text = config_path(&dummy_remote);
        let filter = |name: &str| format!("\"sh -c 'touch {markers_text}/{name}; cat'\"");
        let program = |name: &str| format!("\"sh -c 'touch {markers_text}/{name}; exit 1'\"");
        append(
            &clone_dir.join(".git/config"),
            &format!(
                "[core]\n\trepositoryformatversion = 1\n\tfsmonitor = {}\n\
                 [extensions]\n\tpartialClone = promisor-marker\n\
                 [remote \"promisor-marker\"]\n\turl = {dummy_remote_text}\n\tpromisor = true\n\tuploadpack = {}\n\
                 [uploadpack]\n\tpackObjectsHook = {}\n\
                 [filter \"evil\"]\n\tclean = {}\n\tprocess = {}\n\
                 [log]\n\tshowSignature = true\n[gpg]\n\tprogram = {}\n",
                program("fsmonitor"),
                program("promisor-uploadpack"),
                program("pack-objects-hook"),
                filter("clean"),
                filter("process"),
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

        let _fetched_sha = fetch_lane_back_to_host(&lane).unwrap();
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
        assert!(
            report
                .extra_branches
                .iter()
                .any(|b| b.contains("lane/missing-obj")),
            "extra branch pointing to a missing object must be flagged: {:?}",
            report.extra_branches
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
    /// check (and fetch) into another repository. It is refused, so the clone is kept.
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
        let fetch_err = fetch_lane_back_to_host(&lane).unwrap_err();
        assert!(fetch_err.contains("not a plain directory"), "{fetch_err}");
    }

    /// Teardown fetch and cleanliness checks must work when refs are packed
    /// (`.git/packed-refs`) and on SHA-256 repositories without reading `.git/config`.
    #[test]
    fn teardown_supports_packed_refs_and_sha256_repositories() {
        for object_format in ["sha1", "sha256"] {
            let tmp = tempfile::tempdir().unwrap();
            let host_repo = tmp.path().join("host-repo");
            std::fs::create_dir_all(&host_repo).unwrap();
            git_in(
                &host_repo,
                &["init", &format!("--object-format={object_format}")],
            );
            std::fs::write(host_repo.join("README.md"), "base\n").unwrap();
            git_in(&host_repo, &["add", "README.md"]);
            git_in(&host_repo, &["commit", "-m", "initial"]);

            let clone_dir = tmp.path().join("lane-clone");
            let lane = prepare_isolated_shallow_clone(
                &host_repo,
                &clone_dir,
                &format!("lane/{object_format}-packed"),
            )
            .unwrap();

            std::fs::write(clone_dir.join("work.txt"), "committed\n").unwrap();
            git_in(&clone_dir, &["add", "work.txt"]);
            git_in(&clone_dir, &["commit", "-m", "lane work"]);
            git_in(&clone_dir, &["pack-refs", "--all"]);

            let fetched = fetch_lane_back_to_host(&lane).unwrap();
            assert_ne!(fetched, lane.base_commit);
            let report = verify_lane_clone_clean(&clone_dir, &lane.lane_branch).unwrap();
            assert!(
                report.clean,
                "{object_format} packed-refs clone should be clean: {report:?}"
            );
        }
    }

    /// Container-written symlinks in `.git/refs`, `.git/logs/refs/stash`, or
    /// `.git/objects`, and container-written `.git/objects/info/alternates`,
    /// must be refused so host teardown cannot be redirected outside `clone_dir`.
    #[cfg(unix)]
    #[test]
    fn teardown_refuses_symlinks_in_refs_stash_log_and_objects() {
        // 1. Symlink in .git/refs/heads
        {
            let tmp = tempfile::tempdir().unwrap();
            let (host_repo, lane) = planted_lane(tmp.path(), "lane/sym-ref");
            let evil_ref = lane.clone_dir.join(".git/refs/heads/evil-sym");
            std::os::unix::fs::symlink(host_repo.join(".git/HEAD"), &evil_ref).unwrap();
            let err = verify_lane_clone_clean(&lane.clone_dir, &lane.lane_branch).unwrap_err();
            assert!(err.contains("symlink"), "{err}");
            let fetch_err = fetch_lane_back_to_host(&lane).unwrap_err();
            assert!(fetch_err.contains("symlink"), "{fetch_err}");
        }

        // 2. Symlink at .git/logs/refs/stash
        {
            let tmp = tempfile::tempdir().unwrap();
            let (host_repo, lane) = planted_lane(tmp.path(), "lane/sym-stash");
            let logs_refs = lane.clone_dir.join(".git/logs/refs");
            std::fs::create_dir_all(&logs_refs).unwrap();
            std::os::unix::fs::symlink(host_repo.join(".git/HEAD"), logs_refs.join("stash"))
                .unwrap();
            let err = verify_lane_clone_clean(&lane.clone_dir, &lane.lane_branch).unwrap_err();
            assert!(err.contains("stash"), "{err}");
        }

        // 3. Symlink inside .git/objects
        {
            let tmp = tempfile::tempdir().unwrap();
            let (host_repo, lane) = planted_lane(tmp.path(), "lane/sym-obj");
            let evil_obj = lane.clone_dir.join(".git/objects/evil-link");
            std::os::unix::fs::symlink(host_repo.join(".git/objects"), &evil_obj).unwrap();
            let err = verify_lane_clone_clean(&lane.clone_dir, &lane.lane_branch).unwrap_err();
            assert!(err.contains("symlink"), "{err}");
            let fetch_err = fetch_lane_back_to_host(&lane).unwrap_err();
            assert!(fetch_err.contains("symlink"), "{fetch_err}");
        }

        // 4. Container-written .git/objects/info/alternates
        {
            let tmp = tempfile::tempdir().unwrap();
            let (host_repo, lane) = planted_lane(tmp.path(), "lane/alt-obj");
            let info_dir = lane.clone_dir.join(".git/objects/info");
            std::fs::create_dir_all(&info_dir).unwrap();
            std::fs::write(
                info_dir.join("alternates"),
                format!("{}\n", host_repo.join(".git/objects").display()),
            )
            .unwrap();
            let err = verify_lane_clone_clean(&lane.clone_dir, &lane.lane_branch).unwrap_err();
            assert!(err.contains("alternate"), "{err}");
            let fetch_err = fetch_lane_back_to_host(&lane).unwrap_err();
            assert!(fetch_err.contains("alternate"), "{fetch_err}");
        }
    }
}
