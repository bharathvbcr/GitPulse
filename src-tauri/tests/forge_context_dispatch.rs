use std::process::Command;
use waylode_lib::github::forge::{
    bitbucket::parse_bitbucket_diffstat, gitlab::parse_gitlab_mr_changes,
    load_non_github_forge_runs_report, ForgeDiffStatEntry, ForgeKind, ForgeRepoRef,
};
use waylode_lib::github::load_github_context;

fn init_temp_git_repo(remote_url: Option<&str>) -> tempfile::TempDir {
    let dir = tempfile::TempDir::new().expect("create temp dir");
    let status = Command::new("git")
        .args(["init", "-q"])
        .current_dir(dir.path())
        .status()
        .expect("run git init");
    assert!(status.success(), "git init failed");

    if let Some(url) = remote_url {
        let status = Command::new("git")
            .args(["remote", "add", "origin", url])
            .current_dir(dir.path())
            .status()
            .expect("run git remote add");
        assert!(status.success(), "git remote add failed");
    }
    dir
}

#[test]
fn parses_gitlab_mr_changes_and_converts_bitbucket_diffstat() {
    let gl = parse_gitlab_mr_changes(
        br#"{"changes":[
            {"old_path":"src/main.rs","new_path":"src/main.rs","new_file":false,"renamed_file":false,"deleted_file":false,"diff":"--- a/src/main.rs\n+++ b/src/main.rs\n@@ -1,2 +1,3 @@\n-old\n+new1\n+new2\n"},
            {"old_path":"src/added.rs","new_path":"src/added.rs","new_file":true,"renamed_file":false,"deleted_file":false,"diff":"@@ -0,0 +1,2 @@\n+a\n+b\n"},
            {"old_path":"src/old.rs","new_path":"src/moved.rs","new_file":false,"renamed_file":true,"deleted_file":false,"diff":""},
            {"old_path":"src/gone.rs","new_path":"","new_file":false,"renamed_file":false,"deleted_file":true,"diff":"@@ -1 +0,0 @@\n-x\n"}
        ]}"#,
    )
    .expect("parse GitLab changes");

    assert_eq!(gl.len(), 4);
    assert_eq!(
        gl[0],
        ForgeDiffStatEntry {
            path: "src/main.rs".to_string(),
            status: "modified".to_string(),
            lines_added: 2,
            lines_removed: 1,
        }
    );
    assert_eq!(gl[1].status, "added");
    assert_eq!(gl[1].lines_added, 2);
    assert_eq!(gl[2].path, "src/moved.rs");
    assert_eq!(gl[2].status, "renamed");
    assert_eq!(gl[3].path, "src/gone.rs");
    assert_eq!(gl[3].status, "removed");
    assert_eq!(gl[3].lines_removed, 1);

    let bb = parse_bitbucket_diffstat(
        br#"{"values":[{"status":"modified","lines_added":9,"lines_removed":4,"new":{"path":"lib/app.ts"}}]}"#,
    )
    .expect("parse Bitbucket diffstat");
    let unified: Vec<ForgeDiffStatEntry> = bb.into_iter().map(ForgeDiffStatEntry::from).collect();
    assert_eq!(
        unified,
        vec![ForgeDiffStatEntry {
            path: "lib/app.ts".to_string(),
            status: "modified".to_string(),
            lines_added: 9,
            lines_removed: 4,
        }]
    );
}

#[test]
fn load_github_context_routes_gitlab_remote_through_forge_dispatcher() {
    // Use an unreachable self-hosted GitLab host (validated as ForgeKind::GitLab
    // via `gitlab.` prefix) so the test never hits the live internet and fails fast
    // if DNS is unavailable, while still proving we routed through GitLab and never
    // returned "No GitHub remote configured".
    let repo = init_temp_git_repo(Some("https://gitlab.invalid/acme/platform/core.git"));
    let ctx = load_github_context(repo.path().to_str().unwrap());

    assert_eq!(ctx.forge_kind, Some(ForgeKind::GitLab));
    assert_eq!(ctx.host, "gitlab.invalid");
    assert_eq!(ctx.owner, "acme/platform");
    assert_eq!(ctx.repo, "core");
    assert_eq!(ctx.html_url, "https://gitlab.invalid/acme/platform/core");
    assert_ne!(
        ctx.error.as_deref(),
        Some("No GitHub remote configured"),
        "GitLab repo must never return GitHub-missing error"
    );
}

#[test]
fn load_github_context_reports_no_remote_for_local_only_repo() {
    let repo = init_temp_git_repo(None);
    let ctx = load_github_context(repo.path().to_str().unwrap());
    assert!(!ctx.available);
    assert_eq!(ctx.forge_kind, None);
    assert_eq!(ctx.error.as_deref(), Some("No GitHub remote configured"));
}

#[test]
fn non_github_runs_report_refuses_github_kind() {
    let gh_ref = ForgeRepoRef {
        kind: ForgeKind::GitHub,
        host: "github.com".to_string(),
        owner: "acme".to_string(),
        name: "app".to_string(),
        full_path: "acme/app".to_string(),
    };
    let report = load_non_github_forge_runs_report(&gh_ref);
    assert!(!report.available);
    assert!(!report.checked);
    assert!(report.error.unwrap_or_default().contains("cmd_github_runs"));
}
