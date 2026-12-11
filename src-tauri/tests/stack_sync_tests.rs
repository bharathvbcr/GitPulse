//! Integration tests for the journaled multi-forge stack sync engine,
//! ForgeStackAdapter implementations, and PrAction::Edit.

mod common;

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use waylode_lib::engine::git_cli::git_text;
use waylode_lib::engine::git_writer::SecretPolicy;
use waylode_lib::engine::stack_sync::{
    build_stack_nav_table, execute_stack_sync_with_adapter, journal_path_for,
    plan_stack_sync_with_adapter, resume_stack_sync_with_adapter, upsert_stack_nav_body,
    StackSyncBranchItem, StackSyncMode, StackSyncPlanOptions, StackSyncStepKind,
    StackSyncStepStatus,
};
use waylode_lib::github::forge::bitbucket::parse_bitbucket_pr_ref;
use waylode_lib::github::forge::gitlab::parse_gitlab_mr_ref;
use waylode_lib::github::forge::{
    ForgeCreatePrRequest, ForgeKind, ForgePrRef, ForgeRepoRef, ForgeStackAdapter, NamedForgeRemote,
};
use waylode_lib::github::{parse_created_pr_url, pr_action_argv, GitHubRepoRef, PrAction};
use waylode_lib::ipc_error::CommandError;

struct MockForgeAdapter {
    kind: ForgeKind,
    prs: Mutex<Vec<ForgePrRef>>,
    next_number: Mutex<u64>,
    fail_on_nav_table: Mutex<bool>,
    created_count: Mutex<usize>,
}

impl MockForgeAdapter {
    fn new(kind: ForgeKind, initial: Vec<ForgePrRef>) -> Self {
        let max_num = initial.iter().map(|p| p.number).max().unwrap_or(100);
        Self {
            kind,
            prs: Mutex::new(initial),
            next_number: Mutex::new(max_num + 1),
            fail_on_nav_table: Mutex::new(false),
            created_count: Mutex::new(0),
        }
    }
}

impl ForgeStackAdapter for MockForgeAdapter {
    fn kind(&self) -> ForgeKind {
        self.kind
    }

    fn list_pull_requests(
        &self,
        _repo: &ForgeRepoRef,
        state: &str,
    ) -> Result<Vec<ForgePrRef>, CommandError> {
        let prs = self.prs.lock().unwrap();
        if state == "all" {
            Ok(prs.clone())
        } else {
            Ok(prs
                .iter()
                .filter(|p| p.state.eq_ignore_ascii_case(state))
                .cloned()
                .collect())
        }
    }

    fn get_pull_request(
        &self,
        _repo: &ForgeRepoRef,
        number: u64,
    ) -> Result<ForgePrRef, CommandError> {
        self.prs
            .lock()
            .unwrap()
            .iter()
            .find(|p| p.number == number)
            .cloned()
            .ok_or_else(|| CommandError::from(format!("PR #{number} not found")))
    }

    fn create_pull_request(
        &self,
        repo: &ForgeRepoRef,
        req: &ForgeCreatePrRequest,
        gate: &dyn Fn(&[&str]) -> Result<(), CommandError>,
    ) -> Result<ForgePrRef, CommandError> {
        gate(&[
            "mock-forge",
            "pr",
            "create",
            &req.head_branch,
            &req.base_branch,
        ])?;
        let mut next = self.next_number.lock().unwrap();
        let number = *next;
        *next += 1;
        *self.created_count.lock().unwrap() += 1;
        let pr = ForgePrRef {
            number,
            url: format!("{}/pull/{number}", repo.html_url()),
            title: req.title.clone(),
            head_ref: req.head_branch.clone(),
            base_ref: req.base_branch.clone(),
            body: req.body.clone(),
            state: "OPEN".to_string(),
        };
        self.prs.lock().unwrap().push(pr.clone());
        Ok(pr)
    }

    fn retarget_pull_request(
        &self,
        _repo: &ForgeRepoRef,
        number: u64,
        new_base: &str,
        gate: &dyn Fn(&[&str]) -> Result<(), CommandError>,
    ) -> Result<ForgePrRef, CommandError> {
        let num_s = number.to_string();
        gate(&["mock-forge", "pr", "retarget", &num_s, new_base])?;
        let mut prs = self.prs.lock().unwrap();
        let pr = prs
            .iter_mut()
            .find(|p| p.number == number)
            .ok_or_else(|| CommandError::from("PR not found"))?;
        pr.base_ref = new_base.to_string();
        Ok(pr.clone())
    }

    fn edit_pull_request_body(
        &self,
        _repo: &ForgeRepoRef,
        number: u64,
        new_body: &str,
        gate: &dyn Fn(&[&str]) -> Result<(), CommandError>,
    ) -> Result<ForgePrRef, CommandError> {
        if *self.fail_on_nav_table.lock().unwrap() {
            return Err(CommandError::from("simulated network timeout in Pass 2"));
        }
        let num_s = number.to_string();
        gate(&["mock-forge", "pr", "edit-body", &num_s])?;
        let mut prs = self.prs.lock().unwrap();
        let pr = prs
            .iter_mut()
            .find(|p| p.number == number)
            .ok_or_else(|| CommandError::from("PR not found"))?;
        pr.body = new_body.to_string();
        Ok(pr.clone())
    }
}

fn run_git(dir: &Path, args: &[&str]) {
    let out = std::process::Command::new("git")
        .args(args)
        .current_dir(dir)
        .output()
        .expect("git invocation");
    assert!(
        out.status.success(),
        "git {:?} failed: {}",
        args,
        String::from_utf8_lossy(&out.stderr)
    );
}

fn init_stacked_repo() -> (tempfile::TempDir, PathBuf, PathBuf) {
    let tmp = tempfile::tempdir().expect("tempdir");
    let bare = tmp.path().join("remote.git");
    let work = tmp.path().join("repo");
    fs::create_dir_all(&bare).unwrap();
    fs::create_dir_all(&work).unwrap();

    run_git(&bare, &["init", "--bare", "-b", "main"]);
    run_git(&work, &["init", "-b", "main"]);
    run_git(&work, &["config", "user.name", "Stack Engineer"]);
    run_git(&work, &["config", "user.email", "stack@acme.org"]);
    run_git(&work, &["remote", "add", "origin", bare.to_str().unwrap()]);

    fs::write(work.join("base.txt"), "v1\n").unwrap();
    run_git(&work, &["add", "base.txt"]);
    run_git(&work, &["commit", "-m", "init"]);
    run_git(&work, &["push", "-u", "origin", "main"]);

    run_git(&work, &["checkout", "-b", "feat/b1"]);
    fs::write(work.join("b1.txt"), "b1\n").unwrap();
    run_git(&work, &["add", "b1.txt"]);
    run_git(&work, &["commit", "-m", "feat: b1"]);
    run_git(&work, &["push", "-u", "origin", "feat/b1"]);

    run_git(&work, &["checkout", "-b", "feat/b2"]);
    fs::write(work.join("b2.txt"), "b2\n").unwrap();
    run_git(&work, &["add", "b2.txt"]);
    run_git(&work, &["commit", "-m", "feat: b2"]);

    let work_canon = work.canonicalize().unwrap();
    common::trust_repo(&work_canon);
    (tmp, bare, work_canon)
}

fn sample_forge_remote(kind: ForgeKind) -> NamedForgeRemote {
    let host = match kind {
        ForgeKind::GitHub => "github.com",
        ForgeKind::GitLab => "gitlab.com",
        ForgeKind::Bitbucket => "bitbucket.org",
    };
    NamedForgeRemote {
        remote_name: "origin".to_string(),
        repo: ForgeRepoRef {
            kind,
            host: host.to_string(),
            owner: "acme".to_string(),
            name: "waylode".to_string(),
            full_path: "acme/waylode".to_string(),
        },
    }
}

#[test]
fn pr_action_edit_and_forge_parsers_work_across_all_three_forges() {
    let remote = GitHubRepoRef {
        host: "github.com".into(),
        owner: "acme".into(),
        name: "waylode".into(),
    };
    let argv = pr_action_argv(
        &remote,
        &PrAction::Edit {
            number: 42,
            title: Some("  Updated title  ".into()),
            body: Some("Body with nav table".into()),
            base: Some("feat/parent".into()),
        },
        None,
    )
    .unwrap();
    assert_eq!(
        argv,
        vec![
            "gh",
            "pr",
            "edit",
            "42",
            "--title",
            "Updated title",
            "--body",
            "Body with nav table",
            "--base",
            "feat/parent",
            "--repo",
            "acme/waylode",
        ]
    );
    assert_eq!(
        parse_created_pr_url("https://github.com/acme/waylode/pull/128\n"),
        Some((128, "https://github.com/acme/waylode/pull/128".to_string()))
    );

    let gl_mr = parse_gitlab_mr_ref(
        br#"{"iid": 43, "title": "feat: stack", "description": "GitLab body", "state": "opened", "source_branch": "feat/b2", "target_branch": "feat/b1", "web_url": "https://gitlab.com/acme/app/-/merge_requests/43"}"#,
    )
    .unwrap();
    assert_eq!(gl_mr.number, 43);
    assert_eq!(gl_mr.body, "GitLab body");

    let bb_pr = parse_bitbucket_pr_ref(
        br#"{"id": 15, "title": "Stack PR", "description": "Bitbucket body", "state": "OPEN", "source": {"branch": {"name": "feat/b2"}}, "destination": {"branch": {"name": "feat/b1"}}, "links": {"html": {"href": "https://bitbucket.org/acme/app/pull-requests/15"}}}"#,
    )
    .unwrap();
    assert_eq!(bb_pr.number, 15);
    assert_eq!(bb_pr.body, "Bitbucket body");
}

#[test]
fn interrupt_after_pass1_and_resume_completes_pass2_without_duplicate_prs() {
    let (_tmp, _bare, work) = init_stacked_repo();
    let work_str = work.to_str().unwrap();
    let remote = sample_forge_remote(ForgeKind::GitHub);

    let adapter = MockForgeAdapter::new(
        ForgeKind::GitHub,
        vec![ForgePrRef {
            number: 101,
            url: "https://github.com/acme/waylode/pull/101".into(),
            title: "B1".into(),
            head_ref: "feat/b1".into(),
            base_ref: "main".into(),
            body: "Hand-written PR description for B1.".into(),
            state: "OPEN".into(),
        }],
    );
    *adapter.fail_on_nav_table.lock().unwrap() = true;

    let plan = plan_stack_sync_with_adapter(
        work_str,
        &work,
        &remote,
        &adapter,
        &StackSyncPlanOptions::default(),
    )
    .unwrap();
    assert!(!plan.has_existing_journal);
    assert!(plan.steps.iter().any(|s| matches!(
        &s.kind,
        StackSyncStepKind::CreatePr { branch, .. } if branch == "feat/b2"
    )));

    let gate = |_argv: &[&str]| Ok(());
    let first_run = execute_stack_sync_with_adapter(
        work_str,
        &work,
        plan,
        &adapter,
        SecretPolicy::Enforce,
        &gate,
        &|_| {},
    )
    .unwrap();

    assert!(!first_run.completed);
    assert!(first_run
        .failed_step_id
        .as_deref()
        .unwrap()
        .starts_with("nav-table:"));
    assert_eq!(*adapter.created_count.lock().unwrap(), 1);

    let journal_file = journal_path_for(&work).unwrap();
    assert!(journal_file.exists());
    let journal_json = fs::read_to_string(&journal_file).unwrap();
    assert!(!journal_json.contains("PRIVATE-TOKEN"));
    assert!(!journal_json.contains("Authorization"));

    // Plan again while journal exists -> has_existing_journal is true.
    let replanned = plan_stack_sync_with_adapter(
        work_str,
        &work,
        &remote,
        &adapter,
        &StackSyncPlanOptions::default(),
    )
    .unwrap();
    assert!(replanned.has_existing_journal);
    assert!(replanned.existing_journal.is_some());

    // Clear simulated failure and resume.
    *adapter.fail_on_nav_table.lock().unwrap() = false;
    let resumed = resume_stack_sync_with_adapter(
        work_str,
        &work,
        &adapter,
        SecretPolicy::Enforce,
        false,
        &gate,
        &|_| {},
    )
    .unwrap();

    assert!(resumed.completed);
    assert_eq!(*adapter.created_count.lock().unwrap(), 1);
    assert!(!journal_file.exists());

    let pr101 = adapter.get_pull_request(&remote.repo, 101).unwrap();
    let pr102 = adapter.get_pull_request(&remote.repo, 102).unwrap();
    assert!(pr101.body.contains("Hand-written PR description for B1."));
    assert!(pr101
        .body
        .contains("[#101](https://github.com/acme/waylode/pull/101)"));
    assert!(pr101
        .body
        .contains("[#102](https://github.com/acme/waylode/pull/102)"));
    assert!(!pr101.body.contains("_pending_"));
    assert!(pr102
        .body
        .contains("[#101](https://github.com/acme/waylode/pull/101)"));
    assert!(pr102
        .body
        .contains("[#102](https://github.com/acme/waylode/pull/102)"));
    assert!(!pr102.body.contains("_pending_"));
}

#[test]
fn post_merge_sync_restacks_pushes_with_lease_retargets_and_deletes_merged_branch() {
    let (_tmp, _bare, work) = init_stacked_repo();
    let work_str = work.to_str().unwrap();
    let remote = sample_forge_remote(ForgeKind::GitLab);

    run_git(&work, &["push", "-u", "origin", "feat/b2"]);

    // Simulate feat/b1 merged into main + an extra commit on main.
    run_git(&work, &["checkout", "main"]);
    run_git(&work, &["merge", "--ff-only", "feat/b1"]);
    fs::write(work.join("main-extra.txt"), "extra\n").unwrap();
    run_git(&work, &["add", "main-extra.txt"]);
    run_git(&work, &["commit", "-m", "chore: extra commit on main"]);
    run_git(&work, &["push", "origin", "main"]);
    run_git(&work, &["checkout", "feat/b2"]);

    let adapter = MockForgeAdapter::new(
        ForgeKind::GitLab,
        vec![
            ForgePrRef {
                number: 10,
                url: "https://gitlab.com/acme/waylode/-/merge_requests/10".into(),
                title: "B1".into(),
                head_ref: "feat/b1".into(),
                base_ref: "main".into(),
                body: "MR 10".into(),
                state: "MERGED".into(),
            },
            ForgePrRef {
                number: 11,
                url: "https://gitlab.com/acme/waylode/-/merge_requests/11".into(),
                title: "B2".into(),
                head_ref: "feat/b2".into(),
                base_ref: "feat/b1".into(),
                body: "Custom GitLab MR 11 notes.".into(),
                state: "OPEN".into(),
            },
        ],
    );

    let options = StackSyncPlanOptions {
        mode: Some(StackSyncMode::PostMerge),
        delete_merged_branches: Some(true),
        ..Default::default()
    };
    let plan = plan_stack_sync_with_adapter(work_str, &work, &remote, &adapter, &options).unwrap();

    assert_eq!(plan.merged_branches, vec!["feat/b1"]);
    assert!(plan.steps.iter().any(|s| matches!(
        &s.kind,
        StackSyncStepKind::RestackBranch { branch, onto, .. }
        if branch == "feat/b2" && onto == "main"
    )));
    assert!(plan.steps.iter().any(|s| matches!(
        &s.kind,
        StackSyncStepKind::PushBranch { branch, force_with_lease: true, .. }
        if branch == "feat/b2"
    )));

    let gated_cmds = Mutex::new(Vec::<Vec<String>>::new());
    let gate = |argv: &[&str]| {
        gated_cmds
            .lock()
            .unwrap()
            .push(argv.iter().map(|s| (*s).to_string()).collect());
        Ok(())
    };

    let result = execute_stack_sync_with_adapter(
        work_str,
        &work,
        plan,
        &adapter,
        SecretPolicy::Enforce,
        &gate,
        &|_| {},
    )
    .unwrap();

    assert!(
        result.completed,
        "post-merge sync failed: {:?}",
        result.error
    );
    assert!(result
        .steps
        .iter()
        .all(|s| s.status == StackSyncStepStatus::Completed));

    let mr11 = adapter.get_pull_request(&remote.repo, 11).unwrap();
    assert_eq!(mr11.base_ref, "main");
    assert!(mr11.body.contains("Custom GitLab MR 11 notes."));
    assert!(mr11
        .body
        .contains("[#11](https://gitlab.com/acme/waylode/-/merge_requests/11)"));
    assert!(!mr11.body.contains("_pending_"));

    // Merged branch feat/b1 deleted.
    let branches_out = git_text(&work, &["branch", "--list", "feat/b1"]).unwrap();
    assert!(branches_out.trim().is_empty());

    // Push went through gate with --force-with-lease and --force-if-includes.
    let cmds = gated_cmds.lock().unwrap();
    assert!(cmds.iter().any(|c| {
        c.first().map(String::as_str) == Some("git")
            && c.get(1).map(String::as_str) == Some("push")
            && c.iter().any(|a| a == "--force-with-lease")
            && c.iter().any(|a| a == "--force-if-includes")
    }));
}

#[test]
fn nav_table_upsert_is_idempotent_and_preserves_user_text() {
    let branches = vec![StackSyncBranchItem {
        branch: "feat/b1".into(),
        base_branch: "main".into(),
        depth: 1,
        tip_oid: "111".into(),
        needs_push: false,
        force_with_lease: false,
        existing_pr_number: Some(10),
        existing_pr_url: Some("https://bitbucket.org/acme/waylode/pull-requests/10".into()),
        existing_pr_base: Some("main".into()),
        existing_pr_title: Some("B1".into()),
        suggested_title: "B1".into(),
        merged: false,
    }];
    let mut links = HashMap::new();
    links.insert(
        "feat/b1".to_string(),
        (
            10,
            "https://bitbucket.org/acme/waylode/pull-requests/10".to_string(),
        ),
    );
    let nav = build_stack_nav_table("main", &branches, "feat/b1", &links, "PR");
    assert!(!nav.contains("_pending_"));
    let merged = upsert_stack_nav_body("User description", &nav);
    assert!(merged.contains("User description"));
    assert_eq!(upsert_stack_nav_body(&merged, &nav), merged);
}

#[test]
fn abort_resume_discards_interrupted_journal_cleanly() {
    let (_tmp, _bare, work) = init_stacked_repo();
    let work_str = work.to_str().unwrap();
    let remote = sample_forge_remote(ForgeKind::Bitbucket);

    let adapter = MockForgeAdapter::new(ForgeKind::Bitbucket, vec![]);
    *adapter.fail_on_nav_table.lock().unwrap() = true;

    let plan = plan_stack_sync_with_adapter(
        work_str,
        &work,
        &remote,
        &adapter,
        &StackSyncPlanOptions::default(),
    )
    .unwrap();
    let gate = |_argv: &[&str]| Ok(());
    let first = execute_stack_sync_with_adapter(
        work_str,
        &work,
        plan,
        &adapter,
        SecretPolicy::Enforce,
        &gate,
        &|_| {},
    )
    .unwrap();
    assert!(!first.completed);
    let journal_file = journal_path_for(&work).unwrap();
    assert!(journal_file.exists());

    let aborted = resume_stack_sync_with_adapter(
        work_str,
        &work,
        &adapter,
        SecretPolicy::Enforce,
        true,
        &gate,
        &|_| {},
    )
    .unwrap();
    assert!(!aborted.completed);
    assert!(!journal_file.exists());
}

#[test]
fn secret_scan_refusal_pauses_journal_and_human_override_resumes_cleanly() {
    let (_tmp, _bare, work) = init_stacked_repo();
    let work_str = work.to_str().unwrap();
    let remote = sample_forge_remote(ForgeKind::GitHub);

    // Commit a synthetic credential shape on feat/b2 (constructed dynamically so static scanners ignore test source).
    let synthetic_secret = format!("{}1234567890abcdef1234567890abcdef1234", "ghp_");
    fs::write(work.join("leak.txt"), format!("TOKEN={synthetic_secret}\n")).unwrap();
    run_git(&work, &["add", "leak.txt"]);
    run_git(&work, &["commit", "-m", "add synthetic token for test"]);

    let adapter = MockForgeAdapter::new(
        ForgeKind::GitHub,
        vec![ForgePrRef {
            number: 101,
            url: "https://github.com/acme/waylode/pull/101".into(),
            title: "B1".into(),
            head_ref: "feat/b1".into(),
            base_ref: "main".into(),
            body: "B1 body".into(),
            state: "OPEN".into(),
        }],
    );

    let plan = plan_stack_sync_with_adapter(
        work_str,
        &work,
        &remote,
        &adapter,
        &StackSyncPlanOptions::default(),
    )
    .unwrap();
    let gate = |_argv: &[&str]| Ok(());

    let paused = execute_stack_sync_with_adapter(
        work_str,
        &work,
        plan,
        &adapter,
        SecretPolicy::Enforce,
        &gate,
        &|_| {},
    )
    .unwrap();

    assert!(!paused.completed);
    assert!(paused.paused_for_secret_scan);
    assert_eq!(paused.paused_step_id.as_deref(), Some("push:feat/b2"));
    assert!(paused
        .steps
        .iter()
        .any(|s| s.id == "push:feat/b2" && s.status == StackSyncStepStatus::PausedSecretScan));
    assert!(journal_path_for(&work).unwrap().exists());

    // Resuming with HumanOverride completes the push, PR creation, and Pass 2 nav tables.
    let resumed = resume_stack_sync_with_adapter(
        work_str,
        &work,
        &adapter,
        SecretPolicy::HumanOverride,
        false,
        &gate,
        &|_| {},
    )
    .unwrap();

    assert!(resumed.completed, "resume failed: {:?}", resumed.error);
    assert!(!resumed.paused_for_secret_scan);
    assert!(!journal_path_for(&work).unwrap().exists());
}
