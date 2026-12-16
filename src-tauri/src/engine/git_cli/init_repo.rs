//! Local repository initialization (`git init`), optional `.gitignore` creation,
//! and optional initial commit.

use super::{
    describe_repo, find_enclosing_git_root, git, git_global, is_git_repository, InitRepoResult,
};
use crate::ipc_error::CommandError;
use std::fs::OpenOptions;
use std::io::Write;
use std::path::{Path, PathBuf};

const GITIGNORE_GENERAL: &str = "\
# OS generated files
.DS_Store
Thumbs.db

# Editor directories and files
.vscode/
.idea/
*.swp
*.swo
*~

# Logs and environment
*.log
.env
.env.local
";

const GITIGNORE_NODE: &str = "\
# Dependencies
node_modules/

# Build output
dist/
build/
.next/
.svelte-kit/

# Logs and caches
*.log
.npm
.eslintcache
coverage/

# Environment
.env
.env.local
.DS_Store
";

const GITIGNORE_RUST: &str = "\
# Build artifacts
/target/
**/*.rs.bk
*.pdb

# Environment
.env
.DS_Store
";

const GITIGNORE_PYTHON: &str = "\
# Byte-compiled / optimized / DLL files
__pycache__/
*.py[cod]
*$py.class

# Virtual environments
.venv/
venv/
ENV/

# Testing and tooling
.pytest_cache/
.mypy_cache/
.ruff_cache/
dist/
build/
*.egg-info/

# Environment
.env
.DS_Store
";

const GITIGNORE_GO: &str = "\
# Binaries and test output
*.exe
*.exe~
*.dll
*.so
*.dylib
*.test
*.out
coverage.txt

# Workspace
go.work
go.work.sum

# Environment
.env
.DS_Store
";

const GITIGNORE_MACOS: &str = "\
# macOS metadata
.DS_Store
.AppleDouble
.LSOverride
._*
.Spotlight-V100
.Trashes
";

fn resolve_gitignore_template(
    template: Option<&str>,
) -> Result<Option<&'static str>, CommandError> {
    let Some(raw) = template.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(None);
    };
    match raw.to_ascii_lowercase().as_str() {
        "none" => Ok(None),
        "general" => Ok(Some(GITIGNORE_GENERAL)),
        "node" => Ok(Some(GITIGNORE_NODE)),
        "rust" => Ok(Some(GITIGNORE_RUST)),
        "python" => Ok(Some(GITIGNORE_PYTHON)),
        "go" => Ok(Some(GITIGNORE_GO)),
        "macos" => Ok(Some(GITIGNORE_MACOS)),
        other => Err(CommandError::plain(format!(
            "Unknown .gitignore template: {other}"
        ))),
    }
}

/// Validates that `target_path` is an existing, absolute, standalone directory
/// that is neither already a Git repository nor nested inside one.
pub(crate) fn validate_init_target(target_path: &str) -> Result<PathBuf, CommandError> {
    if target_path.is_empty()
        || target_path.contains('\0')
        || target_path.chars().any(|c| c.is_control())
    {
        return Err(CommandError::plain("Invalid repository path"));
    }
    let path = Path::new(target_path);
    if !path.is_absolute() {
        return Err(CommandError::plain("Repository path must be absolute"));
    }
    let canonical = path
        .canonicalize()
        .map_err(|e| CommandError::plain(format!("Cannot access path '{}': {}", target_path, e)))?;
    if !canonical.is_dir() {
        return Err(CommandError::plain(format!(
            "Not a directory: {}",
            canonical.display()
        )));
    }
    if is_git_repository(&canonical) {
        return Err(CommandError::plain(format!(
            "Directory is already a Git repository: {}",
            canonical.display()
        )));
    }
    if let Some(root) = find_enclosing_git_root(&canonical) {
        return Err(CommandError::plain(format!(
            "Cannot initialize inside existing Git repository: {} is inside {}",
            canonical.display(),
            root.display()
        )));
    }
    Ok(canonical)
}

/// Initializes a new local Git repository at `target_path`, optionally creating
/// a `.gitignore` file (without overwriting an existing one) and an initial
/// commit when Git user identity is configured.
pub fn init_repo(
    target_path: &str,
    default_branch: Option<&str>,
    gitignore_template: Option<&str>,
    initial_commit: bool,
) -> Result<InitRepoResult, CommandError> {
    let canonical = validate_init_target(target_path)?;
    let branch = match default_branch.map(str::trim).filter(|s| !s.is_empty()) {
        Some(name) => {
            crate::engine::git_writer::validate_ref_name(name)?;
            name.to_string()
        }
        None => "main".to_string(),
    };
    let template_body = resolve_gitignore_template(gitignore_template)?;

    let canonical_str = canonical.to_string_lossy().into_owned();
    let initial_branch_arg = format!("--initial-branch={branch}");
    git_global(&["-C", &canonical_str, "init", &initial_branch_arg])?;

    let mut gitignore_skipped_reason: Option<String> = None;
    let mut created_gitignore = false;
    if let Some(body) = template_body {
        let gitignore_path = canonical.join(".gitignore");
        match OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&gitignore_path)
        {
            Ok(mut file) => {
                file.write_all(body.as_bytes())
                    .map_err(|e| CommandError::plain(format!("Could not write .gitignore: {e}")))?;
                created_gitignore = true;
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                gitignore_skipped_reason =
                    Some("Existing .gitignore was preserved and not overwritten.".to_string());
            }
            Err(e) => {
                return Err(CommandError::plain(format!(
                    "Could not create .gitignore: {e}"
                )));
            }
        }
    }

    let mut initial_commit_skipped_reason: Option<String> = None;
    if initial_commit {
        match crate::engine::GitWriter::identity_fresh(&canonical) {
            Ok(identity) => {
                let missing: Vec<&str> = [
                    ("user.name", identity.name.is_none()),
                    ("user.email", identity.email.is_none()),
                ]
                .into_iter()
                .filter_map(|(key, absent)| absent.then_some(key))
                .collect();

                if !missing.is_empty() {
                    initial_commit_skipped_reason = Some(format!(
                        "Initial commit was skipped because Git {} {} not configured. The repository was initialized and opened.",
                        missing.join(" and "),
                        if missing.len() == 1 { "is" } else { "are" }
                    ));
                } else {
                    if created_gitignore {
                        if let Err(err) = git(&canonical, &["add", "--", ".gitignore"]) {
                            initial_commit_skipped_reason = Some(format!(
                                "Initial commit was skipped because staging .gitignore failed: {}",
                                err.message()
                            ));
                        }
                    }
                    if initial_commit_skipped_reason.is_none() {
                        if let Err(err) = git(
                            &canonical,
                            &["commit", "--allow-empty", "-m", "Initial commit"],
                        ) {
                            initial_commit_skipped_reason =
                                Some(format!("Initial commit was skipped: {}", err.message()));
                        }
                    }
                }
            }
            Err(err) => {
                initial_commit_skipped_reason = Some(format!(
                    "Initial commit was skipped because Git identity could not be read: {}",
                    err.message()
                ));
            }
        }
    }

    let repo = describe_repo(canonical)?;
    Ok(InitRepoResult {
        repo,
        initial_commit_skipped_reason,
        gitignore_skipped_reason,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::git_cli::{validate_repo_git_safe, validate_repo_path};
    use crate::ipc_error::{run_command, IpcErrorKind};

    #[test]
    fn rejects_empty_relative_nonexistent_and_file_paths() {
        let err = init_repo("", None, None, false).expect_err("empty path");
        assert!(err.message().contains("Invalid repository path"));

        let err = init_repo("relative/path", None, None, false).expect_err("relative path");
        assert!(err.message().contains("must be absolute"));

        let dir = tempfile::tempdir().expect("tempdir");
        let missing = dir.path().join("does-not-exist");
        let err = init_repo(missing.to_str().unwrap(), None, None, false).expect_err("missing");
        assert!(err.message().contains("Cannot access path"));

        let file = dir.path().join("plain.txt");
        std::fs::write(&file, "hi").expect("write");
        let err = init_repo(file.to_str().unwrap(), None, None, false).expect_err("file");
        assert!(err.message().contains("Not a directory"));
    }

    #[test]
    fn rejects_already_initialized_and_nested_directories_without_modifying_disk() {
        let dir = tempfile::tempdir().expect("tempdir");
        let root = dir.path().join("repo");
        std::fs::create_dir(&root).expect("mkdir");
        let initialized = init_repo(root.to_str().unwrap(), Some("main"), None, false)
            .expect("first init succeeds");
        assert_eq!(initialized.repo.name, "repo");

        // Re-initializing the same directory fails without writing .gitignore
        let err = init_repo(root.to_str().unwrap(), Some("main"), Some("node"), false)
            .expect_err("already initialized");
        assert!(err.message().contains("already a Git repository"));
        assert!(!root.join(".gitignore").exists());

        // Nested directory inside the initialized repo fails without creating nested .git
        let nested = root.join("packages").join("app");
        std::fs::create_dir_all(&nested).expect("mkdir nested");
        let err = init_repo(nested.to_str().unwrap(), Some("main"), Some("rust"), false)
            .expect_err("nested");
        assert!(err.message().contains("inside existing Git repository"));
        assert!(!nested.join(".git").exists());
        assert!(!nested.join(".gitignore").exists());
    }

    #[test]
    fn initializes_with_custom_branch_and_gitignore_without_overwriting_existing() {
        let dir = tempfile::tempdir().expect("tempdir");
        let target = dir.path().join("my-project");
        std::fs::create_dir(&target).expect("mkdir");

        let res = init_repo(
            target.to_str().unwrap(),
            Some("develop"),
            Some("rust"),
            false,
        )
        .expect("init with branch and gitignore");
        assert!(!res.repo.is_bare);
        assert!(res.gitignore_skipped_reason.is_none());
        assert!(target.join(".git").is_dir());
        let head = std::fs::read_to_string(target.join(".git/HEAD")).expect("HEAD");
        assert_eq!(head.trim(), "ref: refs/heads/develop");
        let ignore = std::fs::read_to_string(target.join(".gitignore")).expect(".gitignore");
        assert!(ignore.contains("/target/"));

        // Existing .gitignore must never be overwritten
        let target2 = dir.path().join("existing-ignore");
        std::fs::create_dir(&target2).expect("mkdir");
        std::fs::write(target2.join(".gitignore"), "# custom rules\nsecret.key\n").expect("write");
        let res2 = init_repo(target2.to_str().unwrap(), Some("main"), Some("node"), false)
            .expect("init preserves existing .gitignore");
        assert!(res2.gitignore_skipped_reason.is_some());
        let preserved = std::fs::read_to_string(target2.join(".gitignore")).expect(".gitignore");
        assert_eq!(preserved, "# custom rules\nsecret.key\n");
    }

    #[test]
    fn rejects_invalid_branch_and_unknown_template_before_modifying_disk() {
        let dir = tempfile::tempdir().expect("tempdir");
        let target = dir.path().join("bad-args");
        std::fs::create_dir(&target).expect("mkdir");

        let err = init_repo(
            target.to_str().unwrap(),
            Some("--upload-pack=bad"),
            None,
            false,
        )
        .expect_err("flag-like branch");
        assert!(!err.message().is_empty());
        assert!(!target.join(".git").exists());

        let err = init_repo(
            target.to_str().unwrap(),
            Some("main"),
            Some("unknown_tpl"),
            false,
        )
        .expect_err("unknown template");
        assert!(err.message().contains("Unknown .gitignore template"));
        assert!(!target.join(".git").exists());
    }

    #[test]
    fn resolver_distinguishes_standalone_folder_from_nested_worktree_folder() {
        let dir = tempfile::tempdir().expect("tempdir");
        let standalone = dir.path().join("standalone");
        std::fs::create_dir(&standalone).expect("mkdir standalone");

        let err = run_command(|| validate_repo_git_safe(standalone.to_str().unwrap()))
            .expect_err("standalone is not a git repo");
        assert_eq!(err.kind, IpcErrorKind::NotAGitRepository);
        assert!(err.message.starts_with("Not a Git repository:"));
        assert!(err
            .detail
            .as_ref()
            .and_then(|d| d.get("path"))
            .and_then(|v| v.as_str())
            .is_some());

        let repo_root = dir.path().join("outer");
        std::fs::create_dir(&repo_root).expect("mkdir outer");
        init_repo(repo_root.to_str().unwrap(), Some("main"), None, false).expect("init outer");
        let nested = repo_root.join("subdir");
        std::fs::create_dir(&nested).expect("mkdir subdir");

        let nested_err = run_command(|| validate_repo_git_safe(nested.to_str().unwrap()))
            .expect_err("nested is not a git repo root");
        assert_eq!(nested_err.kind, IpcErrorKind::Unclassified);
        assert!(nested_err.message.contains("is inside Git repository"));

        let str_err = validate_repo_path(nested.to_str().unwrap()).expect_err("nested string err");
        assert!(str_err.contains("is inside Git repository"));
    }
}
