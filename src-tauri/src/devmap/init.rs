//! Per-repository DevCouncil initialization — the setup a repository needs
//! once, done when it is opened instead of retyped for every clone.
//!
//! ## What is automatic, and what is not
//!
//! Everything here writes *only* inside `.git/info/exclude` and the resolved
//! DevMap state directory. Nothing it does appears in `git status`, in a diff,
//! or in a commit. That boundary is the whole design: the state directory and
//! the workspace registry are machine state this application already manages,
//! while agent guides, editor rules and `.mcp.json` are tracked content in a
//! repository GitPulse does not own — those live behind
//! [`super::integrate`], which previews before it writes and never runs
//! unasked.
//!
//! ## Why `info/exclude` and not `.gitignore`
//!
//! `devmap build` leaves `.devmap/` untracked, and nothing in the DevCouncil
//! toolchain ignores it. Indexing a repository automatically would therefore
//! put a permanent `?? .devmap/` into the one view this application exists to
//! render. `.gitignore` is the wrong instrument for fixing that: it is tracked
//! content, so writing to it creates a diff the user has to review, commit or
//! revert. `$GIT_COMMON_DIR/info/exclude` is git's own documented mechanism
//! for ignoring something in one clone, it is never committed, and it applies
//! to linked worktrees through the common directory.

use crate::engine::git_cli::{git_captured, resolve_git_common_dir, validate_repo};
use crate::engine::process::is_deferred_under_load;
use crate::ipc_error::CommandError;
use crate::mutation_plan::{
    global_store, MutationActionDescriptor, MutationActionKind, MutationPlan, MutationPlanStore,
    MutationTarget,
};
use serde::{Deserialize, Serialize};
use std::path::Path;

/// Marker written above a pattern this module added, so a reader can tell who
/// wrote it and a maintainer can remove it by hand without guessing.
const EXCLUDE_MARKER: &str = "# GitPulse: DevMap index state (machine-generated, never committed)";

/// A pathological `info/exclude` must not be read into memory unbounded.
const EXCLUDE_READ_CAP: u64 = 1024 * 1024;

/// Ignore hygiene for one repository's DevMap state directory.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case", tag = "status")]
pub enum ExcludeOutcome {
    /// Git already ignores the state directory. `source` is git's own answer
    /// from `check-ignore -v`, so a project `.gitignore` that already carries
    /// the entry is never duplicated into a local exclude file.
    AlreadyIgnored { source: String },
    /// A pattern was appended to `$GIT_COMMON_DIR/info/exclude`, and git was
    /// asked again afterwards to confirm it took effect.
    Added { file: String, pattern: String },
    /// There is nothing to ignore — `DEVMAP_HOME` puts this repository's state
    /// outside the work tree.
    NotNeeded { reason: String },
    /// The state directory is not yet ignored, and this call ran read-only
    /// without a confirmed [`MutationPlan`] token. Nothing was written to
    /// `$GIT_COMMON_DIR/info/exclude`.
    PendingApproval { file: String, pattern: String },
    /// Nothing was written. `reason` says which: git confirmed the directory
    /// is still not ignored, or the check that would have said so did not run.
    /// Those are different facts, and [`registry_withheld_reason`] keeps them
    /// apart — a deferred `check-ignore` must not be reported as an unignored
    /// directory.
    Refused { reason: String },
}

impl ExcludeOutcome {
    /// True when the state directory will stay out of `git status`.
    pub fn is_clean(&self) -> bool {
        matches!(
            self,
            Self::AlreadyIgnored { .. } | Self::Added { .. } | Self::NotNeeded { .. }
        )
    }
}

/// The state directory as git needs to see it, in both of the forms git wants.
///
/// They are deliberately different strings, and mixing them up fails loudly in
/// one direction and silently in the other. A *pattern* takes a leading slash
/// to anchor it to the repository root — without it, `.devmap` would also hide
/// a directory of that name nested anywhere in the tree. A *pathname argument*
/// to `check-ignore` must not: git reads a leading slash there as an absolute
/// filesystem path and refuses with `Invalid path`.
///
/// `None` when the resolved state directory is not inside this repository,
/// which `DEVMAP_HOME` can arrange. Path resolution is delegated to
/// `devmap_extract::paths` — the CLI's canonical owner — so a legacy
/// `.devcouncil` tree is matched where the CLI actually writes.
struct StateDirPaths {
    /// `.devmap/` — what `check-ignore` is asked about.
    query: String,
    /// `/.devmap/` — what goes in the exclude file.
    pattern: String,
}

fn state_dir_paths(repo: &Path) -> Option<StateDirPaths> {
    let state = devmap_extract::paths::state_dir(repo);
    let relative = state.strip_prefix(repo).ok()?;
    let mut parts = Vec::new();
    for component in relative.components() {
        match component {
            std::path::Component::Normal(part) => parts.push(part.to_str()?.to_string()),
            // A state directory reached through `..` or a root is not under
            // this work tree however the prefix stripped.
            _ => return None,
        }
    }
    if parts.is_empty() {
        return None;
    }
    let joined = parts.join("/");
    Some(StateDirPaths {
        query: format!("{joined}/"),
        pattern: format!("/{joined}/"),
    })
}

/// Ask git whether the state directory is ignored, and by what.
///
/// The trailing slash matters: a `dir/` rule only matches a directory, and
/// `check-ignore` can only know a path is a directory from the trailing slash
/// when the directory does not exist yet — which is exactly the case before
/// the first build. `--no-index` so a state directory someone once committed
/// still reports the rule that covers it rather than its tracked status.
fn ignore_source(repo: &Path, query: &str) -> Result<Option<String>, CommandError> {
    let run = git_captured(repo, &["check-ignore", "-v", "--no-index", "--", query])?;
    match run.status_code {
        0 => {
            let stdout = String::from_utf8_lossy(&run.stdout);
            let first = stdout.lines().next().unwrap_or_default().trim().to_string();
            Ok(Some(if first.is_empty() {
                "an existing ignore rule".to_string()
            } else {
                first
            }))
        }
        1 => Ok(None),
        other => Err(format!(
            "git check-ignore exited {other}: {}",
            String::from_utf8_lossy(&run.stderr).trim()
        )
        .into()),
    }
}

/// Append `pattern` to this repository's local exclude file.
fn append_exclude(exclude: &Path, pattern: &str, marker: &str) -> Result<(), String> {
    use std::io::Write;
    if let Some(parent) = exclude.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|e| format!("cannot create {}: {e}", parent.display()))?;
    }
    // A symlink here would redirect the write outside the git directory.
    if let Ok(meta) = std::fs::symlink_metadata(exclude) {
        if meta.file_type().is_symlink() {
            return Err(format!(
                "{} is a symbolic link; refusing to write through it",
                exclude.display()
            ));
        }
        if !meta.is_file() {
            return Err(format!("{} is not a regular file", exclude.display()));
        }
        if meta.len() > EXCLUDE_READ_CAP {
            return Err(format!(
                "{} is larger than {EXCLUDE_READ_CAP} bytes; refusing to edit it",
                exclude.display()
            ));
        }
    }
    let existing = std::fs::read_to_string(exclude).unwrap_or_default();
    if existing.lines().any(|line| line.trim() == pattern) {
        // Git said the directory is not ignored, yet the pattern is already
        // here — a later rule re-includes it. Appending a second copy of a
        // line that is already being overridden would change nothing.
        return Err(format!(
            "{} already lists `{pattern}`, but git still does not ignore it — a later rule re-includes it",
            exclude.display()
        ));
    }
    let mut file = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(exclude)
        .map_err(|e| format!("cannot open {}: {e}", exclude.display()))?;
    let lead = if existing.is_empty() || existing.ends_with('\n') {
        ""
    } else {
        "\n"
    };
    file.write_all(format!("{lead}{marker}\n{pattern}\n").as_bytes())
        .map_err(|e| format!("cannot write {}: {e}", exclude.display()))?;
    file.flush()
        .map_err(|e| format!("cannot flush {}: {e}", exclude.display()))
}

/// Probe whether this repository's DevMap state directory is ignored without
/// modifying `$GIT_COMMON_DIR/info/exclude`.
pub fn probe_state_dir_excluded(repo: &Path) -> ExcludeOutcome {
    let Some(paths) = state_dir_paths(repo) else {
        return ExcludeOutcome::NotNeeded {
            reason: "this repository's DevMap state directory is outside its work tree".into(),
        };
    };
    match ignore_source(repo, &paths.query) {
        Ok(Some(source)) => ExcludeOutcome::AlreadyIgnored { source },
        Ok(None) => match resolve_git_common_dir(repo) {
            Ok(common) => ExcludeOutcome::PendingApproval {
                file: common
                    .join("info")
                    .join("exclude")
                    .to_string_lossy()
                    .into_owned(),
                pattern: paths.pattern,
            },
            Err(reason) => ExcludeOutcome::Refused {
                reason: reason.into_message(),
            },
        },
        Err(reason) => ExcludeOutcome::Refused {
            reason: reason.into_message(),
        },
    }
}

/// Build a dry-run [`MutationPlan`] for excluding this repository's DevMap
/// state directory via `$GIT_COMMON_DIR/info/exclude`, issuing a short-lived
/// single-use token in the global [`MutationPlanStore`].
pub fn preview_initialize_plan(repo_path: &str) -> Result<MutationPlan, CommandError> {
    preview_initialize_plan_in(global_store(), repo_path)
}

/// Testable counterpart of [`preview_initialize_plan`] accepting an explicit store.
pub(crate) fn preview_initialize_plan_in(
    store: &MutationPlanStore,
    repo_path: &str,
) -> Result<MutationPlan, CommandError> {
    let repo = validate_repo(repo_path)?;
    let canonical_repo = repo.to_string_lossy().into_owned();
    let probe = probe_state_dir_excluded(&repo);
    let descriptor = MutationActionDescriptor::DevcouncilExclude {
        repo_path: canonical_repo,
    };

    match probe {
        ExcludeOutcome::PendingApproval { file, pattern } => Ok(store.issue(
            descriptor,
            format!(
                "Append `{pattern}` to local Git exclude so DevMap state stays out of git status"
            ),
            vec![MutationTarget {
                path: file,
                action: MutationActionKind::AppendLine,
                command: None,
                detail: Some(format!("Append `{pattern}`")),
            }],
            true,
        )),
        ExcludeOutcome::AlreadyIgnored { source } => Ok(store.issue(
            descriptor,
            format!("DevMap state directory is already ignored ({source})"),
            Vec::new(),
            false,
        )),
        ExcludeOutcome::NotNeeded { reason } => {
            Ok(store.issue(descriptor, reason, Vec::new(), false))
        }
        ExcludeOutcome::Refused { reason } => Err(CommandError::plain(reason)),
        ExcludeOutcome::Added { .. } => unreachable!("probe_state_dir_excluded never writes"),
    }
}

/// Keep this repository's DevMap state directory out of `git status`.
///
/// Idempotent, and verified rather than assumed: after writing, git is asked
/// again whether the directory is ignored, and a pattern that did not take
/// effect is reported as a refusal instead of a success.
pub fn ensure_state_dir_excluded(repo: &Path) -> ExcludeOutcome {
    let Some(paths) = state_dir_paths(repo) else {
        return ExcludeOutcome::NotNeeded {
            reason: "this repository's DevMap state directory is outside its work tree".into(),
        };
    };
    exclude_verified(repo, paths, EXCLUDE_MARKER)
}

/// Keep `relative` — a directory under the work tree root, written with `/`
/// and no leading or trailing slash — out of `git status`, the same way and
/// with the same verification as the DevMap state directory. `marker` is the
/// comment written above the pattern, naming who added it.
pub(crate) fn ensure_dir_excluded(repo: &Path, relative: &str, marker: &str) -> ExcludeOutcome {
    let parts: Vec<&str> = relative.split('/').collect();
    if parts
        .iter()
        .any(|part| part.is_empty() || *part == "." || *part == ".." || part.contains('\\'))
        || marker.contains('\n')
        || !marker.starts_with('#')
    {
        return ExcludeOutcome::Refused {
            reason: format!("`{relative}` is not a plain relative directory"),
        };
    }
    exclude_verified(
        repo,
        StateDirPaths {
            query: format!("{relative}/"),
            pattern: format!("/{relative}/"),
        },
        marker,
    )
}

/// Keep a root-level file (`filename`, no slashes) out of `git status` via
/// `$GIT_COMMON_DIR/info/exclude`, verified with `git check-ignore` and never
/// touching tracked `.gitignore`.
pub(crate) fn ensure_file_excluded(repo: &Path, filename: &str, marker: &str) -> ExcludeOutcome {
    if filename.is_empty()
        || filename == "."
        || filename == ".."
        || filename.contains('/')
        || filename.contains('\\')
        || marker.contains('\n')
        || !marker.starts_with('#')
    {
        return ExcludeOutcome::Refused {
            reason: format!("`{filename}` is not a plain root-level file name"),
        };
    }
    exclude_verified(
        repo,
        StateDirPaths {
            query: filename.to_string(),
            pattern: format!("/{filename}"),
        },
        marker,
    )
}

/// Keep the files matching `pattern` out of `git status` the same way and
/// with the same verification as [`ensure_dir_excluded`], when the files are
/// not a whole directory. `query` is one repo-relative path the pattern must
/// make git ignore (`git check-ignore` is asked about it before and after the
/// write); `pattern` is the exclude-file line, anchored with a leading `/`.
pub(crate) fn ensure_glob_excluded(
    repo: &Path,
    query: &str,
    pattern: &str,
    marker: &str,
) -> ExcludeOutcome {
    let plain = |text: &str| {
        !text.is_empty()
            && !text.contains('\\')
            && !text.contains('\n')
            && !text.split('/').any(|part| part == "..")
    };
    if !plain(query)
        || !plain(pattern)
        || query.starts_with('/')
        || !pattern.starts_with('/')
        || marker.contains('\n')
        || !marker.starts_with('#')
    {
        return ExcludeOutcome::Refused {
            reason: format!(
                "`{pattern}` (checked against `{query}`) is not a plain relative pattern"
            ),
        };
    }
    exclude_verified(
        repo,
        StateDirPaths {
            query: query.to_string(),
            pattern: pattern.to_string(),
        },
        marker,
    )
}

fn exclude_verified(repo: &Path, paths: StateDirPaths, marker: &str) -> ExcludeOutcome {
    match ignore_source(repo, &paths.query) {
        Ok(Some(source)) => return ExcludeOutcome::AlreadyIgnored { source },
        Ok(None) => {}
        Err(reason) => {
            return ExcludeOutcome::Refused {
                reason: reason.into_message(),
            }
        }
    }
    let common = match resolve_git_common_dir(repo) {
        Ok(dir) => dir,
        Err(reason) => {
            return ExcludeOutcome::Refused {
                reason: reason.into_message(),
            }
        }
    };
    let exclude = common.join("info").join("exclude");
    if let Err(reason) = append_exclude(&exclude, &paths.pattern, marker) {
        return ExcludeOutcome::Refused { reason };
    }
    // Never report success on an unverified write: an exclude file git does
    // not read, or a pattern a later rule overrides, must not look the same as
    // a directory that is genuinely ignored now.
    match ignore_source(repo, &paths.query) {
        Ok(Some(_)) => ExcludeOutcome::Added {
            file: exclude.to_string_lossy().into_owned(),
            pattern: paths.pattern,
        },
        Ok(None) => ExcludeOutcome::Refused {
            reason: format!(
                "wrote `{}` to {} but git still does not ignore it",
                paths.pattern,
                exclude.display()
            ),
        },
        Err(reason) => ExcludeOutcome::Refused {
            reason: reason.into_message(),
        },
    }
}

/// Why the workspace registry was not written when the state directory is
/// not known to be hidden.
///
/// A `check-ignore` the spawn gate deferred did not learn anything about the
/// directory. Saying it "is not ignored" would record a conclusion the probe
/// never reached, and the next reader would treat an unexamined tree the same
/// as one git has already refused to hide.
fn registry_withheld_reason(exclude: &ExcludeOutcome) -> String {
    match exclude {
        ExcludeOutcome::Refused { reason } if is_deferred_under_load(reason) => format!(
            "the ignore check did not run ({reason}); not creating untracked state until it does"
        ),
        _ => "the DevMap state directory is not ignored; not creating untracked state in it".into(),
    }
}

/// Everything one repository's automatic initialization did or declined to do.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct InitReport {
    pub repo: String,
    /// Resolved DevMap state directory, wherever `devmap_extract::paths` puts
    /// it for this repository.
    pub state_dir: String,
    pub exclude: ExcludeOutcome,
    /// Path of the workspace registry this repository now hosts, when the
    /// open-tab set was synchronized into it.
    pub workspace_registry: Option<String>,
    /// Why the registry was not written, when it was not.
    ///
    /// A partial sync that omitted untrusted tabs still writes the registry,
    /// so this stays unset and those paths are [`Self::skipped_untrusted`].
    pub workspace_reason: Option<String>,
    /// Open tabs left out of the registry because trust refused them.
    ///
    /// Empty when nothing was skipped, including when the registry was not
    /// written at all. A refused host is not a skipped member: the file has
    /// to live in the host, so that failure is [`Self::workspace_reason`].
    pub skipped_untrusted: Vec<String>,
    /// Open tabs left out of a written registry because they could not be
    /// registered at all (gone from disk, no longer a repository), each as
    /// `path: reason`. Empty when nothing was skipped or nothing was written.
    pub skipped_unavailable: Vec<String>,
    /// `devmap` resolved to a binary. Initialization still runs its ignore
    /// hygiene without one — it costs nothing and the directory may already
    /// exist from another host — but it will not create state for a tool that
    /// is not installed.
    pub devmap_available: bool,
}

/// Probe one opened repository read-only (no exclude or state writes).
///
/// To authorize writing `$GIT_COMMON_DIR/info/exclude` and syncing the
/// workspace registry, preview via [`preview_initialize_plan`] and pass the
/// returned `plan_id` to [`initialize_with_plan`].
pub fn initialize(repo_path: &str, open_repos: &[String]) -> Result<InitReport, CommandError> {
    initialize_with_plan(repo_path, open_repos, None)
}

/// Initialize one opened repository, executing exclude and registry writes only
/// when a valid, unexpired `plan_id` matching `repo_path` is supplied and
/// atomically consumed.
///
/// When `plan_id` is `None`, this runs strictly read-only: it probes `devmap`
/// availability and ignore status without modifying `$GIT_COMMON_DIR/info/exclude`
/// or creating state directories.
pub fn initialize_with_plan(
    repo_path: &str,
    open_repos: &[String],
    plan_id: Option<&str>,
) -> Result<InitReport, CommandError> {
    initialize_with_plan_in(global_store(), repo_path, open_repos, plan_id)
}

/// Testable counterpart of [`initialize_with_plan`] accepting an explicit store.
pub(crate) fn initialize_with_plan_in(
    store: &MutationPlanStore,
    repo_path: &str,
    open_repos: &[String],
    plan_id: Option<&str>,
) -> Result<InitReport, CommandError> {
    let repo = validate_repo(repo_path)?;
    let canonical_repo = repo.to_string_lossy().into_owned();
    let state_dir = devmap_extract::paths::state_dir(&repo);
    let devmap_available = super::cli::resolve_binary().is_ok();

    let authorized = if let Some(token) = plan_id {
        let expected = MutationActionDescriptor::DevcouncilExclude {
            repo_path: canonical_repo.clone(),
        };
        store
            .consume(Some(token), &expected)
            .map_err(|err| err.into_command_error())?;
        true
    } else {
        false
    };

    let exclude = if authorized {
        ensure_state_dir_excluded(&repo)
    } else {
        probe_state_dir_excluded(&repo)
    };

    let mut workspace_registry = None;
    let mut workspace_reason = None;
    let mut skipped_untrusted = Vec::new();
    let mut skipped_unavailable = Vec::new();
    if !authorized {
        workspace_reason = match &exclude {
            ExcludeOutcome::PendingApproval { .. } => Some(
                "DevMap exclude setup requires confirmation before writing local exclude rules"
                    .into(),
            ),
            _ => None,
        };
    } else if open_repos.is_empty() {
        workspace_reason = Some("no open repositories to register".into());
    } else if !devmap_available && !state_dir.is_dir() {
        // Creating a state directory for a tool that is not installed would
        // put an empty `.devmap/` in a tree that has no use for one.
        workspace_reason =
            Some("devmap is not installed and this repository has no DevMap state yet".into());
    } else if !exclude.is_clean() {
        // Writing the registry now would create exactly the untracked
        // directory the exclude step failed to hide. A probe that did not
        // run is not the same fact as a directory git says is unignored.
        workspace_reason = Some(registry_withheld_reason(&exclude));
    } else {
        match crate::workspace_registry::sync_open_tabs(repo_path, open_repos) {
            Ok(snapshot) => {
                workspace_registry = Some(snapshot.registry_path);
                skipped_untrusted = snapshot.skipped_untrusted;
                skipped_unavailable = snapshot.skipped_unavailable;
            }
            Err(reason) => workspace_reason = Some(reason.into_message()),
        }
    }

    Ok(InitReport {
        repo: canonical_repo,
        state_dir: state_dir.to_string_lossy().into_owned(),
        exclude,
        workspace_registry,
        workspace_reason,
        skipped_untrusted,
        skipped_unavailable,
        devmap_available,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::procguard::LockedSpawn;

    fn git(repo: &Path, args: &[&str]) {
        let mut command = std::process::Command::new("git");
        crate::test_support::pin_git(&mut command);
        let out = command
            .args(args)
            .current_dir(repo)
            .output_locked()
            .expect("git");
        assert!(out.status.success(), "git {args:?}: {out:?}");
    }

    fn init_repo() -> tempfile::TempDir {
        let dir = tempfile::TempDir::new().expect("tempdir");
        git(dir.path(), &["init", "-b", "main"]);
        git(dir.path(), &["config", "user.email", "t@example.invalid"]);
        git(dir.path(), &["config", "user.name", "Test"]);
        std::fs::write(dir.path().join("a.txt"), "hi").expect("write");
        git(dir.path(), &["add", "-A"]);
        git(dir.path(), &["commit", "-m", "init"]);
        // Every git call this module makes runs through `git_captured`, which
        // requires trust — so an untrusted repository is never probed, let
        // alone written to.
        crate::test_support::trust_repo(dir.path());
        dir
    }

    /// `git status` must not gain an untracked entry because the index was
    /// built. This is the defect in its measurable form.
    #[test]
    fn an_indexed_repository_stays_clean_in_git_status() {
        let repo = init_repo();
        let outcome = ensure_state_dir_excluded(repo.path());
        assert!(
            matches!(outcome, ExcludeOutcome::Added { .. }),
            "{outcome:?}"
        );

        // Simulate what a build leaves behind.
        let state = devmap_extract::paths::state_dir(repo.path());
        std::fs::create_dir_all(state.join("codeintel")).expect("state dir");
        std::fs::write(state.join("codeintel").join("devmap.sqlite"), "x").expect("store");
        std::fs::write(state.join("repo_map.json"), "{}").expect("map");

        let status = std::process::Command::new("git")
            .args(["status", "--porcelain"])
            .current_dir(repo.path())
            .output_locked()
            .expect("git status");
        assert_eq!(
            String::from_utf8_lossy(&status.stdout).trim(),
            "",
            "the state directory must not appear in git status"
        );
    }

    #[test]
    fn a_second_initialization_adds_nothing() {
        let repo = init_repo();
        assert!(matches!(
            ensure_state_dir_excluded(repo.path()),
            ExcludeOutcome::Added { .. }
        ));
        let exclude = repo.path().join(".git/info/exclude");
        let after_first = std::fs::read_to_string(&exclude).expect("exclude");

        let second = ensure_state_dir_excluded(repo.path());
        assert!(
            matches!(second, ExcludeOutcome::AlreadyIgnored { .. }),
            "{second:?}"
        );
        assert_eq!(
            std::fs::read_to_string(&exclude).expect("exclude"),
            after_first,
            "a repeat run must not append a second copy"
        );
    }

    #[test]
    fn an_existing_gitignore_entry_is_not_duplicated_into_the_exclude_file() {
        let repo = init_repo();
        std::fs::write(repo.path().join(".gitignore"), ".devmap/\n").expect("gitignore");
        git(repo.path(), &["add", "-A"]);
        git(repo.path(), &["commit", "-m", "ignore"]);

        let outcome = ensure_state_dir_excluded(repo.path());
        match outcome {
            ExcludeOutcome::AlreadyIgnored { source } => {
                assert!(source.contains(".gitignore"), "{source}");
            }
            other => panic!("expected the project rule to be honoured, got {other:?}"),
        }
        assert!(
            !repo.path().join(".git/info/exclude").exists()
                || !std::fs::read_to_string(repo.path().join(".git/info/exclude"))
                    .unwrap_or_default()
                    .contains(EXCLUDE_MARKER),
            "nothing should have been written"
        );
    }

    /// A linked worktree has no `info/exclude` of its own: git reads the
    /// common directory's. Writing to the worktree's own git directory would
    /// silently do nothing, which is the failure this asserts against.
    #[test]
    fn a_linked_worktree_is_excluded_through_the_common_directory() {
        let repo = init_repo();
        // Its own temp root: the parent of a TempDir is the shared system temp
        // directory, where a fixed name collides with every other run.
        let host = tempfile::TempDir::new().expect("worktree host");
        let linked = host.path().join("linked-wt");
        git(
            repo.path(),
            &[
                "worktree",
                "add",
                "-b",
                "side",
                linked.to_str().expect("utf8 path"),
            ],
        );

        // Trust is per checkout; a linked worktree is its own.
        crate::test_support::trust_repo(&linked);

        let outcome = ensure_state_dir_excluded(&linked);
        match &outcome {
            ExcludeOutcome::Added { file, .. } => {
                // Canonicalized on both sides: on macOS a temp path resolves
                // through the `/var` → `/private/var` link, so a raw prefix
                // comparison would fail on a correct answer.
                let common = std::fs::canonicalize(repo.path().join(".git")).expect("common dir");
                let written = std::fs::canonicalize(file).expect("exclude file");
                assert!(
                    written.starts_with(&common),
                    "expected the common directory {}, got {}",
                    common.display(),
                    written.display()
                );
            }
            other => panic!("expected Added, got {other:?}"),
        }

        std::fs::create_dir_all(devmap_extract::paths::state_dir(&linked)).expect("state");
        let status = std::process::Command::new("git")
            .args(["status", "--porcelain"])
            .current_dir(&linked)
            .output_locked()
            .expect("git status");
        assert_eq!(String::from_utf8_lossy(&status.stdout).trim(), "");
        git(
            repo.path(),
            &[
                "worktree",
                "remove",
                "--force",
                linked.to_str().expect("utf8"),
            ],
        );
    }

    /// A `.devcouncil` tree that already exists is the state directory the CLI
    /// resolves, so it is the one that has to be ignored — not a hard-coded
    /// `.devmap` the tools would never write to.
    #[test]
    fn a_legacy_state_directory_is_the_one_excluded() {
        let repo = init_repo();
        std::fs::create_dir_all(repo.path().join(".devcouncil")).expect("legacy dir");
        let outcome = ensure_state_dir_excluded(repo.path());
        match outcome {
            ExcludeOutcome::Added { pattern, .. } => {
                assert_eq!(pattern, "/.devcouncil/");
            }
            other => panic!("expected the legacy directory to be excluded, got {other:?}"),
        }
        let status = std::process::Command::new("git")
            .args(["status", "--porcelain"])
            .current_dir(repo.path())
            .output_locked()
            .expect("git status");
        assert_eq!(String::from_utf8_lossy(&status.stdout).trim(), "");
    }

    /// The exclude pattern is anchored, so a `.devmap` directory nested
    /// somewhere in the tree is still the user's business, not ours.
    #[test]
    fn the_pattern_is_anchored_to_the_repository_root() {
        let repo = init_repo();
        let paths = state_dir_paths(repo.path()).expect("inside the work tree");
        assert_eq!(paths.pattern, "/.devmap/");
        assert_eq!(paths.query, ".devmap/");
        ensure_state_dir_excluded(repo.path());
        std::fs::create_dir_all(repo.path().join("vendor/.devmap")).expect("nested");
        std::fs::write(repo.path().join("vendor/.devmap/keep.txt"), "x").expect("write");
        let status = std::process::Command::new("git")
            .args(["status", "--porcelain"])
            .current_dir(repo.path())
            .output_locked()
            .expect("git status");
        assert!(
            String::from_utf8_lossy(&status.stdout).contains("vendor/"),
            "a nested directory of the same name must stay visible, got {:?}",
            String::from_utf8_lossy(&status.stdout)
        );
    }

    /// Honesty: a pattern already present but overridden by a later rule must
    /// not be re-appended and must not report success.
    #[test]
    fn an_overridden_pattern_is_refused_rather_than_duplicated() {
        let repo = init_repo();
        let exclude = repo.path().join(".git/info/exclude");
        std::fs::create_dir_all(exclude.parent().expect("parent")).expect("info");
        // The pattern is present, and a negation after it wins.
        std::fs::write(&exclude, "/.devmap/\n!/.devmap/\n").expect("exclude");
        let before = std::fs::read_to_string(&exclude).expect("read");

        let outcome = ensure_state_dir_excluded(repo.path());
        match outcome {
            ExcludeOutcome::Refused { reason } => {
                assert!(reason.contains("re-includes it"), "{reason}");
            }
            other => panic!("expected a refusal, got {other:?}"),
        }
        assert_eq!(std::fs::read_to_string(&exclude).expect("read"), before);
    }

    #[test]
    fn a_symlinked_exclude_file_is_refused() {
        #[cfg(unix)]
        {
            let repo = init_repo();
            let elsewhere = repo.path().join("target-of-link");
            std::fs::write(&elsewhere, "").expect("target");
            let exclude = repo.path().join(".git/info/exclude");
            std::fs::create_dir_all(exclude.parent().expect("parent")).expect("info");
            let _ = std::fs::remove_file(&exclude);
            std::os::unix::fs::symlink(&elsewhere, &exclude).expect("symlink");

            let outcome = ensure_state_dir_excluded(repo.path());
            match outcome {
                ExcludeOutcome::Refused { reason } => {
                    assert!(reason.contains("symbolic link"), "{reason}")
                }
                other => panic!("expected a refusal, got {other:?}"),
            }
            assert_eq!(
                std::fs::read_to_string(&elsewhere).expect("target"),
                "",
                "the link target must be untouched"
            );
        }
    }

    #[test]
    fn initialize_registers_the_open_tab_set() {
        let _stub = super::super::cli::bind_test_binary("devmap");
        let store = MutationPlanStore::new();
        let repo = init_repo();
        let other = init_repo();
        let repo_path = repo.path().to_string_lossy().into_owned();
        let other_path = other.path().to_string_lossy().into_owned();

        let plan = preview_initialize_plan_in(&store, &repo_path).expect("preview plan");
        assert!(plan.requires_mutation);
        assert_eq!(plan.targets.len(), 1);
        assert!(plan.targets[0].path.ends_with("info/exclude"));

        let report = initialize_with_plan_in(
            &store,
            &repo_path,
            &[repo_path.clone(), other_path.clone()],
            Some(&plan.plan_id),
        )
        .expect("initialize");
        assert!(report.exclude.is_clean(), "{:?}", report.exclude);
        let registry = report
            .workspace_registry
            .as_deref()
            .unwrap_or_else(|| panic!("registry not written: {:?}", report.workspace_reason));
        let written = std::fs::read_to_string(registry).expect("registry file");
        assert!(written.contains(other.path().file_name().unwrap().to_str().unwrap()));

        // And the registry it just created is itself ignored.
        let status = std::process::Command::new("git")
            .args(["status", "--porcelain"])
            .current_dir(repo.path())
            .output_locked()
            .expect("git status");
        assert_eq!(String::from_utf8_lossy(&status.stdout).trim(), "");
    }

    #[test]
    fn initialize_keeps_the_registry_when_one_open_tab_is_untrusted() {
        let _stub = super::super::cli::bind_test_binary("devmap");
        let store = MutationPlanStore::new();
        let repo = init_repo();
        let other = init_repo();
        let untrusted = tempfile::TempDir::new().expect("tempdir");
        git(untrusted.path(), &["init", "-b", "main"]);

        let repo_path = repo.path().to_string_lossy().into_owned();
        let other_path = other.path().to_string_lossy().into_owned();
        let untrusted_path = untrusted.path().to_string_lossy().into_owned();
        let plan = preview_initialize_plan_in(&store, &repo_path).expect("preview plan");
        let report = initialize_with_plan_in(
            &store,
            &repo_path,
            &[repo_path.clone(), other_path, untrusted_path.clone()],
            Some(&plan.plan_id),
        )
        .expect("initialize");

        assert!(
            report.workspace_registry.is_some(),
            "a skipped member must not erase the registry: {:?}",
            report.workspace_reason
        );
        assert!(report.workspace_reason.is_none());
        assert_eq!(report.skipped_untrusted, vec![untrusted_path]);
    }

    #[test]
    fn initialize_writes_no_state_when_the_directory_cannot_be_ignored() {
        // With no devmap binary the registry is withheld for that reason
        // first, and the refused ignore rule this test is about never speaks.
        let _stub = super::super::cli::bind_test_binary("devmap");
        let store = MutationPlanStore::new();
        let repo = init_repo();
        let exclude = repo.path().join(".git/info/exclude");
        std::fs::create_dir_all(exclude.parent().expect("parent")).expect("info");
        std::fs::write(&exclude, "/.devmap/\n!/.devmap/\n").expect("exclude");

        let repo_path = repo.path().to_string_lossy().into_owned();
        let plan = preview_initialize_plan_in(&store, &repo_path).expect("preview plan");
        let report = initialize_with_plan_in(
            &store,
            &repo_path,
            std::slice::from_ref(&repo_path),
            Some(&plan.plan_id),
        )
        .expect("initialize");
        assert!(matches!(report.exclude, ExcludeOutcome::Refused { .. }));
        assert!(report.workspace_registry.is_none());
        let reason = report.workspace_reason.expect("registry withheld");
        assert!(
            reason.contains("is not ignored"),
            "a rule git confirmed does not hide the directory must say so: {reason}"
        );
        assert!(!Path::new(&report.state_dir).exists(), "no state written");
    }

    #[test]
    fn initialize_without_plan_is_read_only_regardless_of_devmap_availability() {
        let repo = init_repo();
        let exclude_path = repo.path().join(".git/info/exclude");
        let before = std::fs::read_to_string(&exclude_path).unwrap_or_default();
        let repo_path = repo.path().to_string_lossy().into_owned();

        // Without devmap available
        let report_no_cli =
            initialize(&repo_path, std::slice::from_ref(&repo_path)).expect("read-only init");
        assert!(matches!(
            report_no_cli.exclude,
            ExcludeOutcome::PendingApproval { .. }
        ));
        assert!(report_no_cli.workspace_registry.is_none());
        assert_eq!(
            std::fs::read_to_string(&exclude_path).unwrap_or_default(),
            before,
            "info/exclude must not be modified without a plan_id"
        );
        assert!(!Path::new(&report_no_cli.state_dir).exists());

        // With devmap available
        let _stub = super::super::cli::bind_test_binary("devmap");
        let report_with_cli =
            initialize(&repo_path, std::slice::from_ref(&repo_path)).expect("read-only init");
        assert!(matches!(
            report_with_cli.exclude,
            ExcludeOutcome::PendingApproval { .. }
        ));
        assert!(report_with_cli.workspace_registry.is_none());
        assert_eq!(
            std::fs::read_to_string(&exclude_path).unwrap_or_default(),
            before,
            "info/exclude must not be modified without a plan_id even when devmap is available"
        );
        assert!(!Path::new(&report_with_cli.state_dir).exists());
    }

    #[test]
    fn initialize_with_plan_rejects_expired_mismatched_and_replayed_tokens() {
        let repo_a = init_repo();
        let repo_b = init_repo();
        let path_a = repo_a.path().to_string_lossy().into_owned();
        let path_b = repo_b.path().to_string_lossy().into_owned();
        let exclude_a = repo_a.path().join(".git/info/exclude");
        let exclude_b = repo_b.path().join(".git/info/exclude");
        let before_a = std::fs::read_to_string(&exclude_a).unwrap_or_default();
        let before_b = std::fs::read_to_string(&exclude_b).unwrap_or_default();

        // Expired token fails closed and writes nothing.
        let expiring = MutationPlanStore::with_config(std::time::Duration::from_millis(15), 8);
        let expired_plan = preview_initialize_plan_in(&expiring, &path_a).expect("plan");
        std::thread::sleep(std::time::Duration::from_millis(30));
        let err = initialize_with_plan_in(&expiring, &path_a, &[], Some(&expired_plan.plan_id))
            .expect_err("expired plan must fail");
        assert_eq!(
            err.kind(),
            crate::ipc_error::IpcErrorKind::MutationPlanInvalid
        );
        assert_eq!(
            std::fs::read_to_string(&exclude_a).unwrap_or_default(),
            before_a
        );

        // Mismatched repo_path fails closed and writes nothing.
        let store = MutationPlanStore::new();
        let plan_a = preview_initialize_plan_in(&store, &path_a).expect("plan a");
        let mismatch = initialize_with_plan_in(&store, &path_b, &[], Some(&plan_a.plan_id))
            .expect_err("mismatched repo must fail");
        assert_eq!(
            mismatch.kind(),
            crate::ipc_error::IpcErrorKind::MutationPlanInvalid
        );
        assert_eq!(
            std::fs::read_to_string(&exclude_b).unwrap_or_default(),
            before_b
        );

        // Valid consumption succeeds once, then replay fails closed without duplicating lines.
        let ok = initialize_with_plan_in(&store, &path_a, &[], Some(&plan_a.plan_id))
            .expect("valid plan succeeds");
        assert!(matches!(ok.exclude, ExcludeOutcome::Added { .. }));
        let after_first = std::fs::read_to_string(&exclude_a).expect("exclude written");

        let replay = initialize_with_plan_in(&store, &path_a, &[], Some(&plan_a.plan_id))
            .expect_err("replayed token must fail");
        assert_eq!(
            replay.kind(),
            crate::ipc_error::IpcErrorKind::MutationPlanInvalid
        );
        assert_eq!(
            std::fs::read_to_string(&exclude_a).expect("exclude unchanged"),
            after_first
        );
    }

    #[test]
    fn a_deferred_ignore_check_is_not_reported_as_an_unignored_directory() {
        let deferred = ExcludeOutcome::Refused {
            reason: "git check-ignore deferred under load after 2.008s: the git spawn rate \
                     limit admitted nothing sooner"
                .into(),
        };
        let reason = registry_withheld_reason(&deferred);
        assert!(
            reason.contains("did not run"),
            "an unrun check must say it did not run: {reason}"
        );
        assert!(
            reason.contains("deferred under load"),
            "the gate's own sentence must survive: {reason}"
        );
        assert!(
            !reason.contains("is not ignored"),
            "an unrun check must not be reported as a directory git found unignored: {reason}"
        );

        let confirmed = ExcludeOutcome::Refused {
            reason: "a later rule re-includes it".into(),
        };
        let confirmed_reason = registry_withheld_reason(&confirmed);
        assert!(
            confirmed_reason.contains("is not ignored"),
            "{confirmed_reason}"
        );
        assert!(!confirmed_reason.contains("deferred under load"));
    }
}
