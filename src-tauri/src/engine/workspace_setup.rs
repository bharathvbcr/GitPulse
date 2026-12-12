//! Preflight inspection for the unified workspace setup flow (Open, Initialize, Clone).
//!
//! Computes the exact resolved path (sharing [`resolve_clone_destination`] and
//! [`repo_name_from_url`] with [`GitWriter::clone_repo_with`]), checks for
//! directory/file/repository collisions, and reads current repository and
//! trusted-folder coverage without executing Git or mutating the filesystem.

use crate::engine::git_cli::repo_name_from_url;
use crate::engine::git_writer::{resolve_clone_destination, validate_clone_url};
use crate::ipc_error::CommandError;
use crate::repository_trust::{self, folder::FolderPreview, TrustPreview, TrustScope};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum WorkspaceSetupMode {
    Open,
    Init,
    Clone,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WorkspaceRepoStatus {
    GitRepo,
    NonGitDir,
    NotFound,
    FileConflict,
    NonEmptyDir,
    ExistingGitRepo,
    Invalid,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WorkspaceTrustState {
    TrustedRepo,
    TrustedFolder,
    Inert,
    Untrusted,
    AlwaysAsk,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct WorkspaceTrustStatus {
    pub state: WorkspaceTrustState,
    pub covered_by_folder: Option<String>,
    pub can_trust_parent_folder: bool,
    pub parent_folder: Option<FolderPreview>,
    pub repo_trust: Option<TrustPreview>,
    pub requires_confirmation: bool,
    pub summary: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct WorkspaceTargetInspection {
    pub mode: WorkspaceSetupMode,
    pub default_parent_dir: Option<String>,
    pub resolved_path: Option<String>,
    pub repo_status: WorkspaceRepoStatus,
    pub collision: Option<String>,
    pub error: Option<String>,
    pub trust: WorkspaceTrustStatus,
}

/// Picks a sensible default parent folder for cloning: the first existing
/// common workspace folder under `$HOME`, or `$HOME` itself.
pub fn default_parent_dir() -> Option<String> {
    let home = std::env::var_os("HOME")
        .filter(|v| !v.is_empty())
        .or_else(|| std::env::var_os("USERPROFILE").filter(|v| !v.is_empty()))
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())?;
    let home = crate::engine::process::canonicalize_plain(&home).unwrap_or(home);
    for candidate in ["Projects", "Developer", "code", "Code", "repos", "src"] {
        let dir = home.join(candidate);
        if dir.is_dir() {
            return Some(dir.to_string_lossy().into_owned());
        }
    }
    Some(home.to_string_lossy().into_owned())
}

fn looks_like_git_repo(path: &Path) -> bool {
    if path.join(".git").exists() {
        return true;
    }
    // Bare repository heuristic: HEAD + objects/ + refs/
    path.join("HEAD").is_file() && path.join("objects").is_dir() && path.join("refs").is_dir()
}

fn untrusted_default() -> WorkspaceTrustStatus {
    WorkspaceTrustStatus {
        state: WorkspaceTrustState::Untrusted,
        covered_by_folder: None,
        can_trust_parent_folder: false,
        parent_folder: None,
        repo_trust: None,
        requires_confirmation: true,
        summary: "Will prompt once for native trust confirmation".into(),
    }
}

fn inspect_parent_folder_offer(target: &Path) -> Option<FolderPreview> {
    let parent = if target.is_dir() && !looks_like_git_repo(target) {
        // When `target` is the clone parent folder (before URL is entered),
        // inspect `target` itself; otherwise inspect its parent.
        target.parent().unwrap_or(target)
    } else {
        target.parent()?
    };
    let parent_str = parent.to_str()?;
    repository_trust::folder::inspect(parent_str).ok()
}

fn inspect_trust_for_path(
    resolved: Option<&Path>,
    fallback_dir: Option<&Path>,
    is_existing_git_repo: bool,
) -> WorkspaceTrustStatus {
    if is_existing_git_repo {
        if let Some(path) = resolved {
            if let Some(path_str) = path.to_str() {
                if let Ok(preview) = repository_trust::inspect(path_str) {
                    let parent_folder = if preview.always_ask {
                        None
                    } else {
                        path.parent()
                            .and_then(Path::to_str)
                            .and_then(|p| repository_trust::folder::inspect(p).ok())
                    };
                    let can_trust_parent_folder = parent_folder
                        .as_ref()
                        .is_some_and(|f| f.refused.is_none() && !f.trusted);
                    let covered_by_folder = if preview.scope == TrustScope::Folder {
                        repository_trust::folder::covering_path(path)
                            .ok()
                            .flatten()
                            .map(|p| p.to_string_lossy().into_owned())
                    } else {
                        None
                    };
                    let (state, requires_confirmation, summary) = if preview.always_ask {
                        (
                            WorkspaceTrustState::AlwaysAsk,
                            true,
                            "Revoked previously — will prompt for native trust confirmation".into(),
                        )
                    } else {
                        match preview.scope {
                            TrustScope::Repository | TrustScope::Checkout => (
                                WorkspaceTrustState::TrustedRepo,
                                false,
                                "Already trusted".into(),
                            ),
                            TrustScope::Folder => (
                                WorkspaceTrustState::TrustedFolder,
                                false,
                                covered_by_folder
                                    .as_deref()
                                    .map(|f| format!("Covered by trusted folder {f}"))
                                    .unwrap_or_else(|| "Covered by trusted folder".into()),
                            ),
                            TrustScope::Inert => (
                                WorkspaceTrustState::Inert,
                                true,
                                "Git reads allowed automatically; prompt once for terminals and agents"
                                    .into(),
                            ),
                            TrustScope::None => (
                                WorkspaceTrustState::Untrusted,
                                true,
                                "Will prompt once for native trust confirmation".into(),
                            ),
                        }
                    };
                    return WorkspaceTrustStatus {
                        state,
                        covered_by_folder,
                        can_trust_parent_folder,
                        parent_folder,
                        repo_trust: Some(preview),
                        requires_confirmation,
                        summary,
                    };
                }
            }
        }
    }

    let check_path = resolved.or(fallback_dir);
    let Some(target) = check_path else {
        return untrusted_default();
    };

    let covered = repository_trust::folder::covering_path(target)
        .ok()
        .flatten();
    if let Some(folder) = covered {
        let folder_str = folder.to_string_lossy().into_owned();
        return WorkspaceTrustStatus {
            state: WorkspaceTrustState::TrustedFolder,
            covered_by_folder: Some(folder_str.clone()),
            can_trust_parent_folder: false,
            parent_folder: None,
            repo_trust: None,
            requires_confirmation: false,
            summary: format!("Covered by trusted folder {folder_str}"),
        };
    }

    let parent_folder = if resolved.is_some() {
        inspect_parent_folder_offer(target)
    } else {
        target
            .to_str()
            .and_then(|p| repository_trust::folder::inspect(p).ok())
    };
    let can_trust_parent_folder = parent_folder
        .as_ref()
        .is_some_and(|f| f.refused.is_none() && !f.trusted);
    WorkspaceTrustStatus {
        state: WorkspaceTrustState::Untrusted,
        covered_by_folder: None,
        can_trust_parent_folder,
        parent_folder,
        repo_trust: None,
        requires_confirmation: true,
        summary: "Will prompt once for native trust confirmation".into(),
    }
}

/// Preflight inspection for Open local, Initialize new, and Clone remote.
pub fn inspect_workspace_target(
    mode: WorkspaceSetupMode,
    path: Option<&str>,
    url: Option<&str>,
) -> Result<WorkspaceTargetInspection, CommandError> {
    let default_parent = default_parent_dir();
    let raw_path = path.map(str::trim).filter(|s| !s.is_empty());
    let raw_url = url.map(str::trim).filter(|s| !s.is_empty());

    match mode {
        WorkspaceSetupMode::Open => inspect_open(raw_path, default_parent),
        WorkspaceSetupMode::Init => inspect_init(raw_path, default_parent),
        WorkspaceSetupMode::Clone => inspect_clone(raw_path, raw_url, default_parent),
    }
}

fn inspect_open(
    raw_path: Option<&str>,
    default_parent: Option<String>,
) -> Result<WorkspaceTargetInspection, CommandError> {
    let Some(raw) = raw_path else {
        return Ok(WorkspaceTargetInspection {
            mode: WorkspaceSetupMode::Open,
            default_parent_dir: default_parent,
            resolved_path: None,
            repo_status: WorkspaceRepoStatus::NotFound,
            collision: None,
            error: None,
            trust: untrusted_default(),
        });
    };
    if raw.contains('\0') {
        return Ok(WorkspaceTargetInspection {
            mode: WorkspaceSetupMode::Open,
            default_parent_dir: default_parent,
            resolved_path: None,
            repo_status: WorkspaceRepoStatus::Invalid,
            collision: None,
            error: Some("Path contains an invalid null byte".into()),
            trust: untrusted_default(),
        });
    }
    let path = Path::new(raw);
    if !path.is_absolute() {
        return Ok(WorkspaceTargetInspection {
            mode: WorkspaceSetupMode::Open,
            default_parent_dir: default_parent,
            resolved_path: None,
            repo_status: WorkspaceRepoStatus::Invalid,
            collision: None,
            error: Some("Repository path must be an absolute path".into()),
            trust: untrusted_default(),
        });
    }
    if !path.exists() {
        return Ok(WorkspaceTargetInspection {
            mode: WorkspaceSetupMode::Open,
            default_parent_dir: default_parent,
            resolved_path: Some(raw.to_string()),
            repo_status: WorkspaceRepoStatus::NotFound,
            collision: None,
            error: Some("Folder does not exist".into()),
            trust: inspect_trust_for_path(Some(path), None, false),
        });
    }
    if !path.is_dir() {
        return Ok(WorkspaceTargetInspection {
            mode: WorkspaceSetupMode::Open,
            default_parent_dir: default_parent,
            resolved_path: Some(raw.to_string()),
            repo_status: WorkspaceRepoStatus::FileConflict,
            collision: Some("Selected path is a file, not a folder".into()),
            error: None,
            trust: inspect_trust_for_path(Some(path), None, false),
        });
    }
    let canonical =
        crate::engine::process::canonicalize_plain(path).unwrap_or_else(|_| path.to_path_buf());
    let resolved_str = canonical.to_string_lossy().into_owned();
    if looks_like_git_repo(&canonical) {
        let trust = inspect_trust_for_path(Some(&canonical), None, true);
        Ok(WorkspaceTargetInspection {
            mode: WorkspaceSetupMode::Open,
            default_parent_dir: default_parent,
            resolved_path: Some(resolved_str),
            repo_status: WorkspaceRepoStatus::GitRepo,
            collision: None,
            error: None,
            trust,
        })
    } else {
        let trust = inspect_trust_for_path(Some(&canonical), None, false);
        Ok(WorkspaceTargetInspection {
            mode: WorkspaceSetupMode::Open,
            default_parent_dir: default_parent,
            resolved_path: Some(resolved_str),
            repo_status: WorkspaceRepoStatus::NonGitDir,
            collision: None,
            error: None,
            trust,
        })
    }
}

fn inspect_init(
    raw_path: Option<&str>,
    default_parent: Option<String>,
) -> Result<WorkspaceTargetInspection, CommandError> {
    let Some(raw) = raw_path else {
        return Ok(WorkspaceTargetInspection {
            mode: WorkspaceSetupMode::Init,
            default_parent_dir: default_parent,
            resolved_path: None,
            repo_status: WorkspaceRepoStatus::NotFound,
            collision: None,
            error: None,
            trust: untrusted_default(),
        });
    };
    let dest = match resolve_clone_destination(Path::new(raw)) {
        Ok(dest) => dest,
        Err(err) => {
            return Ok(WorkspaceTargetInspection {
                mode: WorkspaceSetupMode::Init,
                default_parent_dir: default_parent,
                resolved_path: None,
                repo_status: WorkspaceRepoStatus::Invalid,
                collision: None,
                error: Some(err.message().to_string()),
                trust: untrusted_default(),
            });
        }
    };
    let resolved_str = dest.to_string_lossy().into_owned();
    if looks_like_git_repo(&dest) {
        let trust = inspect_trust_for_path(Some(&dest), None, true);
        return Ok(WorkspaceTargetInspection {
            mode: WorkspaceSetupMode::Init,
            default_parent_dir: default_parent,
            resolved_path: Some(resolved_str),
            repo_status: WorkspaceRepoStatus::ExistingGitRepo,
            collision: Some("Directory is already a Git repository".into()),
            error: None,
            trust,
        });
    }
    if dest.exists() && !dest.is_dir() {
        let trust = inspect_trust_for_path(Some(&dest), None, false);
        return Ok(WorkspaceTargetInspection {
            mode: WorkspaceSetupMode::Init,
            default_parent_dir: default_parent,
            resolved_path: Some(resolved_str),
            repo_status: WorkspaceRepoStatus::FileConflict,
            collision: Some("A file already exists at this path".into()),
            error: None,
            trust,
        });
    }
    let status = if dest.is_dir() {
        WorkspaceRepoStatus::NonGitDir
    } else {
        WorkspaceRepoStatus::NotFound
    };
    let trust = inspect_trust_for_path(Some(&dest), None, false);
    Ok(WorkspaceTargetInspection {
        mode: WorkspaceSetupMode::Init,
        default_parent_dir: default_parent,
        resolved_path: Some(resolved_str),
        repo_status: status,
        collision: None,
        error: None,
        trust,
    })
}

fn inspect_clone(
    raw_path: Option<&str>,
    raw_url: Option<&str>,
    default_parent: Option<String>,
) -> Result<WorkspaceTargetInspection, CommandError> {
    let target_str = raw_path.or(default_parent.as_deref());
    let Some(target) = target_str else {
        return Ok(WorkspaceTargetInspection {
            mode: WorkspaceSetupMode::Clone,
            default_parent_dir: default_parent,
            resolved_path: None,
            repo_status: WorkspaceRepoStatus::NotFound,
            collision: None,
            error: None,
            trust: untrusted_default(),
        });
    };

    if let Some(url) = raw_url {
        if let Err(err) = validate_clone_url(url) {
            let fallback = Path::new(target);
            let trust = inspect_trust_for_path(None, Some(fallback), false);
            return Ok(WorkspaceTargetInspection {
                mode: WorkspaceSetupMode::Clone,
                default_parent_dir: default_parent,
                resolved_path: None,
                repo_status: WorkspaceRepoStatus::Invalid,
                collision: None,
                error: Some(err.message().to_string()),
                trust,
            });
        }
    }

    let dest = match resolve_clone_destination(Path::new(target)) {
        Ok(dest) => dest,
        Err(err) => {
            return Ok(WorkspaceTargetInspection {
                mode: WorkspaceSetupMode::Clone,
                default_parent_dir: default_parent,
                resolved_path: None,
                repo_status: WorkspaceRepoStatus::Invalid,
                collision: None,
                error: Some(err.message().to_string()),
                trust: untrusted_default(),
            });
        }
    };

    if dest.join(".git").exists() {
        let trust = inspect_trust_for_path(Some(&dest), None, true);
        return Ok(WorkspaceTargetInspection {
            mode: WorkspaceSetupMode::Clone,
            default_parent_dir: default_parent,
            resolved_path: Some(dest.to_string_lossy().into_owned()),
            repo_status: WorkspaceRepoStatus::ExistingGitRepo,
            collision: Some("Destination folder is already a Git repository".into()),
            error: None,
            trust,
        });
    }

    let is_parent_dir = dest.is_dir();
    let Some(url) = raw_url else {
        // URL not entered yet: preview trust of the chosen parent folder.
        let trust = inspect_trust_for_path(None, Some(&dest), false);
        return Ok(WorkspaceTargetInspection {
            mode: WorkspaceSetupMode::Clone,
            default_parent_dir: default_parent,
            resolved_path: if is_parent_dir {
                None
            } else {
                Some(dest.to_string_lossy().into_owned())
            },
            repo_status: WorkspaceRepoStatus::NotFound,
            collision: None,
            error: None,
            trust,
        });
    };

    let clone_path = if is_parent_dir {
        match resolve_clone_destination(&dest.join(repo_name_from_url(url))) {
            Ok(p) => p,
            Err(err) => {
                let trust = inspect_trust_for_path(None, Some(&dest), false);
                return Ok(WorkspaceTargetInspection {
                    mode: WorkspaceSetupMode::Clone,
                    default_parent_dir: default_parent,
                    resolved_path: None,
                    repo_status: WorkspaceRepoStatus::Invalid,
                    collision: None,
                    error: Some(err.message().to_string()),
                    trust,
                });
            }
        }
    } else {
        dest
    };

    let resolved_str = clone_path.to_string_lossy().into_owned();
    if clone_path.join(".git").exists() {
        let trust = inspect_trust_for_path(Some(&clone_path), None, true);
        return Ok(WorkspaceTargetInspection {
            mode: WorkspaceSetupMode::Clone,
            default_parent_dir: default_parent,
            resolved_path: Some(resolved_str.clone()),
            repo_status: WorkspaceRepoStatus::ExistingGitRepo,
            collision: Some(format!("Already cloned at {resolved_str}")),
            error: None,
            trust,
        });
    }
    if clone_path.exists() {
        let trust = inspect_trust_for_path(Some(&clone_path), None, false);
        if !clone_path.is_dir() {
            return Ok(WorkspaceTargetInspection {
                mode: WorkspaceSetupMode::Clone,
                default_parent_dir: default_parent,
                resolved_path: Some(resolved_str.clone()),
                repo_status: WorkspaceRepoStatus::FileConflict,
                collision: Some(format!("A file already exists at {resolved_str}")),
                error: None,
                trust,
            });
        }
        return Ok(WorkspaceTargetInspection {
            mode: WorkspaceSetupMode::Clone,
            default_parent_dir: default_parent,
            resolved_path: Some(resolved_str.clone()),
            repo_status: WorkspaceRepoStatus::NonEmptyDir,
            collision: Some(format!("Directory already exists at {resolved_str}")),
            error: None,
            trust,
        });
    }

    let trust = inspect_trust_for_path(Some(&clone_path), None, false);
    Ok(WorkspaceTargetInspection {
        mode: WorkspaceSetupMode::Clone,
        default_parent_dir: default_parent,
        resolved_path: Some(resolved_str),
        repo_status: WorkspaceRepoStatus::NotFound,
        collision: None,
        error: None,
        trust,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::git_writer::GitWriter;

    #[test]
    fn open_detects_non_git_folder_and_git_repo() {
        let temp = tempfile::tempdir().expect("tempdir");
        let non_git = inspect_workspace_target(
            WorkspaceSetupMode::Open,
            Some(temp.path().to_str().unwrap()),
            None,
        )
        .expect("inspect non-git");
        assert_eq!(non_git.repo_status, WorkspaceRepoStatus::NonGitDir);
        assert!(non_git.error.is_none());

        let initialized =
            GitWriter::init_repo(temp.path().to_str().unwrap(), Some("trunk")).expect("init_repo");
        assert!(Path::new(&initialized).join(".git").exists());

        let git_repo = inspect_workspace_target(WorkspaceSetupMode::Open, Some(&initialized), None)
            .expect("inspect git repo");
        assert_eq!(git_repo.repo_status, WorkspaceRepoStatus::GitRepo);
        assert!(git_repo.collision.is_none());
    }

    #[test]
    fn clone_previews_resolved_path_and_flags_collisions() {
        let temp = tempfile::tempdir().expect("tempdir");
        let parent = temp.path().to_str().unwrap();

        let ready = inspect_workspace_target(
            WorkspaceSetupMode::Clone,
            Some(parent),
            Some("https://github.com/waylode/starter-kit.git"),
        )
        .expect("inspect ready clone");
        assert_eq!(ready.repo_status, WorkspaceRepoStatus::NotFound);
        assert!(ready.collision.is_none());
        let resolved = ready.resolved_path.expect("resolved path");
        assert!(resolved.ends_with("starter-kit"));

        // Create a colliding directory at the resolved path.
        std::fs::create_dir(&resolved).expect("create colliding dir");
        let collision = inspect_workspace_target(
            WorkspaceSetupMode::Clone,
            Some(parent),
            Some("https://github.com/waylode/starter-kit.git"),
        )
        .expect("inspect collision");
        assert_eq!(collision.repo_status, WorkspaceRepoStatus::NonEmptyDir);
        assert!(collision.collision.is_some());
    }

    #[test]
    fn init_rejects_existing_git_repo_and_invalid_branch() {
        let temp = tempfile::tempdir().expect("tempdir");
        let dir_str = temp.path().to_str().unwrap();

        let err = GitWriter::init_repo(dir_str, Some("-bad")).expect_err("leading dash rejected");
        assert!(err.message().contains("'-'"));

        GitWriter::init_repo(dir_str, Some("main")).expect("first init succeeds");
        let second = GitWriter::init_repo(dir_str, None).expect_err("second init rejected");
        assert!(second.message().contains("already a Git repository"));
    }
}
