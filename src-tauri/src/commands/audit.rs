// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Ledger, task binding and catch-up commands.

use super::*;
use crate::ipc_error::CommandError;

// --- the action ledger -------------------------------------------------

/// Reads durable ledger events after `cursor`, oldest first. With `newest`,
/// the newest `limit` of them, so a reader that keeps only recent rows takes
/// one request rather than paging the whole history.
///
/// The frontend's action list is a projection of this, not a store of its own:
/// it holds the last cursor it saw and asks for what followed. That is what
/// makes the history survive a reload, a crash, and a restart — and what makes
/// "everything visible is a projection of the log" true rather than aspirational.
///
/// `session_ids` and `action` narrow the read to one run's rows (a run is two
/// session ids: the terminal's, which the spawn and lifecycle rows carry, and
/// the agent's own, which the transcript rows carry) or to one kind of row.
/// Both are optional; with neither, this is the unfiltered read it always was.
/// Filtered, the read goes through [`crate::ledger::EventQuery`], whose
/// session and action filters are indexed, so a run's rows are found without
/// scanning the history. At most [`MAX_TAIL_SESSIONS`] ids are accepted, and
/// more are refused rather than trimmed. The `limit` applies to the merged
/// answer, and a caller that gets `limit` rows back has been capped.
#[tauri::command(async)]
pub async fn cmd_ledger_tail(
    repo_path: String,
    cursor: i64,
    limit: u32,
    newest: Option<bool>,
    session_ids: Option<Vec<String>>,
    action: Option<String>,
) -> Result<Vec<crate::ledger::LedgerEvent>, IpcError> {
    off_thread(move || {
        let repo = validate_repo(&repo_path)?;
        let address = crate::ledger::bindings::repository_address(&repo.to_string_lossy())
            .map_err(|e| e.to_string())?;
        let newest = newest.unwrap_or(false);
        if session_ids.as_ref().is_none_or(Vec::is_empty) && action.is_none() {
            let read = if newest {
                crate::ledger::tail_newest
            } else {
                crate::ledger::tail
            };
            return read(&address.anchor, cursor, limit)
                .map_err(|e| e.to_string())
                .map_err(CommandError::from);
        }
        filtered_tail(
            &address.anchor,
            cursor,
            limit,
            newest,
            session_ids.as_deref().unwrap_or_default(),
            action,
        )
        .map_err(CommandError::from)
    })
    .await
}

/// Most session ids one filtered tail takes: a run is two, with room for a
/// subagent's.
const MAX_TAIL_SESSIONS: usize = 4;

/// The byte budget of each page a filtered tail reads.
const FILTERED_TAIL_BYTES: usize = 4 << 20;

/// The rows of `session_ids` (or of every session, when empty) after `cursor`,
/// oldest first, at most `limit`: the newest `limit` of them when `newest`.
///
/// One indexed query per id, merged by row id. A page the byte budget cut is an
/// error and not a short answer, because a short answer reads as "that is all
/// there was".
fn filtered_tail(
    anchor: &str,
    cursor: i64,
    limit: u32,
    newest: bool,
    session_ids: &[String],
    action: Option<String>,
) -> Result<Vec<crate::ledger::LedgerEvent>, String> {
    if session_ids.len() > MAX_TAIL_SESSIONS {
        return Err(format!(
            "at most {MAX_TAIL_SESSIONS} session ids can be read at once, got {}",
            session_ids.len()
        ));
    }
    let wanted: Vec<Option<&String>> = if session_ids.is_empty() {
        vec![None]
    } else {
        session_ids.iter().map(Some).collect()
    };
    let mut rows: Vec<crate::ledger::LedgerEvent> = Vec::new();
    for session in wanted {
        let query = crate::ledger::EventQuery {
            after: cursor,
            limit,
            descending: newest,
            action: action.clone(),
            session_id: session.cloned(),
            ..crate::ledger::EventQuery::default()
        };
        let Some(page) = crate::ledger::query_readonly_page(anchor, &query, FILTERED_TAIL_BYTES)
            .map_err(|e| e.to_string())?
        else {
            continue;
        };
        if page.byte_capped {
            return Err("a ledger page was cut by its byte budget; narrow the read".to_string());
        }
        rows.extend(page.events);
    }
    rows.sort_by_key(|event| event.id);
    rows.dedup_by_key(|event| event.id);
    let limit = limit.clamp(1, 1000) as usize;
    if rows.len() > limit {
        if newest {
            rows.drain(..rows.len() - limit);
        } else {
            rows.truncate(limit);
        }
    }
    Ok(rows)
}

/// Reports whether the ledger is recording for this repository.
///
/// Separate from the events themselves on purpose. A repository whose ledger
/// cannot be opened returns an empty history, and an empty history is exactly
/// what a repository with nothing in it returns; without this, the two would be
/// the same picture.
#[tauri::command(async)]
pub async fn cmd_ledger_status(repo_path: String) -> Result<crate::ledger::LedgerStatus, IpcError> {
    off_thread(move || {
        let repo = validate_repo(&repo_path)?;
        crate::ledger::bindings::repository_status(&repo.to_string_lossy())
            .map_err(|e| e.to_string())
            .map_err(CommandError::from)
    })
    .await
}

/// Reads both ledger status and the newest event tail after `cursor` under one
/// repository validation and worktree-family lookup.
#[tauri::command(async)]
pub async fn cmd_ledger_sync(
    repo_path: String,
    cursor: i64,
    limit: u32,
    newest: Option<bool>,
) -> Result<crate::ledger::LedgerSync, IpcError> {
    off_thread(move || {
        let repo = validate_repo(&repo_path)?;
        crate::ledger::bindings::repository_sync(
            &repo.to_string_lossy(),
            cursor,
            limit,
            newest.unwrap_or(true),
        )
        .map_err(|e| e.to_string())
        .map_err(CommandError::from)
    })
    .await
}

// --- task binding ------------------------------------------------------

/// DevCouncil tasks currently leased in this repository.
///
/// Read-only. GitPulse never acquires, renews or releases a lease: those
/// contend with an active agent's writer lease, and a UI process that takes one
/// strands the task when the window closes.
#[tauri::command(async)]
pub async fn cmd_task_view(repo_path: String) -> Result<crate::tasks::TaskView, IpcError> {
    off_thread(move || {
        let repo = validate_repo(&repo_path)?;
        let address = crate::ledger::bindings::repository_address(&repo.to_string_lossy())
            .map_err(|e| e.to_string())?;
        Ok(crate::tasks::view(&address.anchor))
    })
    .await
}

/// The scopes several tasks declare. A task the store does not hold, or a
/// repository with no store, is simply absent from the list.
///
/// One call for the whole set, because finding the store authenticates the
/// repository with a `git worktree list`: a per-task command started one git
/// process for every task title the Work view showed, on every refresh.
#[tauri::command(async)]
pub async fn cmd_task_scopes(
    repo_path: String,
    task_ids: Vec<String>,
) -> Result<Vec<crate::tasks::TaskScope>, IpcError> {
    off_thread(move || task_scopes(&repo_path, &task_ids)).await
}

pub(super) fn task_scopes(
    repo_path: &str,
    task_ids: &[String],
) -> Result<Vec<crate::tasks::TaskScope>, CommandError> {
    let repo = validate_repo(repo_path)?;
    if task_ids.is_empty() {
        return Ok(Vec::new());
    }
    let address = crate::ledger::bindings::repository_address(&repo.to_string_lossy())
        .map_err(|e| e.to_string())?;
    crate::tasks::scopes(&address.anchor, task_ids).map_err(CommandError::from)
}

/// Writes structured `planned_symbols` for a task into the repository's
/// `dc-store` database without modifying `agent_appended_symbols`.
#[tauri::command(async)]
pub async fn cmd_set_task_planned_symbols(
    repo_path: String,
    task_id: String,
    planned_symbols: Vec<String>,
) -> Result<crate::tasks::SetPlannedSymbolsResult, IpcError> {
    off_thread(move || set_task_planned_symbols(&repo_path, &task_id, &planned_symbols)).await
}

pub(super) fn set_task_planned_symbols(
    repo_path: &str,
    task_id: &str,
    planned_symbols: &[String],
) -> Result<crate::tasks::SetPlannedSymbolsResult, CommandError> {
    let repo = validate_repo(repo_path)?;
    let address = crate::ledger::bindings::repository_address(&repo.to_string_lossy())
        .map_err(|e| e.to_string())?;
    crate::tasks::set_planned_symbols(&address.anchor, task_id, planned_symbols)
        .map_err(CommandError::from)
}

/// The catch-up a bind or unbind runs first: the worktree's own, inside the
/// ordinary catch-up budget.
fn catch_up_before_binding(
    address: &crate::ledger::bindings::BindingAddress,
) -> crate::ingest::CatchUp {
    crate::ingest::catch_up_into_bounded(
        &address.anchor,
        &address.worktree,
        Some(crate::ingest::CATCH_UP_DEADLINE),
    )
}

/// Whether a catch-up is a PARTIAL result rather than a failure: it is
/// `truncated` only because reflog entries are known and not yet recorded
/// (more than a window since the last pass, a log longer than the first pass
/// reads, a worktree past the per-pass bound), every write that was tried
/// landed, and nothing else went wrong. The next pass carries on from where
/// this one stopped, so a bind over a long log is not a failed one. A deadline
/// that cut the pass, a failed write or any other error is not partial.
fn is_partial(found: &crate::ingest::CatchUp) -> bool {
    // Transcripts the walk left unlisted are a standing, counted condition of
    // the corpus, not a failed pass: they are visible as unlisted counts, and
    // a bind must not add a failure for them every time it runs.
    let backlog = found.reflog_pending > 0
        || found.reflog_unreached
        || found.reflog_refs_skipped > 0
        || found.transcripts_unlisted > 0
        || found.unlisted_lower_bound;
    found.truncated
        && backlog
        && found.failed_records == 0
        && found.error.split("; ").all(|part| {
            part.starts_with("catch-up truncated: ") && !part.contains("deadline elapsed")
        })
}

/// Runs `catch_up` for the address a binding change is about to be written at,
/// and returns what it found as the `detail_json` of that row:
/// `{"catch_up": {"ok", "partial", "truncated", "recorded", "failed_records",
/// "reflog_pending", "error"}}` (`partial`: see [`is_partial`]; it is `ok`),
/// plus a `note` when
/// there was nothing to read.
///
/// The catch-up is best-effort. Whatever it does, the binding is written, and
/// one that did not finish is counted
/// ([`crate::ledger::record_catch_up_failure`], surfaced as
/// `LedgerStatus::catch_up_failures`, apart from dropped appends) as well as
/// recorded on the row, so a failure never reads as a clean bind. No home
/// directory to find transcripts in is "nothing to read": `ok` stays true, it
/// is not counted, and the row keeps the reason as a `note`.
fn catch_up_note(
    address: &crate::ledger::bindings::BindingAddress,
    catch_up: impl FnOnce(&crate::ledger::bindings::BindingAddress) -> crate::ingest::CatchUp,
) -> Option<String> {
    let found = catch_up(address);
    let nothing_to_read = found.error == crate::ingest::NO_TRANSCRIPT_ROOT;
    let partial = is_partial(&found);
    let ok = found.failed_records == 0
        && (partial || ((found.error.is_empty() || nothing_to_read) && !found.truncated));
    if !ok {
        crate::ledger::record_catch_up_failure(&address.anchor);
    }
    let mut note = serde_json::json!({
        "ok": ok,
        "partial": partial,
        "truncated": found.truncated,
        "recorded": found.recorded,
        "transcripts_unlisted": found.transcripts_unlisted,
        "failed_records": found.failed_records,
        "reflog_pending": found.reflog_pending,
        "error": if nothing_to_read {
            String::new()
        } else {
            found.error.chars().take(500).collect::<String>()
        },
    });
    if nothing_to_read {
        note["note"] = found.error.into();
    }
    Some(serde_json::json!({ "catch_up": note }).to_string())
}

/// [`crate::ledger::bindings::bind_with`] after `catch_up`.
pub(super) fn bind_after_catch_up(
    repo_path: &str,
    worktree_path: &str,
    task_id: &str,
    catch_up: impl FnOnce(&crate::ledger::bindings::BindingAddress) -> crate::ingest::CatchUp,
) -> Result<i64, String> {
    crate::ledger::bindings::bind_with(repo_path, worktree_path, task_id, |address| {
        catch_up_note(address, catch_up)
    })
    .map_err(|e| e.to_string())
}

/// [`crate::ledger::bindings::unbind_with`] after `catch_up`.
pub(super) fn unbind_after_catch_up(
    repo_path: &str,
    worktree_path: &str,
    catch_up: impl FnOnce(&crate::ledger::bindings::BindingAddress) -> crate::ingest::CatchUp,
) -> Result<i64, String> {
    crate::ledger::bindings::unbind_with(repo_path, worktree_path, |address| {
        catch_up_note(address, catch_up)
    })
    .map_err(|e| e.to_string())
}

/// Binds a worktree to a task, so every later mutation in it is judged against
/// that task's plan.
///
/// Recorded as a ledger event rather than a setting, so a later audit can say
/// which task a commit was made under — not merely which task the worktree is
/// bound to now. Work an agent did while GitPulse was closed is caught up
/// first, so the new binding's row is appended after it and the rows that
/// catch-up writes are stamped with the task that held when they happened. A
/// catch-up that fails or runs out of time does not stop the bind: the result
/// is recorded on the row (`detail_json.catch_up`) and counted.
#[tauri::command(async)]
pub async fn cmd_bind_worktree_task(
    repo_path: String,
    worktree_path: String,
    task_id: String,
) -> Result<i64, IpcError> {
    off_thread(move || {
        bind_after_catch_up(
            &repo_path,
            &worktree_path,
            &task_id,
            catch_up_before_binding,
        )
        .map_err(CommandError::from)
    })
    .await
}

/// Clears a worktree's task binding. The bind stays on the record. Catches up
/// first, exactly as [`cmd_bind_worktree_task`] does.
#[tauri::command(async)]
pub async fn cmd_unbind_worktree_task(
    repo_path: String,
    worktree_path: String,
) -> Result<i64, IpcError> {
    off_thread(move || {
        unbind_after_catch_up(&repo_path, &worktree_path, catch_up_before_binding)
            .map_err(CommandError::from)
    })
    .await
}

/// The task a worktree is bound to, or `null`.
#[tauri::command(async)]
pub async fn cmd_worktree_task(
    repo_path: String,
    worktree_path: String,
) -> Result<Option<String>, IpcError> {
    off_thread(move || {
        crate::ledger::bindings::resolve(&repo_path, &worktree_path)
            .map_err(|e| e.to_string())
            .map_err(CommandError::from)
    })
    .await
}

// --- catching up ------------------------------------------------------

/// Replays what happened while GitPulse was closed.
///
/// Two sources, both observed rather than self-reported: git's reflog, which is
/// authoritative for ref movements and survives GitPulse being uninstalled, and
/// agent transcripts, which attribute file edits and commands to a session.
/// Both replays are idempotent, so this is safe to run on every repo open. The
/// call is bounded by the catch-up budget however a phase stalls, and repeated
/// calls inside a minute share one pass.
#[tauri::command(async)]
pub async fn cmd_catch_up(repo_path: String) -> Result<crate::ingest::CatchUp, IpcError> {
    off_thread(move || {
        let repo = validate_repo(&repo_path)?;
        // Resolving the repository's family happens inside the pass's budget,
        // and a pass that finished moments ago answers for this one: the app
        // asks on every repository change.
        Ok(crate::ingest::catch_up_coalesced(&repo.to_string_lossy()))
    })
    .await
}

#[cfg(test)]
mod catch_up_binding_tests {
    use super::*;

    use crate::ingest::CatchUp;
    use crate::ledger::{self, bindings};
    use crate::test_support::git_in;

    fn git_repo() -> (tempfile::TempDir, String) {
        // Granting trust reads the config directory from the environment, which
        // the test that removes HOME unsets under this lock: without it a
        // sibling's fixture could run in that window and fail to resolve the
        // trust store. Released before the repository is handed back.
        let _env = crate::test_support::env::env_serial();
        let dir = tempfile::tempdir().expect("temp repository");
        let path = dir.path().canonicalize().expect("canonical path");
        git_in(&path, &["init", "-b", "main"]);
        std::fs::write(path.join("seed.txt"), "seed").expect("seed repository");
        git_in(&path, &["add", "seed.txt"]);
        git_in(&path, &["commit", "-m", "seed"]);
        let text = path.to_string_lossy().into_owned();
        (dir, text)
    }

    fn detail(event: &ledger::LedgerEvent) -> serde_json::Value {
        serde_json::from_str(event.detail_json.as_deref().expect("a detail_json")).unwrap()
    }

    fn marker(repo: &str) -> i64 {
        ledger::append(ledger::Draft {
            repo_path: repo.to_string(),
            action: "session.edit".into(),
            object: Some("caught-up".into()),
            ..Default::default()
        })
        .unwrap()
    }

    #[test]
    fn a_bind_catches_up_before_its_row_is_written() {
        let (_dir, repo) = git_repo();
        let mut caught_up = 0;
        let bound = bind_after_catch_up(&repo, &repo, "T-1", |address| {
            caught_up = marker(&address.anchor);
            CatchUp {
                recorded: 1,
                ..CatchUp::default()
            }
        })
        .unwrap();
        assert!(
            caught_up > 0 && bound > caught_up,
            "the bind ({bound}) must come after what the catch-up recorded ({caught_up})"
        );
        let row = ledger::tail(&repo, 0, 100)
            .unwrap()
            .into_iter()
            .find(|event| event.id == bound)
            .unwrap();
        let note = &detail(&row)["catch_up"];
        assert_eq!(note["ok"], true, "{note}");
        assert_eq!(note["recorded"], 1, "{note}");
        assert_eq!(ledger::status(&repo).catch_up_failures, 0);
    }

    #[test]
    fn a_failed_catch_up_still_binds_and_is_recorded_and_counted() {
        let (_dir, repo) = git_repo();
        let failed = bind_after_catch_up(&repo, &repo, "T-1", |_| CatchUp {
            error: "the reflog could not be read".into(),
            ..CatchUp::default()
        });
        let bound = failed.expect("the bind goes ahead whatever the catch-up did");
        assert_eq!(bindings::resolve(&repo, &repo).unwrap(), Some("T-1".into()));
        let row = ledger::tail(&repo, 0, 100)
            .unwrap()
            .into_iter()
            .find(|event| event.id == bound)
            .unwrap();
        let note = &detail(&row)["catch_up"];
        assert_eq!(note["ok"], false, "{note}");
        assert_eq!(note["error"], "the reflog could not be read", "{note}");
        assert_eq!(
            ledger::status(&repo).catch_up_failures,
            1,
            "the failure is counted"
        );

        // A pass the deadline cut short is a failure too, however empty its error.
        unbind_after_catch_up(&repo, &repo, |_| CatchUp {
            truncated: true,
            ..CatchUp::default()
        })
        .unwrap();
        assert_eq!(ledger::status(&repo).catch_up_failures, 2);
        assert_eq!(bindings::resolve(&repo, &repo).unwrap(), None);
    }

    /// A bind over a reflog longer than one pass reads is PARTIAL (`truncated`
    /// with what is pending), never a failed catch-up: the next pass carries on.
    #[test]
    fn a_first_pass_over_a_long_reflog_is_partial_not_failed() {
        let (dir, repo) = git_repo();
        for n in 0..250 {
            crate::test_support::commit_at(
                dir.path(),
                &format!("c{n}"),
                1_790_000_000 + n,
                "gitpulse@test.local",
            );
        }
        let corpus = tempfile::tempdir().unwrap();
        let serial = crate::test_support::env::env_serial();
        let _env = crate::test_support::env::bind_env(&serial)
            .set("GITPULSE_TRANSCRIPT_ROOT", corpus.path());
        let bound = bind_after_catch_up(&repo, &repo, "T-1", catch_up_before_binding).unwrap();
        let row = ledger::tail(&repo, 0, 10_000)
            .unwrap()
            .into_iter()
            .find(|event| event.id == bound)
            .unwrap();
        let note = &detail(&row)["catch_up"];
        assert_eq!(note["truncated"], true, "{note}");
        assert_eq!(note["partial"], true, "{note}");
        assert_eq!(
            note["ok"], true,
            "a partial result is not a failure: {note}"
        );
        assert_eq!(note["failed_records"], 0, "{note}");
        assert_eq!(ledger::status(&repo).catch_up_failures, 0);
    }

    /// Partial is only the reflog backlog: a failed write, a deadline cut or any
    /// other error beside it is still a failure.
    #[test]
    fn only_a_reflog_backlog_alone_is_partial() {
        let backlog = |error: &str| CatchUp {
            truncated: true,
            reflog_pending: 50,
            error: error.into(),
            ..CatchUp::default()
        };
        let note = "catch-up truncated: HEAD: 50 entr(ies) not yet recorded";
        assert!(is_partial(&backlog(note)));
        assert!(!is_partial(&backlog(&format!(
            "{note}; catch-up truncated: deadline elapsed after reflog"
        ))));
        assert!(!is_partial(&backlog(&format!(
            "the ledger is locked; {note}"
        ))));
        assert!(!is_partial(&CatchUp {
            failed_records: 1,
            ..backlog(note)
        }));
        assert!(!is_partial(&CatchUp {
            truncated: true,
            error: "catch-up truncated: deadline elapsed".into(),
            ..CatchUp::default()
        }));
    }

    #[test]
    fn an_unbind_catches_up_what_happened_under_the_binding_it_ends() {
        let (_dir, repo) = git_repo();
        bindings::bind(&repo, &repo, "T-1").unwrap();
        std::thread::sleep(std::time::Duration::from_millis(20));
        let corpus = tempfile::tempdir().unwrap();
        let slug = corpus.path().join("slug");
        std::fs::create_dir_all(&slug).unwrap();
        let file = format!("{repo}/a.rs");
        let line = serde_json::json!({
            "type": "assistant",
            "sessionId": "AU",
            "timestamp": ledger::ids::iso8601_utc(ledger::ids::now_millis()),
            "version": "2.1.241",
            "cwd": repo,
            "message": { "content": [
                { "type": "tool_use", "name": "Edit", "input": { "file_path": file } }
            ]}
        })
        .to_string();
        std::fs::write(slug.join("AU.jsonl"), line + "\n").unwrap();

        let serial = crate::test_support::env::env_serial();
        let _env = crate::test_support::env::bind_env(&serial)
            .set("GITPULSE_TRANSCRIPT_ROOT", corpus.path());
        std::thread::sleep(std::time::Duration::from_millis(20));
        let unbound = unbind_after_catch_up(&repo, &repo, catch_up_before_binding).unwrap();

        let events = ledger::tail(&repo, 0, 100).unwrap();
        let edit = events
            .iter()
            .find(|event| event.object.as_deref() == Some(file.as_str()))
            .expect("the unbind caught the call up first");
        assert!(edit.id < unbound, "the call was recorded before the unbind");
        assert_eq!(edit.task_id.as_deref(), Some("T-1"));
        let unbind_row = events.iter().find(|event| event.id == unbound).unwrap();
        assert!(detail(unbind_row)["catch_up"]["recorded"].as_i64().unwrap() >= 1);
    }

    /// Concurrent binds of one worktree: every row lands, the live read agrees
    /// with the last row inserted (the highest id, which `write_tx` serialises;
    /// the `(ts_utc, ulid)` of rows written in one millisecond decides nothing),
    /// and each failed catch-up is counted exactly once.
    #[test]
    fn concurrent_binds_all_land_and_each_failed_catch_up_is_counted_once() {
        let (_dir, repo) = git_repo();
        let ids: Vec<i64> = std::thread::scope(|scope| {
            let threads: Vec<_> = (0..8)
                .map(|n| {
                    let repo = &repo;
                    scope.spawn(move || {
                        bind_after_catch_up(repo, repo, &format!("T-{n}"), |_| CatchUp {
                            truncated: n % 2 == 0,
                            ..CatchUp::default()
                        })
                        .unwrap()
                    })
                })
                .collect();
            threads.into_iter().map(|t| t.join().unwrap()).collect()
        });
        assert_eq!(ids.len(), 8);
        let rows = ledger::tail(&repo, 0, 100).unwrap();
        let binds: Vec<_> = rows
            .iter()
            .filter(|event| event.action == bindings::BIND)
            .collect();
        assert_eq!(binds.len(), 8);
        let last_inserted = binds.iter().max_by_key(|event| event.id).unwrap();
        assert_eq!(Some(last_inserted.id), ids.iter().copied().max());
        assert_eq!(
            bindings::resolve(&repo, &repo).unwrap(),
            last_inserted.task_id
        );
        assert_eq!(ledger::status(&repo).catch_up_failures, 4);
    }

    /// A catch-up that fails for a reason that is not about the ledger (no home
    /// directory to look for transcripts in) makes `LedgerStatus::dropped` say
    /// an append was dropped. Nothing was: the bind row landed and the ledger is
    /// complete. The counter is the only thing a person sees, and it is
    /// per-process and never cleared.
    #[test]
    fn a_catch_up_that_had_nothing_to_read_does_not_read_as_a_dropped_append() {
        let (_dir, repo) = git_repo();
        let serial = crate::test_support::env::env_serial();
        let _env = crate::test_support::env::bind_env(&serial).remove("GITPULSE_TRANSCRIPT_ROOT");
        // Not `.remove("HOME")`: that is process-wide, and unlocked readers in
        // parallel tests (the trust store) lose their home while it is gone.
        let _no_home = crate::ingest::home_hidden::hide();
        assert!(
            crate::repository_trust::persistent_root().is_ok(),
            "hiding the home from the transcript walk must not unset the process's HOME"
        );
        let before = ledger::status(&repo);
        // The unbounded pass: a deadline-bounded one runs on a worker thread,
        // where this thread's hidden home does not reach.
        let bound = bind_after_catch_up(&repo, &repo, "T-1", |address| {
            crate::ingest::catch_up_into_bounded(&address.anchor, &address.worktree, None)
        })
        .unwrap();
        let row = ledger::tail(&repo, 0, 100)
            .unwrap()
            .into_iter()
            .find(|event| event.id == bound)
            .unwrap();
        let note = &detail(&row)["catch_up"];
        let after = ledger::status(&repo);
        assert_eq!(
            after.dropped, before.dropped,
            "a bind whose catch-up merely found no transcript root is counted as a dropped append"
        );
        assert_eq!(after.catch_up_failures, before.catch_up_failures, "{note}");
        // Visible on the row, not a failure.
        assert_eq!(note["ok"], true, "{note}");
        assert_eq!(note["note"], crate::ingest::NO_TRANSCRIPT_ROOT, "{note}");

        // A real failure is counted in its own counter, and never as a drop.
        bind_after_catch_up(&repo, &repo, "T-2", |_| crate::ingest::CatchUp {
            error: "the reflog could not be read".into(),
            ..crate::ingest::CatchUp::default()
        })
        .unwrap();
        let failed = ledger::status(&repo);
        assert_eq!(failed.catch_up_failures, before.catch_up_failures + 1);
        assert_eq!(failed.dropped, before.dropped);
    }
}

#[cfg(test)]
mod ledger_tail_filter_tests {
    use super::*;

    use crate::ledger;
    use crate::test_support::git_in;

    fn git_repo() -> (tempfile::TempDir, String) {
        let _env = crate::test_support::env::env_serial();
        let dir = tempfile::tempdir().expect("temp repository");
        let path = dir.path().canonicalize().expect("canonical path");
        git_in(&path, &["init", "-b", "main"]);
        std::fs::write(path.join("seed.txt"), "seed").expect("seed repository");
        git_in(&path, &["add", "seed.txt"]);
        git_in(&path, &["commit", "-m", "seed"]);
        let text = path.to_string_lossy().into_owned();
        (dir, text)
    }

    fn row(repo: &str, session: Option<&str>, action: &str, object: &str) -> i64 {
        ledger::append(ledger::Draft {
            repo_path: repo.to_string(),
            session_id: session.map(str::to_string),
            action: action.into(),
            object: Some(object.into()),
            ..Default::default()
        })
        .unwrap()
    }

    fn ids(events: &[ledger::LedgerEvent]) -> Vec<i64> {
        events.iter().map(|event| event.id).collect()
    }

    /// A run is two session ids (the terminal's and the agent's own); the read
    /// takes both and nothing else, in the order the rows were written.
    #[test]
    fn a_run_is_read_by_both_of_its_session_ids_and_no_other_session() {
        let (_dir, repo) = git_repo();
        let pty = row(&repo, Some("pty-1"), "session.spawn", "zsh");
        let other = row(&repo, Some("other"), "session.command", "ls");
        let agent = row(&repo, Some("claude-uuid"), "session.command", "cargo test");
        let none = row(&repo, None, "git.commit", "abc");
        let ids_wanted = vec!["claude-uuid".to_string(), "pty-1".to_string()];
        let got = filtered_tail(&repo, 0, 100, false, &ids_wanted, None).unwrap();
        assert_eq!(ids(&got), vec![pty, agent]);
        assert!(!ids(&got).contains(&other) && !ids(&got).contains(&none));
    }

    #[test]
    fn the_action_narrows_the_read_with_or_without_a_session() {
        let (_dir, repo) = git_repo();
        row(&repo, Some("s"), "session.command", "ls");
        let state = row(&repo, Some("s"), "session.state", "x");
        row(&repo, Some("t"), "session.state", "y");
        let wanted = vec!["s".to_string()];
        let got =
            filtered_tail(&repo, 0, 100, false, &wanted, Some("session.state".into())).unwrap();
        assert_eq!(ids(&got), vec![state]);
        let any = filtered_tail(&repo, 0, 100, false, &[], Some("session.state".into())).unwrap();
        assert_eq!(any.len(), 2);
    }

    #[test]
    fn the_limit_is_the_merged_answers_and_newest_keeps_the_end() {
        let (_dir, repo) = git_repo();
        let mut all = Vec::new();
        for i in 0..6 {
            let session = if i % 2 == 0 { "a" } else { "b" };
            all.push(row(
                &repo,
                Some(session),
                "session.command",
                &format!("c{i}"),
            ));
        }
        let wanted = vec!["a".to_string(), "b".to_string()];
        let first = filtered_tail(&repo, 0, 4, false, &wanted, None).unwrap();
        assert_eq!(ids(&first), all[..4].to_vec());
        let last = filtered_tail(&repo, 0, 4, true, &wanted, None).unwrap();
        assert_eq!(ids(&last), all[2..].to_vec());
        // A cursor skips what the reader already holds.
        let after = filtered_tail(&repo, all[3], 100, false, &wanted, None).unwrap();
        assert_eq!(ids(&after), all[4..].to_vec());
    }

    #[test]
    fn too_many_session_ids_are_refused_not_trimmed() {
        let (_dir, repo) = git_repo();
        row(&repo, Some("s0"), "session.command", "ls");
        let many: Vec<String> = (0..=MAX_TAIL_SESSIONS).map(|i| format!("s{i}")).collect();
        let refused = filtered_tail(&repo, 0, 100, false, &many, None).unwrap_err();
        assert!(refused.contains("at most"), "{refused}");
    }

    #[test]
    fn a_repository_with_no_ledger_yet_reads_as_no_rows() {
        let (_dir, repo) = git_repo();
        let wanted = vec!["s".to_string()];
        assert!(filtered_tail(&repo, 0, 100, false, &wanted, None)
            .unwrap()
            .is_empty());
    }
}
