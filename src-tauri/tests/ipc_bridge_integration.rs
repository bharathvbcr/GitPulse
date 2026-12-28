// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! End-to-end coverage of the IPC bridge itself.
//!
//! Every other test calls command functions directly, which skips the part the
//! frontend actually depends on: argument deserialization from the JSON the
//! webview sends, and serialization of the reply back into JSON it can read. A
//! command can have correct types and still be unusable across that boundary —
//! a renamed field, a shape serde flattens differently, an error variant that
//! serializes to something the caller cannot match on.
//!
//! These drive commands through Tauri's own MockRuntime, so the request takes
//! the real path: `invoke_handler` dispatch, serde deserialization of the body,
//! the command, then serialization of the response.

use serde_json::json;
use tauri::test::{get_ipc_response, mock_builder, INVOKE_KEY};
use tauri::webview::InvokeRequest;
use tauri::{ipc::CallbackFn, WebviewWindowBuilder};
use waylode_lib::procguard::LockedSpawn;

/// Test-local command not granted in `capabilities/default.json` so the ACL
/// refusal test still exercises the production capability manifest.
#[tauri::command]
fn test_ungranted_command() -> &'static str {
    "denied"
}

/// A mock app exposing the commands under test, wired the way lib.rs wires
/// them so dispatch and (de)serialization are the real implementations.
fn webview_labeled(label: &str) -> tauri::WebviewWindow<tauri::test::MockRuntime> {
    let app = mock_builder()
        // A hand-picked subset rather than lib.rs's full registry. Sharing the
        // real list was tried and does not work: exposing it as
        // `fn invoke_handler<R: Runtime>()` fails to compile because commands
        // like cmd_watch_repo and cmd_terminal_spawn take a concrete
        // `AppHandle` (AppHandle<Wry>), so the list cannot be generic over the
        // runtime, and MockRuntime needs it to be. Making those commands
        // generic would change production signatures for a testing
        // convenience. The cost of the subset is that a newly added command is
        // not automatically covered here — add it below when it is worth
        // driving over the bridge.
        //
        // Full paths: generate_handler! resolves each command's hidden macro
        // from the crate that defined it, which an external test crate cannot
        // see by bare name.
        .invoke_handler(tauri::generate_handler![
            test_ungranted_command,
            waylode_lib::commands::cmd_list_branches,
            waylode_lib::commands::cmd_get_status,
            waylode_lib::commands::cmd_stage_file,
            waylode_lib::commands::cmd_change_index,
            waylode_lib::commands::cmd_stash_list,
            waylode_lib::commands::cmd_stash_show,
            waylode_lib::commands::cmd_stash_save,
            waylode_lib::commands::cmd_get_commit_graph,
            waylode_lib::commands::cmd_cancel_read,
            waylode_lib::commands::cmd_branch_stats,
            waylode_lib::commands::cmd_get_file_diff,
            waylode_lib::commands::cmd_get_file_content,
            waylode_lib::commands::cmd_get_file_blob,
            waylode_lib::commands::cmd_write_file_content,
            waylode_lib::commands::cmd_list_tags,
            waylode_lib::commands::cmd_get_commit_details,
            waylode_lib::commands::cmd_get_commit_files,
            waylode_lib::commands::cmd_get_compare_diff,
            waylode_lib::commands::cmd_get_compare_files,
            waylode_lib::commands::cmd_get_commit_notes,
            waylode_lib::commands::cmd_get_commit_bodies,
            waylode_lib::commands::cmd_get_reflog,
            waylode_lib::commands::cmd_hygiene_prepare,
            waylode_lib::commands::cmd_hygiene_execute,
            waylode_lib::commands::cmd_hygiene_cancel,
            waylode_lib::commands::cmd_cleaner_state,
            waylode_lib::commands::cmd_cleaner_save,
            waylode_lib::commands::cmd_cleaner_run,
            waylode_lib::desktop::cmd_resolve_git_root
        ])
        // State the commands above take, managed as lib.rs manages it:
        // cmd_get_status reads through the repository's watch.
        .manage(waylode_lib::watcher::WatcherState::default())
        // The app's own context, from the same accessor run() uses, so the
        // capabilities deciding whether a command may be invoked are the real
        // ones — and the bundle metadata is embedded once, not twice.
        .build(waylode_lib::context())
        .expect("mock app builds");
    WebviewWindowBuilder::new(&app, label, Default::default())
        .build()
        .expect("mock webview builds")
}

fn invoke(cmd: &str, body: serde_json::Value) -> Result<serde_json::Value, serde_json::Value> {
    invoke_from("main", cmd, body)
}

fn invoke_from(
    label: &str,
    cmd: &str,
    body: serde_json::Value,
) -> Result<serde_json::Value, serde_json::Value> {
    common::unmetered_spawns();
    let view = webview_labeled(label);
    let response = get_ipc_response(
        &view,
        InvokeRequest {
            cmd: cmd.into(),
            callback: CallbackFn(0),
            error: CallbackFn(1),
            // The webview origin is platform-specific, and a mismatch is
            // rejected before the command is reached.
            url: if cfg!(any(windows, target_os = "android")) {
                "http://tauri.localhost"
            } else {
                "tauri://localhost"
            }
            .parse()
            .expect("valid url"),
            body: body.into(),
            headers: Default::default(),
            invoke_key: INVOKE_KEY.to_string(),
        },
    );
    // get_ipc_response returns Result<InvokeResponseBody, serde_json::Value>:
    // the success and error channels are already distinct here, which is the
    // property these tests care about.
    response.map(|body| match body {
        tauri::ipc::InvokeResponseBody::Raw(bytes) if bytes.starts_with(b"GPBG") => {
            let payload = waylode_lib::commands::decode_commit_graph_payload(&bytes)
                .expect("binary GPBG response decodes cleanly");
            serde_json::to_value(payload).expect("decoded payload converts to JSON")
        }
        other => other
            .deserialize::<serde_json::Value>()
            .expect("response deserializes to JSON"),
    })
}

#[test]
fn a_command_reachable_from_the_frontend_round_trips_through_the_bridge() {
    // camelCase argument names are what the frontend actually sends. The app
    // ACL only lets a window call what the frontend uses, so the sample must
    // be one it does: `cmd_stash_list` is.
    let repo = repo_with_change();
    let result = invoke(
        "cmd_stash_list",
        json!({ "repoPath": repo.path().to_string_lossy() }),
    )
    .expect("a successful response");
    // The envelope's field names are what the TypeScript side reads.
    assert!(result["entries"].is_array(), "got: {result}");
    assert_eq!(result["truncated"], json!(false), "got: {result}");
}

/// The app manifest makes capabilities binding for registered commands: a
/// command that is registered but that no capability names is refused before
/// it runs.
#[test]
fn a_registered_command_no_capability_grants_is_refused_by_the_acl() {
    let error =
        invoke("test_ungranted_command", json!({})).expect_err("an ungranted command must not run");
    assert!(error.to_string().contains("not allowed"), "{error}");
}

/// The status popover loads only its own page, but it is a local window with
/// the IPC bridge; its capability grants three commands and nothing else.
#[test]
fn the_status_popover_cannot_call_commands_it_does_not_use() {
    let repo = repo_with_change();
    let body = json!({ "repoPath": repo.path().to_string_lossy() });
    assert!(invoke_from("main", "cmd_stash_list", body.clone()).is_ok());
    let error = invoke_from("status-popover", "cmd_stash_list", body)
        .expect_err("the popover is not granted cmd_stash_list");
    assert!(error.to_string().contains("not allowed"), "{error}");
}

#[test]
fn hygiene_preview_validates_frontend_arguments_before_any_mutation() {
    let repo = repo_with_change();
    let error = invoke(
        "cmd_hygiene_prepare",
        json!({ "repoPath": repo.path(), "target": "local:../target", "minAgeDays": 0 }),
    )
    .expect_err("invalid retention must be rejected");
    assert!(error.to_string().contains("Retention"), "{error}");
    let error = invoke(
        "cmd_hygiene_prepare",
        json!({ "repoPath": repo.path(), "target": "local:../target", "minAgeDays": 30 }),
    )
    .expect_err("a path escape must be rejected");
    assert!(error.to_string().contains("repository-relative"), "{error}");
    let error = invoke(
        "cmd_hygiene_prepare",
        json!({ "repoPath": repo.path(), "target": "local:target", "minAgeDays": "30" }),
    )
    .expect_err("string retention must not be coerced");
    assert!(error.to_string().contains("minAgeDays"), "{error}");
}

#[test]
fn hygiene_execution_requires_a_backend_plan_and_cancel_is_idempotent() {
    let repo = repo_with_change();
    let error = invoke(
        "cmd_hygiene_execute",
        json!({ "repoPath": repo.path(), "planId": "unissued-plan", "command": "rm -rf /" }),
    )
    .expect_err("client commands cannot substitute for a prepared plan");
    assert!(error.to_string().contains("Preview"), "{error}");
    for _ in 0..2 {
        assert_eq!(
            invoke(
                "cmd_hygiene_cancel",
                json!({ "repoPath": repo.path(), "planId": "unissued-plan" }),
            )
            .expect("cancellation is idempotent"),
            json!(null)
        );
    }
    assert!(repo.path().join(".git").is_dir());
}

#[test]
fn a_missing_argument_is_refused_by_the_bridge_rather_than_reaching_the_command() {
    let error =
        invoke("cmd_stash_list", json!({})).expect_err("a missing argument must not dispatch");
    assert!(
        error.to_string().contains("repoPath") || error.to_string().contains("repo_path"),
        "the failure should name the missing argument: {error}"
    );
}

#[test]
fn an_unknown_command_is_rejected() {
    let error = invoke("cmd_does_not_exist", json!({})).expect_err("unknown commands must fail");
    assert!(
        error.to_string().contains("cmd_does_not_exist") || error.to_string().contains("not found"),
        "unexpected error: {error}"
    );
}

#[test]
fn a_command_error_crosses_the_bridge_as_an_error_not_a_success() {
    // cmd_resolve_git_root returns Result<String, String>; the Err arm must
    // arrive on the error channel, or the frontend's catch never runs.
    let error = invoke(
        "cmd_resolve_git_root",
        json!({ "path": "/nonexistent/definitely/not/a/repo" }),
    )
    .expect_err("a failing command must not look successful");
    assert!(
        error
            .as_str()
            .unwrap_or_default()
            .contains("Not a Git repository"),
        "unexpected error payload: {error}"
    );
}

#[test]
fn a_successful_result_arrives_unwrapped_on_the_success_channel() {
    let dir = tempfile::TempDir::new().expect("tempdir");
    let status = std::process::Command::new("git")
        .args(["init", "-b", "main"])
        .current_dir(dir.path())
        .status_locked()
        .expect("git on PATH");
    assert!(status.success());

    let value = invoke(
        "cmd_resolve_git_root",
        json!({ "path": dir.path().to_string_lossy() }),
    )
    .expect("a repository resolves");
    // Ok(String) must serialize as a bare JSON string, not as {"Ok": ...}.
    assert!(value.is_string(), "got: {value}");
    assert!(!value.as_str().unwrap_or_default().is_empty());
}

/// A repository with one commit and one unstaged change.
fn repo_with_change() -> tempfile::TempDir {
    common::unmetered_spawns();
    let dir = tempfile::TempDir::new().expect("tempdir");
    let git = |args: &[&str]| {
        let out = std::process::Command::new("git")
            .args(args)
            .current_dir(dir.path())
            .output_locked()
            .expect("git on PATH");
        assert!(
            out.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    };
    git(&["init", "-b", "main"]);
    common::trust_repo(dir.path());
    git(&["config", "user.email", "test@example.com"]);
    git(&["config", "user.name", "Test User"]);
    git(&["config", "commit.gpgsign", "false"]);
    std::fs::write(dir.path().join("README.md"), "hello\n").expect("write");
    git(&["add", "."]);
    git(&["commit", "-m", "initial"]);
    std::fs::write(dir.path().join("README.md"), "changed\n").expect("write");
    dir
}

#[test]
fn a_list_returning_command_serializes_as_an_array_of_the_expected_shape() {
    let repo = repo_with_change();
    let value = invoke(
        "cmd_list_branches",
        json!({ "repoPath": repo.path().to_string_lossy() }),
    )
    .expect("branches list");
    let branches = value.as_array().expect("an array, not an object");
    assert!(!branches.is_empty());
    // Field names the TypeScript BranchInfo interface reads.
    for field in [
        "name",
        "is_current",
        "is_remote",
        "ahead_count",
        "last_commit_timestamp",
    ] {
        assert!(
            branches[0].get(field).is_some(),
            "missing {field} in {}",
            branches[0]
        );
    }
    // snake_case must survive: serde is not renaming to camelCase on the way out.
    assert!(branches[0].get("isCurrent").is_none());
}

#[test]
fn status_reports_the_working_tree_change_through_the_bridge() {
    let repo = repo_with_change();
    let value = invoke(
        "cmd_get_status",
        json!({ "repoPath": repo.path().to_string_lossy() }),
    )
    .expect("status");
    let entries = value.as_array().expect("an array");
    assert_eq!(entries.len(), 1, "one modified file: {value}");
    assert_eq!(entries[0]["path"], "README.md");
    assert!(entries[0].get("is_staged").is_some());
}

#[test]
fn a_guarded_command_returns_the_policy_verdict_beside_its_output() {
    // The frontend's runMutating unwraps `{ policy, output }`. If the envelope
    // ever flattened or renamed, mutations would appear to succeed while the
    // harness verdict silently vanished.
    let repo = repo_with_change();
    let value = invoke(
        "cmd_stage_file",
        json!({ "repoPath": repo.path().to_string_lossy(), "filePath": "README.md" }),
    )
    .expect("staging succeeds");
    assert!(value.get("policy").is_some(), "no policy in {value}");
    assert!(value.get("output").is_some(), "no output in {value}");
    // PolicyVerdict must carry a status the frontend can branch on.
    assert!(
        value["policy"].get("status").is_some(),
        "verdict has no status: {}",
        value["policy"]
    );
    // Unit output serializes as null, not as an omitted key.
    assert!(value["output"].is_null());

    // The security-relevant half: no MANVI sidecar runs in tests, so the gate
    // could not actually judge this write. A missing harness is the one
    // unchecked verdict allowed to proceed — but it must not arrive looking
    // like a check that ran and passed, or the UI would report a guarded
    // mutation that nothing guarded.
    // Observed here: "demoted", which the verdict ranking in commands/policy.rs
    // places strictly above "allowed" (Blocked > Warned > Demoted > Unchecked
    // > Allowed). Asserting the negative rather than the exact value keeps this
    // from breaking if a sidecar is present in some environment.
    let status = value["policy"]["status"].as_str().expect("a status string");
    assert_ne!(
        status, "allow",
        "an unrun gate must not report the same status as one that ran and allowed"
    );
}

#[test]
fn a_repo_path_that_is_not_a_repository_fails_on_the_error_channel() {
    let plain = tempfile::TempDir::new().expect("tempdir");
    let error = invoke(
        "cmd_get_status",
        json!({ "repoPath": plain.path().to_string_lossy() }),
    )
    .expect_err("a non-repository must not report an empty status");
    assert_eq!(error["kind"], "not_a_git_repository", "got {error}");
    assert!(
        error["message"]
            .as_str()
            .is_some_and(|m| m.starts_with("Not a Git repository")),
        "the message is the text the string error carried: {error}"
    );
}

#[test]
fn optional_arguments_may_be_omitted_entirely_by_the_caller() {
    // The frontend leaves `query`, `revision` and `skip` out rather than
    // sending nulls. Option<T> must deserialize from an absent key, or every
    // graph load fails at the bridge before reaching the reader.
    let repo = repo_with_change();
    let value = invoke(
        "cmd_get_commit_graph",
        json!({ "repoPath": repo.path().to_string_lossy(), "maxCommits": 50 }),
    )
    .expect("the graph loads without the optional arguments");
    assert!(value.get("rows").is_some(), "payload: {value}");
}

#[test]
fn a_cancel_for_a_read_that_is_not_running_answers_false_not_an_error() {
    // The frontend sends a cancel without knowing whether the read has
    // finished: an unknown or finished id must be a harmless no-op.
    let value = invoke("cmd_cancel_read", json!({ "requestId": "no-such-read" }))
        .expect("a cancel that lost the race is not a failure");
    assert_eq!(value, json!(false));
    let repo = repo_with_change();
    let value = invoke(
        "cmd_get_commit_graph",
        json!({
            "repoPath": repo.path().to_string_lossy(),
            "maxCommits": 50,
            "requestId": "rc-bridge-1"
        }),
    )
    .expect("a read that names a request id still answers");
    assert!(value.get("rows").is_some(), "payload: {value}");
    let value = invoke("cmd_cancel_read", json!({ "requestId": "rc-bridge-1" }))
        .expect("cancelling a finished read is not a failure");
    assert_eq!(
        value,
        json!(false),
        "a finished read is no longer registered"
    );
}

#[test]
fn an_explicit_null_is_accepted_where_the_caller_sends_one() {
    let repo = repo_with_change();
    let value = invoke(
        "cmd_get_commit_graph",
        json!({
            "repoPath": repo.path().to_string_lossy(),
            "maxCommits": 50,
            "query": null,
            "revision": null,
            "skip": null
        }),
    )
    .expect("explicit nulls are equivalent to omission");
    assert!(value.get("rows").is_some(), "payload: {value}");
}

/// A repository the graph cannot fully draw: one commit is reachable only
/// from `refs/cmux/last-turn/a`, which the default (named) scope leaves out.
/// That is exactly the shape an agent-harness checkout has in the wild.
fn repo_with_a_hidden_commit() -> tempfile::TempDir {
    let dir = repo_with_change();
    let git = |args: &[&str]| {
        let out = std::process::Command::new("git")
            .args(args)
            .current_dir(dir.path())
            .output_locked()
            .expect("git on PATH");
        assert!(
            out.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    };
    git(&["add", "."]);
    git(&["commit", "-m", "a turn checkpoint"]);
    let head = std::process::Command::new("git")
        .args(["rev-parse", "HEAD"])
        .current_dir(dir.path())
        .output_locked()
        .expect("git on PATH");
    let oid = String::from_utf8_lossy(&head.stdout).trim().to_string();
    // Park the tip under a custom namespace and rewind main off it, so the
    // commit is reachable from the custom ref and from nothing else.
    git(&["update-ref", "refs/cmux/last-turn/a", &oid]);
    git(&["reset", "--hard", "HEAD~1"]);
    dir
}

/// The routing contract behind [`waylode_lib::commands::GraphNotes`]: a
/// repository fact and a malfunction travel in different lists, because the
/// client files one in the fault log and shows the other on screen.
///
/// This repository is entirely healthy — every probe ran and answered — and
/// its graph still cannot draw one commit. Before the split, that true
/// sentence was pushed into the diagnostics ring on every load of every such
/// repository, which is how a crash log fills with correct statements.
#[test]
fn a_healthy_load_that_hides_history_reports_a_notice_and_no_warning() {
    let repo = repo_with_a_hidden_commit();
    let value = invoke(
        "cmd_get_commit_graph",
        json!({ "repoPath": repo.path().to_string_lossy(), "maxCommits": 50 }),
    )
    .expect("the graph loads");

    let warnings = value["warnings"].as_array().expect("warnings array");
    let notices = value["notices"].as_array().expect("notices array");
    assert!(
        warnings.is_empty(),
        "nothing failed, so nothing is a warning: {warnings:?}"
    );
    let disclosure = notices
        .iter()
        .filter_map(|n| n.as_str())
        .find(|n| n.contains("reachable only from refs outside"))
        .unwrap_or_else(|| panic!("the hidden commit must still be disclosed: {notices:?}"));
    assert!(
        disclosure.contains("refs/cmux"),
        "the disclosure must name where the history lives: {disclosure}"
    );
    assert!(
        disclosure.contains("All refs"),
        "and how to see it: {disclosure}"
    );
}

/// The inverse, so the split cannot be "fixed" by moving everything: a probe
/// that could not run is a fault and must stay in `warnings`, where the
/// diagnostics log will pick it up.
#[test]
fn a_failed_probe_is_a_warning_not_a_notice() {
    let repo = repo_with_a_hidden_commit();
    // A repository whose HEAD cannot resolve: the walk still succeeds from
    // the branch, but the HEAD probe fails.
    std::fs::write(
        repo.path().join(".git").join("HEAD"),
        "ref: refs/heads/
",
    )
    .expect("write");
    let value = invoke(
        "cmd_get_commit_graph",
        json!({ "repoPath": repo.path().to_string_lossy(), "maxCommits": 50 }),
    );
    // The walk runs from the branch, so the load survives; a load that
    // failed outright would leave nothing below to check, so it is asserted
    // rather than skipped.
    let value = value.expect("the graph still loads from the branch");
    let warnings = value["warnings"].as_array().expect("warnings array");
    assert!(
        warnings
            .iter()
            .filter_map(|w| w.as_str())
            .any(|w| w.contains("HEAD")),
        "the failed HEAD probe must be reported as a warning: {warnings:?}"
    );
    let notices = value["notices"].as_array().expect("notices array");
    for notice in notices.iter().filter_map(|n| n.as_str()) {
        assert!(
            !notice.contains("unavailable")
                && !notice.contains("probe failed")
                && !notice.contains("thread panic")
                && !notice.contains("Could not read HEAD"),
            "a failure was filed as a notice: {notice}"
        );
    }
}

#[test]
fn a_wrongly_typed_argument_is_refused_at_the_bridge() {
    // maxCommits is a usize; a string must not be coerced into one.
    let repo = repo_with_change();
    let error = invoke(
        "cmd_get_commit_graph",
        json!({ "repoPath": repo.path().to_string_lossy(), "maxCommits": "fifty" }),
    )
    .expect_err("a string is not a usize");
    assert!(
        error.to_string().contains("maxCommits") || error.to_string().contains("max_commits"),
        "the failure should name the argument: {error}"
    );
}

#[test]
fn a_boolean_argument_round_trips_rather_than_being_coerced() {
    let repo = repo_with_change();
    // isStaged=false is the unstaged diff, which exists for the modified file.
    let unstaged = invoke(
        "cmd_get_file_diff",
        json!({
            "repoPath": repo.path().to_string_lossy(),
            "filePath": "README.md",
            "isStaged": false
        }),
    )
    .expect("an unstaged diff");
    // A diff crosses as `{ text, truncated }`, never a bare string: the flag
    // is what stops a payload cut at the read budget from rendering as a whole
    // diff, so the bridge must carry both fields.
    assert!(
        unstaged.is_object(),
        "a diff crosses as an object: {unstaged}"
    );
    assert!(
        unstaged["text"]
            .as_str()
            .unwrap_or_default()
            .contains("changed"),
        "the diff text must survive the bridge: {unstaged}"
    );
    assert_eq!(
        unstaged["truncated"], false,
        "a small diff must not claim to be truncated: {unstaged}"
    );

    // isStaged=true is a different question with a different answer, so the
    // flag is genuinely being read rather than defaulted.
    let staged = invoke(
        "cmd_get_file_diff",
        json!({
            "repoPath": repo.path().to_string_lossy(),
            "filePath": "README.md",
            "isStaged": true
        }),
    )
    .expect("a staged diff query");
    assert_ne!(staged, unstaged, "isStaged must change the result");
}

#[test]
fn a_nested_report_struct_keeps_its_shape_across_the_bridge() {
    let repo = repo_with_change();
    let value = invoke(
        "cmd_branch_stats",
        json!({ "repoPath": repo.path().to_string_lossy() }),
    )
    .expect("branch stats");
    // An object carrying the nested list, not a flattened scalar the frontend
    // would have to reconstruct. Asserting only `is_object()` would pass for
    // almost any payload, so check the fields the TS side actually reads.
    assert!(value.is_object(), "got: {value}");
    assert!(
        value["updates"].is_array(),
        "updates missing or not a list: {value}"
    );
    for field in ["compared_to", "computed", "cached"] {
        assert!(value.get(field).is_some(), "missing {field} in {value}");
    }
    // usize fields must arrive as JSON numbers, not stringified.
    assert!(
        value["computed"].is_number(),
        "computed: {}",
        value["computed"]
    );
    assert!(value["cached"].is_number(), "cached: {}", value["cached"]);
}

#[test]
fn non_ascii_content_survives_the_json_boundary_intact() {
    // A JSON boundary is exactly where encoding damage shows up, and file
    // content is user data the app must not corrupt: combining marks, CJK,
    // emoji outside the BMP, and RTL text all round-trip or none do.
    let repo = repo_with_change();
    let payload = "héllo café ｜ 日本語 ｜ العربية ｜ 👩‍👩‍👧‍👦 ｜ e\u{0301}\n";
    invoke(
        "cmd_write_file_content",
        json!({
            "repoPath": repo.path().to_string_lossy(),
            "filePath": "unicode.txt",
            "content": payload
        }),
    )
    .expect("the write succeeds");

    let read_back = invoke(
        "cmd_get_file_content",
        json!({
            "repoPath": repo.path().to_string_lossy(),
            "filePath": "unicode.txt"
        }),
    )
    .expect("the read succeeds");
    assert_eq!(
        read_back.as_str().expect("a string"),
        payload,
        "content changed crossing the bridge"
    );
}

#[test]
fn text_from_outside_is_checked_for_unseen_characters_across_the_bridge() {
    let repo = repo_with_change();
    let root = repo.path().to_string_lossy().into_owned();
    std::fs::write(repo.path().join("suggested.txt"), "one\ntwo\n").expect("seed the file");
    let blob = invoke(
        "cmd_get_file_blob",
        json!({ "repoPath": root, "filePath": "suggested.txt" }),
    )
    .expect("the read succeeds");
    let save = |content: &str, outside: Option<bool>| {
        invoke(
            "cmd_write_file_content",
            json!({
                "repoPath": root,
                "filePath": "suggested.txt",
                "content": content,
                "expectedBase": blob["disk_base"],
                "outsideText": outside,
            }),
        )
    };
    let hidden = "one\nx\u{202E}y\n";
    save(hidden, Some(true)).expect_err("an unseen character from outside is refused");
    assert_eq!(
        std::fs::read_to_string(repo.path().join("suggested.txt")).expect("read back"),
        "one\ntwo\n"
    );
    save(hidden, None).expect("a person's own edit may hold any text");
}

#[test]
fn content_with_json_metacharacters_is_not_reinterpreted() {
    // Content that looks like JSON, or contains quotes and backslashes, must
    // travel as data rather than being parsed or mangled by the transport.
    let repo = repo_with_change();
    let payload = "{\"looks\":\"like json\"}\n\\backslash\\ \"quoted\" \t tab\n";
    invoke(
        "cmd_write_file_content",
        json!({
            "repoPath": repo.path().to_string_lossy(),
            "filePath": "tricky.txt",
            "content": payload
        }),
    )
    .expect("the write succeeds");

    let read_back = invoke(
        "cmd_get_file_content",
        json!({
            "repoPath": repo.path().to_string_lossy(),
            "filePath": "tricky.txt"
        }),
    )
    .expect("the read succeeds");
    assert_eq!(read_back.as_str().expect("a string"), payload);
}

#[test]
fn an_empty_collection_arrives_as_an_empty_array_not_null() {
    // A fresh repository has no tags. `[]` and `null` are different values to
    // the frontend: one maps and renders nothing, the other throws.
    let repo = repo_with_change();
    let value = invoke(
        "cmd_list_tags",
        json!({ "repoPath": repo.path().to_string_lossy() }),
    )
    .expect("tags list");
    assert!(value.is_object(), "expected a TagList object, got: {value}");
    let tags = value["tags"].as_array().expect("tags array");
    assert_eq!(tags.len(), 0);
    assert_eq!(value["truncated"], false);
    assert!(!value.is_null());
}

#[test]
fn a_large_payload_crosses_the_bridge_without_truncation() {
    // The transport must not silently cap content; a truncated file written
    // back would be data loss the user never sees.
    let repo = repo_with_change();
    let payload = "abcdefghij\n".repeat(50_000); // ~550 KB
    invoke(
        "cmd_write_file_content",
        json!({
            "repoPath": repo.path().to_string_lossy(),
            "filePath": "large.txt",
            "content": payload
        }),
    )
    .expect("the write succeeds");

    let read_back = invoke(
        "cmd_get_file_content",
        json!({
            "repoPath": repo.path().to_string_lossy(),
            "filePath": "large.txt"
        }),
    )
    .expect("the read succeeds");
    assert_eq!(read_back.as_str().expect("a string").len(), payload.len());
}

#[test]
fn a_path_escaping_the_repository_is_refused_across_the_bridge() {
    // The sandbox rejects absolute paths, parent traversal and NUL bytes. Those
    // refusals only protect anything if they survive the IPC boundary as
    // errors — a refusal that arrived on the success channel would hand the
    // frontend whatever the read produced.
    let repo = repo_with_change();
    let root = repo.path().to_string_lossy().into_owned();
    for hostile in [
        "../../../etc/passwd",
        "/etc/passwd",
        "subdir/../../escape.txt",
        "",
    ] {
        let result = invoke(
            "cmd_get_file_content",
            json!({ "repoPath": root, "filePath": hostile }),
        );
        assert!(
            result.is_err(),
            "{hostile:?} must be refused, got success: {result:?}"
        );
    }
}

#[test]
fn a_write_escaping_the_repository_is_refused_across_the_bridge() {
    // The write side matters more than the read side: a traversal that
    // succeeded would modify a file outside the repository the user opened.
    //
    // Two layers refuse this, and the policy gate fires before `sandbox_write`
    // is reached — bypassing the sandbox alone leaves the write still refused.
    // This asserts the outcome rather than which layer produced it, so it
    // keeps holding if the order changes, and it fails if both layers are lost:
    // verified by bypassing guard_file and sandbox_write together, which makes
    // the escape succeed and this test fail.
    // The repository lives inside a private directory, so "did a traversal
    // escape" is answerable. Using the TempDir's own parent would ask about
    // the shared system temp directory, where unrelated files exist and the
    // answer means nothing.
    let enclosing = tempfile::TempDir::new().expect("tempdir");
    let repo = enclosing.path().join("repo");
    std::fs::create_dir(&repo).expect("repo dir");
    let git = |args: &[&str]| {
        let out = std::process::Command::new("git")
            .args(args)
            .current_dir(&repo)
            .output_locked()
            .expect("git on PATH");
        assert!(out.status.success(), "git {args:?}");
    };
    git(&["init", "-b", "main"]);
    common::trust_repo(&repo);
    git(&["config", "user.email", "test@example.com"]);
    git(&["config", "user.name", "Test User"]);
    let root = repo.to_string_lossy().into_owned();

    for hostile in ["../escaped.txt", "a/../../escaped.txt"] {
        let result = invoke(
            "cmd_write_file_content",
            json!({ "repoPath": root, "filePath": hostile, "content": "escaped\n" }),
        );
        assert!(
            result.is_err(),
            "{hostile:?} must be refused, got {result:?}"
        );
    }
    let escaped = enclosing.path().join("escaped.txt");
    assert!(
        !escaped.exists(),
        "a refused write still created {}",
        escaped.display()
    );
    // An absolute path is refused too; assert on the refusal rather than on
    // the absence of a file in a directory this test does not own.
    assert!(invoke(
        "cmd_write_file_content",
        json!({ "repoPath": root, "filePath": "/tmp/escaped.txt", "content": "escaped\n" }),
    )
    .is_err());
}

#[test]
fn concurrent_invocations_do_not_interfere() {
    // Commands run on a blocking pool; two in flight must return their own
    // answers rather than one another's.
    let repo = repo_with_change();
    let root = repo.path().to_string_lossy().into_owned();
    for (name, body) in [("a.txt", "alpha\n"), ("b.txt", "beta\n")] {
        invoke(
            "cmd_write_file_content",
            json!({ "repoPath": root, "filePath": name, "content": body }),
        )
        .expect("write succeeds");
    }
    let handles: Vec<_> = [("a.txt", "alpha\n"), ("b.txt", "beta\n")]
        .into_iter()
        .map(|(name, expected)| {
            let root = root.clone();
            std::thread::spawn(move || {
                for _ in 0..10 {
                    let value = invoke(
                        "cmd_get_file_content",
                        json!({ "repoPath": root, "filePath": name }),
                    )
                    .expect("read succeeds");
                    assert_eq!(value.as_str().expect("a string"), expected);
                }
            })
        })
        .collect();
    for handle in handles {
        handle.join().expect("no thread panicked");
    }
}

/// The head commit id of a repository, for commands that address one.
fn head_of(repo: &std::path::Path) -> String {
    let out = std::process::Command::new("git")
        .args(["rev-parse", "HEAD"])
        .current_dir(repo)
        .output_locked()
        .expect("git on PATH");
    assert!(out.status.success(), "rev-parse failed");
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

#[test]
fn a_nested_commit_payload_keeps_its_field_names() {
    let repo = repo_with_change();
    let head = head_of(repo.path());
    let value = invoke(
        "cmd_get_commit_details",
        json!({ "repoPath": repo.path().to_string_lossy(), "commitId": head }),
    )
    .expect("commit details");
    assert!(value.is_object(), "got: {value}");
    // The names the TypeScript side reads; a serde rename here would break the
    // detail pane without any type error to catch it.
    for field in ["id", "summary", "author_name", "author_email"] {
        assert!(value.get(field).is_some(), "missing {field} in {value}");
    }
    // The full commit id round-trips rather than being abbreviated in transit.
    assert_eq!(value["id"].as_str().unwrap_or_default(), head);
}

/// The Diff view's history rail compares two commits and reads their notes:
/// the camelCase argument names (and the optional `filePath`) are what the
/// TypeScript side sends, and the field names are what it reads.
#[test]
fn compare_and_notes_reads_keep_their_wire_names() {
    let repo = repo_with_change();
    let first = head_of(repo.path());
    let git = |args: &[&str]| {
        let out = std::process::Command::new("git")
            .args(args)
            .current_dir(repo.path())
            .output_locked()
            .expect("git on PATH");
        assert!(out.status.success(), "git {args:?}");
    };
    git(&["commit", "-qam", "second"]);
    git(&["notes", "add", "-m", "reviewed", &first]);
    let second = head_of(repo.path());
    let root = repo.path().to_string_lossy().to_string();

    let whole = invoke(
        "cmd_get_compare_diff",
        json!({ "repoPath": root, "from": first, "to": second, "filePath": null }),
    )
    .expect("compare diff");
    assert!(
        whole["text"]
            .as_str()
            .unwrap_or_default()
            .contains("+changed"),
        "{whole}"
    );
    let one = invoke(
        "cmd_get_compare_diff",
        json!({ "repoPath": root, "from": first, "to": second, "filePath": "README.md" }),
    )
    .expect("compare file diff");
    assert!(
        one["text"]
            .as_str()
            .unwrap_or_default()
            .contains("README.md"),
        "{one}"
    );

    let files = invoke(
        "cmd_get_compare_files",
        json!({ "repoPath": root, "from": first, "to": second }),
    )
    .expect("compare files");
    let listed = files["files"].as_array().expect("files array");
    assert_eq!(listed.len(), 1, "{files}");
    for field in ["path", "status_code", "additions", "deletions"] {
        assert!(listed[0].get(field).is_some(), "missing {field} in {files}");
    }

    let notes = invoke(
        "cmd_get_commit_notes",
        json!({ "repoPath": root, "commitIds": [second, first] }),
    )
    .expect("notes");
    let rows = notes.as_array().expect("notes array");
    assert_eq!(rows.len(), 2, "{notes}");
    assert!(rows[0]["note"].is_null(), "{notes}");
    assert_eq!(rows[1]["note"].as_str(), Some("reviewed"), "{notes}");
    assert!(rows[1].get("commit_id").is_some(), "{notes}");

    let bodies = invoke(
        "cmd_get_commit_bodies",
        json!({ "repoPath": root, "commitIds": [second] }),
    )
    .expect("bodies");
    let rows = bodies.as_array().expect("bodies array");
    assert_eq!(rows.len(), 1, "{bodies}");
    assert_eq!(rows[0]["body"].as_str(), Some(""), "{bodies}");
    assert!(rows[0].get("commit_id").is_some(), "{bodies}");
}

#[test]
fn a_commit_with_no_parent_is_reported_rather_than_erroring() {
    // The initial commit is the edge case every history walker gets wrong: it
    // has no parent, and the detail pane still has to render it.
    let repo = repo_with_change();
    let head = head_of(repo.path());
    let files = invoke(
        "cmd_get_commit_files",
        json!({ "repoPath": repo.path().to_string_lossy(), "commitId": head }),
    )
    .expect("the root commit's files list");
    let entries = files.as_array().expect("an array");
    assert!(
        !entries.is_empty(),
        "the initial commit added a file: {files}"
    );
    assert!(entries[0].get("path").is_some(), "entry: {}", entries[0]);
}

#[test]
fn an_unknown_commit_id_fails_on_the_error_channel() {
    let repo = repo_with_change();
    for bad in ["", "not-a-sha", "0000000000000000000000000000000000000000"] {
        let result = invoke(
            "cmd_get_commit_details",
            json!({ "repoPath": repo.path().to_string_lossy(), "commitId": bad }),
        );
        assert!(
            result.is_err(),
            "commit id {bad:?} must be refused, got {result:?}"
        );
    }
}

#[test]
fn an_optional_numeric_argument_is_honoured_and_bounded() {
    // maxEntries is Option<usize> with a default; omitting it and passing it
    // must both work, and the cap must actually limit the result.
    let repo = repo_with_change();
    let root = repo.path().to_string_lossy().into_owned();

    let defaulted =
        invoke("cmd_get_reflog", json!({ "repoPath": root })).expect("reflog with the default cap");
    assert!(defaulted.is_array(), "got: {defaulted}");

    let capped = invoke(
        "cmd_get_reflog",
        json!({ "repoPath": root, "maxEntries": 1 }),
    )
    .expect("reflog with an explicit cap");
    assert!(
        capped.as_array().expect("an array").len() <= 1,
        "cap ignored: {capped}"
    );
}

#[test]
fn cmd_get_reflog_reads_branch_reflogs_defaults_to_head_and_validates_ref_name() {
    let repo = repo_with_change();
    let root = repo.path().to_string_lossy().into_owned();

    // Create a feature branch with its own commit so refs/heads/feature has a
    // distinct reflog, then switch back to the original branch and commit again
    // so HEAD's reflog diverges from refs/heads/feature.
    common::run_git(repo.path(), &["checkout", "-b", "feature"]);
    std::fs::write(repo.path().join("feature.txt"), "feature work\n").unwrap();
    common::run_git(repo.path(), &["add", "feature.txt"]);
    common::run_git(
        repo.path(),
        &[
            "-c",
            "commit.gpgsign=false",
            "commit",
            "-m",
            "feature commit",
        ],
    );
    common::run_git(repo.path(), &["checkout", "-"]);
    std::fs::write(repo.path().join("main-next.txt"), "main work\n").unwrap();
    common::run_git(repo.path(), &["add", "main-next.txt"]);
    common::run_git(
        repo.path(),
        &[
            "-c",
            "commit.gpgsign=false",
            "commit",
            "-m",
            "main follow-up",
        ],
    );

    // Non-HEAD branch reflog returns feature's entries, not HEAD's latest commit.
    let feature_reflog = invoke(
        "cmd_get_reflog",
        json!({ "repoPath": root, "refName": "refs/heads/feature" }),
    )
    .expect("feature branch reflog");
    let feature_entries = feature_reflog.as_array().expect("feature reflog array");
    assert!(
        !feature_entries.is_empty(),
        "expected feature branch reflog entries"
    );
    assert!(
        feature_entries.iter().any(|e| {
            e["message"]
                .as_str()
                .unwrap_or_default()
                .contains("feature commit")
        }),
        "expected feature commit in refs/heads/feature reflog: {feature_reflog}"
    );
    assert!(
        !feature_entries.iter().any(|e| {
            e["message"]
                .as_str()
                .unwrap_or_default()
                .contains("main follow-up")
        }),
        "HEAD-only commit should not appear in refs/heads/feature reflog: {feature_reflog}"
    );

    // Omitted and blank refName both default to HEAD.
    let head_default =
        invoke("cmd_get_reflog", json!({ "repoPath": root })).expect("HEAD reflog when omitted");
    let head_blank = invoke(
        "cmd_get_reflog",
        json!({ "repoPath": root, "refName": "   " }),
    )
    .expect("HEAD reflog when blank");
    assert_eq!(head_default, head_blank);
    assert!(
        head_default
            .as_array()
            .expect("HEAD reflog array")
            .iter()
            .any(|e| {
                e["message"]
                    .as_str()
                    .unwrap_or_default()
                    .contains("main follow-up")
            }),
        "expected main follow-up in HEAD reflog: {head_default}"
    );

    // A branch with no reflog file returns an empty list rather than an error.
    common::run_git(
        repo.path(),
        &["-c", "core.logAllRefUpdates=false", "branch", "no-reflog"],
    );
    let no_log = invoke(
        "cmd_get_reflog",
        json!({ "repoPath": root, "refName": "refs/heads/no-reflog" }),
    )
    .expect("missing branch reflog should return empty list");
    assert_eq!(no_log, json!([]));

    // Invalid ref names are rejected.
    for bad_ref in ["../escape", "-bad", "refs/heads/a..b", "HEAD@{0}"] {
        assert!(
            invoke(
                "cmd_get_reflog",
                json!({ "repoPath": root, "refName": bad_ref }),
            )
            .is_err(),
            "expected invalid ref name '{bad_ref}' to be rejected"
        );
    }
}

#[test]
fn global_cleaner_state_crosses_ipc_without_an_open_repository() {
    let state = invoke("cmd_cleaner_state", json!({})).unwrap();
    // Cleaner policy version 2: the default reclaim scopes changed.
    assert_eq!(state["config"]["version"], 2);
    assert!(state["config"]["roots"].is_array());
    assert!(state["history"].is_array());
    assert!(state["background_supported"].is_boolean());
    assert!(state["agent_rules"]
        .as_str()
        .unwrap()
        .contains("Agents must not enable or widen"));
}

#[test]
fn global_cleaner_ipc_rejects_invalid_policies_and_caller_supplied_execution_authority() {
    let mut config =
        serde_json::to_value(waylode_lib::storage::hygiene::global::CleanerConfig::default())
            .unwrap();
    config["retention_days"] = json!(0);
    let error = invoke("cmd_cleaner_save", json!({"config":config})).unwrap_err();
    assert!(error["message"].as_str().unwrap().contains("Retention"));
    config["retention_days"] = json!(30);
    config["command"] = json!("untrusted command");
    assert!(invoke("cmd_cleaner_save", json!({"config":config})).is_err());
    for body in [
        json!({"paths":["/tmp"]}),
        json!({"revision":-1}),
        json!({"revision":"0"}),
    ] {
        assert!(invoke("cmd_cleaner_run", body).is_err());
    }
}

#[test]
fn release_index_selection_round_trips_counts_actions_and_validation() {
    let repo = repo_with_change();
    for action in ["stage", "unstage"] {
        let result = invoke("cmd_change_index", json!({ "repoPath": repo.path(), "filePaths": ["README.md", "README.md"], "action": action })).unwrap();
        assert_eq!(result["output"], 1);
        assert!(result["policy"]["status"].is_string());
        let statuses = invoke("cmd_get_status", json!({ "repoPath": repo.path() })).unwrap();
        assert_eq!(statuses[0]["is_staged"], action == "stage");
        assert_eq!(
            std::fs::read_to_string(repo.path().join("README.md")).unwrap(),
            "changed\n"
        );
    }
    for body in [
        json!({ "repoPath": repo.path(), "filePaths": ["README.md"], "action": "erase" }),
        json!({ "repoPath": repo.path(), "filePaths": "README.md", "action": "stage" }),
        json!({ "repoPath": repo.path(), "filePaths": ["README.md", "../escape"], "action": "stage" }),
    ] {
        assert!(invoke("cmd_change_index", body).is_err());
    }
    let statuses = invoke("cmd_get_status", json!({ "repoPath": repo.path() })).unwrap();
    assert_eq!(statuses[0]["is_staged"], false);
}

#[test]
fn release_stash_options_and_preview_preserve_the_ipc_envelopes() {
    let repo = repo_with_change();
    std::fs::write(repo.path().join("untracked.txt"), "keep locally\n").unwrap();
    assert!(invoke(
        "cmd_stash_save",
        json!({ "repoPath": repo.path(), "message": "rejected", "options": { "keepIndex": true } })
    )
    .is_err());
    let result = invoke("cmd_stash_save", json!({ "repoPath": repo.path(), "message": "review this", "options": { "include_untracked": false, "keep_index": false } })).unwrap();
    assert!(result["policy"]["status"].is_string());
    assert_eq!(
        std::fs::read_to_string(repo.path().join("untracked.txt")).unwrap(),
        "keep locally\n"
    );
    let list = invoke("cmd_stash_list", json!({ "repoPath": repo.path() })).unwrap();
    assert_eq!(list["truncated"], false);
    let entries = list["entries"].as_array().unwrap();
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0]["message"], "review this");
    let preview = invoke(
        "cmd_stash_show",
        json!({ "repoPath": repo.path(), "oid": entries[0]["oid"] }),
    )
    .unwrap();
    assert!(preview["text"].as_str().unwrap().contains("+changed"));
    assert_eq!(preview["truncated"], false);
    assert!(preview["truncation_reason"].is_null());
}

mod common;
