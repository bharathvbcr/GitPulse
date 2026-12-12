//! The Codex transcript source, end to end: synthetic rollouts (the structure
//! of what Codex CLI 0.149.1 writes, with invented content) through the whole
//! pass into a ledger. Nothing here reads a real `~/.codex` or `~/.claude`.

use super::*;

const CLAUDE_ENV: &str = "GITPULSE_TRANSCRIPT_ROOT";
const CODEX_ENV: &str = "GITPULSE_CODEX_TRANSCRIPT_ROOT";

/// Runs `f` with the two transcript roots as given: `None` leaves the variable
/// unset, so the root falls to the (test-moved) home directory.
fn with_roots<T>(
    claude: Option<&std::path::Path>,
    codex: Option<&std::path::Path>,
    f: impl FnOnce() -> T,
) -> T {
    let serial = crate::test_support::env::env_serial();
    let mut env = crate::test_support::env::bind_env(&serial);
    env = match claude {
        Some(path) => env.set(CLAUDE_ENV, path),
        None => env.remove(CLAUDE_ENV),
    };
    env = match codex {
        Some(path) => env.set(CODEX_ENV, path),
        None => env.remove(CODEX_ENV),
    };
    let _env = env;
    f()
}

fn stamp(second: u32) -> String {
    format!("2026-09-01T12:00:{second:02}.000Z")
}

fn envelope(second: u32, kind: &str, payload: serde_json::Value) -> String {
    serde_json::json!({
        "timestamp": stamp(second),
        "ordinal": second,
        "type": kind,
        "payload": payload,
    })
    .to_string()
}

fn session_meta(thread: &str, cwd: &str) -> String {
    envelope(
        0,
        "session_meta",
        serde_json::json!({
            "id": thread,
            "timestamp": stamp(0),
            "cwd": cwd,
            "originator": "codex_sdk_ts",
            "cli_version": "0.149.1",
            "history_mode": "paginated",
        }),
    )
}

/// A `custom_tool_call` named `exec`, whose input is the given script.
fn exec(second: u32, script: &str) -> String {
    envelope(
        second,
        "response_item",
        serde_json::json!({
            "type": "custom_tool_call",
            "id": format!("ctc_{second}"),
            "status": "completed",
            "call_id": format!("call_{second}"),
            "name": "exec",
            "input": script,
        }),
    )
}

/// A command, as the ordinary Codex CLI writes it: a `function_call` whose
/// `arguments` are a JSON string.
fn run(second: u32, cmd: &str, workdir: &str) -> String {
    envelope(
        second,
        "response_item",
        serde_json::json!({
            "type": "function_call",
            "name": "exec_command",
            "call_id": format!("call_{second}"),
            "arguments": serde_json::json!({
                "cmd": cmd, "workdir": workdir, "yield_time_ms": 1000
            }).to_string(),
        }),
    )
}

/// A freeform patch, as the ordinary Codex CLI writes it.
fn patch(second: u32, header: &str) -> String {
    envelope(
        second,
        "response_item",
        serde_json::json!({
            "type": "custom_tool_call",
            "name": "apply_patch",
            "call_id": format!("call_{second}"),
            "input": format!("*** Begin Patch\n{header}\n+x\n*** End Patch"),
        }),
    )
}

fn inert(second: u32) -> Vec<String> {
    vec![
        envelope(
            second,
            "event_msg",
            serde_json::json!({ "type": "task_started" }),
        ),
        envelope(
            second,
            "response_item",
            serde_json::json!({ "type": "reasoning", "id": "rs_1" }),
        ),
        envelope(
            second,
            "response_item",
            serde_json::json!({ "type": "message", "role": "assistant", "content": [] }),
        ),
        envelope(
            second,
            "response_item",
            serde_json::json!({ "type": "custom_tool_call_output", "call_id": "c", "output": [] }),
        ),
        envelope(
            second,
            "turn_context",
            serde_json::json!({ "turn_id": "t" }),
        ),
        envelope(second, "world_state", serde_json::json!({})),
    ]
}

/// `rel`, a `/`-separated relative path, joined one component at a time. A
/// transcript's cursor is keyed by the text of the path the walk reached it
/// by, which appends each directory entry with the platform separator; a
/// fixture that joins `"2026/09/01"` in one piece asks for a different key on
/// Windows, where `/` stays in the text.
trait JoinParts {
    fn join_parts(&self, rel: &str) -> std::path::PathBuf;
}

impl JoinParts for std::path::Path {
    fn join_parts(&self, rel: &str) -> std::path::PathBuf {
        rel.split('/')
            .fold(self.to_path_buf(), |path, part| path.join(part))
    }
}

fn rollout_path(root: &std::path::Path, thread: &str) -> std::path::PathBuf {
    root.join_parts("2026/09/01")
        .join(format!("rollout-2026-09-01T12-00-00-{thread}.jsonl"))
}

fn backdate_by(path: &std::path::Path, age_secs: u64) {
    let when = std::time::SystemTime::now() - std::time::Duration::from_secs(age_secs);
    std::fs::File::options()
        .write(true)
        .open(path)
        .unwrap()
        .set_modified(when)
        .unwrap();
}

fn write_lines_fresh(path: &std::path::Path, lines: &[String]) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, lines.join("\n") + "\n").unwrap();
}

fn write_lines(path: &std::path::Path, lines: &[String]) {
    write_lines_fresh(path, lines);
    // Synthetic fixtures without matching `function_call_output` lines represent
    // idle rollouts so `finish(true)` flushes calls as `Unobserved`.
    backdate_by(path, 3600);
}

fn append_text_fresh(path: &std::path::Path, text: &str) {
    let mut file = std::fs::File::options().append(true).open(path).unwrap();
    std::io::Write::write_all(&mut file, text.as_bytes()).unwrap();
}

fn append_text(path: &std::path::Path, text: &str) {
    append_text_fresh(path, text);
    backdate_by(path, 1800);
}

fn rows(ledger_repo: &str) -> Vec<ledger::LedgerEvent> {
    ledger::tail(ledger_repo, 0, 1000)
        .unwrap()
        .into_iter()
        .filter(|e| transcript::ACTIONS.contains(&e.action.as_str()))
        .collect()
}

#[test]
fn a_codex_rollout_yields_session_rows_with_actor_codex() {
    let repo_dir = tempfile::tempdir().unwrap();
    let repo = repo_dir.path().to_str().unwrap();
    let codex = tempfile::tempdir().unwrap();
    let empty_claude = tempfile::tempdir().unwrap();
    let mut lines = vec![session_meta("THREAD-1", repo)];
    lines.extend(inert(1));
    lines.push(run(2, "cargo test", repo));
    lines.push(patch(3, "*** Update File: src/a.rs"));
    lines.push(patch(4, &format!("*** Add File: {repo}/src/new.rs")));
    write_lines(&rollout_path(codex.path(), "THREAD-1"), &lines);

    let out = with_roots(Some(empty_claude.path()), Some(codex.path()), || {
        ingest_transcripts(repo)
    });

    assert_eq!(out.recorded, 3, "{out:?}");
    assert_eq!(
        (out.skipped_lines, out.walk_complete),
        (0, Some(true)),
        "{out:?}"
    );
    assert_eq!(out.error, "", "{out:?}");
    let rows = rows(repo);
    let mut seen: Vec<(String, String)> = rows
        .iter()
        .map(|e| (e.action.clone(), e.object.clone().unwrap_or_default()))
        .collect();
    seen.sort();
    assert_eq!(
        seen,
        vec![
            ("session.command".to_string(), "cargo test".to_string()),
            ("session.edit".to_string(), format!("{repo}/src/a.rs")),
            ("session.edit".to_string(), format!("{repo}/src/new.rs")),
        ]
    );
    for row in &rows {
        assert_eq!(row.actor_id.as_deref(), Some("codex"), "{row:?}");
        assert_eq!(row.actor_kind, "agent");
        assert_eq!(row.session_id.as_deref(), Some("THREAD-1"));
        assert!(row.verdict_json.is_none(), "no gate saw this: {row:?}");
        let detail: serde_json::Value =
            serde_json::from_str(row.detail_json.as_deref().unwrap()).unwrap();
        assert_eq!(detail["source"], "transcript");
        assert_eq!(detail["transcript_version"], "0.149.1");
    }
}

#[test]
fn unknown_and_malformed_codex_lines_are_counted_and_never_panic() {
    let repo_dir = tempfile::tempdir().unwrap();
    let repo = repo_dir.path().to_str().unwrap();
    let codex = tempfile::tempdir().unwrap();
    let empty_claude = tempfile::tempdir().unwrap();
    let valid = run(9, "ls", repo);
    let truncated = valid[..valid.len() - 5].to_string();
    let lines = vec![
        session_meta("THREAD-2", repo),
        "this is not json".to_string(),
        truncated,
        r#"{"foo":1}"#.to_string(),
        r#"{"timestamp":"2026-09-01T12:00:01.000Z","type":"surprise","payload":{}}"#.to_string(),
        // The shape an older Codex wrote: no envelope.
        r#"{"type":"message","role":"user","content":[]}"#.to_string(),
        // A shell call in a shape this reader does not know.
        envelope(
            2,
            "response_item",
            serde_json::json!({ "type": "function_call", "name": "shell_command",
                                "arguments": "{\"command\":\"ls\"}", "call_id": "c" }),
        ),
        envelope(
            3,
            "response_item",
            serde_json::json!({ "type": "local_shell_call",
                                "action": { "type": "other", "command": ["ls"] } }),
        ),
        // A command that is not a literal.
        exec(4, "const c = 'ls'; await tools.exec_command({cmd: c});"),
        // A call to a tool that changes nothing is not a gap.
        envelope(
            5,
            "response_item",
            serde_json::json!({ "type": "function_call", "name": "wait", "arguments": "{}" }),
        ),
        valid,
    ];
    write_lines(&rollout_path(codex.path(), "THREAD-2"), &lines);

    let out = with_roots(Some(empty_claude.path()), Some(codex.path()), || {
        ingest_transcripts(repo)
    });

    assert_eq!(out.recorded, 1, "the one readable command: {out:?}");
    // Not JSON, truncated, no envelope, an unknown kind, the older envelope-less
    // shape, a shell call and a local shell call in unknown shapes, and a
    // command that is not a literal.
    assert_eq!(out.skipped_lines, 8, "{out:?}");
    assert_eq!(rows(repo).len(), 1);
}

#[test]
fn a_call_before_the_session_meta_is_counted_not_placed() {
    let repo_dir = tempfile::tempdir().unwrap();
    let repo = repo_dir.path().to_str().unwrap();
    let codex = tempfile::tempdir().unwrap();
    let empty_claude = tempfile::tempdir().unwrap();
    write_lines(
        &rollout_path(codex.path(), "THREAD-3"),
        &[run(1, "ls", repo), session_meta("THREAD-3", repo)],
    );

    let out = with_roots(Some(empty_claude.path()), Some(codex.path()), || {
        ingest_transcripts(repo)
    });

    assert_eq!((out.recorded, out.skipped_lines), (0, 1), "{out:?}");
}

#[test]
fn a_missing_codex_override_is_reported_not_read_as_no_sessions() {
    let repo_dir = tempfile::tempdir().unwrap();
    let repo = repo_dir.path().to_str().unwrap();
    let claude = tempfile::tempdir().unwrap();
    let scratch = tempfile::tempdir().unwrap();
    let missing = scratch.path().join("no-such-dir");

    let out = with_roots(Some(claude.path()), Some(&missing), || {
        ingest_transcripts(repo)
    });

    assert_eq!(out.walk_complete, Some(false), "{out:?}");
    assert!(out.error.contains("Codex"), "{out:?}");
    assert!(out.error.contains("no-such-dir"), "{out:?}");

    // The same when a Claude corpus is there to read: the Codex gap is still
    // said, and does not cost the Claude rows.
    let file = scratch.path().join("a-file");
    std::fs::write(&file, "x").unwrap();
    std::fs::create_dir_all(claude.path().join("slug")).unwrap();
    std::fs::write(
        claude.path().join_parts("slug/S1.jsonl"),
        serde_json::json!({
            "type": "assistant", "sessionId": "S1", "timestamp": stamp(1), "cwd": repo,
            "message": { "content": [
                { "type": "tool_use", "name": "Edit", "input": { "file_path": format!("{repo}/a.rs") } }
            ]}
        })
        .to_string()
            + "\n",
    )
    .unwrap();
    let out = with_roots(Some(claude.path()), Some(&file), || {
        ingest_transcripts(repo)
    });
    assert_eq!(out.recorded, 1, "{out:?}");
    assert_eq!(out.walk_complete, Some(false), "{out:?}");
    assert!(out.error.contains("Codex"), "{out:?}");
}

#[cfg(unix)]
#[test]
fn an_unreadable_codex_root_is_an_incomplete_walk_with_a_reason() {
    use std::os::unix::fs::PermissionsExt;
    let repo_dir = tempfile::tempdir().unwrap();
    let repo = repo_dir.path().to_str().unwrap();
    let claude = tempfile::tempdir().unwrap();
    let codex = tempfile::tempdir().unwrap();
    let shut = codex.path().join("2026");
    std::fs::create_dir_all(&shut).unwrap();
    std::fs::set_permissions(&shut, std::fs::Permissions::from_mode(0o000)).unwrap();
    let readable = std::fs::read_dir(&shut).is_ok();

    let out = with_roots(Some(claude.path()), Some(codex.path()), || {
        ingest_transcripts(repo)
    });

    std::fs::set_permissions(&shut, std::fs::Permissions::from_mode(0o755)).unwrap();
    if readable {
        return; // running as a user the mode does not bind
    }
    assert_eq!(out.walk_complete, Some(false), "{out:?}");
    assert!(out.error.contains("Codex"), "{out:?}");
}

#[test]
fn a_codex_directory_that_was_never_there_is_not_an_error() {
    let repo_dir = tempfile::tempdir().unwrap();
    let repo = repo_dir.path().to_str().unwrap();
    let claude = tempfile::tempdir().unwrap();

    // `None` leaves the Codex root at its default under the test's own HOME.
    let out = with_roots(Some(claude.path()), None, || ingest_transcripts(repo));

    assert_eq!(out.error, "", "{out:?}");
    assert_eq!(out.walk_complete, Some(true), "{out:?}");
}

/// Two worktrees as the family tests have them: plain directories, the ledger
/// under the first.
struct Pair {
    _root: tempfile::TempDir,
    base: String,
    wt: [String; 2],
}

impl Pair {
    fn new() -> Self {
        let root = tempfile::tempdir().unwrap();
        let base = crate::test_support::canonical_slash_path(root.path()).unwrap();
        let wt = ["w1", "w2"].map(|name| {
            let path = std::path::PathBuf::from(format!("{}/{name}", base.display()));
            std::fs::create_dir_all(&path).unwrap();
            path.to_string_lossy().into_owned()
        });
        Self {
            base: base.to_string_lossy().into_owned(),
            _root: root,
            wt,
        }
    }

    fn pass(&self) -> CatchUp {
        pass::ingest_family_until(&self.wt[0], &self.wt[0], &[self.wt[1].clone()], &mut |_| {
            false
        })
    }
}

fn claude_edit(cwd: &str, session: &str, second: u32, file: &str) -> String {
    serde_json::json!({
        "type": "assistant", "sessionId": session, "timestamp": stamp(second),
        "version": "2.1.241", "cwd": cwd,
        "message": { "content": [
            { "type": "tool_use", "name": "Edit", "input": { "file_path": file } }
        ]}
    })
    .to_string()
}

#[test]
fn both_sources_in_one_pass_are_attributed_to_their_own_worktrees() {
    let pair = Pair::new();
    let claude = tempfile::tempdir().unwrap();
    let codex = tempfile::tempdir().unwrap();
    let [w1, w2] = &pair.wt;
    write_lines(
        &claude.path().join_parts("slug/C1.jsonl"),
        &[
            claude_edit(w1, "C1", 1, &format!("{w1}/claude1.rs")),
            claude_edit(w2, "C1", 2, &format!("{w2}/claude2.rs")),
        ],
    );
    write_lines(
        &rollout_path(codex.path(), "X1"),
        &[
            session_meta("X1", w2),
            run(3, "cargo build", w2),
            patch(4, &format!("*** Update File: {w1}/codex1.rs")),
            // Outside every worktree of the family: nobody's.
            run(5, "ls", "/elsewhere"),
        ],
    );

    let out = with_roots(Some(claude.path()), Some(codex.path()), || pair.pass());

    assert_eq!(out.recorded, 4, "{out:?}");
    assert_eq!(out.transcripts, 2, "{out:?}");
    assert_eq!(out.transcripts_listed, 2, "{out:?}");
    assert_eq!(out.walk_complete, Some(true), "{out:?}");
    let mut seen: Vec<(String, String, String)> = rows(&pair.wt[0])
        .into_iter()
        .map(|e| {
            let owner = e.worktree_path.unwrap_or_else(|| "<anchor>".to_string());
            (
                owner.replace(&pair.base, "$ROOT"),
                e.actor_id.unwrap_or_default(),
                e.object.unwrap_or_default().replace(&pair.base, "$ROOT"),
            )
        })
        .collect();
    seen.sort();
    let want = |owner: &str, actor: &str, object: &str| {
        (owner.to_string(), actor.to_string(), object.to_string())
    };
    assert_eq!(
        seen,
        vec![
            want("$ROOT/w2", "claude-code", "$ROOT/w2/claude2.rs"),
            want("$ROOT/w2", "codex", "cargo build"),
            // The ledger's own worktree is the one whose rows name no other.
            want("<anchor>", "claude-code", "$ROOT/w1/claude1.rs"),
            want("<anchor>", "codex", "$ROOT/w1/codex1.rs"),
        ]
    );
}

#[test]
fn a_second_pass_adds_no_codex_rows_and_an_appended_call_is_read_in_context() {
    let repo_dir = tempfile::tempdir().unwrap();
    let repo = repo_dir.path().to_str().unwrap();
    let codex = tempfile::tempdir().unwrap();
    let empty_claude = tempfile::tempdir().unwrap();
    let path = rollout_path(codex.path(), "THREAD-4");
    write_lines(
        &path,
        &[session_meta("THREAD-4", repo), run(1, "first", repo)],
    );

    let (first, second, third) = with_roots(Some(empty_claude.path()), Some(codex.path()), || {
        let first = ingest_transcripts(repo);
        let second = ingest_transcripts(repo);
        // The cursor now stands past `session_meta`: the new call must still
        // be placed in its thread and directory.
        append_text(&path, &(run(2, "second", repo) + "\n"));
        (first, second, ingest_transcripts(repo))
    });

    assert_eq!((first.recorded, second.recorded, third.recorded), (1, 0, 1));
    assert_eq!(
        second.transcripts, 0,
        "an unchanged rollout is not reopened"
    );
    let rows = rows(repo);
    assert_eq!(rows.len(), 2);
    for row in rows {
        assert_eq!(row.session_id.as_deref(), Some("THREAD-4"));
        assert_eq!(row.actor_id.as_deref(), Some("codex"));
    }
}

/// A legacy `session.edit` row, written before the first pass: it freezes the
/// baseline floor the old watermark drew, at "now".
fn legacy_row(repo: &str) {
    ledger::append(ledger::Draft {
        repo_path: repo.to_string(),
        action: "session.edit".into(),
        object: Some("legacy".into()),
        ..Default::default()
    })
    .unwrap();
}

#[test]
fn the_legacy_baseline_floor_holds_claude_to_it_and_does_not_hold_codex() {
    let repo_dir = tempfile::tempdir().unwrap();
    let repo = repo_dir.path().to_str().unwrap();
    legacy_row(repo);
    let claude = tempfile::tempdir().unwrap();
    let codex = tempfile::tempdir().unwrap();
    // Both calls are from 2026-09-01, long before the baseline.
    write_lines(
        &claude.path().join_parts("slug/C1.jsonl"),
        &[claude_edit(repo, "C1", 1, &format!("{repo}/claude.rs"))],
    );
    write_lines(
        &rollout_path(codex.path(), "X2"),
        &[session_meta("X2", repo), run(2, "cargo test", repo)],
    );

    let out = with_roots(Some(claude.path()), Some(codex.path()), || {
        ingest_transcripts(repo)
    });

    assert_eq!(out.recorded, 1, "{out:?}");
    let objects: Vec<String> = rows(repo)
        .into_iter()
        .filter_map(|e| e.object)
        .filter(|o| o != "legacy")
        .collect();
    assert_eq!(
        objects,
        vec!["cargo test".to_string()],
        "the Claude call was the old watermark's; the Codex one never was"
    );
}

#[test]
fn caps_apply_per_source_so_a_full_claude_root_does_not_starve_codex() {
    let repo_dir = tempfile::tempdir().unwrap();
    let repo = repo_dir.path().to_str().unwrap();
    let claude = tempfile::tempdir().unwrap();
    let codex = tempfile::tempdir().unwrap();
    for i in 0..(MAX_WALK_FILES + 3) {
        let dir = claude.path().join(format!("p{}", i % 50));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join(format!("{i}.jsonl")), "").unwrap();
    }
    write_lines(
        &rollout_path(codex.path(), "X3"),
        &[session_meta("X3", repo), run(1, "cargo test", repo)],
    );

    let out = with_roots(Some(claude.path()), Some(codex.path()), || {
        ingest_transcripts(repo)
    });

    assert_eq!(out.unlisted_cap, 3, "{out:?}");
    assert_eq!(
        out.transcripts_listed,
        i64::try_from(MAX_WALK_FILES).unwrap() + 1,
        "{out:?}"
    );
    assert_eq!(out.recorded, 1, "the Codex rollout is read: {out:?}");
    assert!(out.truncated, "{out:?}");
    assert_eq!(out.walk_complete, Some(false), "{out:?}");
}

#[test]
fn a_codex_cursor_is_not_forgotten_while_its_root_is_not_walked() {
    let repo_dir = tempfile::tempdir().unwrap();
    let repo = repo_dir.path().to_str().unwrap();
    let claude = tempfile::tempdir().unwrap();
    let codex = tempfile::tempdir().unwrap();
    write_lines(
        &rollout_path(codex.path(), "X4"),
        &[session_meta("X4", repo), run(1, "cargo test", repo)],
    );
    let scratch = tempfile::tempdir().unwrap();
    let missing = scratch.path().join("gone");

    let (first, between, again) = with_roots(Some(claude.path()), Some(codex.path()), || {
        let first = ingest_transcripts(repo);
        // The root goes away for a pass (an unmounted volume): the cursor is
        // not evidence that the file is gone.
        let between = with_roots(Some(claude.path()), Some(&missing), || {
            ingest_transcripts(repo)
        });
        (first, between, ingest_transcripts(repo))
    });

    assert_eq!(first.recorded, 1, "{first:?}");
    assert_eq!(between.recorded, 0, "{between:?}");
    assert_eq!(again.recorded, 0, "the rollout was replayed: {again:?}");
    assert_eq!(rows(repo).len(), 1);
}

/// A resume that cannot read the start of the rollout (its first line is past
/// the per-line bound) must not place the resumed call by a guessed directory:
/// it is counted unread, with the first pass's rows untouched.
#[test]
fn a_resume_that_cannot_recover_the_context_counts_the_calls_instead_of_placing_them() {
    let pair = Pair::new();
    let w1 = &pair.wt[0];
    let codex = tempfile::tempdir().unwrap();
    let claude = tempfile::tempdir().unwrap();
    let path = rollout_path(codex.path(), "HUGEMETA");
    let mut meta: serde_json::Value = serde_json::from_str(&session_meta("HUGEMETA", w1)).unwrap();
    meta["payload"]["base_instructions"] = serde_json::json!("x".repeat(9 << 20));
    write_lines(&path, &[meta.to_string()]);

    let second = with_roots(Some(claude.path()), Some(codex.path()), || {
        pair.pass();
        append_text(&path, &(run(5, "later", w1) + "\n"));
        pair.pass()
    });

    assert_eq!(
        (second.recorded, second.skipped_lines),
        (0, 1),
        "{second:?}"
    );
}

/// A resume whose replay does not fit what is left of the pass's budget is
/// deferred, never dropped: the pass says it was cut short (so it is not a
/// finished catch-up), and the next pass, with its budget back, reads it.
#[test]
fn a_resume_deferred_by_the_budget_leaves_the_pass_truncated_and_is_read_next_pass() {
    let pair = Pair::new();
    let w1 = &pair.wt[0];
    let codex = tempfile::tempdir().unwrap();
    let claude = tempfile::tempdir().unwrap();
    let path = rollout_path(codex.path(), "DEFER");
    write_lines(&path, &[session_meta("DEFER", w1), run(1, "first", w1)]);

    let (first, deferred, next) = with_roots(Some(claude.path()), Some(codex.path()), || {
        let first = pair.pass();
        append_text(&path, &(run(5, "later", w1) + "\n"));
        pass::RESUME_BUDGET.with(|budget| budget.set(Some(0)));
        let deferred = pair.pass();
        pass::RESUME_BUDGET.with(|budget| budget.set(None));
        (first, deferred, pair.pass())
    });

    assert!(first.finished(), "{first:?}");
    assert_eq!(deferred.recorded, 0, "{deferred:?}");
    assert!(deferred.truncated, "{deferred:?}");
    assert!(
        !deferred.finished(),
        "a deferred resume read as finished: {deferred:?}"
    );
    assert!(
        deferred.error.contains("deferred to the next pass"),
        "{deferred:?}"
    );
    assert_eq!(next.recorded, 1, "the deferred call was dropped: {next:?}");
    assert!(next.finished(), "{next:?}");
}

fn call(second: u32, payload: serde_json::Value) -> String {
    envelope(second, "response_item", payload)
}

/// The shapes the ordinary Codex CLI writes (Codex's protocol types), as
/// synthetic fixtures: the arguments are a JSON *string*, an argv is an array,
/// and a freeform patch is the raw text.
#[test]
fn the_ordinary_codex_tool_call_shapes_are_read() {
    let repo_dir = tempfile::tempdir().unwrap();
    let repo = repo_dir.path().to_str().unwrap();
    let codex = tempfile::tempdir().unwrap();
    let empty_claude = tempfile::tempdir().unwrap();
    let args = |v: serde_json::Value| v.to_string();
    let lines = vec![
        session_meta("THREAD-5", repo),
        call(
            1,
            serde_json::json!({ "type": "function_call", "name": "exec_command", "call_id": "a",
                "arguments": args(serde_json::json!({ "cmd": "cargo build", "workdir": repo,
                                                      "yield_time_ms": 1000 })) }),
        ),
        call(
            2,
            serde_json::json!({ "type": "function_call", "name": "shell", "call_id": "b",
                "arguments": args(serde_json::json!({ "command": ["bash", "-lc", "make all"],
                                                      "workdir": "sub" })) }),
        ),
        call(
            3,
            serde_json::json!({ "type": "local_shell_call", "call_id": "c", "status": "completed",
                "action": { "type": "exec", "command": ["git", "status"],
                            "working_directory": repo } }),
        ),
        call(
            4,
            serde_json::json!({ "type": "custom_tool_call", "name": "apply_patch", "call_id": "d",
                "input": format!("*** Begin Patch\n*** Update File: src/p.rs\n@@\n-a\n+b\n*** Add File: {repo}/n.rs\n+x\n*** End Patch") }),
        ),
        // Tools that change nothing, and a function call's output.
        call(
            5,
            serde_json::json!({ "type": "function_call", "name": "wait", "arguments": "{}", "call_id": "e" }),
        ),
        call(
            6,
            serde_json::json!({ "type": "function_call_output", "call_id": "a", "output": "ok" }),
        ),
    ];
    write_lines(&rollout_path(codex.path(), "THREAD-5"), &lines);

    let out = with_roots(Some(empty_claude.path()), Some(codex.path()), || {
        ingest_transcripts(repo)
    });

    assert_eq!((out.recorded, out.skipped_lines), (5, 0), "{out:?}");
    let mut seen: Vec<(String, String)> = rows(repo)
        .into_iter()
        .map(|e| (e.action, e.object.unwrap_or_default()))
        .collect();
    seen.sort();
    assert_eq!(
        seen,
        vec![
            ("session.command".to_string(), "cargo build".to_string()),
            ("session.command".to_string(), "git status".to_string()),
            ("session.command".to_string(), "make all".to_string()),
            ("session.edit".to_string(), format!("{repo}/n.rs")),
            ("session.edit".to_string(), format!("{repo}/src/p.rs")),
        ]
    );
}

#[test]
fn a_relative_workdir_attributes_to_the_turns_directory() {
    let pair = Pair::new();
    let codex = tempfile::tempdir().unwrap();
    let empty_claude = tempfile::tempdir().unwrap();
    let [w1, w2] = &pair.wt;
    write_lines(
        &rollout_path(codex.path(), "X5"),
        &[
            session_meta("X5", &pair.base),
            call(
                1,
                serde_json::json!({ "type": "function_call", "name": "exec_command", "call_id": "a",
                    "arguments": serde_json::json!({ "cmd": "ls", "workdir": "w2" }).to_string() }),
            ),
            call(
                2,
                serde_json::json!({ "type": "function_call", "name": "exec_command", "call_id": "b",
                    "arguments": serde_json::json!({ "cmd": "pwd", "workdir": w1 }).to_string() }),
            ),
        ],
    );

    let out = with_roots(Some(empty_claude.path()), Some(codex.path()), || {
        pair.pass()
    });

    assert_eq!(out.recorded, 2, "{out:?}");
    let owners: Vec<(String, String)> = {
        let mut v: Vec<_> = rows(w1)
            .into_iter()
            .map(|e| (e.object.unwrap(), e.worktree_path.unwrap_or_default()))
            .collect();
        v.sort();
        v
    };
    assert_eq!(
        owners,
        vec![
            ("ls".to_string(), w2.clone()),
            ("pwd".to_string(), String::new())
        ]
    );
}

#[test]
fn a_function_call_whose_arguments_do_not_parse_is_counted() {
    let repo_dir = tempfile::tempdir().unwrap();
    let repo = repo_dir.path().to_str().unwrap();
    let codex = tempfile::tempdir().unwrap();
    let empty_claude = tempfile::tempdir().unwrap();
    let bad = |name: &str, arguments: &str| {
        call(
            1,
            serde_json::json!({ "type": "function_call", "name": name, "arguments": arguments,
                                "call_id": "x" }),
        )
    };
    write_lines(
        &rollout_path(codex.path(), "THREAD-6"),
        &[
            session_meta("THREAD-6", repo),
            bad("exec_command", "not json"),
            bad("exec_command", "{}"),
            bad("shell", r#"{"command":"a string, not an argv"}"#),
            bad("shell", r#"{"command":[]}"#),
        ],
    );

    let out = with_roots(Some(empty_claude.path()), Some(codex.path()), || {
        ingest_transcripts(repo)
    });

    assert_eq!((out.recorded, out.skipped_lines), (0, 4), "{out:?}");
}

/// Runs `f` with the Codex variables as given and the Claude root pointed away.
fn codex_root_with(
    codex_home: Option<&std::path::Path>,
    over: Option<&std::path::Path>,
) -> std::path::PathBuf {
    let serial = crate::test_support::env::env_serial();
    let mut env = crate::test_support::env::bind_env(&serial);
    env = match codex_home {
        Some(path) => env.set("CODEX_HOME", path),
        None => env.remove("CODEX_HOME"),
    };
    env = match over {
        Some(path) => env.set(CODEX_ENV, path),
        None => env.remove(CODEX_ENV),
    };
    let _env = env;
    source::sources()
        .iter()
        .find(|s| s.actor_id() == "codex")
        .and_then(|s| s.roots().list.into_iter().next())
        .unwrap()
        .path
}

#[test]
fn the_codex_root_is_the_override_then_codex_home_then_the_home_directory() {
    let home = tempfile::tempdir().unwrap();
    let other = tempfile::tempdir().unwrap();
    assert_eq!(
        codex_root_with(Some(home.path()), Some(other.path())),
        other.path(),
        "the override wins"
    );
    assert_eq!(
        codex_root_with(Some(home.path()), None),
        home.path().join("sessions"),
        "CODEX_HOME names Codex's home, whose sessions are below it"
    );
    // Neither: under the process's own (hermetic) HOME, never the real one.
    let default = codex_root_with(None, None);
    assert!(default.ends_with(".codex/sessions"), "{default:?}");
    assert!(
        default.starts_with(crate::test_support::env::hermetic::root()),
        "{default:?} is outside the hermetic root"
    );
}

fn git_cmd(dir: &std::path::Path, args: &[&str], unix_secs: Option<i64>) -> String {
    use crate::procguard::LockedSpawn;
    let mut cmd = std::process::Command::new("git");
    cmd.current_dir(dir).args(args);
    if let Some(secs) = unix_secs {
        let date = format!("{secs} +0000");
        cmd.env("GIT_AUTHOR_DATE", &date)
            .env("GIT_COMMITTER_DATE", &date);
    }
    let out = cmd.output_locked().unwrap();
    assert!(
        out.status.success(),
        "git {args:?} failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

fn init_real_git_repo() -> (tempfile::TempDir, String) {
    let dir = tempfile::tempdir().unwrap();
    git_cmd(dir.path(), &["init", "-b", "main"], None);
    git_cmd(dir.path(), &["config", "user.name", "Waylode Test"], None);
    git_cmd(
        dir.path(),
        &["config", "user.email", "test@waylode.local"],
        None,
    );
    let repo = crate::test_support::canonical_slash_path(dir.path())
        .unwrap()
        .to_string_lossy()
        .into_owned();
    (dir, repo)
}

#[test]
fn codex_git_commit_with_output_attributes_commit_to_session() {
    let (repo_dir, repo) = init_real_git_repo();
    let now_secs = i64::try_from(ledger::ids::now_millis() / 1000).unwrap();
    git_cmd(
        repo_dir.path(),
        &["commit", "--allow-empty", "-m", "codex attributed commit"],
        Some(now_secs),
    );
    let sha = git_cmd(repo_dir.path(), &["rev-parse", "HEAD"], None);

    let budget = flight::Budget::unbounded();
    ingest_reflogs(&repo, &repo, &Ok(vec![]), 18, &budget);

    let at_ms = u64::try_from(now_secs).unwrap() * 1000;
    let call_ts = ledger::ids::iso8601_utc(at_ms - 2_000);
    let out_ts = ledger::ids::iso8601_utc(at_ms + 1_000);
    let meta_ts = ledger::ids::iso8601_utc(at_ms - 5_000);

    let codex = tempfile::tempdir().unwrap();
    let empty_claude = tempfile::tempdir().unwrap();
    let path = rollout_path(codex.path(), "CODEX-ATTR-1");
    write_lines_fresh(
        &path,
        &[
            serde_json::json!({
                "timestamp": meta_ts,
                "type": "session_meta",
                "payload": { "id": "CODEX-ATTR-1", "cwd": repo, "cli_version": "0.149.1" }
            })
            .to_string(),
            serde_json::json!({
                "timestamp": meta_ts,
                "type": "turn_context",
                "payload": { "turn_id": "t1", "cwd": repo }
            })
            .to_string(),
            serde_json::json!({
                "timestamp": call_ts,
                "type": "response_item",
                "payload": {
                    "type": "function_call",
                    "name": "exec_command",
                    "call_id": "call_commit_1",
                    "arguments": serde_json::json!({
                        "cmd": "git commit --allow-empty -m \"codex attributed commit\"",
                        "workdir": repo
                    }).to_string()
                }
            })
            .to_string(),
            serde_json::json!({
                "timestamp": out_ts,
                "type": "response_item",
                "payload": {
                    "type": "function_call_output",
                    "call_id": "call_commit_1",
                    "output": "Chunk ID: 1\nProcess exited with code 0\nOutput:\n[main abc1234] codex attributed commit"
                }
            })
            .to_string(),
        ],
    );

    let out = with_roots(Some(empty_claude.path()), Some(codex.path()), || {
        ingest_transcripts(&repo)
    });
    assert_eq!(out.recorded, 1, "{out:?}");

    let cmd_rows = rows(&repo);
    assert_eq!(cmd_rows.len(), 1);
    let row = &cmd_rows[0];
    assert_eq!(row.action, "session.command");
    assert_eq!(row.outcome, "ok");
    assert_eq!(row.duration_ms, Some(3_000));
    let detail: serde_json::Value =
        serde_json::from_str(row.detail_json.as_deref().unwrap()).unwrap();
    assert_eq!(detail["cwd_trusted"], true);
    assert_eq!(detail["result"], "ok");

    let linked = ledger::attribution::link_commits(&repo, std::slice::from_ref(&sha));
    let link = linked.get(&sha).expect("commit should be linked");
    assert_eq!(
        link.session_id.as_deref(),
        Some("CODEX-ATTR-1"),
        "expected Codex session attribution, got {link:?}"
    );
}

#[test]
fn codex_nonzero_exit_and_unfinished_call_do_not_link_commit() {
    let (repo_dir, repo) = init_real_git_repo();
    let now_secs = i64::try_from(ledger::ids::now_millis() / 1000).unwrap();
    git_cmd(
        repo_dir.path(),
        &["commit", "--allow-empty", "-m", "unlinked commit"],
        Some(now_secs),
    );
    let sha = git_cmd(repo_dir.path(), &["rev-parse", "HEAD"], None);

    let budget = flight::Budget::unbounded();
    ingest_reflogs(&repo, &repo, &Ok(vec![]), 18, &budget);

    let at_ms = u64::try_from(now_secs).unwrap() * 1000;
    let meta_ts = ledger::ids::iso8601_utc(at_ms - 5_000);
    let err_call_ts = ledger::ids::iso8601_utc(at_ms - 3_000);
    let err_out_ts = ledger::ids::iso8601_utc(at_ms - 2_000);
    let hanging_ts = ledger::ids::iso8601_utc(at_ms - 1_000);

    let codex = tempfile::tempdir().unwrap();
    let empty_claude = tempfile::tempdir().unwrap();
    let path = rollout_path(codex.path(), "CODEX-NO-LINK");
    // Backdated via `write_lines` so the unfinished call is flushed by `finish(true)`.
    write_lines(
        &path,
        &[
            serde_json::json!({
                "timestamp": meta_ts,
                "type": "session_meta",
                "payload": { "id": "CODEX-NO-LINK", "cwd": repo, "cli_version": "0.149.1" }
            })
            .to_string(),
            serde_json::json!({
                "timestamp": err_call_ts,
                "type": "response_item",
                "payload": {
                    "type": "function_call",
                    "name": "shell",
                    "call_id": "call_fail",
                    "arguments": serde_json::json!({
                        "command": ["bash", "-lc", "git commit --allow-empty -m failed"],
                        "workdir": repo
                    }).to_string()
                }
            })
            .to_string(),
            serde_json::json!({
                "timestamp": err_out_ts,
                "type": "response_item",
                "payload": {
                    "type": "function_call_output",
                    "call_id": "call_fail",
                    "output": r#"{"output":"hook failed","metadata":{"exit_code":1}}"#
                }
            })
            .to_string(),
            serde_json::json!({
                "timestamp": hanging_ts,
                "type": "response_item",
                "payload": {
                    "type": "local_shell_call",
                    "call_id": "call_unfinished",
                    "action": {
                        "type": "exec",
                        "command": ["git", "commit", "--allow-empty", "-m", "unfinished"],
                        "working_directory": repo
                    }
                }
            })
            .to_string(),
        ],
    );

    let out = with_roots(Some(empty_claude.path()), Some(codex.path()), || {
        ingest_transcripts(&repo)
    });
    assert_eq!(out.recorded, 2, "{out:?}");

    let cmd_rows = rows(&repo);
    assert_eq!(cmd_rows.len(), 2);
    let err_row = cmd_rows
        .iter()
        .find(|r| r.object.as_deref() == Some("git commit --allow-empty -m failed"))
        .unwrap();
    let err_detail: serde_json::Value =
        serde_json::from_str(err_row.detail_json.as_deref().unwrap()).unwrap();
    assert_eq!(err_detail["result"], "error");
    assert_eq!(err_row.outcome, "failed");

    let unobs_row = cmd_rows
        .iter()
        .find(|r| r.object.as_deref() == Some("git commit --allow-empty -m unfinished"))
        .unwrap();
    let unobs_detail: serde_json::Value =
        serde_json::from_str(unobs_row.detail_json.as_deref().unwrap()).unwrap();
    assert!(
        unobs_detail.get("result").is_none(),
        "unfinished call must remain Unobserved: {unobs_detail}"
    );
    assert_eq!(unobs_row.duration_ms, None);

    let linked = ledger::attribution::link_commits(&repo, std::slice::from_ref(&sha));
    assert!(
        linked
            .get(&sha)
            .and_then(|l| l.session_id.as_deref())
            .is_none(),
        "errored/unfinished calls must not link commit: {linked:?}"
    );
}

#[test]
fn codex_split_call_and_output_holds_cursor_across_passes_without_duplicates() {
    let repo_dir = tempfile::tempdir().unwrap();
    let repo = repo_dir.path().to_str().unwrap();
    let codex = tempfile::tempdir().unwrap();
    let empty_claude = tempfile::tempdir().unwrap();
    let path = rollout_path(codex.path(), "CODEX-SPLIT");

    // Pass 1: fresh rollout with call only (no output yet).
    write_lines_fresh(
        &path,
        &[
            session_meta("CODEX-SPLIT", repo),
            run(10, "cargo check", repo),
        ],
    );

    let (first, second, third) = with_roots(Some(empty_claude.path()), Some(codex.path()), || {
        let first = ingest_transcripts(repo);
        // Pass 2: output arrives on the next pass.
        let out_line = envelope(
            12,
            "response_item",
            serde_json::json!({
                "type": "function_call_output",
                "call_id": "call_10",
                "output": "Process exited with code 0\nOutput:\nFinished"
            }),
        );
        append_text_fresh(&path, &(out_line + "\n"));
        let second = ingest_transcripts(repo);
        // Pass 3: no further changes -> zero duplicate rows.
        let third = ingest_transcripts(repo);
        (first, second, third)
    });

    assert_eq!(first.recorded, 0, "call should wait for output: {first:?}");
    assert_eq!(
        second.recorded, 1,
        "call should resolve on pass 2: {second:?}"
    );
    assert_eq!(third.recorded, 0, "no duplicates on pass 3: {third:?}");

    let cmd_rows = rows(repo);
    assert_eq!(cmd_rows.len(), 1);
    assert_eq!(cmd_rows[0].duration_ms, Some(2_000));
    let detail: serde_json::Value =
        serde_json::from_str(cmd_rows[0].detail_json.as_deref().unwrap()).unwrap();
    assert_eq!(detail["result"], "ok");
    assert_eq!(detail["cwd_trusted"], true);
}

mod adv2_w4l1;
mod adv_w4l1;
mod adversarial;
mod adversarial2;
mod adversarial3;
mod codemode;
mod roots_retire;
