//! Durable launch intent and process receipts. These records never complete or
//! accept a task. The native host owns filesystem checks, process identity and
//! termination evidence; storage alone cannot prove a process exists or stopped.

use super::{
    Entity, Error, Input, MAX_INTEGER, MAX_PAGE_DOCUMENTS, Result, briefs, collect_page, page,
    page_response, put_body,
};
use rusqlite::{OptionalExtension, params, params_from_iter, types::Value};

/// Live attempts across the whole profile when the host names no limit.
/// Concurrency is per checkout (see `prepare`), so this bounds only how many
/// agents one machine supervises at once; it is not what keeps two agents out
/// of one working tree.
pub const DEFAULT_ACTIVE_RUNS: i64 = 8;
/// The most a host may raise that limit to. How many agents to run is the
/// user's choice, passed by the host as `max_active_runs`; this ceiling is a
/// resource bound on one machine's process and file-handle budget, never a
/// product limit, and Manvi's managed runner refuses past the same number.
pub const MAX_ACTIVE_RUNS_CEILING: i64 = 64;
/// Supported execution adapter kinds for task runs.
/// Mirrored in TypeScript (`src/lib/workbench/vocabulary.ts`).
pub const RUN_KINDS: &[&str] = &["external_terminal", "managed", "mavi"];
const ACTIVE: &str =
    "(state IN ('starting','running','unresolved') OR (state='prepared' AND expires_at>?1))";
const STATES: &[&str] = &[
    "prepared",
    "starting",
    "running",
    "exited",
    "failed",
    "cancelled",
    "unresolved",
];
/// States no lifecycle method leaves: `mutate` only moves a run out of
/// `prepared`, `starting`, `running` or `unresolved`. A run here holds no
/// checkout (see `ACTIVE`), so nothing it launched can still move its branch.
/// `unresolved` is deliberately absent: its outcome is uncertain and it keeps
/// its slot because the writer may still be alive.
pub(super) const TERMINAL: &[&str] = &["exited", "failed", "cancelled"];

/// Whether any attempt still holds a checkout of this repository. A relink
/// must not move the identity out from under a run that is prepared or live.
pub(super) fn active_on_repository(
    conn: &rusqlite::Connection,
    repository_id: &str,
    now: i64,
) -> Result<bool> {
    Ok(conn.query_row(
        &format!("SELECT EXISTS(SELECT 1 FROM work_runs WHERE repository_id=?2 AND {ACTIVE})"),
        params![now, repository_id],
        |r| r.get(0),
    )?)
}

/// Whether a specific working tree checkout has an active, prepared, or unresolved
/// run that occupies the local checkout (`skip_checkout_occupancy` runs do not).
///
/// Directories are compared resolved, on both sides: a row stored before
/// checkout paths were resolved still holds whatever spelling the host sent.
/// A stored path that no longer resolves matches only by its exact string
/// (see [`resolved_or_raw`]): a stale row must not fail every other launch in
/// the repository, and it still blocks the spelling it was stored under.
pub(super) fn has_active_checkout(
    conn: &rusqlite::Connection,
    repository_id: &str,
    git_dir: &str,
    now: i64,
) -> Result<bool> {
    let wanted = resolved_or_raw(git_dir);
    let mut stmt = conn.prepare(&format!(
        "SELECT json_extract(body,'$.git_dir') FROM work_runs WHERE repository_id=?2 AND coalesce(json_extract(body,'$.skip_checkout_occupancy'),0)=0 AND {ACTIVE}"
    ))?;
    let rows = stmt.query_map(params![now, repository_id], |row| {
        row.get::<_, Option<String>>(0)
    })?;
    for row in rows {
        // A row with no git_dir names no checkout, as the plain column compare
        // it replaces never matched NULL either.
        if row?.is_some_and(|stored| resolved_or_raw(&stored) == wanted) {
            return Ok(true);
        }
    }
    Ok(false)
}

/// One directory, one spelling. `..`, a symlink and a trailing slash collapse
/// to the same string. A path that is missing, is a file, or is a symlink to a
/// file is an error: failing to resolve a directory is neither a free checkout
/// nor a match. The message names `path` as supplied, not the target.
pub(super) fn canonical_directory(path: &str) -> Result<String> {
    let canonical = std::fs::canonicalize(path)
        .ok()
        .filter(|canonical| canonical.is_dir())
        .ok_or_else(|| {
            Error::invalid(format!(
                "checkout path does not resolve to a directory: {path}"
            ))
        })?;
    canonical
        .to_str()
        .map(str::to_owned)
        .ok_or_else(|| Error::invalid("checkout path is not valid Unicode after resolving it"))
}

/// The resolved spelling of a directory the store already holds, or the string
/// as stored when it no longer resolves. Strictness belongs to the caller's own
/// `git_dir` and `git_common_dir` ([`canonical_directory`]); a stored or
/// registered path that went stale compares only by its exact string, so it
/// can neither fail an unrelated request nor match a different directory.
pub(super) fn resolved_or_raw(path: &str) -> String {
    canonical_directory(path).unwrap_or_else(|_| path.to_owned())
}

/// Read a portable repository ID from `<common_git_dir>/waylode-repo-id`.
fn read_portable_repo_id(common: &str) -> Option<String> {
    let path = std::path::Path::new(common).join("waylode-repo-id");
    let meta = std::fs::symlink_metadata(&path).ok()?;
    if !meta.file_type().is_file() || meta.len() > 128 {
        return None;
    }
    let raw = std::fs::read_to_string(&path).ok()?;
    let trimmed = raw.trim();
    if trimmed.starts_with("repo:") && trimmed.len() <= 72 {
        Some(trimmed.to_owned())
    } else {
        None
    }
}

/// `local:` keys name a directory and compare resolved; `repo:` keys match the
/// portable repository ID stored in `<common_git_dir>/waylode-repo-id`; any
/// other key, such as `fixture:`, stays an exact string compare.
fn same_registered_checkout(identity: &str, common: &str) -> bool {
    if let Some(registered) = identity.strip_prefix("local:") {
        resolved_or_raw(registered) == common
    } else if identity.starts_with("repo:") {
        read_portable_repo_id(common).as_deref() == Some(identity)
    } else {
        identity == format!("local:{common}")
    }
}

fn refuse(code: &'static str, message: &str) -> Error {
    Error {
        code,
        message: message.into(),
        cap: None,
    }
}

pub(super) fn mutate(
    input: &Input<'_>,
    method: &str,
    id: &str,
    revision: i64,
    now: i64,
) -> Result<()> {
    if method == "runs.prepare" {
        return prepare(input, id, revision, now);
    }
    let body: String = input
        .conn
        .query_row("SELECT body FROM work_runs WHERE id=?1", [id], |r| r.get(0))
        .optional()?
        .ok_or_else(Error::missing)?;
    let prior = Input {
        conn: input.conn,
        raw: &body,
    };
    let state = prior.required_text("state", 32)?;
    let next: String = match method {
        "runs.claim" if state == "prepared" => {
            input.fields(&[
                "id",
                "request_id",
                "expected_revision",
                "owner_id",
                "session_id",
                "kind",
            ])?;
            let kind = input
                .text("kind", 32)?
                .unwrap_or_else(|| "external_terminal".into());
            if kind != prior.required_text("kind", 32)? {
                return Err(refuse(
                    "run_kind_mismatch",
                    "this attempt belongs to a different execution adapter",
                ));
            }
            if now >= prior.integer("expires_at", None, MAX_INTEGER)? {
                return Err(refuse(
                    "expired",
                    "the launch preparation expired; prepare a new attempt",
                ));
            }
            let owner = input.id("owner_id")?;
            let session = input.id("session_id")?;
            let original: String = input.conn.query_row(
                "SELECT brief FROM work_run_inputs WHERE run_id=?1",
                [id],
                |r| r.get(0),
            )?;
            let current = snapshot(
                input,
                &prior.id("task_id")?,
                prior.integer("source_revision", None, MAX_INTEGER)?,
            )?;
            if current != original {
                return Err(refuse(
                    "revision_conflict",
                    "the task, repository or workspace snapshot changed before launch",
                ));
            }
            input.conn.query_row("SELECT json_set(?1,'$.state','starting','$.owner_id',?2,'$.session_id',?3,'$.claimed_at',?4)",params![body,owner,session,now],|r|r.get(0))?
        }
        "runs.started" if state == "starting" => {
            input.fields(&[
                "id",
                "request_id",
                "expected_revision",
                "owner_id",
                "session_id",
                "process_id",
                "process_start",
            ])?;
            owns(input, &prior)?;
            let pid = input.integer("process_id", None, u32::MAX.into())?;
            if pid == 0 {
                return Err(Error::invalid("process_id must be positive"));
            }
            let birth = input.required_text("process_start", 256)?;
            input.conn.query_row("SELECT json_set(?1,'$.state','running','$.process_id',?2,'$.process_start',?3,'$.started_at',?4)",params![body,pid,birth,now],|r|r.get(0))?
        }
        "runs.cancel" if state == "prepared" => {
            input.fields(&["id", "request_id", "expected_revision"])?;
            input.conn.query_row("SELECT json_set(?1,'$.state','cancelled','$.finished_at',?2,'$.reason','Cancelled before a launch claim')",params![body,now],|r|r.get(0))?
        }
        "runs.finish" if matches!(state.as_str(), "starting" | "running" | "unresolved") => {
            finish(input, &prior, &state, now)?
        }
        "runs.reconcile" if matches!(state.as_str(), "starting" | "running" | "unresolved") => {
            reconcile(input, &prior, now)?
        }
        "runs.bind_thread"
            if matches!(
                state.as_str(),
                "prepared" | "starting" | "running" | "unresolved"
            ) =>
        {
            bind_thread(input, &prior, &state, now)?
        }
        "runs.protocol" => protocol(input, &prior, &state)?,
        _ => {
            return Err(refuse(
                "invalid_state",
                "the requested transition is not valid for this run state",
            ));
        }
    };
    let updated: String = input.conn.query_row(
        "SELECT json_set(?1,'$.revision',?2,'$.updated_at',?3)",
        params![next, revision, now],
        |r| r.get(0),
    )?;
    put_body(input.conn, Entity::Run, id, revision, &updated)
}

/// Binds an external terminal attempt to the provider conversation ID observed
/// at runtime (such as Antigravity's `conversationId`, which is generated by
/// the CLI rather than passed via `--session-id`), or binds a Mavi attempt to
/// its local `mavi_thread_key`. Once bound, the thread ID is immutable for the
/// lifetime of the attempt.
fn bind_thread(input: &Input<'_>, prior: &Input<'_>, state: &str, now: i64) -> Result<String> {
    let prior_kind = prior.required_text("kind", 32)?;
    if prior_kind == "mavi" {
        input.fields(&["id", "request_id", "expected_revision", "mavi_thread_key"])?;
        let thread = input.required_text("mavi_thread_key", 256)?;
        if thread.trim().is_empty()
            || thread
                .chars()
                .any(|c| c.is_control() || c == '/' || c == '\\')
            || thread == "."
            || thread == ".."
        {
            return Err(Error::invalid(
                "mavi_thread_key must be a single opaque identifier without path separators or control characters",
            ));
        }
        if let Some(existing) = prior.text("mavi_thread_key", 256)?
            && existing != thread
        {
            return Err(refuse(
                "revision_conflict",
                "the Mavi thread identity is immutable for this attempt",
            ));
        }
        if state == "prepared" {
            if now >= prior.integer("expires_at", None, MAX_INTEGER)? {
                return Err(refuse(
                    "expired",
                    "the launch preparation expired; prepare a new attempt",
                ));
            }
            return input
                .conn
                .query_row(
                    "SELECT json_set(?1,'$.mavi_thread_key',?2,'$.state','running','$.claimed_at',?3,'$.started_at',?3)",
                    params![prior.raw, thread, now],
                    |r| r.get(0),
                )
                .map_err(Into::into);
        }
        return input
            .conn
            .query_row(
                "SELECT json_set(?1,'$.mavi_thread_key',?2)",
                params![prior.raw, thread],
                |r| r.get(0),
            )
            .map_err(Into::into);
    }
    if prior_kind != "external_terminal" {
        return Err(refuse(
            "run_kind_mismatch",
            "thread binding is for external terminal or Mavi attempts; managed attempts report via runs.protocol",
        ));
    }
    if !matches!(state, "starting" | "running" | "unresolved") {
        return Err(refuse(
            "invalid_state",
            "the requested transition is not valid for this run state",
        ));
    }
    input.fields(&[
        "id",
        "request_id",
        "expected_revision",
        "owner_id",
        "session_id",
        "provider_thread_id",
    ])?;
    owns(input, prior)?;
    let thread = input.required_text("provider_thread_id", 256)?;
    if thread
        .chars()
        .any(|c| c.is_control() || c == '/' || c == '\\')
        || thread == "."
        || thread == ".."
    {
        return Err(Error::invalid(
            "provider_thread_id must be a single opaque identifier without path separators or control characters",
        ));
    }
    if let Some(existing) = prior.text("provider_thread_id", 256)?
        && existing != thread
    {
        return Err(refuse(
            "revision_conflict",
            "the provider thread identity is immutable for this attempt",
        ));
    }
    input
        .conn
        .query_row(
            "SELECT json_set(?1,'$.provider_thread_id',?2)",
            params![prior.raw, thread],
            |r| r.get(0),
        )
        .map_err(Into::into)
}

fn protocol(input: &Input<'_>, prior: &Input<'_>, state: &str) -> Result<String> {
    input.fields(&[
        "id",
        "request_id",
        "expected_revision",
        "owner_id",
        "session_id",
        "provider_thread_id",
        "provider_turn_id",
        "provider_state",
        "effective_configuration",
        "output",
        "output_truncated",
    ])?;
    owns(input, prior)?;
    if prior.required_text("kind", 32)? != "managed"
        || !matches!(state, "starting" | "running" | "unresolved")
    {
        return Err(refuse(
            "invalid_state",
            "protocol evidence requires an owned managed attempt",
        ));
    }
    let thread = input.required_text("provider_thread_id", 256)?;
    let turn = input.text("provider_turn_id", 256)?;
    let status = input.required_text("provider_state", 32)?;
    let configuration = input.required_text("effective_configuration", 65536)?;
    let output = input.text("output", 131072)?.unwrap_or_default();
    let truncated = input.boolean("output_truncated", false)?;
    let config = Input::new(input.conn, &configuration)?;
    if config.kind("cwd")?.as_deref() != Some("text")
        || config.required_text("cwd", 4096)? != prior.required_text("cwd", 4096)?
        || config.kind("sandbox")?.as_deref() != Some("object")
    {
        return Err(Error::invalid(
            "effective configuration must identify the selected cwd and sandbox",
        ));
    }
    let old_status = prior.text("provider_state", 32)?;
    let valid = match old_status.as_deref() {
        None => status == "ready" && state == "running" && turn.is_none(),
        Some("ready") => matches!(
            status.as_str(),
            "running" | "failed" | "interrupted" | "unresolved"
        ),
        Some("running") => matches!(
            status.as_str(),
            "running" | "completed" | "failed" | "interrupted" | "unresolved"
        ),
        Some("unresolved") => status == "unresolved",
        _ => false,
    };
    if !valid
        || (matches!(status.as_str(), "running" | "completed")
            && (state != "running" || turn.as_ref().is_none_or(|s| s.trim().is_empty())))
    {
        return Err(refuse(
            "invalid_state",
            "provider progress must follow its managed run lifecycle",
        ));
    }
    for (key, value) in [
        ("provider_thread_id", Some(thread.as_str())),
        ("provider_turn_id", turn.as_deref()),
        ("effective_configuration", Some(configuration.as_str())),
    ] {
        if let Some(original) = prior.text(key, 65536)?
            && Some(original.as_str()) != value
        {
            return Err(refuse(
                "revision_conflict",
                "the provider identity and effective configuration are immutable for this attempt",
            ));
        }
    }
    input.conn.query_row("SELECT json_set(?1,'$.provider_thread_id',?2,'$.provider_turn_id',?3,'$.provider_state',?4,'$.effective_configuration',?5,'$.output',?6,'$.output_truncated',json(CASE WHEN ?7 THEN 'true' ELSE 'false' END))",params![prior.raw,thread,turn,status,configuration,output,truncated],|r|r.get(0)).map_err(Into::into)
}

fn owns(input: &Input<'_>, prior: &Input<'_>) -> Result<()> {
    if input.id("owner_id")? != prior.id("owner_id")?
        || input.id("session_id")? != prior.id("session_id")?
    {
        return Err(refuse(
            "owner_mismatch",
            "the lifecycle report does not match the launch owner and session",
        ));
    }
    Ok(())
}

fn finish(input: &Input<'_>, prior: &Input<'_>, state: &str, now: i64) -> Result<String> {
    input.fields(&[
        "id",
        "request_id",
        "expected_revision",
        "owner_id",
        "session_id",
        "outcome",
        "exit_code",
        "reason",
        "provider_state",
    ])?;
    owns(input, prior)?;
    let outcome = input.required_text("outcome", 32)?;
    let reason = input.required_text("reason", 2048)?;
    let provider = input.text("provider_state", 32)?;
    if let Some(provider) = &provider {
        // Initialization can fail before a verified thread exists. Only the
        // owning managed host may record that failure; finish cannot fabricate
        // success or overwrite an initialized provider's protocol receipt.
        if prior.required_text("kind", 32)? != "managed"
            || !matches!(provider.as_str(), "failed" | "interrupted" | "unresolved")
            || prior.text("provider_state", 32)?.is_some()
            || prior.text("provider_thread_id", 256)?.is_some()
            || (outcome == "failed" && provider != "failed")
        {
            return Err(refuse(
                "invalid_state",
                "finish may only record an uninitialized managed provider failure",
            ));
        }
    }
    let exit = match input.kind("exit_code")?.as_deref() {
        Some("integer") => Some(input.integer("exit_code", None, u32::MAX.into())?),
        None | Some("null") => None,
        _ => return Err(Error::invalid("exit_code must be an integer or null")),
    };
    // An unresolved launch keeps its slot. Only the recorded host/session may
    // later provide a terminal outcome; expiry never proves writer termination.
    let uncertain = outcome == "unresolved";
    let valid = match outcome.as_str() {
        "exited" => {
            state == "running"
                || (state == "unresolved"
                    && prior.kind("process_id")?.as_deref() == Some("integer"))
        }
        "failed" => state == "starting",
        "unresolved" => state != "unresolved",
        _ => false,
    };
    if !valid || (outcome != "exited" && exit.is_some()) {
        return Err(refuse(
            "invalid_state",
            "the outcome is inconsistent with the recorded process lifecycle",
        ));
    }
    let updated: String = input.conn.query_row("SELECT json_set(?1,'$.state',?2,'$.reason',?3,'$.exit_code',?4,'$.outcome_uncertain',json(CASE WHEN ?5 THEN 'true' ELSE 'false' END),'$.finished_at',CASE WHEN ?5 THEN NULL ELSE ?6 END)",params![prior.raw,outcome,reason,exit,uncertain,now],|r|r.get(0))?;
    match provider {
        Some(provider) => input
            .conn
            .query_row(
                "SELECT json_set(?1,'$.provider_state',?2)",
                params![updated, provider],
                |r| r.get(0),
            )
            .map_err(Into::into),
        None => Ok(updated),
    }
}

/// Releases an attempt whose recorded owner can no longer report its outcome.
///
/// `finish` belongs to the owner, and an owner that crashed never calls it, so
/// without this the attempt holds its checkout forever. Storage still cannot
/// prove that anything stopped: a *different* native host supplies that proof
/// (the owner process is gone and so is the recorded child) and carries it in
/// `reason`. The store's part is to refuse every shape that is not that —
/// the recorded owner, which must use `finish`; a reconciler that names an
/// owner other than the one it judged; a claim of success. The result is
/// always `exited` with an uncertain outcome and no exit code, because the
/// one thing a reconciler never observed is how the process ended.
fn reconcile(input: &Input<'_>, prior: &Input<'_>, now: i64) -> Result<String> {
    input.fields(&[
        "id",
        "request_id",
        "expected_revision",
        "owner_id",
        "prior_owner_id",
        "reason",
    ])?;
    let reconciler = input.id("owner_id")?;
    let recorded = prior.id("owner_id")?;
    if input.id("prior_owner_id")? != recorded {
        return Err(refuse(
            "owner_mismatch",
            "the reconciliation names an owner other than the one recorded for this attempt",
        ));
    }
    if reconciler == recorded {
        return Err(refuse(
            "invalid_state",
            "the recorded owner reports its own outcome with runs.finish",
        ));
    }
    let reason = input.required_text("reason", 2048)?;
    if reason.trim().is_empty() {
        return Err(Error::invalid(
            "reconciliation requires the evidence that the owner and its process are gone",
        ));
    }
    input.conn.query_row(
        "SELECT json_set(?1,'$.state','exited','$.reason',?2,'$.exit_code',NULL,'$.outcome_uncertain',json('true'),'$.finished_at',?3)",
        params![prior.raw, format!("Reconciled: {reason}"), now],
        |r| r.get(0),
    )
    .map_err(Into::into)
}

fn snapshot(input: &Input<'_>, task_id: &str, revision: i64) -> Result<String> {
    let raw: String = input.conn.query_row(
        "SELECT json_object('id',?1,'expected_revision',?2)",
        params![task_id, revision],
        |r| r.get(0),
    )?;
    let response = briefs::get(&Input {
        conn: input.conn,
        raw: &raw,
    })?;
    Ok(input
        .conn
        .query_row("SELECT json_extract(?1,'$.item')", [response], |r| r.get(0))?)
}

pub(super) fn absolute_path(input: &Input<'_>, key: &str) -> Result<String> {
    let path = input.required_text(key, 4096)?;
    if !std::path::Path::new(&path).is_absolute() {
        return Err(Error::invalid(format!(
            "{key} must be absolute; the native host must validate its repository identity"
        )));
    }
    Ok(path)
}

fn prepare(input: &Input<'_>, id: &str, revision: i64, now: i64) -> Result<()> {
    input.fields(&[
        "id",
        "request_id",
        "expected_revision",
        "task_id",
        "source_revision",
        "repository_id",
        "repository_revision",
        "provider",
        "permission_mode",
        "acknowledge_bypass",
        "cwd",
        "git_dir",
        "git_common_dir",
        "head_oid",
        "head_ref",
        "kind",
        "max_active_runs",
        "model_choice",
        "require_subtasks_done",
        "skip_checkout_occupancy",
        "runner_id",
        "queue_id",
        "member_id",
        "start_point",
        "branch_name",
        "worktree_path",
        "mavi_thread_key",
    ])?;
    if revision != 1 {
        return Err(refuse(
            "invalid_state",
            "a launch attempt is immutable; prepare a new run ID",
        ));
    }
    // Read before any lookup, so a malformed limit is refused as input rather
    // than surfacing after the checkout and capacity queries have run.
    let limit = input.integer(
        "max_active_runs",
        Some(DEFAULT_ACTIVE_RUNS),
        MAX_ACTIVE_RUNS_CEILING,
    )?;
    if limit < 1 {
        return Err(Error::invalid(format!(
            "max_active_runs must be between 1 and {MAX_ACTIVE_RUNS_CEILING}"
        )));
    }
    let task_id = input.id("task_id")?;
    let source_revision = input.integer("source_revision", None, MAX_INTEGER)?;
    let repository_id = input.id("repository_id")?;
    let repository_revision = input.integer("repository_revision", None, MAX_INTEGER)?;
    let provider = input.required_text("provider", 32)?;
    let mode = input.required_text("permission_mode", 32)?;
    let kind = input
        .text("kind", 32)?
        .unwrap_or_else(|| "external_terminal".into());
    if !RUN_KINDS.contains(&kind.as_str()) {
        return Err(Error::invalid("unsupported execution adapter"));
    }
    if !["codex", "claude", "grok", "agy", "manvi"].contains(&provider.as_str())
        || ![
            "inspect",
            "ask",
            "edit",
            "auto_review",
            "preapproved",
            "bypass",
        ]
        .contains(&mode.as_str())
    {
        return Err(Error::invalid(
            "unsupported terminal provider or permission mode",
        ));
    }
    let model_choice = model_choice(input)?;
    let require_subtasks_done = input.boolean("require_subtasks_done", false)?;
    let skip_checkout_occupancy = input.boolean("skip_checkout_occupancy", false)?;
    let runner_id = input.optional_id("runner_id")?;
    let queue_id = input.optional_id("queue_id")?;
    let member_id = input.optional_id("member_id")?;
    if queue_id.is_some() != member_id.is_some() {
        return Err(Error::invalid(
            "queue_id and member_id must be provided together",
        ));
    }
    let start_point = input.text("start_point", 1024)?;
    if start_point
        .as_ref()
        .is_some_and(|s| s.trim().is_empty() || s.chars().any(char::is_control))
    {
        return Err(Error::invalid(
            "start_point must be a non-blank ref without control characters",
        ));
    }
    let branch_name = input.text("branch_name", 1024)?;
    if branch_name.as_ref().is_some_and(|s| {
        s.trim().is_empty()
            || s.contains("..")
            || s.contains("@{")
            || s.chars()
                .any(|c| c.is_control() || c.is_whitespace() || "~^:?*[\\".contains(c))
    }) {
        return Err(Error::invalid(
            "branch_name must be a valid Git branch name",
        ));
    }
    let worktree_path = match input.kind("worktree_path")?.as_deref() {
        None | Some("null") => None,
        _ => Some(absolute_path(input, "worktree_path")?),
    };
    let mavi_thread_key = input.text("mavi_thread_key", 256)?;
    if mavi_thread_key.as_ref().is_some_and(|s| {
        s.trim().is_empty()
            || s.chars().any(|c| c.is_control() || c == '/' || c == '\\')
            || s == "."
            || s == ".."
    }) {
        return Err(Error::invalid(
            "mavi_thread_key must be a single opaque identifier without path separators or control characters",
        ));
    }
    let bypass = input.boolean("acknowledge_bypass", false)?;
    if (mode == "bypass") != bypass {
        return Err(Error::invalid(
            "bypass requires explicit acknowledgment for this attempt only",
        ));
    }
    let cwd = absolute_path(input, "cwd")?;
    let git_dir = canonical_directory(&absolute_path(input, "git_dir")?)?;
    let common = canonical_directory(&absolute_path(input, "git_common_dir")?)?;
    let head = input.text("head_oid", 64)?;
    let head_ref = input.text("head_ref", 1024)?;
    if head_ref.as_ref().is_some_and(|s| {
        !s.starts_with("refs/heads/")
            || s.len() <= "refs/heads/".len()
            || s.contains("..")
            || s.contains("@{")
            || s.chars()
                .any(|c| c.is_control() || c.is_whitespace() || "~^:?*[\\".contains(c))
    }) {
        return Err(Error::invalid(
            "head_ref must be a branch reference or null for detached or unobserved HEAD",
        ));
    }
    if head
        .as_ref()
        .is_some_and(|s| ![40, 64].contains(&s.len()) || !s.bytes().all(|b| b.is_ascii_hexdigit()))
    {
        return Err(Error::invalid(
            "head_oid must be a full Git object ID or null for an unborn branch",
        ));
    }
    let brief = snapshot(input, &task_id, source_revision)?;
    let blockers = super::items::open_blockers(input.conn, &task_id)?;
    if !blockers.is_empty() {
        let summary = blockers
            .iter()
            .map(|b| format!("{} ({})", b.id, b.status))
            .collect::<Vec<_>>()
            .join(", ");
        return Err(refuse(
            "task_blocked",
            &format!("task {task_id} is blocked by open task(s): {summary}"),
        ));
    }
    if require_subtasks_done {
        let open_subtasks = super::items::open_subtasks(input.conn, &task_id)?;
        if !open_subtasks.is_empty() {
            let summary = open_subtasks
                .iter()
                .map(|s| format!("{} ({})", s.id, s.status))
                .collect::<Vec<_>>()
                .join(", ");
            return Err(refuse(
                "subtasks_incomplete",
                &format!("task {task_id} has incomplete subtask(s): {summary}"),
            ));
        }
    }
    let linked: bool = input.conn.query_row("SELECT EXISTS(SELECT 1 FROM json_each(?1,'$.repositories') WHERE json_extract(value,'$.id')=?2 AND json_extract(value,'$.revision')=?3)",params![brief,repository_id,repository_revision],|r|r.get(0))?;
    if !linked {
        return Err(refuse(
            "revision_conflict",
            "the selected repository is not linked at the requested revision",
        ));
    }
    let identity: String = input.conn.query_row(
        "SELECT identity_key FROM work_repositories WHERE id=?1",
        [&repository_id],
        |r| r.get(0),
    )?;
    if !same_registered_checkout(&identity, &common) {
        return Err(refuse(
            "repository_mismatch",
            "the supplied Git common directory does not match the registered repository",
        ));
    }
    let claimed_queue = queue_id.as_deref().zip(member_id.as_deref());
    super::queue::verify_run_lease(
        input.conn,
        &repository_id,
        &git_dir,
        &task_id,
        claimed_queue,
        now,
    )?;
    // One agent per working tree, not per repository. Linked worktrees share
    // the repository's common directory but each has its own `git_dir`, index
    // and HEAD, so two agents in two worktrees cannot touch each other's files
    // — while two in one checkout would. Keying on the repository serialized
    // every task in it, worktrees included. Remote runners that do not touch
    // the local working tree opt out via `skip_checkout_occupancy`.
    if !skip_checkout_occupancy && has_active_checkout(input.conn, &repository_id, &git_dir, now)? {
        return Err(refuse(
            "checkout_busy",
            "this checkout already has a prepared, active or unresolved run; launch in another worktree, or finish or reconcile that run first",
        ));
    }
    let active: i64 = input.conn.query_row(
        &format!("SELECT count(*) FROM work_runs WHERE {ACTIVE}"),
        [now],
        |r| r.get(0),
    )?;
    if active >= limit {
        return Err(Error {
            code: "capacity_reached",
            message: format!(
                "{limit} runs are already prepared, active or unresolved; finish or reconcile one before launching another"
            ),
            cap: None,
        });
    }
    let body: String = input.conn.query_row("SELECT json_object('id',?1,'revision',?2,'updated_at',?3,'created_at',?3,'expires_at',?4,'kind','external_terminal','task_id',?5,'source_revision',?6,'task_title',json_extract(?7,'$.task.title'),'repository_id',?8,'provider',?9,'permission_mode',?10,'bypass_acknowledged',json(CASE WHEN ?11 THEN 'true' ELSE 'false' END),'cwd',?12,'git_dir',?13,'git_common_dir',?14,'head_oid',?15,'head_ref',?16,'state','prepared','owner_id',NULL,'session_id',NULL,'process_id',NULL,'process_start',NULL,'claimed_at',NULL,'started_at',NULL,'finished_at',NULL,'exit_code',NULL,'reason','','outcome_uncertain',json('false'))",params![id,revision,now,now.saturating_add(300),task_id,source_revision,brief,repository_id,provider,mode,bypass,cwd,git_dir,common,head,head_ref],|r|r.get(0))?;
    let mut body: String = input.conn.query_row(
        "SELECT json_set(?1,'$.kind',?2,'$.model_choice',json(?3),'$.skip_checkout_occupancy',json(CASE WHEN ?4 THEN 'true' ELSE 'false' END),'$.runner_id',?5)",
        params![body, kind, model_choice, skip_checkout_occupancy, runner_id],
        |r| r.get(0),
    )?;
    for (field, value) in [
        ("$.start_point", start_point),
        ("$.branch_name", branch_name),
        ("$.worktree_path", worktree_path),
        ("$.mavi_thread_key", mavi_thread_key),
    ] {
        if let Some(value) = value {
            body = input.conn.query_row(
                "SELECT json_set(?1,?2,?3)",
                params![body, field, value],
                |r| r.get(0),
            )?;
        }
    }
    put_body(input.conn, Entity::Run, id, revision, &body)?;
    input.conn.execute(
        "INSERT INTO work_run_inputs(run_id,brief) VALUES(?1,?2)",
        params![id, brief],
    )?;
    if let Some((qid, mid)) = claimed_queue {
        super::queue::attach_run(input.conn, qid, mid, id, now)?;
    }
    Ok(())
}

/// The model this one attempt was launched with, as the launching host chose
/// it: `{field: value}`, such as `{"model":"opus","effort":"high"}`. Which
/// fields a provider takes is the host's to decide; the store bounds the
/// shape and keeps it with the attempt, so a run says what it ran on even
/// after the host's defaults change. JSON `null` when the host chose nothing.
fn model_choice(input: &Input<'_>) -> Result<String> {
    match input.kind("model_choice")?.as_deref() {
        None | Some("null") => return Ok("null".into()),
        Some("object") => {}
        _ => return Err(Error::invalid("model_choice must be an object")),
    }
    let mut stmt = input
        .conn
        .prepare("SELECT key,type,value FROM json_each(?1,'$.model_choice')")?;
    let mut rows = stmt.query([input.raw])?;
    let mut count = 0;
    while let Some(row) = rows.next()? {
        count += 1;
        let key: String = row.get(0)?;
        let kind: String = row.get(1)?;
        if count > 8
            || key.is_empty()
            || key.len() > 32
            || !key.bytes().all(|b| b.is_ascii_lowercase() || b == b'_')
            || kind != "text"
        {
            return Err(Error::invalid(
                "model_choice holds at most 8 lowercase field names with string values",
            ));
        }
        let value: String = row.get(2)?;
        if value.trim().is_empty() || value.len() > 128 || value.chars().any(char::is_control) {
            return Err(Error::invalid(format!(
                "model_choice.{key} must be a non-blank name of at most 128 bytes"
            )));
        }
    }
    Ok(input.conn.query_row(
        "SELECT json_extract(?1,'$.model_choice')",
        [input.raw],
        |r| r.get(0),
    )?)
}

pub(super) fn get(input: &Input<'_>) -> Result<String> {
    input.fields(&["id"])?;
    let id = input.id("id")?;
    let result: String = input.conn.query_row("SELECT json_object('ok',json('true'),'item',json_set(r.body,'$.brief',json(i.brief))) FROM work_runs r JOIN work_run_inputs i ON i.run_id=r.id WHERE r.id=?1",[id],|r|r.get(0)).optional()?.ok_or_else(Error::missing)?;
    if result.len() > MAX_PAGE_DOCUMENTS {
        return Err(refuse(
            "response_too_large",
            "the complete run and brief exceed the response budget",
        ));
    }
    Ok(result)
}

pub(super) fn list(input: &Input<'_>) -> Result<String> {
    input.fields(&[
        "task_id",
        "repository_id",
        "state",
        "limit",
        "cursor",
        "newest",
    ])?;
    let task = input.optional_id("task_id")?;
    let repo = input.optional_id("repository_id")?;
    // Deleted tasks keep their run history. Unknown identifiers remain errors.
    super::require_record(input, Entity::Item, task.as_deref(), true)?;
    super::require_record(input, Entity::Repository, repo.as_deref(), false)?;
    let state = input.text("state", 32)?;
    if state.as_deref().is_some_and(|s| !STATES.contains(&s)) {
        return Err(Error::invalid("unknown run state"));
    }
    let newest = input.boolean("newest", false)?;
    let mut p = page(input)?;
    if newest && input.text("cursor", 180)?.is_none() {
        p.position = MAX_INTEGER;
        p.id = "~".into();
    }
    let mut clauses = Vec::new();
    let mut bindings = Vec::new();
    for (column, value) in [("task_id", task), ("repository_id", repo), ("state", state)] {
        if let Some(value) = value {
            bindings.push(Value::Text(value));
            clauses.push(format!("{column}=?{}", bindings.len()));
        }
    }
    // Only supplied filters enter the statement, so task/repository indexes
    // remain usable instead of hiding equality behind optional OR clauses.
    let filter = if clauses.is_empty() {
        "1".into()
    } else {
        clauses.join(" AND ")
    };
    let total = input.conn.query_row(
        &format!("SELECT count(*) FROM work_runs WHERE {filter}"),
        params_from_iter(&bindings),
        |r| r.get(0),
    )?;
    let (position, id, limit) = (bindings.len() + 1, bindings.len() + 2, bindings.len() + 3);
    let (compare, direction) = if newest { ("<", "DESC") } else { (">", "ASC") };
    let mut statement = input.conn.prepare(&format!("SELECT json_remove(body,'$.output','$.effective_configuration'),created_at,id FROM work_runs WHERE {filter} AND (created_at,id){compare}(?{position},?{id}) ORDER BY created_at {direction},id {direction} LIMIT ?{limit}"))?;
    bindings.extend([
        Value::Integer(p.position),
        Value::Text(p.id),
        Value::Integer(p.limit + 1),
    ]);
    let mut rows = statement.query(params_from_iter(&bindings))?;
    page_response(input.conn, collect_page(&mut rows, p.limit)?, total)
}

#[cfg(test)]
mod tests {
    use super::same_registered_checkout;
    use std::fs;

    #[test]
    fn same_registered_checkout_matches_portable_repo_id_across_paths() {
        let dir = std::env::temp_dir().join(format!("dc-store-portable-id-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let common = dir.canonicalize().unwrap();
        let common_str = common.to_str().unwrap();
        let id = "repo:11111111-2222-4333-8444-555555555555";
        fs::write(common.join("waylode-repo-id"), format!("{id}\n")).unwrap();

        assert!(same_registered_checkout(id, common_str));
        assert!(!same_registered_checkout(
            "repo:99999999-2222-4333-8444-555555555555",
            common_str
        ));
        assert!(same_registered_checkout(
            &format!("local:{common_str}"),
            common_str
        ));

        let _ = fs::remove_dir_all(&dir);
    }
}
