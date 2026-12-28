// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Task intake: the one path by which a task authored outside the board — an
//! agent over MCP, or a brief in a repository's `tasks/` folder — becomes a
//! workbench item, which is the only thing the task board renders.
//!
//! Before this existed, `gitpulse_add_task` wrote `tasks/<id>.md` and nothing
//! in GitPulse read that folder: an agent was told its task was recorded, and
//! the person it was recorded for could not see it anywhere.
//!
//! # Identity
//!
//! An external task is keyed by (repository, task key), and its workbench id is
//! derived from both. A retried add or a re-run import therefore finds the item
//! it made instead of making a second one; the same key in another repository
//! is a different task; and a task someone deleted on the board stays deleted,
//! because the store refuses to reuse a deleted id.
//!
//! # What does not fit
//!
//! The workbench has no planned-files field, and it links registered
//! repositories rather than names. Planned files, and repository names other
//! than the one the task is filed under, are folded into the description under
//! their own headings — kept visible, not dropped.

use super::verification_driver;
use super::verification_gate;
use super::{query, WorkbenchError};
use crate::tasks::file_tasks::{self, TaskBrief};
use dc_store::Store;
use serde::Serialize;
use serde_json::{json, Map, Value};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Condvar, Mutex};
use std::time::{Duration, Instant};

/// The store refuses a deleted id with exactly this message; `place` turns it
/// into an outcome. Pinned by a test so a wording change upstream fails loudly.
const DELETED_ID_REFUSAL: &str = "deleted task IDs cannot be reused";
const ITEM_PREFIX: &str = "ft-";

/// Where the profile database lives when no test overrides it. For naming it;
/// to open it, ask [`default_profile_path`].
pub(crate) fn board_path() -> Result<PathBuf, WorkbenchError> {
    crate::path_layout::resolve_channel_state_entry(
        crate::path_layout::ACTIVE_CHANNEL,
        "workbench.sqlite",
    )
    .ok_or_else(|| {
        WorkbenchError::new(
            "store_error",
            "Cannot resolve the Waylode profile directory.",
        )
    })
}

/// [`board_path`] for a process that does not own the profile. While the board
/// of an earlier build waits for the app to bring it over, this is an error:
/// opening the board before that would show, or create, an empty one.
pub(crate) fn default_profile_path() -> Result<PathBuf, WorkbenchError> {
    static SETTLED: Mutex<Option<PathBuf>> = Mutex::new(None);
    let path = board_path()?;
    let mut settled = crate::supervisor::lock_or_recover(&SETTLED);
    if settled.as_ref() != Some(&path) {
        super::board_adoption::pending(
            &path,
            &super::board_adoption::earlier_boards(),
            super::board_adoption::Edition::active(),
        )
        .map_err(|error| WorkbenchError::new("store_error", error))?;
        *settled = Some(path.clone());
    }
    Ok(path)
}

/// The code of the answer while an earlier board is being copied. The board view
/// shows that as progress and asks again.
const BOARD_ADOPTING: &str = "board_adopting";
/// The code when that copy failed; [`retry_adoption`] lets the next ask try again.
const BOARD_NOT_ADOPTED: &str = "board_not_adopted";
const ADOPTION_NOTE: &str = "Task board of an earlier version";
/// How long a request waits for the copy before it answers [`BOARD_ADOPTING`].
const ADOPTION_PATIENCE: Duration = Duration::from_secs(1);

/// The path asked about, and how its adoption ended; `None` while it runs.
type Adoption = Option<(PathBuf, Option<Result<(), String>>)>;
static ADOPTION: Mutex<Adoption> = Mutex::new(None);
static ADOPTION_ENDED: Condvar = Condvar::new();

/// [`board_path`] for the host that owns the profile, with the board of an
/// earlier build brought there first ([`super::board_adoption`]), on a thread of
/// its own because a large board takes a while.
///
/// Done once per process and path. A failure is kept too: a caller that polls
/// would otherwise copy a whole board every time.
pub(crate) fn owned_profile_path() -> Result<PathBuf, WorkbenchError> {
    adopted_profile_path(Some(ADOPTION_PATIENCE))
}

/// [`owned_profile_path`] that waits as long as the copy takes, for work done
/// once at startup that would otherwise be skipped until the next one.
pub(crate) fn wait_for_owned_profile() -> Result<PathBuf, WorkbenchError> {
    adopted_profile_path(None)
}

/// Forgets a failed adoption, so that the next request tries again. The person
/// asks for this; nothing does it by itself.
pub(crate) fn retry_adoption() {
    let mut asked = crate::supervisor::lock_or_recover(&ADOPTION);
    if matches!(&*asked, Some((_, Some(Err(_))))) {
        *asked = None;
    }
}

fn adopted_profile_path(patience: Option<Duration>) -> Result<PathBuf, WorkbenchError> {
    adopted_profile_path_on(patience, &|work| {
        crate::supervisor::spawn_one_of_many("board-adoption", ADOPTION_NOTE, work).map(drop)
    })
}

pub(super) type StartThread<'a> = &'a dyn Fn(Box<dyn FnOnce() + Send>) -> std::io::Result<()>;

pub(super) fn adopted_profile_path_on(
    patience: Option<Duration>,
    start: StartThread<'_>,
) -> Result<PathBuf, WorkbenchError> {
    let path = board_path()?;
    let mut asked = crate::supervisor::lock_or_recover(&ADOPTION);
    if asked.as_ref().is_none_or(|(of, _)| *of != path) {
        *asked = Some((path.clone(), None));
        let (target, sources) = (path.clone(), super::board_adoption::earlier_boards());
        let started = start(Box::new(move || {
            let ended = std::panic::catch_unwind(|| {
                super::board_adoption::adopt(
                    &target,
                    &sources,
                    super::board_adoption::Edition::active(),
                )
            })
            .unwrap_or_else(|_| Err("bringing the earlier task board over failed".into()));
            match &ended {
                Ok(()) => crate::supervisor::note_recovered(ADOPTION_NOTE),
                Err(error) => {
                    log::error!(target: "workbench", "{error}");
                    crate::supervisor::note_degraded(ADOPTION_NOTE, error);
                }
            }
            let mut asked = crate::supervisor::lock_or_recover(&ADOPTION);
            if let Some((_, state)) = asked.as_mut().filter(|(of, _)| *of == target) {
                *state = Some(ended);
            }
            ADOPTION_ENDED.notify_all();
        }));
        if let Err(error) = started {
            let error = format!(
                "The task board of an earlier version was not brought over: {error}. Try again."
            );
            crate::supervisor::note_degraded(ADOPTION_NOTE, &error);
            *asked = Some((path.clone(), Some(Err(error))));
        }
    }
    let started = Instant::now();
    loop {
        match asked.as_ref() {
            Some((of, Some(ended))) if *of == path => {
                return ended
                    .clone()
                    .map(|()| path)
                    .map_err(|error| WorkbenchError::new(BOARD_NOT_ADOPTED, error));
            }
            _ if patience.is_some_and(|patience| started.elapsed() >= patience) => {
                return Err(WorkbenchError::new(
                    BOARD_ADOPTING,
                    "Your tasks are being brought over from the earlier version.",
                ));
            }
            _ => {
                asked = ADOPTION_ENDED
                    .wait_timeout(asked, Duration::from_millis(100))
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .0;
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Repositories
// ---------------------------------------------------------------------------

/// A local checkout, resolved to the identity the board registers it under.
pub(crate) struct LocalRepository {
    pub path: String,
    pub name: String,
    pub is_bare: bool,
    /// Portable repository ID (`repo:<uuid>`), so every linked worktree and
    /// moved/rebuilt checkout resolves to one repository.
    pub identity: String,
    /// Legacy host-bound key (`local:<common git dir>`) used for automatic
    /// dual-read migration of pre-existing workbench databases.
    pub legacy_identity: String,
}

pub(crate) fn resolve(repo_path: &str) -> Result<LocalRepository, WorkbenchError> {
    let resolved = crate::engine::git_cli::resolve_repo(repo_path)
        .map_err(|e| WorkbenchError::new("repository_unavailable", e.into_message()))?;
    let common = crate::engine::git_cli::resolve_git_common_dir(Path::new(&resolved.path))
        .map_err(|e| WorkbenchError::new("repository_unavailable", e.into_message()))?;
    let common_str = common.to_str().ok_or_else(|| {
        WorkbenchError::new("invalid_input", "Repository path is not valid Unicode.")
    })?;
    let portable_id = crate::portable_repo_id::ensure_for_common_dir(&common)
        .unwrap_or_else(|_| format!("local:{common_str}"));
    // Keep `identity` compatible with vendored `dc-store`'s `runs.prepare`
    // (`local:<common>`), while anchoring `<common_git_dir>/waylode-repo-id`
    // and dual-reading `repo:<uuid>` rows in `find_or_migrate`.
    Ok(LocalRepository {
        identity: format!("local:{common_str}"),
        legacy_identity: portable_id,
        path: resolved.path,
        name: resolved.name,
        is_bare: resolved.is_bare,
    })
}

/// The registered record for a repository, if the board has one. Never writes.
pub(crate) fn find(store: &Store, identity: &str) -> Result<Option<Value>, WorkbenchError> {
    // One request through the store's UNIQUE index on the identity.
    match query(
        store,
        "repositories.get",
        &json!({"identity_key": identity}).to_string(),
    ) {
        Ok(found) => Ok(Some(found["item"].clone())),
        Err(error) if error.code == "not_found" => Ok(None),
        Err(error) => Err(error),
    }
}

/// Find a repository by its portable identity, automatically migrating an
/// existing legacy `local:<common_git_dir>` record in place when present.
pub(crate) fn find_or_migrate(
    store: &Store,
    local: &LocalRepository,
    request_id: &str,
) -> Result<Option<Value>, WorkbenchError> {
    if let Some(repository) = find(store, &local.identity)? {
        return Ok(Some(repository));
    }
    if local.legacy_identity == local.identity {
        return Ok(None);
    }
    let Some(legacy) = find(store, &local.legacy_identity)? else {
        return Ok(None);
    };
    let Some(repo_id) = legacy["id"].as_str() else {
        return Ok(Some(legacy));
    };
    let Some(revision) = legacy["revision"].as_i64() else {
        return Ok(Some(legacy));
    };
    let migrate_req = format!("{request_id}-migrate-portable-id");
    let input = json!({
        "id": repo_id,
        "request_id": migrate_req,
        "expected_revision": revision,
        "identity_key": local.identity,
        "name": local.name,
    });
    match query(store, "repositories.relink", &input.to_string()) {
        Ok(response) => Ok(Some(response["item"].clone())),
        Err(_) => match find(store, &local.identity)? {
            Some(migrated) => Ok(Some(migrated)),
            None => Ok(Some(legacy)),
        },
    }
}

/// Find or register a repository. The board's own registration goes through
/// here too, so an agent's task and a person's land under one record.
pub(crate) fn register(
    store: &Store,
    local: &LocalRepository,
    id: &str,
    request_id: &str,
) -> Result<Value, WorkbenchError> {
    if let Some(repository) = find_or_migrate(store, local, request_id)? {
        return Ok(json!({"repository":repository,"path":local.path,"is_bare":local.is_bare}));
    }
    let input = json!({"id":id,"request_id":request_id,"expected_revision":0,"name":local.name,"identity_key":local.identity});
    match query(store, "repositories.put", &input.to_string()) {
        Ok(response) => Ok(
            json!({"repository":response["item"],"path":local.path,"is_bare":local.is_bare,"sequence":response["sequence"]}),
        ),
        // Two first registrations raced — the board opening the repository
        // while an agent files into it. The loser adopts the winner's record.
        Err(error) => match find(store, &local.identity)? {
            Some(repository) => {
                Ok(json!({"repository":repository,"path":local.path,"is_bare":local.is_bare}))
            }
            None => Err(error),
        },
    }
}

/// Point a registered repository at the checkout `local` resolved to.
///
/// The repository keeps its id, so its tasks, workspace memberships, runs and
/// history stay where they are; the store swaps only the identity. When the
/// new checkout was already opened — which registers it as a record of its own
/// — that record is named for the store to absorb. The store, not this
/// function, decides whether it may: it refuses unless the record holds no
/// tasks, memberships or runs, so two clones with work of their own are never
/// merged by a relink.
pub(crate) fn relink(
    store: &Store,
    local: &LocalRepository,
    repository_id: &str,
    expected_revision: i64,
    request_id: &str,
) -> Result<Value, WorkbenchError> {
    let mut input = json!({
        "id": repository_id,
        "request_id": request_id,
        "expected_revision": expected_revision,
        "identity_key": local.identity,
        "name": local.name,
    });
    if let Some(holder) = find(store, &local.identity)? {
        let holder_id = holder["id"].as_str().ok_or_else(|| {
            WorkbenchError::new("protocol_error", "Registered repository has no id.")
        })?;
        if holder_id == repository_id {
            return Err(WorkbenchError::new(
                "invalid_input",
                "This repository is already linked to that checkout.",
            ));
        }
        input["absorb_id"] = json!(holder_id);
    }
    let response = query(store, "repositories.relink", &input.to_string())?;
    Ok(json!({
        "repository": response["item"],
        "path": local.path,
        "is_bare": local.is_bare,
        "sequence": response["sequence"],
    }))
}

// ---------------------------------------------------------------------------
// Tasks
// ---------------------------------------------------------------------------

/// A task from outside the board, before it is placed on it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct ExternalTask {
    pub key: String,
    pub title: String,
    pub description: String,
    pub status: Option<String>,
    pub priority: Option<u8>,
    pub severity: Option<String>,
    pub kind: Option<String>,
    pub owner: Option<String>,
    pub due: Option<String>,
    pub labels: Vec<String>,
    pub acceptance_criteria: Vec<String>,
    pub planned_files: Vec<String>,
    pub repositories: Vec<String>,
    pub logs: Option<String>,
    /// The task this one is a subtask of: a filed task's key, or a board item
    /// id, in this repository. Written as the store's own `parent` link, so
    /// the store's rules (a live target, one parent, no cycle, bounded depth)
    /// decide it, not a second check here.
    pub parent: Option<String>,
}

impl ExternalTask {
    pub(crate) fn from_brief(key: String, brief: TaskBrief) -> Self {
        Self {
            key,
            title: brief.title,
            description: brief.description,
            status: brief.status,
            priority: brief.priority,
            severity: brief.severity,
            kind: brief.kind,
            owner: brief.owner,
            due: brief.due,
            labels: brief.labels,
            acceptance_criteria: brief.acceptance_criteria,
            planned_files: brief.planned_files,
            repositories: brief.repositories,
            logs: brief.logs,
            parent: None,
        }
    }

    /// The fields an `items.put` carries, checked against the board's rules
    /// here so a refusal names the field rather than surfacing as a store code.
    /// `own` is what the card being replaced holds for a wave already: sent
    /// back as it was, it is not refused.
    fn item_fields(
        &self,
        repository_name: &str,
        own: &WaveMarks,
    ) -> Result<Map<String, Value>, String> {
        file_tasks::validate_task_key(&self.key)?;
        let title = file_tasks::validate_title(&self.title)?;
        let status = match &self.status {
            Some(status) => file_tasks::normalize_status(status)?,
            None => "backlog".into(),
        };
        let priority = self.priority.unwrap_or(2);
        if priority > 3 {
            return Err(format!(
                "priority {priority} is out of range; use 0 (urgent) to 3 (low)"
            ));
        }
        let severity = match &self.severity {
            Some(severity) => file_tasks::parse_severity(severity)?,
            None => None,
        };
        let kind = self
            .kind
            .as_deref()
            .map(str::trim)
            .filter(|k| !k.is_empty())
            .unwrap_or("feature")
            .to_ascii_lowercase();
        if kind.len() > file_tasks::MAX_KIND_BYTES || kind.chars().any(char::is_control) {
            return Err(format!(
                "type exceeds {} bytes or spans lines",
                file_tasks::MAX_KIND_BYTES
            ));
        }
        let owner = self
            .owner
            .as_deref()
            .map(str::trim)
            .filter(|o| !o.is_empty());
        if owner.is_some_and(|o| {
            o.len() > file_tasks::MAX_OWNER_BYTES || o.chars().any(char::is_control)
        }) {
            return Err(format!(
                "owner exceeds {} bytes or spans lines",
                file_tasks::MAX_OWNER_BYTES
            ));
        }
        let bounded = |items: &[String],
                       max: usize,
                       bytes: usize,
                       name: &str|
         -> Result<Vec<String>, String> {
            let mut out: Vec<String> = Vec::new();
            for item in items.iter().map(|i| i.trim()).filter(|i| !i.is_empty()) {
                if item.len() > bytes || item.chars().any(char::is_control) {
                    return Err(format!(
                        "a {name} item exceeds {bytes} bytes or spans lines"
                    ));
                }
                if !out.iter().any(|seen| seen == item) {
                    out.push(item.to_string());
                }
            }
            if out.len() > max {
                return Err(format!("{name} has {} items; at most {max}", out.len()));
            }
            Ok(out)
        };
        let labels = bounded(
            &self.labels,
            file_tasks::MAX_TASK_LABELS,
            file_tasks::MAX_LABEL_BYTES,
            "labels",
        )?;
        if let Some(label) = labels
            .iter()
            .find(|label| is_wave_label(label) && !own.labels.contains(label))
        {
            return Err(format!(
                "Waylode sets labels that start with {WAVE_LABEL_PREFIX:?} itself, on the cards of a wave it runs; file the task without the label {label:?}"
            ));
        }
        let criteria = bounded(
            &self.acceptance_criteria,
            file_tasks::MAX_TASK_CRITERIA,
            file_tasks::MAX_CRITERION_BYTES,
            "acceptance_criteria",
        )?;
        let planned = bounded(
            &self.planned_files,
            file_tasks::MAX_TASK_PLANNED_FILES,
            file_tasks::MAX_PLANNED_FILE_BYTES,
            "planned_files",
        )?;
        let others: Vec<String> = bounded(
            &self.repositories,
            file_tasks::MAX_TASK_REPOSITORIES,
            file_tasks::MAX_REPOSITORY_BYTES,
            "repositories",
        )?
        .into_iter()
        .filter(|name| !name.eq_ignore_ascii_case(repository_name))
        .collect();
        let description = fold_description(&self.description, &planned, &others);
        if description.contains('\0') || description.len() > file_tasks::MAX_TASK_DESCRIPTION {
            return Err(format!(
                "description with planned files exceeds {} bytes",
                file_tasks::MAX_TASK_DESCRIPTION
            ));
        }
        let logs = self.logs.as_deref().map(str::trim_end).unwrap_or("");
        if logs.contains('\0') || logs.len() > file_tasks::MAX_TASK_LOGS {
            return Err(format!(
                "raw logs exceed {} bytes or contain NUL",
                file_tasks::MAX_TASK_LOGS
            ));
        }
        check_no_wave_record("raw logs", &own.without_lines(logs))?;
        let mut fields = Map::new();
        fields.insert("title".into(), json!(title));
        fields.insert("description".into(), json!(description));
        fields.insert("kind".into(), json!(kind));
        fields.insert("status".into(), json!(status));
        fields.insert("priority".into(), json!(priority));
        fields.insert("severity".into(), json!(severity));
        fields.insert("owner".into(), json!(owner));
        if let Some(due_at) = parse_due(self.due.as_deref())? {
            fields.insert("due_at".into(), json!(due_at));
        }
        fields.insert("labels".into(), json!(labels));
        fields.insert("acceptance_criteria".into(), json!(criteria));
        // An explicit empty string clears; omission would keep stale evidence.
        fields.insert("logs".into(), json!(logs));
        Ok(fields)
    }
}

fn fold_description(description: &str, planned: &[String], repositories: &[String]) -> String {
    let mut out = description.trim().to_string();
    for (heading, items) in [
        ("Planned files", planned),
        ("Related repositories", repositories),
    ] {
        if items.is_empty() {
            continue;
        }
        if !out.is_empty() {
            out.push_str("\n\n");
        }
        out.push_str("## ");
        out.push_str(heading);
        for item in items {
            out.push_str("\n- ");
            out.push_str(item);
        }
    }
    out
}

/// Repo-relative paths under a description's `## Planned files` list.
///
/// The board stores the card's planned files in the description (see
/// [`fold_description`]), not in a column. Absolute paths, `..`, and anything
/// the claim store would reject are skipped. At most 64 paths are returned.
pub(crate) fn planned_paths(description: &str) -> Vec<String> {
    let mut paths = Vec::new();
    let mut in_section = false;
    for line in description.lines() {
        let trimmed = line.trim();
        if let Some(heading) = trimmed.strip_prefix("## ") {
            in_section = heading.trim() == "Planned files";
            continue;
        }
        if !in_section {
            continue;
        }
        let Some(item) = trimmed
            .strip_prefix("- ")
            .or_else(|| trimmed.strip_prefix("* "))
        else {
            continue;
        };
        let Some(item) = bare_path(item) else {
            continue;
        };
        let Ok(path) = crate::insights::claims::normalize_rel(&item) else {
            continue;
        };
        if !paths.contains(&path) {
            paths.push(path);
        }
        if paths.len() >= 64 {
            break;
        }
    }
    paths
}

/// The path in one `## Planned files` list item. Cards annotate their items:
/// `` `src/a.rs` `` in backticks, or `src/a.rs (new, bounded store)` with a
/// trailing parenthetical. Both name the file; neither spelling is the path.
/// An item that is still not one token after that is prose, not a path, and
/// is dropped rather than claimed.
fn bare_path(item: &str) -> Option<String> {
    let item = item.trim();
    let path = match item.strip_prefix('`') {
        Some(rest) => rest.split('`').next()?.trim(),
        None => {
            let mut path = item;
            while path.ends_with(')') {
                match path.rfind(" (") {
                    Some(at) => path = path[..at].trim_end(),
                    None => break,
                }
            }
            path
        }
    };
    (!path.is_empty() && !path.contains(char::is_whitespace)).then(|| path.to_string())
}

/// A task's structured scope from DevCouncil's store. Needs an approved
/// repository, as every read of the task board does, and writes nothing: the
/// read-only launch checks come through here.
fn declared_scopes(repo_path: &str, task_id: &str) -> Result<Vec<crate::tasks::TaskScope>, String> {
    crate::repository_trust::require(std::path::Path::new(repo_path))
        .map_err(|error| error.into_message())?;
    let address = crate::ledger::bindings::repository_address_readonly(repo_path)
        .map_err(|error| error.to_string())?;
    crate::tasks::scopes(&address.anchor, &[task_id.to_string()])
}

/// The paths a run declares claims for: the structured scope the wave planner
/// reads (`TaskScope.planned_files` and what an executor appended to it) when
/// DevCouncil's store has one, and otherwise the card's `## Planned files`
/// list, cleaned by [`bare_path`]. The Markdown list is a fallback because a
/// card filed over MCP keeps its planned files only there. A scope that cannot
/// be read is logged and falls back; it is never an empty claim list.
pub(crate) fn declared_paths(repo_path: &str, task_id: &str, description: &str) -> Vec<String> {
    match declared_scopes(repo_path, task_id) {
        Ok(found) => {
            let mut paths = Vec::new();
            for scope in found {
                for raw in scope
                    .planned_files
                    .iter()
                    .chain(&scope.agent_appended_files)
                {
                    if let Ok(path) = crate::insights::claims::normalize_rel(raw) {
                        if !paths.contains(&path) {
                            paths.push(path);
                        }
                    }
                }
            }
            if !paths.is_empty() {
                paths.truncate(64);
                return paths;
            }
        }
        Err(error) => log::warn!(
            target: "workbench",
            "the structured scope of {task_id} could not be read for declared claims ({error}); using its planned-files list"
        ),
    }
    planned_paths(description)
}

/// The symbols a run declares claims for: `TaskScope.planned_symbols` and
/// `TaskScope.agent_appended_symbols` when DevCouncil's store has them.
/// Deduplicated and capped at 64 entries.
pub(crate) fn declared_symbols(repo_path: &str, task_id: &str) -> Vec<String> {
    match declared_scopes(repo_path, task_id) {
        Ok(found) => {
            let mut symbols = Vec::new();
            for scope in found {
                for raw in scope
                    .planned_symbols
                    .iter()
                    .chain(&scope.agent_appended_symbols)
                {
                    let trimmed = raw.trim();
                    if !trimmed.is_empty() && !symbols.iter().any(|existing| existing == trimmed) {
                        symbols.push(trimmed.to_string());
                    }
                }
            }
            symbols.truncate(64);
            symbols
        }
        Err(error) => {
            log::warn!(
                target: "workbench",
                "the structured symbol scope of {task_id} could not be read ({error}); proceeding without declared symbols"
            );
            Vec::new()
        }
    }
}

/// `YYYY-MM-DD` (placed at 12:00 UTC, which is that calendar day in every
/// time zone from UTC−11 to UTC+11), or Unix seconds.
pub(crate) fn parse_due(raw: Option<&str>) -> Result<Option<i64>, String> {
    let Some(raw) = raw
        .map(str::trim)
        .filter(|r| !r.is_empty() && !r.eq_ignore_ascii_case("none"))
    else {
        return Ok(None);
    };
    const MAX: i64 = 9_007_199_254_740_990;
    if raw.bytes().all(|b| b.is_ascii_digit()) {
        return raw
            .parse::<i64>()
            .ok()
            .filter(|v| *v <= MAX)
            .map(Some)
            .ok_or_else(|| format!("due {raw:?} is out of range"));
    }
    let parts: Vec<&str> = raw.split('-').collect();
    let date = match parts.as_slice() {
        [y, m, d] if y.len() == 4 && m.len() == 2 && d.len() == 2 => {
            match (y.parse::<i64>(), m.parse::<u32>(), d.parse::<u32>()) {
                (Ok(y), Ok(m), Ok(d)) => Some((y, m, d)),
                _ => None,
            }
        }
        _ => None,
    };
    let (year, month, day) =
        date.ok_or_else(|| format!("due {raw:?} is not YYYY-MM-DD or Unix seconds"))?;
    let leap = year % 4 == 0 && (year % 100 != 0 || year % 400 == 0);
    let days_in_month = [
        31,
        if leap { 29 } else { 28 },
        31,
        30,
        31,
        30,
        31,
        31,
        30,
        31,
        30,
        31,
    ];
    if !(1970..=9999).contains(&year)
        || !(1..=12).contains(&month)
        || day == 0
        || day > days_in_month[month as usize - 1]
    {
        return Err(format!(
            "due {raw:?} is not a calendar date on or after 1970-01-01"
        ));
    }
    // Days from civil (Howard Hinnant), proleptic Gregorian.
    let y = if month <= 2 { year - 1 } else { year };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let mp = (month as i64 + 9) % 12;
    let doy = (153 * mp + 2) / 5 + day as i64 - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + doe - 719_468;
    Ok(Some(days * 86_400 + 12 * 3_600))
}

/// The workbench id of an external task: one per (repository, key).
pub(crate) fn item_id(repository_id: &str, key: &str) -> String {
    let fnv = |offset: u64| {
        let mut hash = offset;
        for byte in repository_id.bytes().chain([0x1f]).chain(key.bytes()) {
            hash ^= u64::from(byte);
            hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
        }
        hash
    };
    format!(
        "{ITEM_PREFIX}{:016x}{:016x}",
        fnv(0xcbf2_9ce4_8422_2325),
        fnv(0x84222325_cbf29ce4)
    )
}

/// A fresh opaque id: process, clock and a counter, so two writers never share one.
fn fresh_id(prefix: &str) -> String {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    format!(
        "{prefix}-{}-{nanos:x}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    )
}

/// What placing a task did.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Outcome {
    Created,
    Updated,
    Unchanged,
    /// On the board already and `replace` was not asked for; left alone.
    AlreadyPresent,
    /// Someone deleted it on the board. Deletion wins over re-import.
    DeletedOnBoard,
}

/// The refusal for a key that is already on the board. It names the card it
/// collided with so a caller can tell "same task" from "unrelated task that
/// happens to share the key", and offers both ways forward.
fn already_on_board_message(key: &str, item_id: &str, item: Option<&Value>) -> String {
    let title = item
        .and_then(|i| i["title"].as_str())
        .unwrap_or("(untitled)");
    let status = item.and_then(|i| i["status"].as_str()).unwrap_or("unknown");
    format!(
        "Task {key:?} is already on the board as {item_id} (title {title:?}, status {status}). \
         If this IS the same task, pass overwrite: true to fold your content into that card. \
         If it is new work, choose a different task_id; overwrite: true would replace that card's content."
    )
}

pub(crate) struct Placed {
    pub outcome: Outcome,
    pub item_id: String,
    pub item: Option<Value>,
    pub sequence: Option<u64>,
}

fn links(item: &Value, repository_id: &str) -> bool {
    item["repository_ids"]
        .as_array()
        .is_some_and(|ids| ids.iter().any(|v| v.as_str() == Some(repository_id)))
}

pub(crate) fn get_item(store: &Store, id: &str) -> Result<Option<Value>, WorkbenchError> {
    match query(store, "items.get", &json!({"id":id}).to_string()) {
        Ok(response) => Ok(Some(response["item"].clone())),
        Err(error) if error.code == "not_found" => Ok(None),
        Err(error) => Err(error),
    }
}

/// For an update to an existing card: every field `task` left unset keeps
/// the card's value instead of `item_fields`' default. Without this, folding a
/// line of work into a person's card would move it back to backlog, reset its
/// priority, drop its criteria and owner, and clear its logs.
fn keep_unsent(fields: &mut Map<String, Value>, task: &ExternalTask, card: &Value) {
    let unsent = [
        ("status", task.status.is_none()),
        ("priority", task.priority.is_none()),
        ("severity", task.severity.is_none()),
        ("kind", task.kind.is_none()),
        ("owner", task.owner.is_none()),
        ("due_at", task.due.is_none()),
        ("labels", task.labels.is_empty()),
        ("acceptance_criteria", task.acceptance_criteria.is_empty()),
        (
            "description",
            task.description.trim().is_empty()
                && task.planned_files.is_empty()
                && task.repositories.is_empty(),
        ),
        ("logs", task.logs.is_none()),
    ];
    for (key, keep) in unsent {
        if !keep {
            continue;
        }
        if card[key].is_null() {
            fields.remove(key);
        } else {
            fields.insert(key.into(), card[key].clone());
        }
    }
}

/// The fields a person locked on a card (title, description). A lock says the
/// person's text stays as they wrote it; the board's Quick Enhance honours it,
/// and so does every agent write: one that would change a locked field is
/// refused rather than applied.
fn locked_fields(item: &Value) -> Vec<&str> {
    item["locked_fields"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .collect()
}

fn refuse_locked(
    item: &Value,
    id: &str,
    fields: &Map<String, Value>,
) -> Result<(), WorkbenchError> {
    let changed: Vec<&str> = locked_fields(item)
        .into_iter()
        .filter(|field| {
            fields
                .get(*field)
                .is_some_and(|value| *value != item[*field])
        })
        .collect();
    if changed.is_empty() {
        return Ok(());
    }
    Err(WorkbenchError::new(
        "field_locked",
        format!("The person locked the {} of task {id}, so an agent does not change it. Leave {} as it is, or ask them to unlock it.", changed.join(" and "), if changed.len() == 1 { "it" } else { "them" }),
    ))
}

/// The live board item whose id is `key` itself, when it links `repository_id`:
/// a key that is a board id rather than a filed task key.
fn linked_board_item(
    store: &Store,
    repository_id: &str,
    key: &str,
) -> Result<Option<Value>, WorkbenchError> {
    if !key
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
    {
        return Ok(None);
    }
    Ok(get_item(store, key)?.filter(|item| links(item, repository_id)))
}

/// The live card a filed key names in this repository: the one filed under it,
/// or the board's own card with that id.
fn card_named(
    store: &Store,
    repository_id: &str,
    key: &str,
) -> Result<Option<Value>, WorkbenchError> {
    match get_item(store, &item_id(repository_id, key))? {
        Some(card) => Ok(Some(card).filter(|card| links(card, repository_id))),
        None => linked_board_item(store, repository_id, key),
    }
}

/// What the card this task would replace holds for a wave: nothing when it
/// replaces none.
fn wave_marks_kept(
    store: &Store,
    repository_id: &str,
    key: &str,
    replace: bool,
) -> Result<WaveMarks, WorkbenchError> {
    if !replace {
        return Ok(WaveMarks::default());
    }
    Ok(card_named(store, repository_id, key)?
        .as_ref()
        .map(WaveMarks::of)
        .unwrap_or_default())
}

/// Put one task on the board under `repository` (a registered record).
pub(crate) fn place(
    store: &Store,
    repository: &Value,
    task: &ExternalTask,
    replace: bool,
    position: i64,
) -> Result<Placed, WorkbenchError> {
    place_once(
        store, repository, task, replace, position, None, None, false,
    )
}

/// [`place`] for a task created from a scan of the board: the creating write
/// names the newest event the scan saw, and the store refuses it with
/// `board_changed` when any task was added, edited or removed since.
///
/// `expected_revision` holds a replace to the revision the caller read (see
/// [`add_task_guarded`]); `None` replaces against the revision read here.
fn place_scanned(
    store: &Store,
    repository: &Value,
    task: &ExternalTask,
    replace: bool,
    position: i64,
    scan_sequence: Option<u64>,
    expected_revision: Option<i64>,
) -> Result<Placed, WorkbenchError> {
    place_once(
        store,
        repository,
        task,
        replace,
        position,
        scan_sequence,
        expected_revision,
        false,
    )
}

#[allow(clippy::too_many_arguments)]
fn place_once(
    store: &Store,
    repository: &Value,
    task: &ExternalTask,
    replace: bool,
    position: i64,
    scan_sequence: Option<u64>,
    expected_revision: Option<i64>,
    retried: bool,
) -> Result<Placed, WorkbenchError> {
    let repository_id = repository["id"]
        .as_str()
        .ok_or_else(|| WorkbenchError::new("protocol_error", "Repository record has no id."))?;
    let repository_name = repository["name"].as_str().unwrap_or_default();
    let own = wave_marks_kept(store, repository_id, &task.key, replace)?;
    let mut fields = task
        .item_fields(repository_name, &own)
        .map_err(|message| WorkbenchError::new("invalid_input", message))?;
    let id = item_id(repository_id, &task.key);
    let current = get_item(store, &id)?;
    // The id is derived from this repository, so an item under it that this
    // repository does not link was not made here. Refuse rather than report it
    // as this task, or replace someone else's: the hash's quality stops mattering.
    if current
        .as_ref()
        .is_some_and(|item| !links(item, repository_id))
    {
        return Err(WorkbenchError::new(
            "key_collision",
            format!("Board item {id} exists but is not linked to this repository; refusing to treat it as task {:?}.", task.key),
        ));
    }

    // A brief exported from the board names the board's own id as its key.
    // Importing it back must find that task, not mint a twin of it — and with
    // `replace`, its content is updated, which is how an agent folds new work
    // into a card it found on the board. Such a card may be the person's, so
    // only what the call actually sends changes; the rest stays as it was.
    let (id, current) = match current {
        None => match linked_board_item(store, repository_id, &task.key)? {
            Some(original) if !replace => {
                return Ok(Placed {
                    outcome: Outcome::AlreadyPresent,
                    item_id: task.key.clone(),
                    item: Some(original),
                    sequence: None,
                });
            }
            Some(original) => {
                keep_unsent(&mut fields, task, &original);
                (task.key.clone(), Some(original))
            }
            None => (id, None),
        },
        current => (id, current),
    };
    if let Some(card) = current.as_ref().filter(|_| replace) {
        keep_wave_marks(&mut fields, card)?;
    }

    // The caller's revision, when it sent one, is checked against the card
    // this call is about to replace — the one just read — and refused before
    // anything is built or written. The write below still goes against the
    // revision it read, which now is the caller's, so the store's own
    // compare-and-swap closes the window between this read and the write.
    if let Some(expected) = expected_revision {
        let Some(item) = &current else {
            return Err(no_task_at_revision(&task.key));
        };
        let revision = item["revision"].as_i64().unwrap_or_default();
        if revision != expected {
            return Err(WorkbenchError::new(
                "revision_conflict",
                format!("The task is at revision {revision}, not {expected}; someone changed it. Re-read it with waylode_get_task before overwriting it. Nothing was written."),
            ));
        }
    }

    // A subtask names its parent through the store's own `parent` link, so the
    // store's rules decide it: a live task, one parent, no cycle, bounded
    // depth. The link goes in only when it is not already the card's own, and
    // every other link the card holds is kept.
    //
    // The parent was already read before anything was registered (`add_task`);
    // it is read again here on purpose. Between the two the board is free to
    // delete or merge it, and the link must name a card that is live at the
    // moment of the write, which this read decides.
    if let Some(reference) = &task.parent {
        let (parent_id, _) = find_live_task(store, repository_id, reference)?;
        let held: Vec<Value> = current
            .as_ref()
            .and_then(|item| item["links"].as_array())
            .into_iter()
            .flatten()
            .cloned()
            .collect();
        let already = held
            .iter()
            .any(|link| link["kind"] == "parent" && link["item_id"] == parent_id.as_str());
        if !already {
            let mut links: Vec<Value> = held
                .into_iter()
                .filter(|link| link["kind"] != "parent")
                .collect();
            links.push(json!({"kind": "parent", "item_id": parent_id}));
            fields.insert("links".into(), json!(links));
        }
    }

    let mut input = fields.clone();
    input.insert("id".into(), json!(id));
    input.insert("request_id".into(), json!(fresh_id("intake")));
    match &current {
        None => {
            input.insert("expected_revision".into(), json!(0));
            if let Some(sequence) = scan_sequence {
                input.insert("scan_sequence".into(), json!(sequence));
            }
            input.insert("repository_ids".into(), json!([repository_id]));
            input.insert("primary_repository_id".into(), json!(repository_id));
            input.insert("home_workspace_id".into(), Value::Null);
            input.insert("position".into(), json!(position));
        }
        Some(_) if !replace => {
            return Ok(Placed {
                outcome: Outcome::AlreadyPresent,
                item_id: id,
                item: current,
                sequence: None,
            });
        }
        Some(item) => {
            refuse_locked(item, &id, &fields)?;
            let same = fields.iter().all(|(key, value)| match key.as_str() {
                "logs" => item["logs"].as_str().unwrap_or("") == value.as_str().unwrap_or(""),
                _ => &item[key] == value,
            }) && (fields.contains_key("due_at") || item["due_at"].is_null());
            if same {
                return Ok(Placed {
                    outcome: Outcome::Unchanged,
                    item_id: id,
                    item: current,
                    sequence: None,
                });
            }
            // Where it lives on the board is the board's business; only the
            // task's own content is replaced.
            for key in [
                "repository_ids",
                "primary_repository_id",
                "home_workspace_id",
                "position",
            ] {
                input.insert(key.into(), item[key].clone());
            }
            input.insert("expected_revision".into(), item["revision"].clone());
        }
    }
    let created = current.is_none();
    match query(store, "items.put", &Value::Object(input).to_string()) {
        Ok(response) => Ok(Placed {
            outcome: if created {
                Outcome::Created
            } else {
                Outcome::Updated
            },
            item_id: id,
            item: Some(response["item"].clone()),
            sequence: response["sequence"].as_u64(),
        }),
        Err(error) if created && error.message.contains(DELETED_ID_REFUSAL) => Ok(Placed {
            outcome: Outcome::DeletedOnBoard,
            item_id: id,
            item: None,
            sequence: None,
        }),
        // Another writer created it between our read and our write. Without
        // replace that is simply "already there"; with it, one fresh attempt
        // against the revision that won.
        Err(error) if created && !retried => match get_item(store, &id)? {
            Some(_) if !replace => {
                let item = get_item(store, &id)?;
                Ok(Placed {
                    outcome: Outcome::AlreadyPresent,
                    item_id: id,
                    item,
                    sequence: None,
                })
            }
            Some(_) => place_once(
                store,
                repository,
                task,
                replace,
                position,
                scan_sequence,
                expected_revision,
                true,
            ),
            None => Err(error),
        },
        Err(error) => Err(error),
    }
}

/// Resolve a repository for an agent. `resolve_repo` already refuses one the
/// person has not trusted in GitPulse; this names that refusal with its own
/// code so an agent can tell "ask the person to trust it" from "no such repo".
fn resolve_for_agent(repo_path: &str) -> Result<LocalRepository, WorkbenchError> {
    resolve(repo_path).map_err(|error| {
        if error.message.contains(crate::repository_trust::REQUIRED) {
            WorkbenchError::new("untrusted_repository", error.message)
        } else {
            error
        }
    })
}

fn repository_summary(repository: &Value) -> Value {
    json!({"id": repository["id"], "name": repository["name"]})
}

/// Words that appear in titles of every kind, so sharing one says nothing
/// about two tasks being the same work.
const GENERIC_WORDS: &[&str] = &[
    "the",
    "and",
    "for",
    "with",
    "from",
    "into",
    "that",
    "this",
    "are",
    "not",
    "but",
    "its",
    "can",
    "has",
    "have",
    "should",
    "when",
    "all",
    "any",
    "add",
    "fix",
    "make",
    "use",
    "new",
    "task",
    "support",
    "update",
    "implement",
    "improve",
    "allow",
    "via",
    "per",
    "one",
    "get",
    "after",
    "before",
    "also",
    "only",
    "more",
    "than",
    "then",
    "does",
    "doesn",
    "isn",
    "won",
    "which",
    "there",
    "their",
    "them",
    "out",
    "now",
    "still",
];
/// Bound on the related tasks one refusal names: a page of the review.
pub(crate) const MAX_RELATED: usize = 25;
/// Bound on the `item_id`s one `reviewed_related` may carry: every related
/// task a repository can have that is worth reviewing one by one. A refusal
/// names [`MAX_RELATED`] at a time, so a caller reviews page by page and passes
/// back everything it has read so far; a cap equal to the page size would make
/// the 26th related task impossible to file.
pub(crate) const MAX_REVIEWED_RELATED: usize = 500;

/// Whether the caller has named `related` among the open tasks it reviewed.
/// The one test every path that honours `reviewed_related` applies (the board
/// intake, `proposals.file`, `proposals.apply`), so they cannot disagree about
/// what a reviewed task is.
pub(crate) fn is_reviewed(related: &Value, reviewed: &[String]) -> bool {
    related["item_id"]
        .as_str()
        .is_some_and(|id| reviewed.iter().any(|r| r.trim() == id))
}

/// Refuse a reviewed set no single call is meant to carry, before it is
/// searched once per related task.
pub(crate) fn check_reviewed_len(reviewed: &[String]) -> Result<(), WorkbenchError> {
    if reviewed.len() > MAX_REVIEWED_RELATED {
        return Err(WorkbenchError::new(
            "invalid_input",
            format!("reviewed_related names at most {MAX_REVIEWED_RELATED} tasks."),
        ));
    }
    Ok(())
}
/// Bound on the open tasks read to look for related ones.
const MAX_SCANNED_TASKS: usize = 2000;

/// The words of a title that can say what it is about: lowercased, three
/// characters or more, a trailing plural `s` dropped, generic words removed.
fn title_words(title: &str) -> std::collections::BTreeSet<String> {
    title
        .split(|c: char| !c.is_alphanumeric())
        .map(str::to_lowercase)
        .filter(|w| w.chars().count() >= 3 && !GENERIC_WORDS.contains(&w.as_str()))
        .map(|w| match w.strip_suffix('s') {
            Some(stem)
                if stem.chars().count() >= 4
                    && !["ss", "us", "is"].iter().any(|end| w.ends_with(end)) =>
            {
                stem.to_owned()
            }
            _ => w,
        })
        .collect()
}

/// Open tasks of a repository — on the board, not archived, not done — that
/// look like the same work as a task about to be filed: two shared title words, or one shared title word and a shared
/// label that is not just that word again ("DevMap: …" labelled `devmap` on
/// both sides is one coincidence, not two). Deliberately generous — a false
/// match costs the agent one look and one `reviewed_related` entry; a missed
/// one costs the person a duplicate card.
pub(crate) struct Related {
    pub tasks: Vec<Value>,
    /// Open tasks compared, and whether that was every open task.
    pub compared: usize,
    pub complete: bool,
}

/// The board columns a task is still open in: every status but `done`.
fn open_statuses() -> impl Iterator<Item = &'static str> {
    file_tasks::STATUSES
        .into_iter()
        .filter(|status| *status != "done")
}

fn related_open_tasks(
    store: &Store,
    repository_id: &str,
    exclude_id: &str,
    task: &ExternalTask,
) -> Result<Related, WorkbenchError> {
    let words = title_words(&task.title);
    let labels: std::collections::BTreeSet<String> = task
        .labels
        .iter()
        .map(|l| l.trim().to_lowercase())
        .collect();
    let normalized = |title: &str| {
        title
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ")
            .to_lowercase()
    };
    let own_title = normalized(&task.title);
    let mut scored = Vec::new();
    let mut compared = 0;
    let mut complete = true;
    // Column by column, so the bound is spent on open work and never on done
    // cards. Archived is its own flag in any column (workbench schema 11): an
    // archived card is off the board, so it is not open work either.
    'columns: for status in open_statuses() {
        if compared >= MAX_SCANNED_TASKS {
            complete = false;
            break;
        }
        let mut cursor: Option<String> = None;
        loop {
            let mut input = json!({"repository_id": repository_id, "status": status, "archived": false, "limit": 200});
            if let Some(cursor) = &cursor {
                input["cursor"] = json!(cursor);
            }
            let page = query(store, "items.list", &input.to_string())?;
            let items = page["items"]
                .as_array()
                .ok_or_else(|| WorkbenchError::new("protocol_error", "Invalid task page."))?;
            for item in items {
                let id = item["id"].as_str().unwrap_or_default();
                if id == exclude_id {
                    continue;
                }
                compared += 1;
                let title = item["title"].as_str().unwrap_or_default();
                let shared_words: std::collections::BTreeSet<String> =
                    title_words(title).intersection(&words).cloned().collect();
                let shared_labels: Vec<String> = item["labels"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(|l| l.as_str().map(|l| l.trim().to_lowercase()))
                    .filter(|l| labels.contains(l))
                    .collect();
                let distinct_labels = shared_labels
                    .iter()
                    .filter(|label| !title_words(label).is_subset(&shared_words))
                    .count();
                let same_title = normalized(title) == own_title;
                if same_title
                    || shared_words.len() >= 2
                    || (!shared_words.is_empty() && distinct_labels > 0)
                {
                    let score =
                        shared_words.len() + distinct_labels + usize::from(same_title) * 100;
                    scored.push((
                        score,
                        json!({
                            "item_id": id, "title": title, "status": item["status"],
                            "revision": item["revision"],
                            "shared_words": shared_words, "shared_labels": shared_labels,
                        }),
                    ));
                }
            }
            if page["has_more"] != true {
                break;
            }
            if compared >= MAX_SCANNED_TASKS {
                complete = false;
                break 'columns;
            }
            let next = page["next_cursor"]
                .as_str()
                .ok_or_else(|| WorkbenchError::new("protocol_error", "Missing task cursor."))?;
            if cursor.as_deref() == Some(next) {
                return Err(WorkbenchError::new(
                    "protocol_error",
                    "Task cursor did not advance.",
                ));
            }
            cursor = Some(next.to_owned());
        }
    }
    scored.sort_by_key(|a| std::cmp::Reverse(a.0));
    Ok(Related {
        tasks: scored.into_iter().map(|(_, task)| task).collect(),
        compared,
        complete,
    })
}

/// Add one task for an agent. An existing key is refused unless `replace`.
///
/// A new task is refused with `related_tasks_exist` while the repository has
/// open tasks that look like the same work, unless every one of them is named
/// in `reviewed_related` — the agent saying it read them and this is separate.
/// The point is the read: agents filed thirty-odd near-duplicates on one board
/// when nothing made them look first. Folding work into an existing task is
/// `replace` with that task's task_id or item_id, which this never gates.
pub(crate) fn add_task(
    store: &Store,
    repo_path: &str,
    task: ExternalTask,
    replace: bool,
    reviewed_related: &[String],
) -> Result<Value, WorkbenchError> {
    add_task_guarded(store, repo_path, task, replace, reviewed_related, None)
}

/// [`add_task`] whose replace can be held to the revision the caller read.
///
/// Without `expected_revision` a replace is exactly what it always was: the
/// revision it writes against is the one this call reads from the store a
/// moment before the write. That read is what the store's compare-and-swap
/// needs, and it keeps a replace from landing on a version that appeared
/// between the read and the write, but it says nothing about edits made after
/// the *caller* last looked, so a replace from a stale view still wins. Every
/// existing caller (the desktop task creation, the proposals, subtask filing)
/// passes none and is unchanged.
///
/// With `expected_revision`, the replace is refused with `revision_conflict`
/// (naming the stored revision, nothing written) when the task is at any other
/// revision, as complete, delete and merge do. The argument only means
/// something for a replace of a task that exists, so anything else is refused
/// rather than guessed at: without `replace` it is `invalid_input`, for a task
/// that is not on the board it is `not_found`, and a revision below 1 (the
/// store starts a task at 1) is `invalid_input`.
pub(crate) fn add_task_guarded(
    store: &Store,
    repo_path: &str,
    task: ExternalTask,
    replace: bool,
    reviewed_related: &[String],
    expected_revision: Option<i64>,
) -> Result<Value, WorkbenchError> {
    // The related-task scan and the creating write are one decision: the write
    // carries the sequence the scan started from, and the store refuses it
    // when the board moved since. One rescan answers a race; a board that keeps
    // changing under it is reported, not retried forever.
    add_task_racing(
        store,
        repo_path,
        &task,
        replace,
        reviewed_related,
        expected_revision,
        &mut || {},
    )
}

/// [`add_task`] with a seam between the board scan and the creating write,
/// where another writer would land: `between` runs once per attempt, after the
/// scan and before the write.
fn add_task_racing(
    store: &Store,
    repo_path: &str,
    task: &ExternalTask,
    replace: bool,
    reviewed_related: &[String],
    expected_revision: Option<i64>,
    between: &mut dyn FnMut(),
) -> Result<Value, WorkbenchError> {
    match add_task_once(
        store,
        repo_path,
        task,
        replace,
        reviewed_related,
        expected_revision,
        between,
    ) {
        Err(error) if error.code == "board_changed" => add_task_once(
            store,
            repo_path,
            task,
            replace,
            reviewed_related,
            expected_revision,
            between,
        ),
        other => other,
    }
}

/// An overwrite held to a revision, for a task that is not on the board.
fn no_task_at_revision(key: &str) -> WorkbenchError {
    WorkbenchError::new(
        "not_found",
        format!("No task {key:?} is on the board for this repository, so there is no revision to hold an overwrite to. Nothing was written; drop expected_revision to file it as a new task."),
    )
}

/// The refusals of an `expected_revision` that cannot mean anything, decided
/// before the repository is registered or the board scanned.
fn check_expected_revision(
    expected_revision: Option<i64>,
    replace: bool,
) -> Result<(), WorkbenchError> {
    let Some(expected) = expected_revision else {
        return Ok(());
    };
    if expected < 1 {
        return Err(WorkbenchError::new(
            "invalid_input",
            format!("expected_revision is {expected}; a task's revision starts at 1."),
        ));
    }
    if !replace {
        return Err(WorkbenchError::new(
            "invalid_input",
            "expected_revision holds an overwrite to the revision you read, so it is only accepted with overwrite: true. Nothing was written.",
        ));
    }
    Ok(())
}

/// The newest event sequence on the board, read before a scan so the scan can
/// only be as new as the number says.
fn latest_sequence(store: &Store) -> Result<u64, WorkbenchError> {
    let page = query(store, "events.list", &json!({"limit": 1}).to_string())?;
    page["latest_sequence"].as_u64().ok_or_else(|| {
        WorkbenchError::new(
            "protocol_error",
            "The store did not report the board's latest sequence.",
        )
    })
}

fn add_task_once(
    store: &Store,
    repo_path: &str,
    task: &ExternalTask,
    replace: bool,
    reviewed_related: &[String],
    expected_revision: Option<i64>,
    between: &mut dyn FnMut(),
) -> Result<Value, WorkbenchError> {
    check_reviewed_len(reviewed_related)?;
    check_expected_revision(expected_revision, replace)?;
    let local = resolve_for_agent(repo_path)?;
    // One lookup serves the parent check and the creation checks below.
    let known_repository = find(store, &local.identity)?;
    // Validate before registering, so a bad request leaves no trace.
    let own = match &known_repository {
        Some(repository) => wave_marks_kept(
            store,
            repository["id"].as_str().unwrap_or_default(),
            &task.key,
            replace,
        )?,
        None => WaveMarks::default(),
    };
    task.item_fields(&local.name, &own)
        .map_err(|message| WorkbenchError::new("invalid_input", message))?;
    let mut related_seen = None;
    let mut scan_sequence = None;
    // The parent a subtask names, checked before anything is registered or
    // scanned. A repository the board has never seen has no task to be a
    // parent of.
    let mut parent_item = None;
    match (&known_repository, &task.parent) {
        (Some(repository), Some(reference)) => {
            let repository_id = repository["id"].as_str().unwrap_or_default();
            parent_item = Some(find_live_task(store, repository_id, reference)?.0);
        }
        (None, Some(reference)) => {
            return Err(WorkbenchError::new(
                "not_found",
                format!("No task {reference:?} on the board for this repository: nothing has been filed here yet, so there is no parent to name."),
            ));
        }
        _ => {}
    }
    if known_repository.is_none() && expected_revision.is_some() {
        // Nothing has been filed here, so there is no task to hold, and
        // nothing is registered on the way to saying so.
        return Err(no_task_at_revision(&task.key));
    }
    if let Some(repository) = known_repository {
        let repository_id = repository["id"].as_str().unwrap_or_default();
        let own = item_id(repository_id, &task.key);
        let creating = get_item(store, &own)?.is_none()
            && linked_board_item(store, repository_id, &task.key)?.is_none();
        // A revision names a card that exists. Said before the related-task
        // scan, which would answer a new card with a refusal about other work.
        // A card deleted or merged away is named as that, with where its work
        // went, as the other tools name it.
        if creating && expected_revision.is_some() {
            return Err(find_live_task(store, repository_id, &task.key)
                .err()
                .filter(|error| error.code != "not_found")
                .unwrap_or_else(|| no_task_at_revision(&task.key)));
        }
        // A key that is the board id of a card deleted or merged away names
        // that card, not a new one: filing under it would recreate exactly what
        // was removed. Say where it went instead. (A deleted card under the
        // key's derived id is `deleted_on_board`, below.)
        if creating {
            if let Some((gone, _)) = deleted_task(store, repository_id, &task.key)? {
                if gone == task.key {
                    return Err(find_live_task(store, repository_id, &task.key)
                        .err()
                        .unwrap_or_else(|| {
                            WorkbenchError::new(
                                "revision_conflict",
                                format!("Task {gone} was just restored on the board; read it again before filing."),
                            )
                        }));
                }
            }
        }
        if creating {
            scan_sequence = Some(latest_sequence(store)?);
            let related = related_open_tasks(store, repository_id, &own, task)?;
            // The parent the call names was read by naming it: a subtask
            // shares its parent's words, and being held back for that would
            // make a subtask impossible to file. Sibling subtasks sharing the same
            // parent are similarly part of the same work decomposition and are exempt.
            let same_parent_ids: std::collections::HashSet<String> =
                if let Some(parent) = parent_item.as_deref() {
                    let candidate_ids: Vec<&str> = related
                        .tasks
                        .iter()
                        .filter_map(|t| t["item_id"].as_str())
                        .collect();
                    if !candidate_ids.is_empty() {
                        super::lineage::read(store, &json!({"ids": candidate_ids}).to_string())
                            .ok()
                            .and_then(|val| val.get("items").cloned())
                            .and_then(|items| items.as_object().cloned())
                            .map(|items_map| {
                                items_map
                                    .into_iter()
                                    .filter_map(|(id, info)| {
                                        if info.get("parent_item_id").and_then(Value::as_str)
                                            == Some(parent)
                                        {
                                            Some(id)
                                        } else {
                                            None
                                        }
                                    })
                                    .collect()
                            })
                            .unwrap_or_default()
                    } else {
                        std::collections::HashSet::new()
                    }
                } else {
                    std::collections::HashSet::new()
                };

            let unreviewed: Vec<&Value> = related
                .tasks
                .iter()
                .filter(|t| !is_reviewed(t, reviewed_related))
                .filter(|t| t["item_id"].as_str() != parent_item.as_deref())
                .filter(|t| {
                    if let Some(id) = t["item_id"].as_str() {
                        !same_parent_ids.contains(id)
                    } else {
                        true
                    }
                })
                .collect();
            if !unreviewed.is_empty() {
                let listed: Vec<String> = unreviewed
                    .iter()
                    .take(MAX_RELATED)
                    .map(|t| {
                        format!(
                            "- {} [{}] {} (shared: {})",
                            t["item_id"].as_str().unwrap_or_default(),
                            t["status"].as_str().unwrap_or_default(),
                            t["title"].as_str().unwrap_or_default(),
                            t["shared_words"]
                                .as_array()
                                .into_iter()
                                .flatten()
                                .chain(t["shared_labels"].as_array().into_iter().flatten())
                                .filter_map(Value::as_str)
                                .collect::<Vec<_>>()
                                .join(", ")
                        )
                    })
                    .collect();
                let more = unreviewed.len().saturating_sub(MAX_RELATED);
                let overflow = if related.tasks.len() > MAX_REVIEWED_RELATED {
                    format!("\n{} open tasks look related, more than the {MAX_REVIEWED_RELATED} one call can review: fold this into one of them.", related.tasks.len())
                } else if more > 0 {
                    format!("\n…and {more} more. Review these, then call again with reviewed_related listing every item_id you have read so far; the next refusal names the following ones.")
                } else {
                    String::new()
                };
                return Err(WorkbenchError::new(
                    "related_tasks_exist",
                    format!(
                        "Not filed: this repository already has {} open task{} that may be the same work. Read {} with waylode_get_task first.\n{}{}\nIf this belongs in one of them, fold it in instead: call waylode_add_task with that task's item_id as task_id and overwrite: true, carrying its existing content plus yours. If it is genuinely separate, call again with reviewed_related listing every item_id above.",
                        unreviewed.len(),
                        if unreviewed.len() == 1 { "" } else { "s" },
                        if unreviewed.len() == 1 { "it" } else { "them" },
                        listed.join("\n"),
                        overflow,
                    ),
                ));
            }
            related_seen = Some(json!({
                "related_open_tasks": related.tasks.len(),
                "open_tasks_compared": related.compared,
                "scan_complete": related.complete,
            }));
        }
    }
    between();
    let registered = register(store, &local, &fresh_id("repo"), &fresh_id("intake"))?;
    let repository = &registered["repository"];
    let placed = place_scanned(
        store,
        repository,
        task,
        replace,
        now_millis(),
        scan_sequence,
        expected_revision,
    )?;
    match placed.outcome {
        Outcome::AlreadyPresent => Err(WorkbenchError::new(
            "already_exists",
            already_on_board_message(&task.key, &placed.item_id, placed.item.as_ref()),
        )),
        Outcome::DeletedOnBoard => Err(WorkbenchError::new(
            "deleted_on_board",
            format!(
                "Task {:?} was deleted on the board and stays deleted; choose another task_id.",
                task.key
            ),
        )),
        outcome => {
            let item = placed.item.unwrap_or(Value::Null);
            Ok(json!({
                "ok": true,
                "outcome": outcome,
                "task_id": task.key,
                "item_id": placed.item_id,
                "revision": item["revision"],
                "title": item["title"],
                "status": item["status"],
                "priority": item["priority"],
                "repository": repository_summary(repository),
                "folded_into_description": {
                    "planned_files": task.planned_files.len(),
                    "repositories": task.repositories.iter().filter(|r| !r.eq_ignore_ascii_case(&local.name)).count(),
                },
                "sequence": placed.sequence,
                // The board id of the parent this task was filed under; null
                // for a task filed without one.
                "parent_item_id": parent_item,
                // What the related-task check saw. Null when it did not run:
                // an overwrite, or the repository's first task.
                "related_check": related_seen,
            }))
        }
    }
}

/// One brief's fate in an import.
#[derive(Debug, Clone, Serialize)]
pub(crate) struct ImportEntry {
    pub file: String,
    pub task_id: Option<String>,
    pub item_id: Option<String>,
    pub title: Option<String>,
    /// An [`Outcome`], or `invalid` (the brief did not parse) or `failed`
    /// (the store refused it).
    pub outcome: String,
    pub reason: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub(crate) struct ImportReport {
    /// True only when every candidate file was read and placed: nothing
    /// invalid, nothing failed, nothing left unread past the scan cap.
    pub ok: bool,
    pub repository: Value,
    pub tasks_dir: String,
    pub directory_exists: bool,
    pub found: usize,
    pub read: usize,
    pub truncated: bool,
    pub created: usize,
    pub updated: usize,
    pub unchanged: usize,
    pub already_present: usize,
    pub deleted_on_board: usize,
    pub invalid: usize,
    pub failed: usize,
    pub entries: Vec<ImportEntry>,
}

/// Import a repository's briefs onto the board.
pub(crate) fn import_briefs(
    store: &Store,
    repo_path: &str,
    tasks_dir: Option<&str>,
    replace: bool,
) -> Result<ImportReport, WorkbenchError> {
    let local = resolve_for_agent(repo_path)?;
    let scan = file_tasks::scan_briefs(&local.path, tasks_dir)
        .map_err(|message| WorkbenchError::new("invalid_input", message))?;
    let mut entries = Vec::new();
    let mut valid = Vec::new();
    for file in scan.files {
        match (file.brief, file.key, file.error) {
            (Some(brief), Some(key), None) => valid.push((file.file, key, brief)),
            (_, key, error) => entries.push(ImportEntry {
                file: file.file,
                task_id: key,
                item_id: None,
                title: None,
                outcome: "invalid".into(),
                reason: Some(error.unwrap_or_else(|| "no brief was read".into())),
            }),
        }
    }
    // Urgent first, so each column keeps the briefs' priority order.
    valid.sort_by(|a, b| {
        a.2.priority
            .unwrap_or(2)
            .cmp(&b.2.priority.unwrap_or(2))
            .then_with(|| a.0.cmp(&b.0))
    });
    let mut repository = Value::Null;
    if !valid.is_empty() {
        repository =
            register(store, &local, &fresh_id("repo"), &fresh_id("intake"))?["repository"].clone();
    }
    let base = now_millis();
    for (index, (file, key, brief)) in valid.into_iter().enumerate() {
        let title = brief.title.clone();
        let task = ExternalTask::from_brief(key.clone(), brief);
        let entry = match place(store, &repository, &task, replace, base + index as i64) {
            Ok(placed) => ImportEntry {
                file,
                task_id: Some(key),
                item_id: Some(placed.item_id),
                title: Some(title),
                outcome: serde_json::to_value(placed.outcome)
                    .ok()
                    .and_then(|v| v.as_str().map(str::to_string))
                    .unwrap_or_default(),
                reason: None,
            },
            Err(error) => ImportEntry {
                file,
                task_id: Some(key),
                item_id: None,
                title: Some(title),
                outcome: if error.code == "invalid_input" {
                    "invalid"
                } else {
                    "failed"
                }
                .into(),
                reason: Some(format!("{}: {}", error.code, error.message)),
            },
        };
        entries.push(entry);
    }
    entries.sort_by(|a, b| a.file.cmp(&b.file));
    let count = |name: &str| entries.iter().filter(|e| e.outcome == name).count();
    let (invalid, failed) = (count("invalid"), count("failed"));
    Ok(ImportReport {
        ok: invalid == 0 && failed == 0 && !scan.truncated,
        repository: if repository.is_null() {
            Value::Null
        } else {
            repository_summary(&repository)
        },
        tasks_dir: scan.tasks_dir,
        directory_exists: scan.directory_exists,
        found: scan.found,
        read: scan.read,
        truncated: scan.truncated,
        created: count("created"),
        updated: count("updated"),
        unchanged: count("unchanged"),
        already_present: count("already_present"),
        deleted_on_board: count("deleted_on_board"),
        invalid,
        failed,
        entries,
    })
}

/// What an agent narrows a task listing to, beside status and side.
#[derive(Debug, Default, Clone, Copy)]
pub(crate) struct TaskFilter<'a> {
    /// Words the store's full-text index must find in the title or description, each as a prefix.
    pub query: Option<&'a str>,
    /// One exact label.
    pub label: Option<&'a str>,
}

/// Board tasks for a repository, for an agent. Never registers anything.
///
/// `items.list` without `archived` reads both sides (workbench schema 11), so
/// this always names one: the board (`archived` false, in board order) or the
/// archive (`archived` true, most recently completed first, as the board's
/// Archive dock shows it).
pub(crate) fn list_tasks(
    store: &Store,
    repo_path: &str,
    status: Option<&str>,
    archived: bool,
    limit: u64,
    cursor: Option<&str>,
    filter: TaskFilter<'_>,
) -> Result<Value, WorkbenchError> {
    let local = resolve_for_agent(repo_path)?;
    let Some(repository) = find(store, &local.identity)? else {
        return Ok(json!({
            "ok": true, "repository": null, "returned": 0, "total": 0, "has_more": false,
            "next_cursor": null, "tasks": [],
            "note": "This repository is not on the Waylode board yet: no task has been filed under it. That is not the same as a repository whose tasks are all done.",
        }));
    };
    let mut input = json!({
        "repository_id": repository["id"], "archived": archived, "limit": limit.clamp(1, 200),
    });
    if archived {
        input["order"] = json!("completed");
    }
    if let Some(status) = status {
        input["status"] = json!(file_tasks::normalize_status(status)
            .map_err(|m| WorkbenchError::new("invalid_input", m))?);
    }
    if let Some(cursor) = cursor {
        input["cursor"] = json!(cursor);
    }
    // A blank query would list everything, and a blank label is refused by the
    // store; both read as "not given".
    if let Some(text) = filter.query.map(str::trim).filter(|text| !text.is_empty()) {
        input["query"] = json!(text);
    }
    if let Some(label) = filter.label.filter(|label| !label.trim().is_empty()) {
        input["label"] = json!(label);
    }
    let page = query(store, "items.list", &input.to_string())?;
    let items = page["items"]
        .as_array()
        .ok_or_else(|| WorkbenchError::new("protocol_error", "Invalid task page."))?;
    let tasks: Vec<Value> = items
        .iter()
        .map(|item| {
            json!({
                "item_id": item["id"], "title": item["title"], "status": item["status"],
                "priority": item["priority"], "severity": item["severity"], "kind": item["kind"],
                "owner": item["owner"], "labels": item["labels"], "due_at": item["due_at"],
                "revision": item["revision"], "updated_at": item["updated_at"],
                "archived": item["archived"], "completed_at": item["completed_at"],
            })
        })
        .collect();
    Ok(json!({
        "ok": true,
        "repository": repository_summary(&repository),
        "returned": tasks.len(),
        "total": page["total"],
        "has_more": page["has_more"],
        "next_cursor": page["next_cursor"],
        "tasks": tasks,
    }))
}

/// One board task with its canonical agent brief, by task key or item id.
pub(crate) fn get_task(
    store: &Store,
    repo_path: &str,
    task: &str,
) -> Result<Value, WorkbenchError> {
    let repository = board_repository(store, repo_path)?;
    let repository_id = repository["id"].as_str().unwrap_or_default();
    let (id, item) = find_live_task(store, repository_id, task)?;
    let brief = query(
        store,
        "items.brief.get",
        &json!({"id": id, "expected_revision": item["revision"]}).to_string(),
    )?;
    Ok(json!({
        "ok": true,
        "item_id": id,
        "repository": repository_summary(&repository),
        "task": item,
        "brief": brief["item"]["markdown"],
    }))
}

/// The managed runs of this repository, or of one of its tasks, newest first and a
/// page at a time. The store does the filtering, so runs of other repositories never
/// take a place on the page. A deleted task keeps its runs. A repository or a task the
/// board does not have has none.
pub(crate) fn list_runs(
    store: &Store,
    repo_path: &str,
    task: Option<&str>,
    limit: u64,
    cursor: Option<&str>,
) -> Result<Value, WorkbenchError> {
    let none = || json!({"items": [], "total": 0, "has_more": false, "next_cursor": null});
    let local = resolve_for_agent(repo_path)?;
    let Some(repository) = find(store, &local.identity)? else {
        return Ok(none());
    };
    let repository_id = repository["id"].as_str().unwrap_or_default();
    let mut input = json!({"limit": limit.clamp(1, 200), "newest": true});
    if let Some(task) = task {
        let mut known = None;
        for id in task_candidates(repository_id, task) {
            if last_revision(store, &id)?.is_some_and(|body| links(&body, repository_id)) {
                known = Some(id);
                break;
            }
        }
        let Some(id) = known else {
            return Ok(none());
        };
        input["task_id"] = json!(id);
    } else {
        input["repository_id"] = json!(repository_id);
    }
    if let Some(cursor) = cursor {
        input["cursor"] = json!(cursor);
    }
    query(store, "runs.list", &input.to_string())
}

/// A board task linked to `repository_id`, by the key it was filed with or by
/// its board id (the id a launched agent finds in its brief).
fn find_task(
    store: &Store,
    repository_id: &str,
    task: &str,
) -> Result<(String, Value), WorkbenchError> {
    let task = task.trim();
    for id in task_candidates(repository_id, task) {
        let Some(item) = get_item(store, &id)? else {
            continue;
        };
        if links(&item, repository_id) {
            return Ok((id, item));
        }
    }
    Err(WorkbenchError::new(
        "not_found",
        format!("No task {task:?} on the board for this repository. Pass the task_id you added it with, or an item_id from waylode_list_tasks."),
    ))
}

/// The item ids `task` can name: the id derived from a filed task key, and
/// the text itself as a board item id. Either may be absent.
fn task_candidates(repository_id: &str, task: &str) -> Vec<String> {
    let mut candidates = Vec::new();
    if file_tasks::validate_task_key(task).is_ok() {
        candidates.push(item_id(repository_id, task));
    }
    if !task.is_empty()
        && task.len() <= 128
        && task
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
    {
        candidates.push(task.to_string());
    }
    candidates
}

/// Every field `items.put` replaces, sent back exactly as read under the
/// revision it was read at, so a write changes only what its caller sets on
/// top and a person's edit in between is a conflict rather than overwritten.
/// Longest caller-supplied request id: the store takes 128, and the record write
/// of a delete derives its own from it with a suffix.
const MAX_REQUEST_ID: usize = 120;

/// A caller's own idempotency key for a write, checked at the boundary so a
/// malformed one is refused before anything is written. The store keys its
/// receipts by it: the same key with the same payload replays the first
/// answer instead of writing twice.
fn check_request_id(supplied: Option<&str>) -> Result<Option<&str>, WorkbenchError> {
    let Some(id) = supplied else { return Ok(None) };
    if id.is_empty()
        || id.len() > MAX_REQUEST_ID
        || !id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
    {
        return Err(WorkbenchError::new(
            "invalid_input",
            format!("request_id must be 1 to {MAX_REQUEST_ID} letters, digits, '-' or '_'."),
        ));
    }
    Ok(Some(id))
}

fn resend(item: &Value, id: &str, revision: i64, request: &str) -> Map<String, Value> {
    let mut input = Map::new();
    for key in [
        "title",
        "description",
        "kind",
        "status",
        "priority",
        "severity",
        "owner",
        "due_at",
        "labels",
        "acceptance_criteria",
        "logs",
        "repository_ids",
        "primary_repository_id",
        "position",
    ] {
        if !item[key].is_null() {
            input.insert(key.into(), item[key].clone());
        }
    }
    input.insert(
        "home_workspace_id".into(),
        item["home_workspace_id"].clone(),
    );
    input.insert("id".into(), json!(id));
    input.insert("request_id".into(), json!(fresh_id(request)));
    input.insert("expected_revision".into(), json!(revision));
    input
}

/// Starts the labels Waylode puts on the cards of a wave it runs
/// (`WAVE_LABEL_PREFIX` in `src/lib/workbench/waveStore.ts`).
const WAVE_LABEL_PREFIX: &str = "wave:";
/// Starts the log line in which Waylode keeps a wave's record on those cards
/// (`WAVE_MARK` in `src/lib/workbench/waveStore.ts`).
const WAVE_RECORD_MARK: &str = "[gitpulse-wave]";

/// Ends a line for some reader of the text. The page splits at `\n` alone; this
/// is wider, so that no reader sees a line here that was not looked at.
fn ends_line(c: char) -> bool {
    matches!(
        c,
        '\n' | '\r' | '\u{b}' | '\u{c}' | '\u{85}' | '\u{2028}' | '\u{2029}'
    )
}

/// Shows nothing at the start of a line or a label. Wider than
/// `char::is_whitespace`: JavaScript's `trim` also drops a byte order mark.
fn shows_nothing(c: char) -> bool {
    c.is_whitespace()
        || c.is_control()
        || matches!(
            c,
            '\u{ad}' | '\u{200b}'..='\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2060}'..='\u{206f}' | '\u{feff}'
        )
}

/// Whether `label` is one that only Waylode sets, for a wave.
fn is_wave_label(label: &str) -> bool {
    label
        .trim_start_matches(shows_nothing)
        .get(..WAVE_LABEL_PREFIX.len())
        .is_some_and(|start| start.eq_ignore_ascii_case(WAVE_LABEL_PREFIX))
}

/// Whether `line` is one that only Waylode writes, for a wave.
fn is_wave_record(line: &str) -> bool {
    line.trim_start_matches(shows_nothing)
        .starts_with(WAVE_RECORD_MARK)
}

/// Whether `text` has a line that only Waylode writes, for a wave.
fn has_wave_record(text: &str) -> bool {
    text.split(ends_line).any(is_wave_record)
}

/// What Waylode keeps on a card for a wave: its label, and its line in the logs.
#[derive(Debug, Default)]
struct WaveMarks {
    labels: Vec<String>,
    lines: Vec<String>,
}

impl WaveMarks {
    fn of(card: &Value) -> Self {
        Self {
            labels: labels_of(card)
                .into_iter()
                .filter(|label| is_wave_label(label))
                .collect(),
            lines: logs_of(card)
                .split('\n')
                .filter(|line| is_wave_record(line))
                .map(str::to_owned)
                .collect(),
        }
    }

    /// `text` without these very lines, and as it is when it has none of them.
    fn without_lines(&self, text: &str) -> String {
        if !text
            .split('\n')
            .any(|line| self.lines.iter().any(|own| own == line))
        {
            return text.to_owned();
        }
        let kept: Vec<&str> = text
            .split('\n')
            .filter(|line| !self.lines.iter().any(|own| own == line))
            .collect();
        kept.join("\n").trim_end_matches('\n').to_owned()
    }
}

fn labels_of(item: &Value) -> Vec<String> {
    item["labels"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|label| label.as_str().map(str::to_owned))
        .collect()
}

fn logs_of(item: &Value) -> &str {
    item["logs"].as_str().unwrap_or_default()
}

/// Replacing a card's content leaves what Waylode keeps on it for a wave, as it
/// is on the card now, whatever of it was sent.
fn keep_wave_marks(fields: &mut Map<String, Value>, card: &Value) -> Result<(), WorkbenchError> {
    let own = WaveMarks::of(card);
    let refused = |message: String| WorkbenchError::new("invalid_input", message);
    let plain = |labels: Vec<String>| -> Vec<String> {
        labels
            .into_iter()
            .filter(|label| !is_wave_label(label))
            .collect()
    };
    let sent = Value::Object(fields.clone());
    // `item_fields` judged the text against the card as it was a read earlier.
    if logs_of(&sent) != logs_of(card) {
        check_no_wave_record("raw logs", &own.without_lines(logs_of(&sent))).map_err(refused)?;
    }
    if fields.contains_key("labels") || !own.labels.is_empty() {
        let mut labels = plain(labels_of(&sent));
        if labels == plain(labels_of(card)) {
            labels = labels_of(card);
        } else {
            labels.extend(own.labels.iter().cloned());
            if labels.len() > file_tasks::MAX_TASK_LABELS {
                return Err(refused(format!(
                    "labels has {} items with the label of the wave this task is in; at most {}",
                    labels.len(),
                    file_tasks::MAX_TASK_LABELS
                )));
            }
        }
        fields.insert("labels".into(), json!(labels));
    }
    if !own.lines.is_empty() {
        let logs = own.without_lines(logs_of(&sent));
        let logs = if logs == own.without_lines(logs_of(card)) {
            logs_of(card).to_owned()
        } else {
            let mut lines: Vec<&str> = if logs.is_empty() {
                Vec::new()
            } else {
                logs.split('\n').collect()
            };
            lines.extend(own.lines.iter().map(String::as_str));
            let logs = lines.join("\n");
            if logs.len() > file_tasks::MAX_TASK_LOGS {
                return Err(refused(format!(
                    "raw logs exceed {} bytes with the record of the wave this task is in",
                    file_tasks::MAX_TASK_LOGS
                )));
            }
            logs
        };
        fields.insert("logs".into(), json!(logs));
    }
    Ok(())
}

/// Refuses text for a card's logs that holds a line only Waylode writes.
/// `what` names the text for the caller.
fn check_no_wave_record(what: &str, text: &str) -> Result<(), String> {
    if has_wave_record(text) {
        return Err(format!(
            "{what} must not have a line that starts with {WAVE_RECORD_MARK:?}: Waylode keeps its own record of a wave there; leave that line out"
        ));
    }
    Ok(())
}

/// `logs` with `block` appended as its own paragraph, or `None` when the
/// result would not fit in a task's logs. A line in `block` that looks like a
/// wave's record is quoted: a block is what somebody said, never that record.
fn append_log(logs: &str, block: &str) -> Option<String> {
    let quoted = has_wave_record(block).then(|| {
        block
            .split_inclusive(ends_line)
            .map(|line| {
                if is_wave_record(line) {
                    format!("> {line}")
                } else {
                    line.to_owned()
                }
            })
            .collect::<String>()
    });
    let block = quoted.as_deref().unwrap_or(block);
    let joined = if logs.trim().is_empty() {
        block.to_owned()
    } else {
        format!("{}\n\n{block}", logs.trim_end())
    };
    (joined.len() <= file_tasks::MAX_TASK_LOGS).then_some(joined)
}

/// The last block `marker` opens in `logs`: the last line that starts with
/// `marker` and ends with ` ---`, and everything after it as the body. A note a
/// person added after the block becomes part of that body, so the block no
/// longer reads as this tool's own last write. A body that itself quotes the
/// marker on a line of its own is not recognised and would be written again on
/// a retry: a duplicate, never a write reported that did not happen.
pub(crate) fn last_block<'a>(logs: &'a str, marker: &str) -> Option<(&'a str, &'a str)> {
    let logs = logs.trim_end();
    let start = logs.rfind(marker)?;
    if start > 0 && !logs[..start].ends_with('\n') {
        return None;
    }
    let (header, body) = logs[start..].split_once('\n')?;
    header.ends_with(" ---").then_some((header, body))
}

/// Whether `logs` already ends with the block `marker` opens and `body` fills —
/// exactly that body, as the last block. This is how a retry recognises its own
/// earlier write. Text that merely ends the logs is not that block: matching it
/// reported a summary or reason as recorded when it never was.
fn ends_with_block(logs: &str, marker: &str, body: &str) -> bool {
    last_block(logs, marker).is_some_and(|(_, last)| last == body.trim())
}

/// Statuses an agent may move its own task to. `done` is where a finished
/// task goes (it stays on the board; archiving is a separate flag a person
/// sets); `review` hands it to a person; `in_progress` says work has started.
pub(crate) const AGENT_STATUSES: [&str; 3] = ["in_progress", "review", "done"];
/// Bound on the completion summary appended to the task's logs.
pub(crate) const MAX_SUMMARY_CHARS: usize = 4000;

/// Opens the log block that records an agent's `done` held in review. The
/// host's verification driver finds the held claims by it.
pub(crate) const HELD_MARKER: &str = "--- Agent asked for done; held in review (";

/// The block a completion summary is recorded as in the task's logs.
fn summary_block(status: &str, summary: &str, at_ms: i64) -> String {
    let at = crate::ledger::ids::iso8601_utc(u64::try_from(at_ms).unwrap_or_default());
    format!(
        "--- Agent moved this task to {status} ({at}) ---\n{}",
        summary.trim()
    )
}

/// Move a board task to `status` on an agent's behalf, optionally recording
/// what the agent says it did.
///
/// Only the status changes. `items.put` replaces a whole item, so every other
/// stored field is sent back exactly as read, under the revision it was read
/// at — a person's edit that lands in between is a conflict that is retried
/// against the new revision, never overwritten. `expected_revision`, when the
/// agent passes one, is held to: a task that changed since the agent read it
/// is refused rather than moved, so the agent re-reads it first.
///
/// A task already in `done` is never moved back out by an agent: the person
/// closed it. The same move twice is `unchanged`, so a retried call cannot
/// append its summary twice.
pub(crate) fn complete_task(
    store: &Store,
    repo_path: &str,
    task: &str,
    status: &str,
    expected_revision: Option<i64>,
    summary: Option<&str>,
    request_id: Option<&str>,
) -> Result<Value, WorkbenchError> {
    let request_id = check_request_id(request_id)?;
    if !AGENT_STATUSES.contains(&status) {
        return Err(WorkbenchError::new(
            "invalid_input",
            format!("An agent can move its task to one of {AGENT_STATUSES:?}, not {status:?}."),
        ));
    }
    let summary = summary.map(str::trim).filter(|s| !s.is_empty());
    if summary.is_some_and(|s| s.chars().count() > MAX_SUMMARY_CHARS) {
        return Err(WorkbenchError::new(
            "invalid_input",
            format!("The summary exceeds {MAX_SUMMARY_CHARS} characters."),
        ));
    }
    check_no_wave_record("The summary", summary.unwrap_or_default())
        .map_err(|message| WorkbenchError::new("invalid_input", message))?;
    let repository = board_repository(store, repo_path)?;
    let repository_id = repository["id"].as_str().unwrap_or_default().to_owned();
    let repository_identity = repository["identity_key"]
        .as_str()
        .unwrap_or_default()
        .to_owned();
    for _ in 0..2 {
        let (id, item) = find_live_task(store, &repository_id, task)?;
        let revision = item["revision"].as_i64().unwrap_or_default();
        let previous = item["status"].as_str().unwrap_or_default().to_owned();
        let logs = item["logs"].as_str().unwrap_or_default();
        // An agent's `done` is a claim: it lands as `done` only where Manvi's
        // verification passed for the work as it stands. A task already done
        // is never judged again (a retry is `unchanged`).
        let gate = (status == "done" && previous != "done").then(|| {
            verification_gate::check(
                verification_gate::Memo::shared(),
                store,
                &id,
                &repository_identity,
                verification_gate::current_head(repo_path).ok().as_deref(),
            )
        });
        let held = match &gate {
            Some(verification_gate::Gate::Held(reason)) => Some(reason.clone()),
            _ => None,
        };
        let requested = status;
        let status = if held.is_some() { "review" } else { status };
        let block = summary.map(|s| summary_block(status, s, now_millis()));
        // The marker carries a timestamp, so compare the summary text itself:
        // the same summary as the last block, under the same status, is a retry.
        let recorded = summary.is_some_and(|s| {
            ends_with_block(logs, &format!("--- Agent moved this task to {status} ("), s)
        });
        let response = |outcome: &str, item: &Value, sequence: Option<u64>| {
            json!({
                "ok": true,
                "outcome": outcome,
                "item_id": id,
                "title": item["title"],
                "previous_status": previous,
                "status": item["status"],
                "revision": item["revision"],
                "requested_status": requested,
                "held_for_review": held.is_some(),
                "verification": held.as_deref().or(match &gate {
                    Some(verification_gate::Gate::Passed(verdict)) => Some(verdict.as_str()),
                    _ => None,
                }),
                "summary_recorded": summary.is_some() && (outcome == "updated" || recorded),
                "repository": repository_summary(&repository),
                "sequence": sequence,
            })
        };
        // Before the revision check: the identical call retried after its
        // response was lost carries the revision it read, which its own first
        // success has since moved. A retry whose state already matches is
        // `unchanged`, not a conflict.
        if previous == status && (summary.is_none() || recorded) {
            return Ok(response("unchanged", &item, None));
        }
        if expected_revision.is_some_and(|expected| expected != revision) {
            return Err(WorkbenchError::new(
                "revision_conflict",
                format!("The task is at revision {revision}, not {}; someone changed it. Re-read it with waylode_get_task before moving it.", expected_revision.unwrap_or_default()),
            ));
        }
        if previous == "done" && status != "done" {
            return Err(WorkbenchError::new(
                "already_done",
                "This task is already done; an agent does not reopen a task a person closed. Ask them to move it back first.",
            ));
        }
        let mut input = resend(&item, &id, revision, "complete");
        if let Some(request_id) = request_id {
            input.insert("request_id".into(), json!(request_id));
        }
        input.insert("status".into(), json!(status));
        // The verdict goes into the task's history ahead of the agent's own
        // summary, so the summary stays the last block and a retry still
        // recognises it.
        let verdict_block = gate.as_ref().map(|gate| match gate {
            verification_gate::Gate::Passed(verdict) => {
                format!(
                    "--- Verification passed ({}) ---\n{verdict}",
                    timestamp(now_millis())
                )
            }
            verification_gate::Gate::Held(reason) => format!(
                "{HELD_MARKER}{}) ---\n{reason}{}",
                timestamp(now_millis()),
                verification_driver::target_line(repo_path)
            ),
        });
        if verdict_block.is_some() || block.is_some() {
            let mut joined = logs.to_owned();
            for part in verdict_block.iter().chain(block.iter()) {
                joined = append_log(&joined, part).ok_or_else(|| {
                    WorkbenchError::new(
                        "invalid_input",
                        "The task's logs are full; move it without a summary, or shorten the summary.",
                    )
                })?;
            }
            input.insert("logs".into(), json!(joined));
        }
        match query(store, "items.put", &Value::Object(input).to_string()) {
            Ok(saved) => {
                return Ok(response(
                    "updated",
                    &saved["item"],
                    saved["sequence"].as_u64(),
                ));
            }
            // A person saved it between our read and our write. Their
            // content wins; move it again from what they saved.
            Err(error) if error.code == "revision_conflict" && expected_revision.is_none() => {
                continue
            }
            Err(error) => return Err(error),
        }
    }
    Err(WorkbenchError::new(
        "revision_conflict",
        "The task kept changing while it was being moved. Re-read it and try again.",
    ))
}

/// Append `block` to a task's logs and, when `status` is given, move it, on
/// behalf of the host's verification driver. Held to `expected_revision`: a
/// task a person changed since the driver last read it is refused with
/// `revision_conflict` and left exactly as they left it.
pub(crate) fn annotate_task(
    store: &Store,
    id: &str,
    expected_revision: i64,
    status: Option<&str>,
    block: &str,
) -> Result<Value, WorkbenchError> {
    let item = get_item(store, id)?
        .ok_or_else(|| WorkbenchError::new("not_found", "The task no longer exists."))?;
    let revision = item["revision"].as_i64().unwrap_or_default();
    if revision != expected_revision {
        return Err(WorkbenchError::new(
            "revision_conflict",
            format!("The task is at revision {revision}, not {expected_revision}."),
        ));
    }
    let mut input = resend(&item, id, revision, "verify");
    if let Some(status) = status {
        input.insert("status".into(), json!(status));
    }
    let logs = append_log(item["logs"].as_str().unwrap_or_default(), block)
        .ok_or_else(|| WorkbenchError::new("invalid_input", "The task's logs are full."))?;
    input.insert("logs".into(), json!(logs));
    Ok(query(store, "items.put", &Value::Object(input).to_string())?["item"].clone())
}

/// Bound on the reason an agent gives for deleting or merging a task.
pub(crate) const MAX_REASON_CHARS: usize = 1000;
/// Opens the log block a deletion reason is recorded in. Present tense on
/// purpose: the block is written before the delete, and if the delete is then
/// refused the task is still there carrying it.
const DELETION_MARKER: &str = "--- Agent is deleting this task (";
/// Opens the log block a merged task carries as it is deleted. The target's
/// item id follows, so a deleted task can say where its work went.
const MERGE_MARKER: &str = "--- Agent merged this task into ";

pub(crate) fn timestamp(at_ms: i64) -> String {
    crate::ledger::ids::iso8601_utc(u64::try_from(at_ms).unwrap_or_default())
}

fn deletion_block(reason: &str, at_ms: i64) -> String {
    format!("{DELETION_MARKER}{}) ---\n{reason}", timestamp(at_ms))
}

/// A reason as both destructive tools require it: present, and bounded.
fn check_reason<'a>(reason: &'a str, doing: &str) -> Result<&'a str, WorkbenchError> {
    let reason = reason.trim();
    if reason.is_empty() {
        return Err(WorkbenchError::new(
            "invalid_input",
            format!("A reason is required: say why {doing}. It is kept in the task's history."),
        ));
    }
    if reason.chars().count() > MAX_REASON_CHARS {
        return Err(WorkbenchError::new(
            "invalid_input",
            format!("The reason exceeds {MAX_REASON_CHARS} characters."),
        ));
    }
    check_no_wave_record("The reason", reason)
        .map_err(|message| WorkbenchError::new("invalid_input", message))?;
    Ok(reason)
}

/// The board record of the repository an agent names, which has to exist
/// already for any write but an add.
fn board_repository(store: &Store, repo_path: &str) -> Result<Value, WorkbenchError> {
    let local = resolve_for_agent(repo_path)?;
    find(store, &local.identity)?.ok_or_else(|| {
        WorkbenchError::new(
            "not_found",
            "This repository is not on the Waylode board yet; no task has been filed under it.",
        )
    })
}

/// The last recorded revision of an item, deleted or not; `None` when the
/// store has never had it. `items.get` hides deleted items, `items.history`
/// does not.
fn last_revision(store: &Store, id: &str) -> Result<Option<Value>, WorkbenchError> {
    // Newest first, one row: no walk from revision 0 through every body.
    let input = json!({"id": id, "limit": 1, "newest_first": true});
    let page = match query(store, "items.history", &input.to_string()) {
        Ok(page) => page,
        Err(error) if error.code == "not_found" => return Ok(None),
        Err(error) => return Err(error),
    };
    let revisions = page["items"]
        .as_array()
        .ok_or_else(|| WorkbenchError::new("protocol_error", "Invalid task history page."))?;
    Ok(revisions.first().cloned())
}

/// A deleted board task that was linked to `repository_id`, as last recorded.
fn deleted_task(
    store: &Store,
    repository_id: &str,
    task: &str,
) -> Result<Option<(String, Value)>, WorkbenchError> {
    for id in task_candidates(repository_id, task.trim()) {
        if let Some(body) = last_revision(store, &id)? {
            if body["deleted"] == true && links(&body, repository_id) {
                return Ok(Some((id, body)));
            }
        }
    }
    Ok(None)
}

/// Where a deleted task's work went, as its last log block says.
#[derive(Debug, PartialEq, Eq)]
enum Gone {
    Merged { into: String, reason: String },
    Deleted { reason: Option<String> },
}

fn why_gone(body: &Value) -> Gone {
    let logs = body["logs"].as_str().unwrap_or_default();
    if let Some((header, reason)) = last_block(logs, MERGE_MARKER) {
        if let Some(into) = header[MERGE_MARKER.len()..].split_whitespace().next() {
            return Gone::Merged {
                into: into.to_owned(),
                reason: reason.to_owned(),
            };
        }
    }
    Gone::Deleted {
        reason: last_block(logs, DELETION_MARKER).map(|(_, reason)| reason.to_owned()),
    }
}

/// A live task by key or item id; a deleted one is named as deleted, with
/// where its work went, rather than reported as never having existed. An
/// agent launched on a task that was merged or deleted under it is told so.
pub(crate) fn find_live_task(
    store: &Store,
    repository_id: &str,
    task: &str,
) -> Result<(String, Value), WorkbenchError> {
    match find_task(store, repository_id, task) {
        Err(error) if error.code == "not_found" => {
            let Some((id, body)) = deleted_task(store, repository_id, task)? else {
                return Err(error);
            };
            let title = body["title"].as_str().unwrap_or_default();
            Err(match why_gone(&body) {
                Gone::Merged { into, reason } => WorkbenchError::new(
                    "task_merged",
                    format!("Task {id} ({title:?}) was merged into {into}: {reason}\nIts work continues there; read it with waylode_get_task and task_id {into}."),
                ),
                Gone::Deleted { reason } => WorkbenchError::new(
                    "task_deleted",
                    match reason {
                        Some(reason) => format!("Task {id} ({title:?}) was deleted: {reason}\nIt cannot be read or completed; ask the person whether the work is still wanted."),
                        None => format!("Task {id} ({title:?}) was deleted on the board, with no reason recorded. It cannot be read or completed; ask the person whether the work is still wanted."),
                    },
                ),
            })
        }
        found => found,
    }
}

/// How many repositories other than `repository_id` a task is linked to.
fn other_repositories(item: &Value, repository_id: &str) -> usize {
    item["repository_ids"].as_array().map_or(0, |ids| {
        ids.iter()
            .filter(|v| v.as_str() != Some(repository_id))
            .count()
    })
}

/// Refuse a destructive write on a task other repositories see too: deleting
/// it here would delete it there.
fn refuse_shared(item: &Value, repository_id: &str) -> Result<(), WorkbenchError> {
    let others = other_repositories(item, repository_id);
    if others == 0 {
        return Ok(());
    }
    Err(WorkbenchError::new(
        "shared_task",
        format!("Task {} is linked to {others} other repositor{} as well, and deleting it here would delete it there too. Ask the person to do this on the board.", item["id"].as_str().unwrap_or_default(), if others == 1 { "y" } else { "ies" }),
    ))
}

/// Run states in which an agent may still be working on its task: prepared
/// and not yet expired, starting, running, or unresolved (its outcome is
/// uncertain, so its process may be alive).
const LIVE_RUN_STATES: [&str; 4] = ["prepared", "starting", "running", "unresolved"];

/// The live agent attempts on a task. `complete` is false when there were more
/// than one page could show, which counts as in use: unread is not idle.
pub(crate) struct LiveRuns {
    pub runs: Vec<Value>,
    pub complete: bool,
}

fn live_runs(store: &Store, task_id: &str) -> Result<LiveRuns, WorkbenchError> {
    let now = now_millis() / 1000;
    let mut runs = Vec::new();
    let mut complete = true;
    for state in LIVE_RUN_STATES {
        let input = json!({"task_id": task_id, "state": state, "limit": 200});
        let page = query(store, "runs.list", &input.to_string())?;
        let items = page["items"]
            .as_array()
            .ok_or_else(|| WorkbenchError::new("protocol_error", "Invalid run page."))?;
        runs.extend(
            items
                .iter()
                .filter(|run| state != "prepared" || run["expires_at"].as_i64().unwrap_or(i64::MAX) > now)
                .map(|run| json!({"run_id": run["id"], "state": run["state"], "provider": run["provider"]})),
        );
        complete &= page["has_more"] != true;
    }
    Ok(LiveRuns { runs, complete })
}

/// Refuse to delete a task an agent may still be working on, unless the
/// caller said it knows: the running agent is itself, or the person asked.
fn refuse_in_use(
    store: &Store,
    id: &str,
    item: &Value,
    even_if_running: bool,
) -> Result<(), WorkbenchError> {
    if even_if_running {
        return Ok(());
    }
    let live = live_runs(store, id)?;
    if live.runs.is_empty() && live.complete {
        return Ok(());
    }
    let listed: Vec<String> = live
        .runs
        .iter()
        .take(10)
        .map(|run| {
            format!(
                "{} ({}, {})",
                run["run_id"].as_str().unwrap_or_default(),
                run["state"].as_str().unwrap_or_default(),
                run["provider"].as_str().unwrap_or_default()
            )
        })
        .collect();
    Err(WorkbenchError::new(
        "task_in_use",
        format!(
            "Task {id} ({:?}) has {}{} agent attempt{} that may still be working on it: {}. Removing it would pull the task out from under {}. If the running agent is you, or the person asked for this, call again with even_if_running: true.",
            item["title"].as_str().unwrap_or_default(),
            if live.complete { "" } else { "at least " },
            live.runs.len().max(1),
            if live.runs.len() == 1 { "" } else { "s" },
            if listed.is_empty() { "more than one page of attempts".to_owned() } else { listed.join(", ") },
            if live.runs.len() == 1 { "it" } else { "them" },
        ),
    ))
}

/// What a caller decided about one delete, handed to the store with it.
#[derive(Clone, Copy, Default)]
pub(super) struct DeleteOptions<'a> {
    /// The caller knows a run may still be working on the task and deletes it
    /// anyway; the store's own live-run refusal is waived for exactly this.
    pub even_if_running: bool,
    /// The caller's idempotency key, already validated by [`check_request_id`].
    pub request_id: Option<&'a str>,
}

/// What removing one task came to.
enum Removal {
    /// Deleted; the store's receipt.
    Deleted(Value),
    /// The task changed under one of the two writes, so it was not deleted.
    /// `recorded`: the block was written (and stays on the live task).
    Changed { recorded: bool },
    /// The block is on the task, but the delete failed for a reason other
    /// than a conflict. The task is still live and carries the block; running
    /// the same call again finishes it without recording the block twice.
    /// `wrote`: this call is the one that recorded the block.
    Interrupted { wrote: bool, error: WorkbenchError },
}

/// Record `block` as the task's last log block (unless `recorded` says it
/// already is) and soft delete the task at the revision that write produced,
/// through the store's own `items.delete` — the same delete as the board's.
///
/// `items.delete` takes no payload, so that is two writes, each conditional on
/// the revision before it: a task that changes in between is left live and
/// reported as [`Removal::Changed`], never deleted at a revision this call did
/// not read. That is what lets a merge promise it deletes only the revision it
/// copied.
fn record_and_delete(
    store: &Store,
    id: &str,
    item: &Value,
    block: &str,
    recorded: bool,
    request: &str,
    delete: DeleteOptions<'_>,
) -> Result<Removal, WorkbenchError> {
    let mut revision = item["revision"]
        .as_i64()
        .ok_or_else(|| WorkbenchError::new("protocol_error", "The task has no revision."))?;
    if !recorded {
        let logs = item["logs"].as_str().unwrap_or_default();
        let joined = append_log(logs, block).ok_or_else(|| {
            WorkbenchError::new(
                "invalid_input",
                format!("Task {id}'s logs are full, so the reason cannot be recorded; shorten the reason."),
            )
        })?;
        let mut input = resend(item, id, revision, request);
        if let Some(request_id) = delete.request_id {
            input.insert("request_id".into(), json!(format!("{request_id}-log")));
        }
        input.insert("logs".into(), json!(joined));
        match query(store, "items.put", &Value::Object(input).to_string()) {
            Ok(saved) => {
                revision = saved["item"]["revision"].as_i64().ok_or_else(|| {
                    WorkbenchError::new(
                        "protocol_error",
                        "The store did not report the task's revision.",
                    )
                })?;
            }
            Err(error) if error.code == "revision_conflict" => {
                return Ok(Removal::Changed { recorded: false })
            }
            Err(error) => return Err(error),
        }
    }
    let mut input = json!({
        "id": id,
        "request_id": delete.request_id.map_or_else(|| fresh_id(request), str::to_owned),
        "expected_revision": revision,
    });
    // The caller already passed (or waived) this check in the host. The store
    // repeats it inside the delete's own transaction, so a run that prepared in
    // between is still refused, and only a caller that said so skips it there.
    if delete.even_if_running {
        input["even_if_running"] = json!(true);
    }
    match query(store, "items.delete", &input.to_string()) {
        Ok(receipt) => {
            // The receipt the board's own delete holds the store to.
            if receipt["item"]["deleted"] != true
                || receipt["item"]["revision"].as_i64() != Some(revision + 1)
            {
                return Err(WorkbenchError::new(
                    "protocol_error",
                    "The store's delete receipt does not show the task deleted at the next revision.",
                ));
            }
            Ok(Removal::Deleted(receipt))
        }
        Err(error) if error.code == "revision_conflict" => Ok(Removal::Changed { recorded: true }),
        // Not a bare error: by now the block is on the task, and a caller
        // that reported only the error would hide that it changed the board.
        Err(error) => Ok(Removal::Interrupted {
            wrote: !recorded,
            error,
        }),
    }
}

/// Delete a board task on an agent's behalf, through the store's own
/// `items.delete` — the same soft delete the board's Delete performs. The row
/// and its revision history stay in the profile, the id is never reused, and
/// nothing over MCP brings it back: only the person can, from the profile.
///
/// The reason is required and is recorded first, as a block appended to the
/// task's logs; the deleted revision carries those logs, so the reason is in
/// the task's history and in the deletion event itself. When the task changes
/// between the two writes nothing is deleted, the task keeps the reason block,
/// and the call is refused (or, with no `expected_revision`, retried on top of
/// the person's edit — the block is recognised and not appended twice).
///
/// Refused: a task linked to more than this repository (deleting it here would
/// delete it from the others too), and one an agent may still be working on
/// unless `even_if_running`. A task already deleted is `unchanged`.
pub(crate) fn delete_task(
    store: &Store,
    repo_path: &str,
    task: &str,
    expected_revision: Option<i64>,
    reason: &str,
    even_if_running: bool,
    request_id: Option<&str>,
) -> Result<Value, WorkbenchError> {
    let request_id = check_request_id(request_id)?;
    let reason = check_reason(reason, "this task is being deleted")?;
    let repository = board_repository(store, repo_path)?;
    let repository_id = repository["id"].as_str().unwrap_or_default().to_owned();
    let response =
        |outcome: &str, id: &str, item: &Value, recorded: bool, sequence: Option<u64>| {
            json!({
                "ok": true,
                "outcome": outcome,
                "item_id": id,
                "title": item["title"],
                "status": item["status"],
                "deleted": true,
                "revision": item["revision"],
                "reason_recorded": recorded,
                "repository": repository_summary(&repository),
                "sequence": sequence,
            })
        };
    for _ in 0..2 {
        let (id, item) = match find_task(store, &repository_id, task) {
            Ok(found) => found,
            Err(error) if error.code == "not_found" => {
                return match deleted_task(store, &repository_id, task)? {
                    Some((id, body)) => {
                        let recorded = ends_with_block(
                            body["logs"].as_str().unwrap_or_default(),
                            DELETION_MARKER,
                            reason,
                        );
                        Ok(response("unchanged", &id, &body, recorded, None))
                    }
                    None => Err(error),
                };
            }
            Err(error) => return Err(error),
        };
        let revision = item["revision"].as_i64().unwrap_or_default();
        // A retry after a refused delete finds its own reason already there.
        let recorded = ends_with_block(
            item["logs"].as_str().unwrap_or_default(),
            DELETION_MARKER,
            reason,
        );
        // That earlier call's own block write moved the revision by one. Its
        // error says "run the same call again", so the identical retry, still
        // carrying the revision it first read, must not be refused for the
        // change it made itself.
        let finishing_own_delete =
            recorded && expected_revision.is_some_and(|expected| revision == expected + 1);
        if expected_revision.is_some_and(|expected| expected != revision) && !finishing_own_delete {
            return Err(WorkbenchError::new(
                "revision_conflict",
                format!("The task is at revision {revision}, not {}; someone changed it. Re-read it with waylode_get_task before deleting it.", expected_revision.unwrap_or_default()),
            ));
        }
        refuse_shared(&item, &repository_id)?;
        refuse_in_use(store, &id, &item, even_if_running)?;
        let block = deletion_block(reason, now_millis());
        let options = DeleteOptions {
            even_if_running,
            request_id,
        };
        match record_and_delete(store, &id, &item, &block, recorded, "delete", options)? {
            Removal::Deleted(receipt) => {
                return Ok(response(
                    "deleted",
                    &id,
                    &receipt["item"],
                    true,
                    receipt["sequence"].as_u64(),
                ));
            }
            // A person saved it between our read and our write. Their
            // content wins; delete again from what they saved.
            Removal::Changed { .. } if expected_revision.is_none() => continue,
            Removal::Changed { recorded: false } => {
                return Err(WorkbenchError::new(
                    "revision_conflict",
                    format!("The task changed after revision {revision} was read, so nothing was recorded or deleted. Re-read it with waylode_get_task and try again."),
                ));
            }
            Removal::Changed { recorded: true } => {
                return Err(WorkbenchError::new(
                    "revision_conflict",
                    "The reason was recorded, but the task changed before it could be deleted, so nothing was deleted. Re-read it with waylode_get_task and try again.",
                ));
            }
            Removal::Interrupted { error, .. } => {
                return Err(WorkbenchError::new(
                    error.code.as_str(),
                    format!("The reason was recorded on the task, but deleting it failed ({}: {}), so it is still on the board. Run the same call again to finish; the reason is not recorded twice.", error.code, error.message),
                ));
            }
        }
    }
    Err(WorkbenchError::new(
        "revision_conflict",
        "The task kept changing while it was being deleted, so nothing was deleted. Re-read it and try again.",
    ))
}

pub(crate) fn now_millis() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

#[path = "intake_merge.rs"]
mod merge;
pub(crate) use merge::{merge_request, merge_tasks, MergeTask, MAX_MERGE_SOURCES};

#[path = "intake_proposals.rs"]
mod proposals;
pub(crate) use proposals::{
    apply_refinement, file_proposal, refine_split, scan_ref_params, scan_start_params,
};

#[cfg(test)]
#[path = "intake_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "intake_proposals_tests.rs"]
mod proposals_tests;

#[cfg(test)]
#[path = "intake_store_tests.rs"]
mod store_tests;

#[cfg(test)]
#[path = "verification_gate_tests.rs"]
pub(crate) mod gate_tests;

#[cfg(test)]
#[path = "verification_driver_tests.rs"]
mod driver_tests;

#[cfg(test)]
#[path = "head_cache_adversarial_tests.rs"]
mod head_cache_adversarial_tests;

#[cfg(test)]
#[path = "verification_memo_tests.rs"]
mod verification_memo_tests;

#[cfg(test)]
#[path = "intake_merge_tests.rs"]
mod merge_tests;

#[cfg(test)]
#[path = "lineage_tests.rs"]
mod lineage_tests;

#[cfg(test)]
#[path = "profile_upgrade_tests.rs"]
mod profile_upgrade_tests;
