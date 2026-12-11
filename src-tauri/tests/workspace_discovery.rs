use std::fs;
use std::path::Path;
use tempfile::TempDir;
use waylode_lib::workspace::discovery::{
    discover_local_repos_with_limits, ScanLimits, MAX_DISCOVERED_REPOS, MAX_SCAN_DEPTH,
    MAX_VISITED_ENTRIES,
};

fn make_git_dir_repo(path: &Path) {
    fs::create_dir_all(path.join(".git")).expect("create .git dir");
}

fn make_gitfile_repo(path: &Path, target_gitdir: &Path) {
    fs::create_dir_all(path).expect("create repo dir");
    fs::write(
        path.join(".git"),
        format!("gitdir: {}\n", target_gitdir.display()),
    )
    .expect("write .git gitfile");
}

#[test]
fn discovers_git_dir_and_gitfile_within_depth_limit() {
    let tmp = TempDir::new().expect("tempdir");
    let root = tmp.path();

    make_git_dir_repo(&root.join("repo-a"));

    let external_gitdir = root.join(".hidden-gitdir");
    fs::create_dir_all(&external_gitdir).expect("create hidden gitdir");
    make_gitfile_repo(&root.join("org").join("repo-b"), &external_gitdir);

    make_git_dir_repo(&root.join("org").join("team").join("repo-c"));
    // Depth 4 exceeds MAX_SCAN_DEPTH (3)
    make_git_dir_repo(&root.join("org").join("team").join("deep").join("repo-d"));

    let res = discover_local_repos_with_limits(Some(root), false, None, ScanLimits::default())
        .expect("discovery should succeed");
    let names: Vec<&str> = res.repositories.iter().map(|r| r.name.as_str()).collect();
    assert_eq!(names, vec!["repo-a", "repo-b", "repo-c"]);
    assert!(res.depth_truncated);
    assert!(res.truncated);
}

#[test]
fn skips_excluded_and_hidden_directories() {
    let tmp = TempDir::new().expect("tempdir");
    let root = tmp.path();

    make_git_dir_repo(&root.join("good-repo"));
    make_git_dir_repo(&root.join("node_modules").join("dep-repo"));
    make_git_dir_repo(&root.join("target").join("build-repo"));
    make_git_dir_repo(&root.join(".venv").join("venv-repo"));
    make_git_dir_repo(&root.join(".hidden-dir").join("secret-repo"));

    let res = discover_local_repos_with_limits(Some(root), false, None, ScanLimits::default())
        .expect("discovery should succeed");
    let names: Vec<&str> = res.repositories.iter().map(|r| r.name.as_str()).collect();
    assert_eq!(names, vec!["good-repo"]);
}

#[test]
fn enforces_repo_cap_and_entry_cap() {
    let tmp = TempDir::new().expect("tempdir");
    let root = tmp.path();
    for i in 0..6 {
        make_git_dir_repo(&root.join(format!("repo-{i:02}")));
    }

    let repo_capped = discover_local_repos_with_limits(
        Some(root),
        false,
        None,
        ScanLimits {
            max_depth: MAX_SCAN_DEPTH,
            max_repos: 3,
            max_entries: MAX_VISITED_ENTRIES,
        },
    )
    .expect("repo cap scan");
    assert_eq!(repo_capped.repositories.len(), 3);
    assert!(repo_capped.repo_limit_reached);
    assert!(repo_capped.truncated);

    let entry_capped = discover_local_repos_with_limits(
        Some(root),
        false,
        None,
        ScanLimits {
            max_depth: MAX_SCAN_DEPTH,
            max_repos: MAX_DISCOVERED_REPOS,
            max_entries: 2,
        },
    )
    .expect("entry cap scan");
    assert!(entry_capped.entry_limit_reached);
    assert!(entry_capped.truncated);
    assert!(entry_capped.visited_entries <= 2);
}

#[cfg(unix)]
#[test]
fn handles_symlink_loops_without_hanging() {
    use std::os::unix::fs::symlink;

    let tmp = TempDir::new().expect("tempdir");
    let root = tmp.path();
    let dir_a = root.join("a");
    fs::create_dir_all(&dir_a).expect("create a");
    make_git_dir_repo(&dir_a.join("real-repo"));
    symlink(&dir_a, dir_a.join("loop-back")).expect("create symlink loop");
    symlink(root, dir_a.join("loop-root")).expect("create root symlink loop");

    let res = discover_local_repos_with_limits(Some(root), false, None, ScanLimits::default())
        .expect("symlink loop scan");
    let names: Vec<&str> = res.repositories.iter().map(|r| r.name.as_str()).collect();
    assert_eq!(names, vec!["real-repo"]);
}

#[test]
fn standard_roots_exclude_tcc_paths_and_require_opt_in() {
    let tmp = TempDir::new().expect("tempdir");
    let fake_home = tmp.path();

    make_git_dir_repo(&fake_home.join("code").join("alpha"));
    make_git_dir_repo(&fake_home.join("dev").join("beta"));
    make_git_dir_repo(&fake_home.join("Desktop").join("desktop-repo"));
    make_git_dir_repo(&fake_home.join("Documents").join("docs-repo"));
    make_git_dir_repo(&fake_home.join("Downloads").join("dl-repo"));
    make_git_dir_repo(&fake_home.join(".Trash").join("trash-repo"));

    let empty =
        discover_local_repos_with_limits(None, false, Some(fake_home), ScanLimits::default())
            .expect("opt-out scan");
    assert!(empty.repositories.is_empty());
    assert!(empty.scanned_roots.is_empty());

    let opt_in =
        discover_local_repos_with_limits(None, true, Some(fake_home), ScanLimits::default())
            .expect("opt-in scan");
    let names: Vec<&str> = opt_in
        .repositories
        .iter()
        .map(|r| r.name.as_str())
        .collect();
    assert_eq!(names, vec!["alpha", "beta"]);
    for root in &opt_in.scanned_roots {
        assert!(!root.contains("Desktop"));
        assert!(!root.contains("Documents"));
        assert!(!root.contains("Downloads"));
        assert!(!root.contains(".Trash"));
    }
}

#[cfg(unix)]
#[test]
fn standard_roots_reject_child_symlinks_and_gitfile_pointers_into_tcc() {
    use std::os::unix::fs::symlink;

    let tmp = TempDir::new().expect("tempdir");
    let fake_home = tmp.path();

    let code_dir = fake_home.join("code");
    fs::create_dir_all(&code_dir).expect("create code");
    let desktop_dir = fake_home.join("Desktop");
    make_git_dir_repo(&desktop_dir.join("secret-desktop-repo"));
    let docs_gitdir = fake_home.join("Documents").join("hidden-gitdir");
    fs::create_dir_all(&docs_gitdir).expect("create docs gitdir");

    // Child symlink inside ~/code pointing into ~/Desktop must not be traversed.
    symlink(&desktop_dir, code_dir.join("desktop-link")).expect("symlink to Desktop");

    // Repo inside ~/code whose .git gitfile points into ~/Documents must skip trust inspection.
    make_gitfile_repo(&code_dir.join("linked-meta-repo"), &docs_gitdir);

    let res = discover_local_repos_with_limits(None, true, Some(fake_home), ScanLimits::default())
        .expect("standard root scan");

    let names: Vec<&str> = res.repositories.iter().map(|r| r.name.as_str()).collect();
    assert_eq!(names, vec!["linked-meta-repo"]);
    assert!(
        res.repositories[0].trust_error.is_some(),
        "expected trust_error when gitfile points into protected folder"
    );
    assert!(
        res.warnings.iter().any(|w| w.contains("protected folder")),
        "expected warning for protected folder symlink/metadata, got {:?}",
        res.warnings
    );
}
