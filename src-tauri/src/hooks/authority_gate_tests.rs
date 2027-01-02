// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

use super::super::run_collision_guard;
use super::*;
use crate::engine::agent_bus::{
    create_work_handoff, now_epoch_ms, transition_work_handoff_as, upsert_peer, AuthorityRequest,
    HandoffActor, HandoffStatus, MessageOrigin, PeerUpsert, WorkHandoffOffer,
};
use crate::test_support::{git_in, git_repo, trust_repo};

const WORKER: &str = "claude:worker";

struct Limited {
    dir: tempfile::TempDir,
    session: String,
}

impl Limited {
    /// A session that accepted a handoff with these limits.
    fn to(paths: &[&str], read_only: bool) -> Self {
        let dir = git_repo();
        trust_repo(dir.path());
        let mark = dir.path().file_name().unwrap().to_string_lossy();
        let limited = Self {
            session: format!("sid-{}", mark.trim_start_matches('.')),
            dir,
        };
        let base = PeerUpsert {
            peer_id: Some(WORKER.into()),
            provider: "claude".into(),
            surface: "external_cli".into(),
            provider_session_id: Some(limited.session.clone()),
            worktree_path: limited.repo(),
            ..Default::default()
        };
        upsert_peer(&limited.repo(), base).unwrap();
        let offer = WorkHandoffOffer {
            handoff_id: Some("h-1".into()),
            title: "title".into(),
            summary: "summary".into(),
            from_peer: "claude:lead".into(),
            to_peer: WORKER.into(),
            authority: Some(AuthorityRequest {
                paths: Some(paths.iter().map(ToString::to_string).collect()),
                read_only: Some(read_only),
                ttl_minutes: None,
            }),
            ..Default::default()
        };
        create_work_handoff(&limited.repo(), MessageOrigin::Agent, offer).unwrap();
        limited.step(HandoffStatus::Accepted);
        limited
    }

    fn repo(&self) -> String {
        self.dir.path().to_str().unwrap().to_string()
    }

    fn step(&self, next: HandoffStatus) {
        let who = HandoffActor {
            peer_id: WORKER.into(),
            session_id: Some(self.session.clone()),
            proven: true,
        };
        let origin = MessageOrigin::Agent;
        transition_work_handoff_as(&self.repo(), origin, &who, "h-1", next, None, None).unwrap();
    }

    fn edit(&self, cwd: &Path, file: &str) -> HookInput {
        HookInput {
            hook_event_name: PRE_TOOL_USE.into(),
            tool_name: "Edit".into(),
            session_id: self.session.clone(),
            cwd: cwd.to_str().unwrap().into(),
            file_path: file.into(),
            ..Default::default()
        }
    }

    /// Why an edit from the repository's own folder is refused, if it is.
    fn refused(&self, file: &str) -> Option<String> {
        refusal_of(&judge(&self.edit(self.dir.path(), file)))
    }

    fn rewrite(&self, change: impl FnOnce(&mut serde_json::Value)) {
        let path = self.dir.path().join(".git/gitpulse/lanes/handoffs.json");
        let mut state: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        change(&mut state["handoffs"][0]);
        std::fs::write(&path, state.to_string()).unwrap();
    }
}

fn refusal_of(output: &HookOutput) -> Option<String> {
    let specific = output.hook_specific_output.as_ref()?;
    assert_eq!(
        specific.permission_decision,
        Some(PermissionDecision::Deny),
        "it refuses or says nothing"
    );
    specific.permission_decision_reason.clone()
}

#[test]
fn a_session_under_a_limited_handoff_edits_what_it_was_given_and_nothing_else() {
    let limited = Limited::to(&["src"], false);
    let root = limited.dir.path();
    std::fs::create_dir(root.join("docs")).unwrap();
    for file in [
        "src/a.rs".to_string(),
        "src/new/deep/b.rs".to_string(),
        format!("{}/src/a.rs", root.display()),
        "docs/../src/a.rs".to_string(),
    ] {
        assert_eq!(limited.refused(&file), None, "{file}");
    }
    for file in [
        "a.rs".to_string(),
        "src2/a.rs".to_string(),
        "src/../a.rs".to_string(),
        "src/../../a.rs".to_string(),
        "/etc/hosts".to_string(),
        "no/such/folder/a.rs".to_string(),
    ] {
        let why = limited.refused(&file).expect(&file);
        assert!(why.contains("h-1") && why.contains("src"), "{why}");
        assert!(why.contains("'complete'"), "how to end it: {why}");
    }
    // Not this session's limit.
    let mut other = limited.edit(root, "a.rs");
    other.session_id = "another-session".into();
    assert!(judge(&other).is_silent());
    limited.step(HandoffStatus::Failed);
    assert_eq!(limited.refused("a.rs"), None, "the handoff is over");
}

#[test]
fn a_read_only_handoff_and_a_blocked_one_allow_no_edit() {
    let review = Limited::to(&[], true);
    assert!(review.refused("src/a.rs").unwrap().contains("read-only"));
    let limited = Limited::to(&["src"], false);
    limited.step(HandoffStatus::Blocked);
    assert!(limited.refused("src/a.rs").unwrap().contains("'progress'"));
    limited.step(HandoffStatus::InProgress);
    assert_eq!(limited.refused("src/a.rs"), None);
}

/// The limit is a term of the work, not a question: a mode that answers every question does not
/// lift it.
#[test]
fn the_edit_guard_refuses_it_in_a_mode_that_stops_asking_too() {
    let limited = Limited::to(&["src"], false);
    for mode in ["default", "acceptEdits", "bypassPermissions", "dontAsk"] {
        let mut input = limited.edit(limited.dir.path(), "a.rs");
        input.permission_mode = mode.into();
        let why = refusal_of(&run_collision_guard(&input));
        assert!(why.is_some_and(|why| why.contains("h-1")), "{mode}");
    }
}

#[cfg(unix)]
#[test]
fn a_link_is_judged_as_what_it_leads_to() {
    use std::os::unix::fs::symlink;
    let limited = Limited::to(&["src"], false);
    let root = limited.dir.path();
    for folder in ["src", "docs"] {
        std::fs::create_dir_all(root.join(folder)).unwrap();
    }
    let outside = tempfile::tempdir().unwrap();
    symlink(root.join("docs"), root.join("src/docs")).unwrap();
    symlink(outside.path(), root.join("src/out")).unwrap();
    symlink(root.join("docs/target.md"), root.join("src/file.md")).unwrap();
    symlink(root.join("src"), root.join("way-in")).unwrap();
    for file in ["src/docs/a.md", "src/out/a.md", "src/file.md"] {
        assert!(limited.refused(file).is_some(), "{file} leads out of src");
    }
    assert_eq!(limited.refused("way-in/a.rs"), None, "it leads into src");
}

#[test]
fn a_session_keeps_its_limit_in_another_worktree_and_from_another_folder() {
    let limited = Limited::to(&["src"], false);
    let root = limited.dir.path();
    let beside = tempfile::tempdir().unwrap();
    let lane = beside.path().join("lane");
    let lane_at = lane.to_str().unwrap();
    git_in(root, &["worktree", "add", "-q", "-b", "lane", lane_at]);
    let judged = |cwd: &Path, file: &str| refusal_of(&judge(&limited.edit(cwd, file)));
    assert_eq!(judged(&lane, "src/a.rs"), None);
    assert!(judged(&lane, "a.rs").is_some());
    assert!(judged(root, &format!("{lane_at}/a.rs")).is_some());
    assert_eq!(judged(root, &format!("{lane_at}/src/a.rs")), None);
    let in_root = format!("{}/a.rs", root.display());
    assert!(judged(beside.path(), &in_root).is_some(), "from outside");
    // Another repository is outside what it was given, `src` there or not.
    let other = git_repo();
    let in_other = format!("{}/src/a.rs", other.path().display());
    assert!(judged(root, &in_other).is_some());
}

#[test]
fn a_limit_whose_time_has_passed_refuses_nothing() {
    let limited = Limited::to(&["src"], false);
    assert!(limited.refused("a.rs").is_some());
    limited.rewrite(|row| row["authority"]["expires_at_ms"] = (now_epoch_ms() - 1).into());
    assert_eq!(limited.refused("a.rs"), None);
}

/// A build without limits writes the record back without its authority. Nothing is made up for it.
#[test]
fn a_record_an_older_build_stripped_refuses_nothing() {
    let limited = Limited::to(&["src"], false);
    limited.rewrite(|row| {
        row.as_object_mut().unwrap().remove("authority");
    });
    assert!(judge(&limited.edit(limited.dir.path(), "a.rs")).is_silent());
}

#[test]
fn limits_that_cannot_be_read_let_the_edit_through_and_say_so_once() {
    let limited = Limited::to(&["src"], false);
    let path = limited.dir.path().join(".git/gitpulse/lanes/handoffs.json");
    std::fs::write(&path, "{").unwrap();
    let input = limited.edit(limited.dir.path(), "a.rs");
    let first = judge(&input);
    assert!(first.hook_specific_output.is_none(), "no decision");
    let note = first.system_message.expect("it is said");
    assert!(note.contains("could not check"), "{note}");
    assert!(judge(&input).is_silent(), "once in a session");
}

/// Codex sends one call for all files of a patch, and names them only in its text.
#[test]
fn every_file_of_a_patch_is_held_to_the_limit() {
    let limited = Limited::to(&["src"], false);
    let root = limited.dir.path();
    let patched = |text: &str| {
        let mut input = limited.edit(root, "");
        input.tool_name = "apply_patch".into();
        input.command = format!("*** Begin Patch\n{text}\n*** End Patch");
        refusal_of(&judge(&input))
    };
    let inside = "*** Add File: src/a.rs\n+x\n*** Update File: src/b.rs\n@@\n-a\n+b";
    assert_eq!(patched(inside), None);
    for outside in [
        "*** Add File: a.rs\n+x",
        "*** Delete File: docs/a.md",
        "*** Update File: src/b.rs\n*** Move to: b.rs\n@@",
        "*** Update File: ../other/a.rs\n@@",
    ] {
        assert!(patched(outside).is_some(), "{outside}");
        let both = format!("{inside}\n{outside}");
        assert!(patched(&both).is_some(), "{both}");
    }
    // What it adds to a file is not a name.
    assert_eq!(patched("*** Add File: src/a.md\n+*** Add File: b.rs"), None);
    // Nor is the unchanged text of a file that shows a patch.
    let shown = "*** Update File: src/b.md\n@@\n *** Update File: a.rs\n-a\n+b";
    assert_eq!(patched(shown), None);
    for outside in [
        format!("{shown}\n*** Update File: a.rs\n@@\n-a\n+b"),
        "*** Update File: src/b.md\n*** Move to: b.md\n@@\n-a\n+b".to_string(),
        "*** Add File: src/a.md\n+x\n *** Update File: a.rs\n@@\n-a\n+b".to_string(),
        format!("{shown}\n*** Delete File: src/c.md\n *** Delete File: a.rs"),
    ] {
        assert!(patched(&outside).is_some(), "{outside}");
    }
    let many: Vec<String> = (0..=MAX_PATCH_FILES)
        .map(|n| format!("*** Add File: src/{n}.rs\n+x"))
        .collect();
    assert_eq!(patched(&many[1..].join("\n")), None);
    assert!(patched(&many.join("\n")).is_some(), "more than are judged");
}
