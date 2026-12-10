//! Recurring workbench routines (`work_routines`) and durable run history
//! (`work_routine_runs`) with per-routine GitHub event deduplication.

use super::{
    Error, Input, MAX_INTEGER, Result, collect_page, cron, page, page_response,
};
use rusqlite::{OptionalExtension, params};

const TRIGGER_KINDS: [&str; 3] = ["schedule", "github_pr", "github_ci_failure"];
const MANAGED_PROVIDERS: [&str; 3] = ["codex", "claude", "antigravity"];
const PERMISSION_MODES: [&str; 5] = ["inspect", "ask", "edit", "auto_review", "preapproved"];
const RUN_STATUSES: [&str; 5] = ["queued", "running", "completed", "failed", "skipped"];
const TRIGGER_SOURCES: [&str; 4] = ["schedule", "github_pr", "github_ci_failure", "manual"];

fn control_free(value: &str) -> bool {
    !value.chars().any(char::is_control)
}

fn optional_integer(input: &Input<'_>, key: &str, max: i64) -> Result<Option<i64>> {
    match input.kind(key)?.as_deref() {
        None | Some("null") => Ok(None),
        _ => input.integer(key, None, max).map(Some),
    }
}

pub(super) fn put(input: &Input<'_>, id: &str, revision: i64, now: i64) -> Result<()> {
    input.fields(&[
        "request_id",
        "id",
        "expected_revision",
        "name",
        "repository_id",
        "repo_path",
        "prompt",
        "provider",
        "permission_mode",
        "trigger_kind",
        "schedule_preset",
        "cron_expr",
        "github_base_branch",
        "github_author",
        "github_labels",
        "catch_up",
        "enabled",
    ])?;

    let name = input.header_required_text("name", 200)?;
    let repository_id = input.id("repository_id")?;
    let repo_exists: bool = input.conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM work_repositories WHERE id=?1)",
        [&repository_id],
        |r| r.get(0),
    )?;
    if !repo_exists {
        return Err(Error::invalid("repository_id is not registered"));
    }

    let repo_path = input.required_text("repo_path", 4096)?;
    if !control_free(&repo_path) {
        return Err(Error::invalid("repo_path must not contain control characters"));
    }
    let prompt = input.required_text("prompt", 32_768)?;

    let provider = input
        .text("provider", 32)?
        .unwrap_or_else(|| "codex".into());
    if !MANAGED_PROVIDERS.contains(&provider.as_str()) {
        return Err(Error::invalid(
            "provider must be codex, claude, or antigravity",
        ));
    }

    let permission_mode = input
        .text("permission_mode", 32)?
        .unwrap_or_else(|| "auto_review".into());
    if !PERMISSION_MODES.contains(&permission_mode.as_str()) {
        return Err(Error::invalid(
            "permission_mode must be inspect, ask, edit, auto_review, or preapproved",
        ));
    }

    let trigger_kind = input.required_text("trigger_kind", 32)?;
    if !TRIGGER_KINDS.contains(&trigger_kind.as_str()) {
        return Err(Error::invalid(
            "trigger_kind must be schedule, github_pr, or github_ci_failure",
        ));
    }

    let catch_up = input.boolean("catch_up", true)?;
    let enabled = input.boolean("enabled", true)?;

    let (schedule_preset, cron_expr, next_run_at) = if trigger_kind == "schedule" {
        let preset = input.required_text("schedule_preset", 32)?;
        let raw_cron = input.header_text("cron_expr", 128)?;
        let (canonical_expr, schedule) =
            cron::resolve_schedule(&preset, raw_cron.as_deref()).map_err(Error::invalid)?;
        let next = if enabled {
            schedule.next_after(now)
        } else {
            None
        };
        (Some(preset), Some(canonical_expr), next)
    } else {
        (None, None, None)
    };

    let github_base_branch = input
        .header_text("github_base_branch", 256)?
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty());
    let github_author = input
        .header_text("github_author", 128)?
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty());
    let github_labels = input.header_strings("github_labels", 16, 100, false)?;
    let labels_json = encode_string_array(input.conn, &github_labels)?;

    // Preserve host-maintained timestamps and status across user edits.
    let existing: Option<(i64, Option<i64>, Option<String>, Option<String>)> = if revision > 1 {
        input
            .conn
            .query_row(
                "SELECT coalesce(json_extract(body,'$.created_at'), ?2),
                        json_extract(body,'$.last_run_at'),
                        json_extract(body,'$.last_status'),
                        json_extract(body,'$.last_reason')
                 FROM work_routines WHERE id=?1 AND deleted=0",
                params![id, now],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
            )
            .optional()?
    } else {
        None
    };
    let (created_at, last_run_at, last_status, last_reason) =
        existing.unwrap_or((now, None, None, None));

    let body: String = input.conn.query_row(
        "SELECT json_object(
            'id', ?1,
            'revision', ?2,
            'name', ?3,
            'repository_id', ?4,
            'repo_path', ?5,
            'prompt', ?6,
            'provider', ?7,
            'permission_mode', ?8,
            'trigger_kind', ?9,
            'schedule_preset', ?10,
            'cron_expr', ?11,
            'github_base_branch', ?12,
            'github_author', ?13,
            'github_labels', json(?14),
            'catch_up', json(CASE WHEN ?15 THEN 'true' ELSE 'false' END),
            'enabled', json(CASE WHEN ?16 THEN 'true' ELSE 'false' END),
            'next_run_at', ?17,
            'last_run_at', ?18,
            'last_status', ?19,
            'last_reason', ?20,
            'created_at', ?21,
            'updated_at', ?22
        )",
        params![
            id,
            revision,
            name,
            repository_id,
            repo_path,
            prompt,
            provider,
            permission_mode,
            trigger_kind,
            schedule_preset,
            cron_expr,
            github_base_branch,
            github_author,
            labels_json,
            catch_up,
            enabled,
            next_run_at,
            last_run_at,
            last_status,
            last_reason,
            created_at,
            now
        ],
        |r| r.get(0),
    )?;

    if revision == 1 {
        input.conn.execute(
            "INSERT INTO work_routines(id,revision,body,deleted,repository_id) VALUES(?1,?2,?3,0,?4)",
            params![id, revision, body, repository_id],
        )?;
    } else {
        input.conn.execute(
            "UPDATE work_routines SET revision=?2,body=?3,repository_id=?4 WHERE id=?1 AND deleted=0",
            params![id, revision, body, repository_id],
        )?;
    }
    Ok(())
}

/// Host-only schedule cursor and runtime status update on an existing routine.
pub(super) fn advance(input: &Input<'_>, id: &str, revision: i64, now: i64) -> Result<()> {
    input.fields(&[
        "request_id",
        "id",
        "expected_revision",
        "next_run_at",
        "last_run_at",
        "last_status",
        "last_reason",
    ])?;
    if revision == 1 {
        return Err(Error::missing());
    }
    let next_run_at = optional_integer(input, "next_run_at", MAX_INTEGER)?;
    let last_run_at = optional_integer(input, "last_run_at", MAX_INTEGER)?;
    let last_status = input.text("last_status", 32)?;
    if let Some(status) = last_status.as_deref()
        && !RUN_STATUSES.contains(&status)
        && !matches!(status, "untrusted" | "rate_limited" | "idle")
    {
        return Err(Error::invalid("unsupported last_status value"));
    }
    let last_reason = input.text("last_reason", 1024)?;

    let has_next = input.kind("next_run_at")?.is_some();
    let has_last_run = input.kind("last_run_at")?.is_some();
    let has_last_status = input.kind("last_status")?.is_some();
    let has_last_reason = input.kind("last_reason")?.is_some();

    let updated = input.conn.execute(
        "UPDATE work_routines
         SET revision=?2,
             body=json_set(
                 body,
                 '$.revision', ?2,
                 '$.updated_at', ?3,
                 '$.next_run_at', CASE WHEN ?4 THEN ?5 ELSE json_extract(body,'$.next_run_at') END,
                 '$.last_run_at', CASE WHEN ?6 THEN ?7 ELSE json_extract(body,'$.last_run_at') END,
                 '$.last_status', CASE WHEN ?8 THEN ?9 ELSE json_extract(body,'$.last_status') END,
                 '$.last_reason', CASE WHEN ?10 THEN ?11 ELSE json_extract(body,'$.last_reason') END
             )
         WHERE id=?1 AND deleted=0",
        params![
            id,
            revision,
            now,
            has_next,
            next_run_at,
            has_last_run,
            last_run_at,
            has_last_status,
            last_status,
            has_last_reason,
            last_reason,
        ],
    )?;
    if updated == 0 {
        return Err(Error::missing());
    }
    Ok(())
}

/// Host-only creation or update of a `work_routine_runs` history record.
pub(super) fn record_run(input: &Input<'_>, id: &str, revision: i64, now: i64) -> Result<()> {
    input.fields(&[
        "request_id",
        "id",
        "expected_revision",
        "routine_id",
        "repository_id",
        "task_id",
        "run_id",
        "event_key",
        "trigger_source",
        "event_id",
        "status",
        "reason",
        "scheduled_for",
        "skipped_intervals",
        "started_at",
        "finished_at",
    ])?;

    let status = input.required_text("status", 32)?;
    if !RUN_STATUSES.contains(&status.as_str()) {
        return Err(Error::invalid(
            "status must be queued, running, completed, failed, or skipped",
        ));
    }
    let reason = input.text("reason", 2048)?.unwrap_or_default();
    let task_id = input.optional_id("task_id")?;
    let run_id = input.optional_id("run_id")?;
    let finished_at = optional_integer(input, "finished_at", MAX_INTEGER)?;

    if revision == 1 {
        let routine_id = input.id("routine_id")?;
        let routine_exists: bool = input.conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM work_routines WHERE id=?1)",
            [&routine_id],
            |r| r.get(0),
        )?;
        if !routine_exists {
            return Err(Error::missing());
        }
        let repository_id = input.id("repository_id")?;
        let repo_exists: bool = input.conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM work_repositories WHERE id=?1)",
            [&repository_id],
            |r| r.get(0),
        )?;
        if !repo_exists {
            return Err(Error::invalid("repository_id is not registered"));
        }
        let trigger_source = input
            .text("trigger_source", 32)?
            .unwrap_or_else(|| "schedule".into());
        if !TRIGGER_SOURCES.contains(&trigger_source.as_str()) {
            return Err(Error::invalid(
                "trigger_source must be schedule, github_pr, github_ci_failure, or manual",
            ));
        }
        let event_key = input.header_text("event_key", 256)?;
        let event_id = input.header_text("event_id", 256)?;
        let scheduled_for = optional_integer(input, "scheduled_for", MAX_INTEGER)?;
        let skipped_intervals = input.integer("skipped_intervals", Some(0), MAX_INTEGER)?;
        let started_at = input.integer("started_at", Some(now), MAX_INTEGER)?;

        let body: String = input.conn.query_row(
            "SELECT json_object(
                'id', ?1,
                'revision', ?2,
                'routine_id', ?3,
                'repository_id', ?4,
                'task_id', ?5,
                'run_id', ?6,
                'event_key', ?7,
                'trigger_source', ?8,
                'event_id', ?9,
                'status', ?10,
                'reason', ?11,
                'scheduled_for', ?12,
                'skipped_intervals', ?13,
                'started_at', ?14,
                'finished_at', ?15,
                'updated_at', ?16
            )",
            params![
                id,
                revision,
                routine_id,
                repository_id,
                task_id,
                run_id,
                event_key,
                trigger_source,
                event_id,
                status,
                reason,
                scheduled_for,
                skipped_intervals,
                started_at,
                finished_at,
                now
            ],
            |r| r.get(0),
        )?;

        if let Err(err) = input.conn.execute(
            "INSERT INTO work_routine_runs(id,revision,body,routine_id,repository_id,task_id,run_id,event_key)
             VALUES(?1,?2,?3,?4,?5,?6,?7,?8)",
            params![
                id,
                revision,
                body,
                routine_id,
                repository_id,
                task_id,
                run_id,
                event_key
            ],
        ) {
            if matches!(
                err,
                rusqlite::Error::SqliteFailure(ref f, _)
                    if f.code == rusqlite::ErrorCode::ConstraintViolation
            ) && event_key.is_some()
            {
                return Err(Error {
                    code: "duplicate_event",
                    message: "this GitHub trigger event was already recorded for this routine"
                        .into(),
                });
            }
            return Err(err.into());
        }
        return Ok(());
    }

    let updated = input.conn.execute(
        "UPDATE work_routine_runs
         SET revision=?2,
             task_id=coalesce(?3, task_id),
             run_id=coalesce(?4, run_id),
             body=json_set(
                 body,
                 '$.revision', ?2,
                 '$.status', ?5,
                 '$.reason', ?6,
                 '$.task_id', coalesce(?3, json_extract(body,'$.task_id')),
                 '$.run_id', coalesce(?4, json_extract(body,'$.run_id')),
                 '$.finished_at', coalesce(?7, json_extract(body,'$.finished_at')),
                 '$.updated_at', ?8
             )
         WHERE id=?1",
        params![id, revision, task_id, run_id, status, reason, finished_at, now],
    )?;
    if updated == 0 {
        return Err(Error::missing());
    }
    Ok(())
}

pub(super) fn list(input: &Input<'_>) -> Result<String> {
    input.fields(&["limit", "cursor", "repository_id", "enabled", "trigger_kind"])?;
    let p = page(input)?;
    let repository_id = input.optional_id("repository_id")?;
    let enabled = match input.kind("enabled")?.as_deref() {
        None | Some("null") => None,
        _ => Some(if input.boolean("enabled", false)? { 1i64 } else { 0i64 }),
    };
    let trigger_kind = input.text("trigger_kind", 32)?;
    if let Some(kind) = trigger_kind.as_deref()
        && !TRIGGER_KINDS.contains(&kind)
    {
        return Err(Error::invalid("invalid trigger_kind filter"));
    }

    let mut clauses = vec!["deleted=0".to_string()];
    let mut values: Vec<rusqlite::types::Value> = Vec::new();
    if let Some(repo) = repository_id {
        values.push(repo.into());
        clauses.push(format!("repository_id=?{}", values.len()));
    }
    if let Some(en) = enabled {
        values.push(en.into());
        clauses.push(format!("enabled=?{}", values.len()));
    }
    if let Some(kind) = trigger_kind {
        values.push(kind.into());
        clauses.push(format!("trigger_kind=?{}", values.len()));
    }
    let where_sql = clauses.join(" AND ");
    let total: i64 = input.conn.query_row(
        &format!("SELECT count(*) FROM work_routines WHERE {where_sql}"),
        rusqlite::params_from_iter(values.iter()),
        |r| r.get(0),
    )?;
    let id_param = values.len() + 1;
    let limit_param = values.len() + 2;
    let mut page_values = values;
    page_values.push(p.id.into());
    page_values.push((p.limit + 1).into());
    let mut stmt = input.conn.prepare(&format!(
        "SELECT body, 0, id FROM work_routines WHERE {where_sql} AND id>?{id_param} ORDER BY id LIMIT ?{limit_param}"
    ))?;
    let rows = collect_page(
        &mut stmt.query(rusqlite::params_from_iter(page_values.iter()))?,
        p.limit,
    )?;
    page_response(input.conn, rows, total)
}

pub(super) fn list_runs(input: &Input<'_>) -> Result<String> {
    input.fields(&["limit", "cursor", "routine_id", "repository_id", "status"])?;
    let p = page(input)?;
    let routine_id = input.optional_id("routine_id")?;
    let repository_id = input.optional_id("repository_id")?;
    let status = input.text("status", 32)?;
    if let Some(st) = status.as_deref()
        && !RUN_STATUSES.contains(&st)
    {
        return Err(Error::invalid("invalid routine run status filter"));
    }

    let mut clauses = vec!["1=1".to_string()];
    let mut values: Vec<rusqlite::types::Value> = Vec::new();
    if let Some(rid) = routine_id {
        values.push(rid.into());
        clauses.push(format!("routine_id=?{}", values.len()));
    }
    if let Some(repo) = repository_id {
        values.push(repo.into());
        clauses.push(format!("repository_id=?{}", values.len()));
    }
    if let Some(st) = status {
        values.push(st.into());
        clauses.push(format!("status=?{}", values.len()));
    }
    let where_sql = clauses.join(" AND ");
    let total: i64 = input.conn.query_row(
        &format!("SELECT count(*) FROM work_routine_runs WHERE {where_sql}"),
        rusqlite::params_from_iter(values.iter()),
        |r| r.get(0),
    )?;

    let position = if p.id.is_empty() {
        MAX_INTEGER
    } else {
        p.position
    };
    let pos_param = values.len() + 1;
    let id_param = values.len() + 2;
    let limit_param = values.len() + 3;
    let mut page_values = values;
    page_values.push(position.into());
    page_values.push(p.id.into());
    page_values.push((p.limit + 1).into());

    let mut stmt = input.conn.prepare(&format!(
        "SELECT body, started_at, id FROM work_routine_runs
         WHERE {where_sql} AND (started_at, id) < (?{pos_param}, ?{id_param})
         ORDER BY started_at DESC, id DESC LIMIT ?{limit_param}"
    ))?;
    let rows = collect_page(
        &mut stmt.query(rusqlite::params_from_iter(page_values.iter()))?,
        p.limit,
    )?;
    page_response(input.conn, rows, total)
}

fn encode_string_array(conn: &rusqlite::Connection, values: &[String]) -> Result<String> {
    let mut out = String::from("[");
    for (idx, item) in values.iter().enumerate() {
        if idx > 0 {
            out.push(',');
        }
        let quoted: String = conn.query_row("SELECT json_quote(?1)", [item], |r| r.get(0))?;
        out.push_str(&quoted);
    }
    out.push(']');
    Ok(out)
}

#[cfg(test)]
mod tests {
    use crate::Store;
    use crate::workbench::WORKBENCH_SCHEMA;

    fn open_with_repo() -> Store {
        let store = Store::open_in_memory().unwrap();
        store
            .workbench_request(
                "repositories.put",
                r#"{"request_id":"r1","id":"repo-1","expected_revision":0,"name":"demo","identity_key":"github:acme/demo","remote_url":"https://github.com/acme/demo"}"#,
            )
            .unwrap();
        store
    }

    #[test]
    fn schema_migrates_to_18_with_routine_tables() {
        assert_eq!(WORKBENCH_SCHEMA, 18);
        let store = open_with_repo();
        let version: i64 = store
            .connection()
            .query_row("SELECT version FROM work_meta WHERE id=1", [], |r| r.get(0))
            .unwrap();
        assert_eq!(version, 18);
        for table in ["work_routines", "work_routine_runs"] {
            let exists: bool = store
                .connection()
                .query_row(
                    "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name=?1)",
                    [table],
                    |r| r.get(0),
                )
                .unwrap();
            assert!(exists, "missing table {table}");
        }
    }

    #[test]
    fn routine_crud_and_event_deduplication() {
        let store = open_with_repo();
        let created = store
            .workbench_request(
                "routines.put",
                r#"{"request_id":"p1","id":"rt-1","expected_revision":0,"name":"Morning triage","repository_id":"repo-1","repo_path":"/tmp/demo","prompt":"Check PRs","provider":"codex","permission_mode":"auto_review","trigger_kind":"github_pr","github_base_branch":"main","github_author":"octocat","github_labels":["triage"],"catch_up":true,"enabled":true}"#,
            )
            .unwrap();
        assert!(created.contains(r#""name":"Morning triage""#));

        // First event record succeeds.
        let r1 = store
            .workbench_request(
                "routines.runs.record",
                r#"{"request_id":"rr1","id":"run-h1","expected_revision":0,"routine_id":"rt-1","repository_id":"repo-1","event_key":"gh:pr:acme/demo:42@abc","trigger_source":"github_pr","event_id":"pr-42","status":"running","reason":"PR #42"}"#,
            )
            .unwrap();
        assert!(r1.contains(r#""status":"running""#));

        // Duplicate (routine_id, repository_id, event_key) is rejected with duplicate_event.
        let dup = store
            .workbench_request(
                "routines.runs.record",
                r#"{"request_id":"rr2","id":"run-h2","expected_revision":0,"routine_id":"rt-1","repository_id":"repo-1","event_key":"gh:pr:acme/demo:42@abc","trigger_source":"github_pr","event_id":"pr-42","status":"running","reason":"PR #42"}"#,
            )
            .unwrap_err();
        assert_eq!(dup.code, "duplicate_event");

        // Advance routine status.
        let adv = store
            .workbench_request(
                "routines.advance",
                r#"{"request_id":"adv1","id":"rt-1","expected_revision":1,"last_status":"running","last_reason":"Launched"}"#,
            )
            .unwrap();
        assert!(adv.contains(r#""last_status":"running""#));

        // Soft delete hides routine from routines.list.
        store
            .workbench_request(
                "routines.delete",
                r#"{"request_id":"del1","id":"rt-1","expected_revision":2}"#,
            )
            .unwrap();
        let listed = store.workbench_request("routines.list", "{}").unwrap();
        assert!(listed.contains(r#""total":0"#));
    }

    #[test]
    fn signals_record_accepts_routine_outcomes_and_deduplicates() {
        let store = Store::open_in_memory().unwrap();
        store.upgrade_workbench_profile().unwrap();
        let base = std::env::temp_dir().join(format!("dc-store-rt-test-{}", std::process::id()));
        let git_common = base.join(".git");
        let git_dir = git_common.join("worktrees").join("run-1");
        std::fs::create_dir_all(&git_dir).unwrap();
        let cwd_s = base.to_str().unwrap();
        let git_dir_s = git_dir.to_str().unwrap();
        let git_common_s = git_common.to_str().unwrap();
        let repo_payload = format!(
            r#"{{"request_id":"r1","id":"repo-1","expected_revision":0,"name":"acme/demo","identity_key":"local:{git_common_s}"}}"#
        );
        store
            .workbench_request("repositories.put", &repo_payload)
            .unwrap();
        store
            .workbench_request(
                "items.put",
                r#"{"request_id":"t1","id":"task-1","expected_revision":0,"title":"[Routine] Audit","description":"Run audit","kind":"chore","status":"ready","priority":2,"repository_ids":["repo-1"],"primary_repository_id":"repo-1","position":0}"#,
            )
            .unwrap();
        let prep_payload = format!(
            r#"{{"request_id":"run1","id":"run-1","expected_revision":0,"task_id":"task-1","source_revision":1,"repository_id":"repo-1","repository_revision":1,"kind":"managed","provider":"codex","permission_mode":"inspect","cwd":"{cwd_s}","git_dir":"{git_dir_s}","git_common_dir":"{git_common_s}","head_oid":"0000000000000000000000000000000000000000","head_ref":"refs/heads/gitpulse/task-1-run-1","max_active_runs":4}}"#
        );
        store
            .workbench_request("runs.prepare", &prep_payload)
            .unwrap();
        let _ = std::fs::remove_dir_all(&base);
        let sig1 = store
            .workbench_request(
                "signals.record",
                r#"{"request_id":"s1","run_id":"run-1","task_id":"task-1","source":"routine","external_id":"rr-1","kind":"routine_completed","conclusion":"completed","workflow":"Morning audit","branch":"gitpulse/task-1-run-1","head_sha":"0000000000000000000000000000000000000000"}"#,
            )
            .unwrap();
        assert!(sig1.contains(r#""recorded":true"#));
        assert!(sig1.contains(r#""kind":"run_routine_completed""#));

        // Repeat with a new request_id deduplicates cleanly.
        let sig2 = store
            .workbench_request(
                "signals.record",
                r#"{"request_id":"s2","run_id":"run-1","task_id":"task-1","source":"routine","external_id":"rr-1","kind":"routine_completed","conclusion":"completed","workflow":"Morning audit","branch":"gitpulse/task-1-run-1","head_sha":"0000000000000000000000000000000000000000"}"#,
            )
            .unwrap();
        assert!(sig2.contains(r#""recorded":false"#));
    }
}
