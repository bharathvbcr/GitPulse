// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Why a step failed, for the app.

use super::*;
use crate::trace::report::{failure_analysis, Selectors};

/// Ranks what may have made a step fail. Reads only.
///
/// At most one of `campaign_id` (with the step's `node_id`), `handoff_id`, `session_id` and
/// `event_ulid` names the failure; none is the newest one. The answer is the one
/// [`crate::trace::report`] describes, and `src/lib/trace/failureAnalysis.ts` reads it field by
/// field. A suspect in it is a suspect: only replays make it `supported` or `refuted`.
#[tauri::command(async)]
pub async fn cmd_failure_analysis(
    repo_path: String,
    campaign_id: Option<String>,
    node_id: Option<String>,
    handoff_id: Option<String>,
    session_id: Option<String>,
    event_ulid: Option<String>,
) -> Result<serde_json::Value, IpcError> {
    off_thread(move || {
        // Here as well as in the analyzer, which answers with text: the refusal of a repository
        // nobody approved keeps its kind, and the app offers to approve it.
        let repo = validate_repo(&repo_path)?;
        let selectors = Selectors {
            event_ulid,
            session_id,
            // The app asks about no single subagent.
            subagent_id: None,
            handoff_id,
            campaign_id,
            node_id,
        };
        failure_analysis(&repo.to_string_lossy(), selectors).map_err(CommandError::from)
    })
    .await
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::campaigns::dag::{
        save_supervisor, CampaignDag, CampaignDagSupervisor, CampaignNode, NodeRole, NodeStatus,
    };
    use crate::ipc_error::IpcErrorKind;
    use serde_json::{json, Value};

    /// A campaign whose author step passed and whose verifier failed with `error`.
    fn failed_campaign(repo: &str, error: &str) {
        let node = |id: &str, after: &[&str], role| {
            let after = after.iter().map(ToString::to_string).collect();
            CampaignNode::new(id, id, after, "claude", role)
        };
        let mut supervisor = CampaignDagSupervisor::new(CampaignDag {
            id: "camp-1".into(),
            title: "Change".into(),
            repo_path: repo.into(),
            base_oid: "a".repeat(40),
            max_concurrency: 1,
            nodes: vec![
                node("impl", &[], NodeRole::Author),
                node("verify", &["impl"], NodeRole::Verifier),
            ],
            created_at_ms: 1,
            updated_at_ms: 1,
        })
        .expect("a campaign");
        supervisor.dag.nodes[0].status = NodeStatus::Passed;
        supervisor.dag.nodes[0].finished_at_ms = Some(5);
        supervisor.dag.nodes[1].status = NodeStatus::Failed;
        supervisor.dag.nodes[1].finished_at_ms = Some(9);
        supervisor.dag.nodes[1].error = Some(error.into());
        save_supervisor(&supervisor).expect("save");
    }

    fn step(repo: &str, campaign: &str, node: Option<&str>) -> Result<Value, IpcError> {
        tauri::async_runtime::block_on(cmd_failure_analysis(
            repo.into(),
            Some(campaign.into()),
            node.map(Into::into),
            None,
            None,
            None,
        ))
    }

    #[test]
    fn a_failed_campaign_step_gets_suspects_and_gaps_and_no_secret() {
        let dir = crate::test_support::git_repo();
        let repo = validate_repo(&dir.path().to_string_lossy()).expect("a repository");
        let repo = repo.to_string_lossy();
        let secret = format!("ghp_{}", "a1B2".repeat(9));
        failed_campaign(&repo, &format!("login --token {secret} was refused"));

        let answer = step(&repo, "camp-1", Some("verify")).expect("an answer");
        assert_eq!(answer["ok"], true);
        assert_eq!(answer["failure"]["step"], "campaign:camp-1/verify");
        assert_eq!(answer["failure"]["outcome"], "failed");
        // The step before it is a suspect, found by reading and so no more than that.
        assert_eq!(answer["suspects"][0]["step"], "campaign:camp-1/impl");
        assert_eq!(answer["suspects"][0]["status"], "suspected");
        assert!(answer["gaps"]
            .as_array()
            .is_some_and(|gaps| !gaps.is_empty()));
        assert!(!answer.to_string().contains(&secret), "{answer:#}");
        // Asking makes no ledger.
        assert!(!crate::ledger::is_initialised(&repo));
    }

    #[test]
    fn what_cannot_be_examined_is_an_error_or_says_that_there_is_nothing() {
        let dir = crate::test_support::git_repo();
        let repo = dir.path().to_string_lossy().into_owned();
        let missing = step(&repo, "camp-1", None).expect_err("no such campaign");
        assert!(missing.to_string().contains("there is no campaign"));
        failed_campaign(&repo, "the tests fail");
        let missing = step(&repo, "camp-1", Some("nope")).expect_err("no such step");
        assert!(missing.to_string().contains("has no step nope"));

        let two = tauri::async_runtime::block_on(cmd_failure_analysis(
            repo.clone(),
            Some("camp-1".into()),
            None,
            Some("ho-1".into()),
            None,
            None,
        ));
        assert!(two.is_err());

        let nothing = tauri::async_runtime::block_on(cmd_failure_analysis(
            repo, None, None, None, None, None,
        ))
        .expect("an answer");
        assert_eq!(nothing["available"], false);
        assert_eq!(nothing["failure"], json!(null));
        assert!(nothing["note"].is_string());
    }

    #[test]
    fn a_step_that_never_ran_is_said_to_and_has_no_replay() {
        let dir = crate::test_support::git_repo();
        let repo = validate_repo(&dir.path().to_string_lossy()).expect("a repository");
        let repo = repo.to_string_lossy();
        let node = |id: &str, after: &[&str], role, status| {
            let after = after.iter().map(ToString::to_string).collect();
            let mut node = CampaignNode::new(id, id, after, "claude", role);
            node.status = status;
            node
        };
        let supervisor = CampaignDagSupervisor::new(CampaignDag {
            id: "camp-2".into(),
            title: "Change".into(),
            repo_path: repo.to_string(),
            base_oid: "a".repeat(40),
            max_concurrency: 1,
            nodes: vec![
                node("impl", &[], NodeRole::Author, NodeStatus::Failed),
                node("verify", &["impl"], NodeRole::Verifier, NodeStatus::Blocked),
            ],
            created_at_ms: 1,
            updated_at_ms: 1,
        })
        .expect("a campaign");
        save_supervisor(&supervisor).expect("save");

        let answer = step(&repo, "camp-2", Some("verify")).expect("an answer");
        assert_eq!(answer["failure"]["never_ran"], true, "{answer:#}");
        let trial = crate::trace::report::NewTrial {
            failure: "campaign:camp-2/verify".into(),
            changed: "code".into(),
            baseline: true,
            passed: true,
            run: "r1".into(),
            recorded_by: "claude-a".into(),
            ..Default::default()
        };
        let refused = crate::trace::report::record_replay(&repo, trial).expect_err("never ran");
        assert!(refused.contains("never ran"), "{refused}");
        assert!(!crate::ledger::is_initialised(&repo));
    }

    /// Panics where `real` lacks a member of `read`, or has another type there. A null says nothing.
    fn covers(real: &Value, read: &Value, at: &str) {
        match (real, read) {
            (Value::Null, _) | (_, Value::Null) => {}
            (Value::Object(real), Value::Object(read)) => {
                for (name, read) in read {
                    let real = real
                        .get(name)
                        .unwrap_or_else(|| panic!("{at}.{name} is gone"));
                    covers(real, read, &format!("{at}.{name}"));
                }
            }
            (Value::Array(real), Value::Array(read)) => {
                let (Some(real), Some(read)) = (real.first(), read.first()) else {
                    panic!("{at} is empty, so nothing is compared");
                };
                covers(real, read, &format!("{at}[0]"));
            }
            (real, read) => assert_eq!(
                std::mem::discriminant(real),
                std::mem::discriminant(read),
                "{at}"
            ),
        }
    }

    /// The fixture that the frontend's reader is tested with has the members of a real answer.
    #[test]
    fn the_answer_has_the_members_the_frontend_reads() {
        use crate::trace::collect::tests::Repo;
        use crate::trace::inputs::InputKind;
        use crate::trace::report::{record_replay, NewTrial};

        let repo = Repo::new();
        repo.sees(0, "A", &[(InputKind::Memory, "first")]);
        repo.command(1, "A", "step 1", true);
        repo.sees(2, "A", &[(InputKind::Memory, "second")]);
        let failed = repo.command(4, "A", "step 4", false);
        repo.error(4, "A", "schema_validation");
        let trial = NewTrial {
            failure: failed.clone(),
            changed: "memory".into(),
            passed: true,
            run: "r1".into(),
            recorded_by: "claude-a".into(),
            ..NewTrial::default()
        };
        record_replay(&repo.path, trial).expect("recorded");

        let answer = tauri::async_runtime::block_on(cmd_failure_analysis(
            repo.path.clone(),
            None,
            None,
            None,
            None,
            Some(failed),
        ))
        .expect("an answer");
        let fixture = include_str!("../../../src/lib/trace/failureAnalysis.fixture.json");
        let fixture: Value = serde_json::from_str(fixture).expect("json");
        for name in ["failure", "first_divergence"] {
            assert!(answer[name].is_object(), "{answer:#}");
        }
        assert!(answer["trials"][0]["needed"].is_object(), "{answer:#}");
        covers(&answer, &fixture, "answer");
    }

    #[test]
    fn a_repository_nobody_approved_is_refused_with_its_kind() {
        use crate::procguard::LockedSpawn;
        let dir = tempfile::TempDir::new().expect("tempdir");
        // Not `test_support::git_in`: its `init` approves the repository.
        let init = crate::test_support::pinned_git_command()
            .args(["init", "-q"])
            .arg(dir.path())
            .status_locked()
            .expect("git init");
        assert!(init.success());
        // A plain repository opens without approval; this one names a program.
        crate::test_support::name_a_program(dir.path());
        let refused = step(&dir.path().to_string_lossy(), "camp-1", None).expect_err("refused");
        assert_eq!(
            refused.kind,
            IpcErrorKind::RepositoryTrustRequired,
            "{refused}"
        );
    }
}
