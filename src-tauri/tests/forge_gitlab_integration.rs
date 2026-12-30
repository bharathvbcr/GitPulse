// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Recorded-fixture integration tests for [`GitLabProvider`], [`BitbucketProvider`],
//! and [`ForgeCapabilities`]. Runs with zero network access against recorded
//! GitLab REST v4 JSON payloads.

#[path = "../src/test_support/env.rs"]
mod hermetic_env;

use http::Method;
use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
use std::time::Instant;
use waylode_lib::github::forge::bitbucket::BitbucketProvider;
use waylode_lib::github::forge::gitlab::{GitLabProvider, GitLabTransport};
use waylode_lib::github::forge::{
    ForgeCapabilities, ForgeCreatePrInput, ForgeHttpResponse, ForgeKind, ForgeMergePrInput,
    ForgeProvider, ForgePullRequest, ForgeRepoRef,
};
use waylode_lib::github::{PrMergeMethod, PullRequestInfo};
use waylode_lib::ipc_error::CommandError;

#[derive(Debug, Clone)]
struct RecordedRequest {
    method: Method,
    suffix: String,
    body: Option<serde_json::Value>,
}

struct MockGitLabTransport {
    responses: Mutex<VecDeque<ForgeHttpResponse>>,
    requests: Mutex<Vec<RecordedRequest>>,
}

impl MockGitLabTransport {
    fn new(responses: Vec<ForgeHttpResponse>) -> Arc<Self> {
        Arc::new(Self {
            responses: Mutex::new(responses.into()),
            requests: Mutex::new(Vec::new()),
        })
    }

    fn recorded(&self) -> Vec<RecordedRequest> {
        self.requests.lock().unwrap().clone()
    }
}

impl GitLabTransport for MockGitLabTransport {
    fn request(
        &self,
        _repo: &ForgeRepoRef,
        method: Method,
        suffix: &str,
        _require_auth: bool,
        json_body: Option<&serde_json::Value>,
    ) -> Result<ForgeHttpResponse, CommandError> {
        self.requests.lock().unwrap().push(RecordedRequest {
            method,
            suffix: suffix.to_string(),
            body: json_body.cloned(),
        });
        self.responses
            .lock()
            .unwrap()
            .pop_front()
            .ok_or_else(|| CommandError::from("MockGitLabTransport ran out of recorded responses"))
    }
}

fn gitlab_repo() -> ForgeRepoRef {
    ForgeRepoRef {
        kind: ForgeKind::GitLab,
        host: "gitlab.com".to_string(),
        owner: "acme/platform".to_string(),
        name: "core".to_string(),
        full_path: "acme/platform/core".to_string(),
    }
}

fn bitbucket_repo() -> ForgeRepoRef {
    ForgeRepoRef {
        kind: ForgeKind::Bitbucket,
        host: "bitbucket.org".to_string(),
        owner: "acme".to_string(),
        name: "core".to_string(),
        full_path: "acme/core".to_string(),
    }
}

fn recorded_mr_json(head_sha: &str) -> Vec<u8> {
    serde_json::json!({
        "iid": 42,
        "title": "feat: native GitLab MR lifecycle",
        "description": "Adds native MR diff, approve, and merge.",
        "state": "opened",
        "source_branch": "feat/gitlab-mr",
        "target_branch": "main",
        "web_url": "https://gitlab.com/acme/platform/core/-/merge_requests/42",
        "draft": false,
        "work_in_progress": false,
        "sha": head_sha,
        "diff_refs": {
            "base_sha": "0000000000000000000000000000000000000001",
            "head_sha": head_sha,
            "start_sha": "0000000000000000000000000000000000000001"
        },
        "has_conflicts": false,
        "changes_count": "2",
        "detailed_merge_status": "mergeable",
        "created_at": "2026-01-01T00:00:00Z",
        "updated_at": "2026-01-02T00:00:00Z",
        "author": { "username": "ada" },
        "head_pipeline": {
            "id": 901,
            "status": "success",
            "ref": "feat/gitlab-mr",
            "sha": head_sha,
            "web_url": "https://gitlab.com/acme/platform/core/-/pipelines/901",
            "created_at": "2026-01-02T00:00:00Z",
            "updated_at": "2026-01-02T00:02:00Z"
        }
    })
    .to_string()
    .into_bytes()
}

fn ok_response(body: Vec<u8>) -> ForgeHttpResponse {
    ForgeHttpResponse {
        status: 200,
        body,
        next_page: None,
        total_count: None,
    }
}

#[test]
fn capability_matrix_matches_gitlab_bitbucket_and_github_profiles() {
    let gl = GitLabProvider::new();
    let bb = BitbucketProvider::new();

    assert_eq!(gl.capabilities(), ForgeCapabilities::gitlab());
    assert!(gl.capabilities().view_detail);
    assert!(gl.capabilities().view_diff);
    assert!(gl.capabilities().create);
    assert!(gl.capabilities().approve);
    assert!(gl.capabilities().merge);
    assert!(!gl.capabilities().inline_threads);
    assert!(!gl.capabilities().check_logs);
    assert!(!gl.capabilities().update_branch);

    assert_eq!(bb.capabilities(), ForgeCapabilities::bitbucket());
    assert!(!bb.capabilities().view_detail);
    assert!(!bb.capabilities().view_diff);
    assert!(!bb.capabilities().create);
    assert!(!bb.capabilities().approve);
    assert!(!bb.capabilities().merge);

    // Unsupported Bitbucket lifecycle methods fail cleanly with descriptive errors.
    let repo = bitbucket_repo();
    assert!(bb.view_pull_request(&repo, 1).is_err());
    assert!(bb.fetch_pull_request_diff(&repo, 1).is_err());
    assert!(bb.approve_pull_request(&repo, 1, "abc1234").is_err());
    assert!(bb
        .merge_pull_request(
            &repo,
            1,
            &ForgeMergePrInput {
                head_oid: "abc1234".into(),
                method: PrMergeMethod::Squash,
                delete_branch: false,
            }
        )
        .is_err());

    // ForgePullRequest -> PullRequestInfo preserves head_oid.
    let info: PullRequestInfo = ForgePullRequest {
        number: 7,
        title: "Test".into(),
        state: "OPEN".into(),
        head_ref: "feat/x".into(),
        base_ref: "main".into(),
        url: "https://gitlab.com/acme/core/-/merge_requests/7".into(),
        is_draft: false,
        ci_status: "success".into(),
        created_at: String::new(),
        updated_at: String::new(),
        author: "ada".into(),
        head_oid: "deadbeef1234567890deadbeef1234567890dead".into(),
    }
    .into();
    assert_eq!(info.head_oid, "deadbeef1234567890deadbeef1234567890dead");
}

#[test]
fn gitlab_full_lifecycle_all_four_actions_and_repeated_run_spread() {
    let head_sha = "abcdef1234567890abcdef1234567890abcdef12";
    let repo = gitlab_repo();
    let diffs_json = serde_json::json!([
        {
            "old_path": "src/lib.rs",
            "new_path": "src/lib.rs",
            "new_file": false,
            "renamed_file": false,
            "deleted_file": false,
            "diff": "@@ -1,2 +1,3 @@\n fn main() {}\n+fn helper() {}\n"
        }
    ])
    .to_string()
    .into_bytes();

    let mut durations_us = Vec::new();
    for _ in 0..5 {
        let start = Instant::now();
        let mock = MockGitLabTransport::new(vec![
            // 1. create_pull_request -> POST merge_requests (201)
            ForgeHttpResponse {
                status: 201,
                body: recorded_mr_json(head_sha),
                next_page: None,
                total_count: None,
            },
            // 2. view_pull_request -> GET merge_requests/42
            ok_response(recorded_mr_json(head_sha)),
            // 3. fetch_pull_request_diff -> GET diffs + GET merge_requests/42
            ok_response(diffs_json.clone()),
            ok_response(recorded_mr_json(head_sha)),
            // 4. approve_pull_request -> GET merge_requests/42 + POST approve
            ok_response(recorded_mr_json(head_sha)),
            ok_response(br#"{"id":42,"iid":42,"approved":true}"#.to_vec()),
            // 5. merge_pull_request -> GET merge_requests/42 + PUT merge
            ok_response(recorded_mr_json(head_sha)),
            ok_response(recorded_mr_json(head_sha)),
        ]);
        let provider = GitLabProvider::with_transport(mock.clone());

        let created = provider
            .create_pull_request(
                &repo,
                &ForgeCreatePrInput {
                    title: "feat: native GitLab MR lifecycle".into(),
                    body: "Summary".into(),
                    source_branch: "feat/gitlab-mr".into(),
                    target_branch: "main".into(),
                    draft: true,
                    labels: vec!["forge".into()],
                },
            )
            .unwrap();
        assert_eq!(created.number, 42);
        assert_eq!(created.head_oid, head_sha);

        let detail = provider.view_pull_request(&repo, 42).unwrap();
        assert_eq!(detail.head_oid, head_sha);
        assert_eq!(detail.ci_status, "success");
        assert_eq!(detail.mergeable, "MERGEABLE");

        let diff = provider.fetch_pull_request_diff(&repo, 42).unwrap();
        assert_eq!(diff.head_oid, head_sha);
        assert!(diff.patch.contains("diff --git a/src/lib.rs b/src/lib.rs"));

        provider
            .approve_pull_request(&repo, 42, &diff.head_oid)
            .unwrap();

        provider
            .merge_pull_request(
                &repo,
                42,
                &ForgeMergePrInput {
                    head_oid: diff.head_oid.clone(),
                    method: PrMergeMethod::Squash,
                    delete_branch: true,
                },
            )
            .unwrap();

        let reqs = mock.recorded();
        assert_eq!(reqs.len(), 8);
        assert_eq!(reqs[0].method, Method::POST);
        assert_eq!(reqs[0].suffix, "merge_requests");
        assert_eq!(
            reqs[0].body.as_ref().unwrap()["title"],
            "Draft: feat: native GitLab MR lifecycle"
        );
        assert_eq!(reqs[5].method, Method::POST);
        assert_eq!(reqs[5].suffix, "merge_requests/42/approve");
        assert_eq!(reqs[5].body.as_ref().unwrap()["sha"], head_sha);
        assert_eq!(reqs[7].method, Method::PUT);
        assert_eq!(reqs[7].suffix, "merge_requests/42/merge");
        assert_eq!(reqs[7].body.as_ref().unwrap()["sha"], head_sha);
        assert_eq!(reqs[7].body.as_ref().unwrap()["squash"], true);
        assert_eq!(
            reqs[7].body.as_ref().unwrap()["should_remove_source_branch"],
            true
        );
        durations_us.push(start.elapsed().as_micros());
    }
    let min_us = *durations_us.iter().min().unwrap();
    let max_us = *durations_us.iter().max().unwrap();
    eprintln!(
        "GitLab 4-action lifecycle (5 runs, 4 actions / 8 recorded HTTP steps): min={min_us}us max={max_us}us"
    );
}

#[test]
fn gitlab_head_moved_after_review_refuses_approve_and_merge_without_mutating() {
    let reviewed_sha = "abcdef1234567890abcdef1234567890abcdef12";
    let moved_sha = "9999999999999999999999999999999999999999";
    let repo = gitlab_repo();

    // Approve refusal on moved head
    let mock_approve = MockGitLabTransport::new(vec![ok_response(recorded_mr_json(moved_sha))]);
    let provider_approve = GitLabProvider::with_transport(mock_approve.clone());
    let approve_err = provider_approve
        .approve_pull_request(&repo, 42, reviewed_sha)
        .expect_err("moved head must refuse approval");
    assert!(approve_err.message().contains("9999999"));
    assert_eq!(
        mock_approve.recorded().len(),
        1,
        "must not send POST /approve"
    );

    // Merge refusal on moved head
    let mock_merge = MockGitLabTransport::new(vec![ok_response(recorded_mr_json(moved_sha))]);
    let provider_merge = GitLabProvider::with_transport(mock_merge.clone());
    let merge_err = provider_merge
        .merge_pull_request(
            &repo,
            42,
            &ForgeMergePrInput {
                head_oid: reviewed_sha.into(),
                method: PrMergeMethod::Merge,
                delete_branch: false,
            },
        )
        .expect_err("moved head must refuse merge");
    assert!(merge_err.message().contains("9999999"));
    assert_eq!(mock_merge.recorded().len(), 1, "must not send PUT /merge");

    // Empty SHA fails closed before any transport call
    let mock_empty = MockGitLabTransport::new(vec![]);
    let provider_empty = GitLabProvider::with_transport(mock_empty.clone());
    assert!(provider_empty.approve_pull_request(&repo, 42, "").is_err());
    assert!(provider_empty
        .merge_pull_request(
            &repo,
            42,
            &ForgeMergePrInput {
                head_oid: String::new(),
                method: PrMergeMethod::Merge,
                delete_branch: false,
            }
        )
        .is_err());
    assert!(mock_empty.recorded().is_empty());
}

#[test]
fn gitlab_create_rejects_secrets_and_ssrf_hosts_before_network() {
    let mock = MockGitLabTransport::new(vec![]);
    let provider = GitLabProvider::with_transport(mock.clone());
    let repo = gitlab_repo();

    let fake_secret = concat!("ghp", "_", "1234567890abcdefghijklmnopqrstuvwxyz");
    let err = provider
        .create_pull_request(
            &repo,
            &ForgeCreatePrInput {
                title: "feat: leaky MR".into(),
                body: format!("token = {fake_secret}"),
                source_branch: "feat/leak".into(),
                target_branch: "main".into(),
                draft: false,
                labels: vec![],
            },
        )
        .expect_err("secret in body must be rejected");
    assert!(!err.message().is_empty());
    assert!(mock.recorded().is_empty());

    let ssrf_repo = ForgeRepoRef {
        host: "127.0.0.1".into(),
        ..repo
    };
    assert!(GitLabProvider::project_endpoint(&ssrf_repo, "merge_requests").is_err());
}
