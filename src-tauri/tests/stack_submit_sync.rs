//! End-to-end integration tests for the unified Rust stack submit and sync engine,
//! `PrAction::Edit`, multi-forge PR extensions, and `waylode_stack_submit` /
//! `waylode_stack_sync` MCP tools.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Mutex;
use waylode_lib::engine::GitWriter;
use waylode_lib::github::forge::{
    bitbucket::{parse_bitbucket_pr, parse_bitbucket_pr_description, BitbucketProvider},
    gitlab::{parse_gitlab_mr, parse_gitlab_mr_description, GitLabProvider},
    CreatePrParams, ForgeKind, ForgeProvider, ForgePullRequest, ForgeRepoRef, GitHubForgeProvider,
    UpdatePrParams,
};
use waylode_lib::github::{pr_action_argv, GitHubRepoRef, PrAction};
use waylode_lib::ipc_error::CommandError;
use waylode_lib::stack::submit_sync::{
    execute_stack_submit_with_forge, execute_stack_sync_with_forge, upsert_stack_navigation_body,
    GateFn, StackForgeClient, StackSubmitOptions, StackSyncOptions, STACK_NAV_END, STACK_NAV_START,
};

struct MockForge {
    open_prs: Mutex<Vec<ForgePullRequest>>,
    merged_prs: Mutex<Vec<ForgePullRequest>>,
    bodies: Mutex<HashMap<u64, String>>,
    next_number: Mutex<u64>,
    fail_on_update_pr: Option<u64>,
}

impl MockForge {
    fn new(
        open_prs: Vec<ForgePullRequest>,
        merged_prs: Vec<ForgePullRequest>,
        bodies: HashMap<u64, String>,
    ) -> Self {
        let max_num = open_prs
            .iter()
            .chain(merged_prs.iter())
            .map(|p| p.number)
            .max()
            .unwrap_or(0);
        Self {
            open_prs: Mutex::new(open_prs),
            merged_prs: Mutex::new(merged_prs),
            bodies: Mutex::new(bodies),
            next_number: Mutex::new(max_num + 1),
            fail_on_update_pr: None,
        }
    }
}

impl StackForgeClient for MockForge {
    fn kind(&self) -> ForgeKind {
        ForgeKind::GitHub
    }

    fn list_open_prs(&self) -> Result<Vec<ForgePullRequest>, CommandError> {
        Ok(self.open_prs.lock().unwrap().clone())
    }

    fn list_merged_prs(&self) -> Result<Vec<ForgePullRequest>, CommandError> {
        Ok(self.merged_prs.lock().unwrap().clone())
    }

    fn create_pr(
        &self,
        params: &CreatePrParams,
        _gate: GateFn<'_>,
    ) -> Result<ForgePullRequest, CommandError> {
        let mut next = self.next_number.lock().unwrap();
        let number = *next;
        *next += 1;
        let pr = ForgePullRequest {
            number,
            title: params.title.clone(),
            state: "OPEN".to_string(),
            head_ref: params.head.clone(),
            base_ref: params.base.clone(),
            url: format!("https://github.com/acme/repo/pull/{number}"),
            is_draft: params.draft,
            ci_status: String::new(),
            created_at: String::new(),
            updated_at: String::new(),
            author: "tester".to_string(),
        };
        self.open_prs.lock().unwrap().push(pr.clone());
        self.bodies
            .lock()
            .unwrap()
            .insert(number, params.body.clone());
        Ok(pr)
    }

    fn update_pr(
        &self,
        pr_number: u64,
        params: &UpdatePrParams,
        _gate: GateFn<'_>,
    ) -> Result<ForgePullRequest, CommandError> {
        if self.fail_on_update_pr == Some(pr_number) {
            return Err(CommandError::from(format!(
                "Simulated update failure on PR #{pr_number}"
            )));
        }
        if let Some(ref body) = params.body {
            self.bodies.lock().unwrap().insert(pr_number, body.clone());
        }
        let mut open = self.open_prs.lock().unwrap();
        let pr = open
            .iter_mut()
            .find(|p| p.number == pr_number)
            .ok_or_else(|| CommandError::from(format!("PR #{pr_number} not found")))?;
        if let Some(ref base) = params.base {
            pr.base_ref = base.clone();
        }
        if let Some(ref title) = params.title {
            pr.title = title.clone();
        }
        Ok(pr.clone())
    }

    fn get_pr_body(&self, pr_number: u64) -> Result<String, CommandError> {
        Ok(self
            .bodies
            .lock()
            .unwrap()
            .get(&pr_number)
            .cloned()
            .unwrap_or_default())
    }
}

fn run_git(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .args(args)
        .current_dir(dir)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_AUTHOR_NAME", "Waylode Dev")
        .env("GIT_AUTHOR_EMAIL", "dev@waylode.local")
        .env("GIT_COMMITTER_NAME", "Waylode Dev")
        .env("GIT_COMMITTER_EMAIL", "dev@waylode.local")
        .output()
        .expect("git command should execute");
    assert!(
        out.status.success(),
        "git {args:?} failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

fn setup_stacked_repo() -> (tempfile::TempDir, PathBuf, PathBuf) {
    let root = tempfile::tempdir().expect("tempdir");
    let bare = root.path().join("origin.git");
    let work = root.path().join("work");
    std::fs::create_dir_all(&bare).unwrap();
    std::fs::create_dir_all(&work).unwrap();
    run_git(&bare, &["init", "--bare", "-b", "main"]);
    run_git(&work, &["init", "-b", "main"]);
    run_git(&work, &["config", "user.name", "Waylode Dev"]);
    run_git(&work, &["config", "user.email", "dev@waylode.local"]);
    let preview = waylode_lib::repository_trust::inspect(work.to_str().unwrap()).unwrap();
    waylode_lib::repository_trust::grant(work.to_str().unwrap(), &preview.identity, false).unwrap();
    run_git(&work, &["remote", "add", "origin", bare.to_str().unwrap()]);
    std::fs::write(work.join("base.txt"), "root\n").unwrap();
    run_git(&work, &["add", "base.txt"]);
    run_git(&work, &["commit", "-m", "initial"]);
    run_git(&work, &["push", "-u", "origin", "main"]);

    // Branch 1: feat/a on main
    run_git(&work, &["checkout", "-b", "feat/a"]);
    std::fs::write(work.join("a.txt"), "a1\n").unwrap();
    run_git(&work, &["add", "a.txt"]);
    run_git(&work, &["commit", "-m", "feat a"]);
    run_git(&work, &["push", "-u", "origin", "feat/a"]);

    // Branch 2: feat/b on feat/a
    run_git(&work, &["checkout", "-b", "feat/b"]);
    std::fs::write(work.join("b.txt"), "b1\n").unwrap();
    run_git(&work, &["add", "b.txt"]);
    run_git(&work, &["commit", "-m", "feat b"]);
    run_git(&work, &["push", "-u", "origin", "feat/b"]);

    // Branch 3: feat/c on feat/b (not yet pushed)
    run_git(&work, &["checkout", "-b", "feat/c"]);
    std::fs::write(work.join("c.txt"), "c1\n").unwrap();
    run_git(&work, &["add", "c.txt"]);
    run_git(&work, &["commit", "-m", "feat c"]);

    let main_oid = run_git(&work, &["rev-parse", "main"]);
    let a_oid = run_git(&work, &["rev-parse", "feat/a"]);
    let b_oid = run_git(&work, &["rev-parse", "feat/b"]);
    GitWriter::set_stack_parent(&work, "feat/a", "main", Some(&main_oid)).unwrap();
    GitWriter::set_stack_parent(&work, "feat/b", "feat/a", Some(&a_oid)).unwrap();
    GitWriter::set_stack_parent(&work, "feat/c", "feat/b", Some(&b_oid)).unwrap();

    (root, bare, work)
}

#[test]
fn pr_action_edit_validates_inputs_and_emits_exact_gh_pr_edit_argv() {
    let remote = GitHubRepoRef {
        host: "github.com".to_string(),
        owner: "acme".to_string(),
        name: "waylode".to_string(),
    };

    // Rejects PR number 0.
    let err = pr_action_argv(
        &remote,
        &PrAction::Edit {
            number: 0,
            base: Some("main".to_string()),
            body: None,
            title: None,
        },
        None,
    )
    .unwrap_err();
    assert!(err.into_message().contains("Invalid pull request number"));

    // Rejects edit with no fields.
    let err = pr_action_argv(
        &remote,
        &PrAction::Edit {
            number: 42,
            base: None,
            body: None,
            title: None,
        },
        None,
    )
    .unwrap_err();
    assert!(err.into_message().contains("at least one field"));

    // Rejects invalid ref name for base.
    assert!(pr_action_argv(
        &remote,
        &PrAction::Edit {
            number: 42,
            base: Some("--evil-flag".to_string()),
            body: None,
            title: None,
        },
        None,
    )
    .is_err());

    // Emits exact argv for valid base + body + title edit.
    let argv = pr_action_argv(
        &remote,
        &PrAction::Edit {
            number: 42,
            base: Some("feat/parent".to_string()),
            body: Some("Updated body".to_string()),
            title: Some("  Clean title  ".to_string()),
        },
        None,
    )
    .expect("valid edit argv");
    assert_eq!(
        argv,
        vec![
            "gh",
            "pr",
            "edit",
            "42",
            "--base",
            "feat/parent",
            "--title",
            "Clean title",
            "--body",
            "Updated body",
            "--repo",
            "acme/waylode",
        ]
    );
}

#[test]
fn forge_providers_parse_and_validate_pr_mutations() {
    // GitHub URL parser
    assert_eq!(
        GitHubForgeProvider::parse_pr_number_from_url("https://github.com/acme/repo/pull/123\n"),
        Some((123, "https://github.com/acme/repo/pull/123".to_string()))
    );

    // GitLab single MR + description parsing
    let gl_json = br#"{
        "iid": 17,
        "title": "Stack child",
        "state": "opened",
        "source_branch": "feat/b",
        "target_branch": "feat/a",
        "web_url": "https://gitlab.com/acme/repo/-/merge_requests/17",
        "draft": false,
        "description": "Author intro\n\n<!-- waylode:stack-nav:start -->"
    }"#;
    let gl_mr = parse_gitlab_mr(gl_json).expect("valid GitLab MR");
    assert_eq!(gl_mr.number, 17);
    assert_eq!(gl_mr.base_ref, "feat/a");
    assert!(parse_gitlab_mr_description(gl_json)
        .unwrap()
        .contains("Author intro"));

    let gl = GitLabProvider::new();
    let gl_repo = ForgeRepoRef {
        kind: ForgeKind::GitLab,
        host: "gitlab.com".to_string(),
        owner: "acme".to_string(),
        name: "repo".to_string(),
        full_path: "acme/repo".to_string(),
    };
    assert!(gl
        .update_pull_request(&gl_repo, 0, &UpdatePrParams::default())
        .is_err());
    assert!(gl
        .update_pull_request(&gl_repo, 17, &UpdatePrParams::default())
        .is_err());

    // Bitbucket single PR + description parsing
    let bb_json = br#"{
        "id": 9,
        "title": "Bitbucket child",
        "state": "OPEN",
        "source": { "branch": { "name": "feat/b" } },
        "destination": { "branch": { "name": "main" } },
        "links": { "html": { "href": "https://bitbucket.org/acme/repo/pull-requests/9" } },
        "description": "BB user notes"
    }"#;
    let bb_pr = parse_bitbucket_pr(bb_json).expect("valid Bitbucket PR");
    assert_eq!(bb_pr.number, 9);
    assert_eq!(bb_pr.base_ref, "main");
    assert_eq!(
        parse_bitbucket_pr_description(bb_json).unwrap(),
        "BB user notes"
    );

    let bb = BitbucketProvider::new();
    let bb_repo = ForgeRepoRef {
        kind: ForgeKind::Bitbucket,
        host: "bitbucket.org".to_string(),
        owner: "acme".to_string(),
        name: "repo".to_string(),
        full_path: "acme/repo".to_string(),
    };
    assert!(bb
        .update_pull_request(&bb_repo, 0, &UpdatePrParams::default())
        .is_err());
    assert!(bb
        .update_pull_request(&bb_repo, 9, &UpdatePrParams::default())
        .is_err());
}

#[test]
fn submit_3_branch_restacked_stack_force_with_lease_retargets_and_backfills_zero_pending() {
    let (_root, _bare, work) = setup_stacked_repo();
    // Amend feat/a so it diverges from origin/feat/a (`behind_count > 0` -> force-with-lease).
    let old_a = String::from_utf8(
        std::process::Command::new("git")
            .args(["rev-parse", "feat/a"])
            .current_dir(&work)
            .output()
            .unwrap()
            .stdout,
    )
    .unwrap()
    .trim()
    .to_string();
    let old_b = String::from_utf8(
        std::process::Command::new("git")
            .args(["rev-parse", "feat/b"])
            .current_dir(&work)
            .output()
            .unwrap()
            .stdout,
    )
    .unwrap()
    .trim()
    .to_string();
    run_git(&work, &["checkout", "feat/a"]);
    std::fs::write(work.join("a.txt"), "a1-amended\n").unwrap();
    run_git(&work, &["add", "a.txt"]);
    run_git(&work, &["commit", "--amend", "-m", "feat a amended"]);
    run_git(&work, &["rebase", "--onto", "feat/a", &old_a, "feat/b"]);
    run_git(&work, &["rebase", "--onto", "feat/b", &old_b, "feat/c"]);

    let existing_b = ForgePullRequest {
        number: 10,
        title: "Feat b".to_string(),
        state: "OPEN".to_string(),
        head_ref: "feat/b".to_string(),
        base_ref: "main".to_string(),
        url: "https://github.com/acme/repo/pull/10".to_string(),
        is_draft: false,
        ci_status: String::new(),
        created_at: String::new(),
        updated_at: String::new(),
        author: "tester".to_string(),
    };
    let mut bodies = HashMap::new();
    bodies.insert(10, "Keep this author summary!".to_string());
    let forge = MockForge::new(vec![existing_b], vec![], bodies);

    let judged: Mutex<Vec<Vec<String>>> = Mutex::new(Vec::new());
    let gate = |_repo: &str, argv: &[&str]| -> Result<(), CommandError> {
        judged
            .lock()
            .unwrap()
            .push(argv.iter().map(|s| s.to_string()).collect());
        Ok(())
    };

    let opts = StackSubmitOptions {
        branch: None,
        draft: false,
        push_before_create: true,
        titles: HashMap::new(),
        allow_secrets: false,
    };
    let result =
        execute_stack_submit_with_forge(work.to_str().unwrap(), &opts, &forge, &gate, |_| {})
            .expect("submit should succeed");

    assert!(result.ok, "expected ok, got error: {:?}", result.error);
    assert_eq!(result.pushed_count, 3);
    assert_eq!(result.created_count, 2);
    assert_eq!(result.retargeted_count, 1);
    assert_eq!(result.pr_links.len(), 3);

    // Diverged pushes must use `--force-with-lease --force-if-includes` and never bare `--force`.
    let cmds = judged.lock().unwrap();
    let push_cmds: Vec<&Vec<String>> = cmds
        .iter()
        .filter(|c| {
            c.first().map(String::as_str) == Some("git")
                && c.get(1).map(String::as_str) == Some("push")
        })
        .collect();
    assert_eq!(push_cmds.len(), 3);
    for cmd in &push_cmds {
        assert!(!cmd.iter().any(|a| a == "--force" || a == "-f"));
    }
    assert!(push_cmds[0].iter().any(|a| a == "--force-with-lease"));
    assert!(push_cmds[0].iter().any(|a| a == "--force-if-includes"));

    // PR #10 retargeted to feat/a and user summary preserved.
    let open_after = forge.open_prs.lock().unwrap();
    assert_eq!(
        open_after.iter().find(|p| p.number == 10).unwrap().base_ref,
        "feat/a"
    );

    // Zero `_pending_` cells in any PR body after Pass 2 backfill.
    let bodies_after = forge.bodies.lock().unwrap();
    assert_eq!(bodies_after.len(), 3);
    for (num, body) in bodies_after.iter() {
        assert!(
            !body.contains("_pending_"),
            "PR #{num} still has _pending_: {body}"
        );
        assert!(body.contains(STACK_NAV_START));
        assert!(body.contains(STACK_NAV_END));
    }
    assert!(bodies_after
        .get(&10)
        .unwrap()
        .contains("Keep this author summary!"));

    // Upsert preserves both prefix and suffix user prose.
    let combined = upsert_stack_navigation_body(
        &format!("Intro\n\n{STACK_NAV_START}\nold\n{STACK_NAV_END}\n\nOutro"),
        &format!("{STACK_NAV_START}\nnew\n{STACK_NAV_END}"),
    );
    assert!(combined.contains("Intro") && combined.contains("new") && combined.contains("Outro"));
}

#[test]
fn sync_after_bottom_pr_merge_retargets_updates_metadata_restacks_pushes_and_refreshes() {
    let (_root, _bare, work) = setup_stacked_repo();
    run_git(&work, &["checkout", "feat/c"]);
    run_git(&work, &["push", "-u", "origin", "feat/c"]);

    // Merge feat/a into main and advance main by one commit.
    run_git(&work, &["checkout", "main"]);
    run_git(&work, &["merge", "--ff-only", "feat/a"]);
    std::fs::write(work.join("main-extra.txt"), "extra\n").unwrap();
    run_git(&work, &["add", "main-extra.txt"]);
    run_git(&work, &["commit", "-m", "post-merge main commit"]);
    run_git(&work, &["push", "origin", "main"]);

    let merged_a = ForgePullRequest {
        number: 1,
        title: "Feat a".to_string(),
        state: "MERGED".to_string(),
        head_ref: "feat/a".to_string(),
        base_ref: "main".to_string(),
        url: "https://github.com/acme/repo/pull/1".to_string(),
        is_draft: false,
        ci_status: String::new(),
        created_at: String::new(),
        updated_at: String::new(),
        author: "tester".to_string(),
    };
    let open_b = ForgePullRequest {
        number: 2,
        title: "Feat b".to_string(),
        state: "OPEN".to_string(),
        head_ref: "feat/b".to_string(),
        base_ref: "feat/a".to_string(),
        url: "https://github.com/acme/repo/pull/2".to_string(),
        is_draft: false,
        ci_status: String::new(),
        created_at: String::new(),
        updated_at: String::new(),
        author: "tester".to_string(),
    };
    let open_c = ForgePullRequest {
        number: 3,
        title: "Feat c".to_string(),
        state: "OPEN".to_string(),
        head_ref: "feat/c".to_string(),
        base_ref: "feat/b".to_string(),
        url: "https://github.com/acme/repo/pull/3".to_string(),
        is_draft: false,
        ci_status: String::new(),
        created_at: String::new(),
        updated_at: String::new(),
        author: "tester".to_string(),
    };
    let forge = MockForge::new(vec![open_b, open_c], vec![merged_a], HashMap::new());
    let gate = |_repo: &str, _argv: &[&str]| -> Result<(), CommandError> { Ok(()) };

    let result = execute_stack_sync_with_forge(
        work.to_str().unwrap(),
        &StackSyncOptions::default(),
        &forge,
        &gate,
        |_| {},
    )
    .expect("sync should succeed");

    assert!(result.ok, "expected ok, got error: {:?}", result.error);
    assert_eq!(result.merged_branches, vec!["feat/a".to_string()]);
    assert_eq!(result.retargeted_count, 1);
    assert_eq!(result.restacked_count, 2);
    assert_eq!(result.pushed_count, 2);
    assert_eq!(result.backfilled_count, 2);

    let open_after = forge.open_prs.lock().unwrap();
    assert_eq!(
        open_after.iter().find(|p| p.number == 2).unwrap().base_ref,
        "main"
    );

    let meta = GitWriter::read_stack_metadata(&work).unwrap();
    assert_eq!(meta.get("feat/b").unwrap().parent_branch, "main");

    let bodies_after = forge.bodies.lock().unwrap();
    for num in [2u64, 3u64] {
        let body = bodies_after.get(&num).unwrap();
        assert!(!body.contains("_pending_"));
        assert!(body.contains("[#2]"));
        assert!(body.contains("[#3]"));
    }
}

#[test]
fn mid_run_failure_halts_dependent_steps_and_returns_partial_completion_report() {
    let (_root, _bare, work) = setup_stacked_repo();
    let existing_b = ForgePullRequest {
        number: 10,
        title: "Feat b".to_string(),
        state: "OPEN".to_string(),
        head_ref: "feat/b".to_string(),
        base_ref: "main".to_string(),
        url: "https://github.com/acme/repo/pull/10".to_string(),
        is_draft: false,
        ci_status: String::new(),
        created_at: String::new(),
        updated_at: String::new(),
        author: "tester".to_string(),
    };
    let mut forge = MockForge::new(vec![existing_b], vec![], HashMap::new());
    forge.fail_on_update_pr = Some(10);
    let gate = |_repo: &str, _argv: &[&str]| -> Result<(), CommandError> { Ok(()) };

    let result = execute_stack_submit_with_forge(
        work.to_str().unwrap(),
        &StackSubmitOptions {
            branch: None,
            draft: false,
            push_before_create: true,
            titles: HashMap::new(),
            allow_secrets: false,
        },
        &forge,
        &gate,
        |_| {},
    )
    .expect("should return partial completion report");

    assert!(!result.ok);
    assert_eq!(result.failed_branch.as_deref(), Some("feat/b"));
    assert!(result.error.as_deref().unwrap_or("").contains("PR #10"));
    assert_eq!(result.created_count, 1);
    assert!(!result.completed_steps.is_empty());
    assert!(!result.pr_links.contains_key("feat/c"));
}

#[test]
fn mcp_binary_exposes_waylode_stack_submit_and_sync_with_dry_run() {
    let bin = env!("CARGO_BIN_EXE_waylode-mcp");
    let out = Command::new(bin)
        .arg("tools")
        .output()
        .expect("waylode-mcp tools should run");
    assert!(
        out.status.success(),
        "waylode-mcp tools failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(
        stdout.contains("waylode_stack_submit"),
        "missing waylode_stack_submit in tool catalog"
    );
    assert!(
        stdout.contains("waylode_stack_sync"),
        "missing waylode_stack_sync in tool catalog"
    );
}
