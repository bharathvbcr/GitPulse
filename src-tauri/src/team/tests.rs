//! Unit and integration tests for Team Space lifecycle, signed roster manifests,
//! pure-ODB orphan-ref backlogs, field-level 3-way merge, secret redaction,
//! and kill-switch fail-closed enforcement.

use super::backlog_git::{
    backlog_ref_name, commit_backlog_snapshot, merge_backlog_refs, read_tree_snapshot,
    resolve_ref_oid, task_commit_history, BacklogTreeSnapshot, CommitMetadata,
};
use super::backlog_merge::{apply_field_resolutions, three_way_merge_task};
use super::backlog_schema::{
    apply_tombstone, build_task_record, contains_local_filesystem_path, serialize_task_for_commit,
};
use super::roster::{
    sign_roster_manifest, validate_assignee_against_roster, verify_roster_manifest,
    RosterVerification,
};
use super::service::TeamService;
use super::state::{
    encode_verifying_key, iso_now_utc, load_or_create_identity_key, verifying_key_fingerprint,
};
use super::types::{
    RosterMember, SpaceBacklogFieldResolution, SpaceChecklistItem, SpacePrLink, SpaceTaskInput,
    SpaceTaskRecord, SpaceTaskRelation,
};
use crate::tool_config::TeamSpaceSettings;
use std::collections::BTreeMap;
use std::path::Path;

fn init_temp_repo() -> tempfile::TempDir {
    let dir = tempfile::tempdir().expect("tempdir");
    let repo = dir.path();
    crate::test_support::git_in(repo, &["init", "-b", "main"]);
    crate::test_support::git_in(repo, &["config", "user.name", "Test Engineer"]);
    crate::test_support::git_in(repo, &["config", "user.email", "test@example.com"]);
    std::fs::write(repo.join("README.md"), "# Demo\n").expect("write readme");
    crate::test_support::git_in(repo, &["add", "README.md"]);
    crate::test_support::git_in(repo, &["commit", "-m", "initial commit"]);
    crate::test_support::trust_repo(repo);
    dir
}

fn enable_team_space_in(config_dir: &Path) {
    let cfg = crate::tool_config::ToolConfig {
        team_space: TeamSpaceSettings { enabled: true },
        ..Default::default()
    };
    let json = serde_json::to_vec_pretty(&cfg).expect("serialize tools.json");
    std::fs::write(config_dir.join("tools.json"), json).expect("write tools.json");
}

fn sample_input(title: &str) -> SpaceTaskInput {
    SpaceTaskInput {
        task_uid: Some("tsk_alpha_1".to_string()),
        title: title.to_string(),
        description: "Implement orphan ref backlog".to_string(),
        kind: Some("feature".to_string()),
        status: Some("ready".to_string()),
        priority: Some(1),
        assignee: None,
        labels: vec!["git-native".to_string(), "team".to_string()],
        due_date: Some("2026-12-31".to_string()),
        acceptance_criteria: vec!["Zero working tree mutation".to_string()],
        checklist: vec![
            SpaceChecklistItem {
                id: "chk_1".to_string(),
                text: "Write schema".to_string(),
                done: true,
            },
            SpaceChecklistItem {
                id: "chk_2".to_string(),
                text: "Write merge driver".to_string(),
                done: false,
            },
        ],
        relations: vec![SpaceTaskRelation {
            kind: "blocks".to_string(),
            target_task_uid: "tsk_beta_2".to_string(),
        }],
        pr_links: vec![SpacePrLink {
            url: "https://github.com/bharathvbcr/GitPulse/pull/42".to_string(),
            title: Some("Orphan ref backlog".to_string()),
            state: Some("open".to_string()),
        }],
        repo_hint: Some("bharathvbcr/GitPulse".to_string()),
    }
}

#[test]
fn opt_in_gate_blocks_space_commands_when_disabled() {
    let cfg_dir = tempfile::tempdir().expect("cfg_dir");
    let svc = TeamService::in_dir(cfg_dir.path().to_path_buf());
    assert!(!svc.status().enabled);
    let err = svc
        .create_space("Core", false)
        .expect_err("must fail closed");
    assert!(err.contains("opt-in"));
}

#[test]
fn space_lifecycle_invite_join_and_roster_verification() {
    let cfg_dir = tempfile::tempdir().expect("cfg_dir");
    enable_team_space_in(cfg_dir.path());
    let svc = TeamService::in_dir(cfg_dir.path().to_path_buf());

    let space = svc.create_space("Platform", false).expect("create space");
    assert_eq!(space.name, "Platform");
    assert_eq!(space.role, "owner");

    let bundle = svc
        .create_invite(&space.space_id, Some(3600))
        .expect("create invite");
    assert!(bundle
        .invite_uri
        .as_deref()
        .unwrap()
        .starts_with("waylode://space/join?code="));
    let fp = bundle.admin_fingerprint.clone().expect("fingerprint");

    // Wrong fingerprint must fail closed.
    let bad = svc.join_space(
        &bundle.code,
        Some("0000000000000000000000000000000000000000000000000000000000000000"),
    );
    assert!(bad.is_err());

    // Valid fingerprint succeeds and pins admin.
    let joined = svc
        .join_space(&bundle.code, Some(&fp))
        .expect("join with valid fp");
    assert_eq!(joined.space.space_id, space.space_id);
    assert_eq!(
        joined.pinned_admin_fingerprint.as_deref(),
        Some(fp.as_str())
    );

    // Invite teammate, promote role, verify roster manifest, remove teammate.
    let inv = svc
        .invite_member(&space.space_id, "alice", Some("developer"))
        .expect("invite alice");
    assert_eq!(inv.account.as_deref(), Some("alice"));

    let updated = svc
        .set_member_role(&space.space_id, "alice", "approver")
        .expect("promote alice");
    assert_eq!(updated.role, "approver");

    let roster = svc.list_space_roster(&space.space_id).expect("roster");
    assert!(roster.manifest_verified);
    assert!(roster
        .members
        .iter()
        .any(|m| m.account == "alice" && m.role == "approver"));

    let removed = svc
        .remove_member(&space.space_id, "alice")
        .expect("remove alice");
    assert!(removed.removed);
}

#[test]
fn signed_roster_manifest_detects_tampering_and_validates_assignees() {
    let cfg_dir = tempfile::tempdir().expect("cfg_dir");
    let signing_key = load_or_create_identity_key(cfg_dir.path()).expect("identity key");
    let pub_b64 = encode_verifying_key(&signing_key.verifying_key());
    let mut pinned = BTreeMap::new();
    pinned.insert("admin_1".to_string(), pub_b64.clone());

    let members = vec![
        RosterMember {
            account: "admin_1".to_string(),
            login: "admin".to_string(),
            role: "owner".to_string(),
            public_key_b64: Some(pub_b64),
            joined_at: iso_now_utc(),
        },
        RosterMember {
            account: "eng_2".to_string(),
            login: "eng2".to_string(),
            role: "developer".to_string(),
            public_key_b64: None,
            joined_at: iso_now_utc(),
        },
    ];
    let mut manifest = sign_roster_manifest(
        "spc_test",
        "Core",
        1,
        &iso_now_utc(),
        "admin_1",
        members,
        &signing_key,
    )
    .expect("sign manifest");

    assert!(matches!(
        verify_roster_manifest(&manifest, "spc_test", &pinned),
        RosterVerification::Verified { .. }
    ));
    assert!(
        validate_assignee_against_roster(Some("eng_2"), &manifest, "spc_test", &pinned).is_ok()
    );
    assert!(
        validate_assignee_against_roster(Some("stranger"), &manifest, "spc_test", &pinned).is_err()
    );

    // Tamper with member list -> signature verification fails closed.
    manifest.members.push(RosterMember {
        account: "stranger".to_string(),
        login: "stranger".to_string(),
        role: "developer".to_string(),
        public_key_b64: None,
        joined_at: iso_now_utc(),
    });
    assert!(matches!(
        verify_roster_manifest(&manifest, "spc_test", &pinned),
        RosterVerification::Invalid(_)
    ));
    assert!(
        validate_assignee_against_roster(Some("stranger"), &manifest, "spc_test", &pinned).is_err()
    );
}

#[test]
fn schema_redacts_secrets_and_rejects_local_filesystem_paths() {
    assert!(contains_local_filesystem_path("/Users/alice/src/repo"));
    assert!(contains_local_filesystem_path("C:\\Users\\alice\\repo"));
    assert!(!contains_local_filesystem_path("bharathvbcr/GitPulse"));

    let mut bad_path = sample_input("Fix bug");
    bad_path.description = "Look at /Users/alice/secret/file.rs".to_string();
    assert!(
        build_task_record("spc_1", "tsk_1", &bad_path, "admin_1", &iso_now_utc(), None).is_err()
    );

    let mut with_secret = sample_input("Rotate token");
    with_secret.description = "Token ghp_1234567890abcdef1234567890abcdef1234 leaked".to_string();
    let rec = build_task_record(
        "spc_1",
        "tsk_1",
        &with_secret,
        "admin_1",
        &iso_now_utc(),
        None,
    )
    .expect("redacts secret");
    assert!(!rec.description.contains("ghp_1234567890abcdef"));
    let serialized = serialize_task_for_commit(&rec).expect("serialize clean");
    assert!(!String::from_utf8_lossy(&serialized).contains("ghp_1234567890abcdef"));
}

#[test]
fn orphan_ref_writes_leave_working_tree_and_branches_untouched_and_reject_unknown_assignee() {
    let repo_dir = init_temp_repo();
    let cfg_dir = tempfile::tempdir().expect("cfg_dir");
    enable_team_space_in(cfg_dir.path());
    let svc = TeamService::in_dir(cfg_dir.path().to_path_buf());

    let space = svc.create_space("Backend", false).expect("create space");
    let head_before = resolve_ref_oid(repo_dir.path(), "HEAD").expect("head");
    let main_before = resolve_ref_oid(repo_dir.path(), "refs/heads/main").expect("main");

    // Unrecognized assignee is rejected BEFORE commit.
    let mut bad_assignee = sample_input("Unverified assignee task");
    bad_assignee.assignee = Some("not_in_roster".to_string());
    let err = svc
        .backlog_upsert_task(
            &repo_dir.path().to_string_lossy(),
            &space.space_id,
            bad_assignee,
        )
        .expect_err("must reject unrecognized assignee");
    assert!(err.contains("not a verified member"));

    // Invite alice, then assign to alice -> commits cleanly to orphan ref.
    svc.invite_member(&space.space_id, "alice", Some("developer"))
        .expect("invite alice");
    let mut good = sample_input("Orphan backlog task");
    good.assignee = Some("alice".to_string());
    let created = svc
        .backlog_upsert_task(&repo_dir.path().to_string_lossy(), &space.space_id, good)
        .expect("upsert task");
    assert_eq!(created.assignee.as_deref(), Some("alice"));

    // Verify HEAD, refs/heads/main, and working tree are 100% untouched.
    assert_eq!(
        resolve_ref_oid(repo_dir.path(), "HEAD").expect("head"),
        head_before
    );
    assert_eq!(
        resolve_ref_oid(repo_dir.path(), "refs/heads/main").expect("main"),
        main_before
    );
    let status = crate::engine::git_cli::git_captured(repo_dir.path(), &["status", "--porcelain"])
        .expect("git status");
    assert!(String::from_utf8_lossy(&status.stdout).trim().is_empty());

    // Verify isolated cache lists the task unbound from any local branch.
    let listed = svc
        .backlog_list(&repo_dir.path().to_string_lossy(), &space.space_id, false)
        .expect("list backlog");
    assert!(listed.roster_verified);
    assert_eq!(listed.tasks.len(), 1);
    assert!(listed.tasks[0].assignee_verified);
    assert!(listed.tasks[0].local_binding.is_none());

    // Explicit opt-in local branch binding.
    let binding = svc
        .backlog_bind_local_branch(
            &space.space_id,
            &created.task_uid,
            &repo_dir.path().to_string_lossy(),
            "feat/orphan-backlog",
        )
        .expect("bind branch");
    assert_eq!(binding.branch_name, "feat/orphan-backlog");

    // Archive tombstone + auditable commit history.
    let archived = svc
        .backlog_tombstone_task(
            &repo_dir.path().to_string_lossy(),
            &space.space_id,
            &created.task_uid,
            "archived",
            Some("Completed in milestone 1"),
        )
        .expect("archive task");
    assert_eq!(archived.tombstone.as_ref().unwrap().state, "archived");

    let history = task_commit_history(repo_dir.path(), &space.space_id, &created.task_uid, 10)
        .expect("history");
    assert_eq!(history.len(), 2);
    assert!(history[0].diffs.iter().any(|d| d.field == "tombstone"));
}

#[test]
fn three_way_merge_auto_merges_disjoint_fields_and_blocks_same_field_overwrite() {
    let base = build_task_record(
        "spc_merge",
        "tsk_1",
        &sample_input("Initial title"),
        "alice",
        "2026-12-01T00:00:00Z",
        None,
    )
    .expect("base");

    // Engineer A changes priority + adds label + checks off chk_2.
    let mut ours = base.clone();
    ours.priority = 0;
    ours.labels.push("urgent".to_string());
    ours.checklist[1].done = true;

    // Engineer B changes due_date + adds a new checklist item chk_3.
    let mut theirs = base.clone();
    theirs.due_date = Some("2027-01-15".to_string());
    theirs.checklist.push(SpaceChecklistItem {
        id: "chk_3".to_string(),
        text: "Add docs".to_string(),
        done: false,
    });

    let outcome =
        three_way_merge_task(Some(&base), &ours, &theirs, "alice", "2026-12-02T00:00:00Z");
    assert!(
        outcome.conflicts.is_empty(),
        "disjoint edits must auto-merge"
    );
    assert_eq!(outcome.merged.priority, 0);
    assert_eq!(outcome.merged.due_date.as_deref(), Some("2027-01-15"));
    assert!(outcome.merged.labels.contains(&"urgent".to_string()));
    assert_eq!(outcome.merged.checklist.len(), 3);
    assert!(outcome
        .merged
        .checklist
        .iter()
        .any(|c| c.id == "chk_2" && c.done));

    // Same-field conflict on title + edit-vs-tombstone conflict.
    let mut ours_conflict = base.clone();
    ours_conflict.title = "Title from Alice".to_string();
    let mut theirs_conflict = base.clone();
    theirs_conflict.title = "Title from Bob".to_string();
    let theirs_deleted = apply_tombstone(
        &theirs_conflict,
        "deleted",
        "bob",
        "2026-12-02T00:00:00Z",
        Some("Duplicate"),
    )
    .expect("tombstone");

    let conflict_outcome = three_way_merge_task(
        Some(&base),
        &ours_conflict,
        &theirs_deleted,
        "alice",
        "2026-12-02T00:00:00Z",
    );
    assert!(conflict_outcome
        .conflicts
        .iter()
        .any(|c| c.field == "title"));
    assert!(conflict_outcome
        .conflicts
        .iter()
        .any(|c| c.field == "tombstone"));

    // Resolve conflicts explicitly -> succeeds.
    let resolved = apply_field_resolutions(
        &conflict_outcome,
        &ours_conflict,
        &theirs_deleted,
        &[
            SpaceBacklogFieldResolution {
                task_uid: "tsk_1".to_string(),
                field: "title".to_string(),
                choice: "ours".to_string(),
                custom_json: None,
            },
            SpaceBacklogFieldResolution {
                task_uid: "tsk_1".to_string(),
                field: "tombstone".to_string(),
                choice: "ours".to_string(),
                custom_json: None,
            },
        ],
    )
    .expect("resolve conflicts");
    assert_eq!(resolved.title, "Title from Alice");
    assert!(resolved.tombstone.is_none());
}

#[test]
fn git_orphan_ref_three_way_merge_and_kill_switch_push_fail_closed() {
    let repo_dir = init_temp_repo();
    let remote_dir = tempfile::tempdir().expect("remote");
    crate::test_support::git_in(remote_dir.path(), &["init", "--bare"]);
    crate::test_support::git_in(
        repo_dir.path(),
        &[
            "remote",
            "add",
            "origin",
            &remote_dir.path().to_string_lossy(),
        ],
    );

    let cfg_dir = tempfile::tempdir().expect("cfg_dir");
    enable_team_space_in(cfg_dir.path());
    let svc = TeamService::in_dir(cfg_dir.path().to_path_buf());
    let space = svc.create_space("SyncSpace", false).expect("create space");
    let ref_name = backlog_ref_name(&space.space_id).expect("ref");

    // Base commit on orphan ref.
    let created = svc
        .backlog_upsert_task(
            &repo_dir.path().to_string_lossy(),
            &space.space_id,
            sample_input("Base task"),
        )
        .expect("base task");
    let base_oid = resolve_ref_oid(repo_dir.path(), &ref_name)
        .expect("oid")
        .expect("exists");

    // Create divergent commit B (theirs) parented at base_oid touching due_date.
    let mut theirs_snap: BacklogTreeSnapshot =
        read_tree_snapshot(repo_dir.path(), &base_oid).expect("read base");
    let theirs_task: &mut SpaceTaskRecord = theirs_snap.tasks.get_mut(&created.task_uid).unwrap();
    theirs_task.due_date = Some("2027-02-01".to_string());
    let theirs_ref = format!("refs/waylode/space/{}/remote/origin", space.space_id);
    let theirs_oid = commit_backlog_snapshot(
        repo_dir.path(),
        &theirs_ref,
        &theirs_snap,
        None,
        None,
        &CommitMetadata {
            space_id: &space.space_id,
            action: "update",
            task_uid: Some(&created.task_uid),
            subject: "Set due date offline",
            author_name: "Bob",
            author_email: "bob@example.com",
            roster_account: "bob",
        },
    )
    .expect("commit theirs");

    // Advance ours touching priority (disjoint from due_date).
    let mut ours_input = sample_input("Base task");
    ours_input.priority = Some(0);
    svc.backlog_upsert_task(
        &repo_dir.path().to_string_lossy(),
        &space.space_id,
        ours_input,
    )
    .expect("ours update");

    // Merge via merge_backlog_refs -> note theirs_oid has no common parent here so title/etc match except priority & due_date!
    let merged = merge_backlog_refs(
        repo_dir.path(),
        &space.space_id,
        &theirs_oid,
        &BTreeMap::new(),
        "alice",
        "Alice",
        "alice@example.com",
        &iso_now_utc(),
        None,
        None,
    )
    .expect("merge");
    // Without common ancestor, priority (0 vs 1) and due_date (2026-12-31 vs 2027-02-01) conflict safely instead of silently overwriting!
    assert!(!merged.merged);
    assert_eq!(merged.conflicts.len(), 1);

    // Pause Space kill switch -> backlog_push MUST fail closed.
    svc.pause_space(&space.space_id, Some("Incident freeze"))
        .expect("pause space");
    let push_err = svc
        .backlog_push(
            &repo_dir.path().to_string_lossy(),
            &space.space_id,
            Some("origin"),
        )
        .expect_err("push must fail closed when paused");
    assert!(push_err.contains("paused"));

    // Resume Space kill switch -> backlog_push succeeds.
    svc.resume_space(&space.space_id).expect("resume space");
    let pushed = svc
        .backlog_push(
            &repo_dir.path().to_string_lossy(),
            &space.space_id,
            Some("origin"),
        )
        .expect("push after resume");
    assert_eq!(pushed.status, "pushed");
    let _ = verifying_key_fingerprint(
        &load_or_create_identity_key(cfg_dir.path())
            .unwrap()
            .verifying_key(),
    );
}

#[test]
fn cross_machine_signed_invite_and_readonly_role_and_snapshot_validation() {
    // 1. Cross-machine join: Machine A mints an invite, Machine B (completely
    //    separate config dir) joins using only the signed token + fingerprint.
    let admin_cfg = tempfile::tempdir().expect("admin_cfg");
    let peer_cfg = tempfile::tempdir().expect("peer_cfg");
    enable_team_space_in(admin_cfg.path());
    enable_team_space_in(peer_cfg.path());
    let admin_svc = TeamService::in_dir(admin_cfg.path().to_path_buf());
    let peer_svc = TeamService::in_dir(peer_cfg.path().to_path_buf());

    let space = admin_svc
        .create_space("CrossMachine", false)
        .expect("create space");
    let bundle = admin_svc
        .create_invite(&space.space_id, Some(3600))
        .expect("mint invite");
    let fp = bundle.admin_fingerprint.as_deref().expect("fp");

    // Wrong fingerprint fails closed on Machine B.
    assert!(peer_svc
        .join_space(
            &bundle.code,
            Some("ffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffff")
        )
        .is_err());

    // Valid token + fingerprint succeeds on Machine B without shared state.
    let joined = peer_svc
        .join_space(&bundle.code, Some(fp))
        .expect("cross-machine join");
    assert_eq!(joined.space.space_id, space.space_id);
    assert_eq!(joined.space.name, "CrossMachine");

    // Replay of the same token on Machine B is rejected.
    assert!(peer_svc.join_space(&bundle.code, Some(fp)).is_err());

    // 2. Targeted read-only (auditor) invite enforced across upsert, tombstone,
    //    merge, and push.
    let auditor_cfg = tempfile::tempdir().expect("auditor_cfg");
    enable_team_space_in(auditor_cfg.path());
    let auditor_svc = TeamService::in_dir(auditor_cfg.path().to_path_buf());
    let targeted = admin_svc
        .invite_member(&space.space_id, "auditor_1", Some("auditor"))
        .expect("invite auditor");
    let auditor_token = targeted.code.as_deref().expect("targeted token");
    let auditor_join = auditor_svc
        .join_space(auditor_token, Some(fp))
        .expect("auditor join");
    assert_eq!(auditor_join.space.role, "auditor");

    let repo_dir = init_temp_repo();
    let repo_str = repo_dir.path().to_string_lossy().into_owned();
    let created = admin_svc
        .backlog_upsert_task(&repo_str, &space.space_id, sample_input("Admin task"))
        .expect("admin upsert");

    assert!(auditor_svc
        .backlog_tombstone_task(
            &repo_str,
            &space.space_id,
            &created.task_uid,
            "archived",
            None
        )
        .is_err());
    assert!(auditor_svc
        .backlog_merge_ref(&repo_str, &space.space_id, "HEAD", None, None)
        .is_err());
    assert!(auditor_svc
        .backlog_push(&repo_str, &space.space_id, Some("origin"))
        .is_err());

    // 3. Stale expected_ours_oid returns fresh conflicts instead of applying stale choices.
    let ref_name = backlog_ref_name(&space.space_id).expect("ref");
    let ours_oid_1 = resolve_ref_oid(repo_dir.path(), &ref_name)
        .expect("oid")
        .expect("exists");
    let mut theirs_snap = read_tree_snapshot(repo_dir.path(), &ours_oid_1).expect("read");
    theirs_snap.tasks.get_mut(&created.task_uid).unwrap().title = "Peer title".to_string();
    let theirs_ref = format!("refs/waylode/space/{}/remote/peer", space.space_id);
    let theirs_oid = commit_backlog_snapshot(
        repo_dir.path(),
        &theirs_ref,
        &theirs_snap,
        None,
        None,
        &CommitMetadata {
            space_id: &space.space_id,
            action: "update",
            task_uid: Some(&created.task_uid),
            subject: "Peer edit",
            author_name: "Peer",
            author_email: "peer@example.com",
            roster_account: "peer",
        },
    )
    .expect("commit theirs");

    // Advance ours locally so ours_oid_1 is now stale.
    let mut updated_input = sample_input("Updated local title");
    updated_input.task_uid = Some(created.task_uid.clone());
    admin_svc
        .backlog_upsert_task(&repo_str, &space.space_id, updated_input)
        .expect("advance ours");

    let stale_res = admin_svc
        .backlog_merge_ref(
            &repo_str,
            &space.space_id,
            &theirs_oid,
            Some(vec![SpaceBacklogFieldResolution {
                task_uid: created.task_uid.clone(),
                field: "title".to_string(),
                choice: "ours".to_string(),
                custom_json: None,
            }]),
            Some(&ours_oid_1),
        )
        .expect("stale expected_ours_oid returns fresh preview");
    assert!(!stale_res.merged);
    assert!(!stale_res.conflicts.is_empty());
}
