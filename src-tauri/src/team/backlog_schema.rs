//! Strict allowlist serialization, field validation, local filesystem path
//! rejection, and `dc_redact::redact_secrets` enforcement for Space task files
//! committed to `refs/waylode/space/<space_id>/backlog`.
//!
//! Every task file passes through [`validate_and_sanitize_task`] and
//! [`serialize_task_for_commit`] before any blob is written to Git's object
//! database so local paths, agent logs, and credentials can never enter the
//! shared orphan ref.

use super::state::{is_valid_account, is_valid_id};
use super::types::{
    SpaceChecklistItem, SpacePrLink, SpaceTaskInput, SpaceTaskRecord, SpaceTaskRelation,
    SpaceTaskTombstone,
};
use std::collections::BTreeSet;

pub const TASK_SCHEMA_VERSION: u32 = 1;

const MAX_TITLE_CHARS: usize = 240;
const MAX_DESCRIPTION_BYTES: usize = 16 * 1024;
const MAX_LABELS: usize = 32;
const MAX_LABEL_CHARS: usize = 48;
const MAX_CRITERIA: usize = 32;
const MAX_CRITERION_CHARS: usize = 512;
const MAX_CHECKLIST: usize = 64;
const MAX_CHECKLIST_ITEM_CHARS: usize = 320;
const MAX_RELATIONS: usize = 32;
const MAX_PR_LINKS: usize = 16;
const MAX_REPO_HINT_CHARS: usize = 120;
const MAX_REASON_CHARS: usize = 256;

const ALLOWED_KINDS: &[&str] = &["feature", "bug", "chore", "research"];
const ALLOWED_STATUSES: &[&str] = &["backlog", "ready", "in_progress", "review", "done"];
const ALLOWED_RELATION_KINDS: &[&str] = &[
    "blocks",
    "blocked_by",
    "parent",
    "child",
    "relates_to",
    "duplicate_of",
];
const ALLOWED_TOMBSTONE_STATES: &[&str] = &["archived", "deleted"];

/// Returns `true` if `text` contains a local filesystem path pattern that must
/// never be committed to a shared Space backlog ref.
pub fn contains_local_filesystem_path(text: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    if lower.contains("file://") {
        return true;
    }
    for prefix in [
        "/users/",
        "/home/",
        "/private/var/",
        "/var/folders/",
        "/tmp/",
        "c:\\users\\",
        "c:/users/",
        "d:\\users\\",
        "\\\\?\\",
    ] {
        if lower.contains(prefix) {
            return true;
        }
    }
    false
}

/// Strips control characters (preserving `\n` and `\t` in multiline fields),
/// applies `dc_redact::redact_secrets`, and rejects local filesystem paths.
fn sanitize_text_field(
    field: &str,
    raw: &str,
    max_chars: usize,
    allow_newlines: bool,
) -> Result<String, String> {
    let cleaned: String = raw
        .chars()
        .filter(|&c| {
            if allow_newlines && (c == '\n' || c == '\t') {
                true
            } else {
                !c.is_control()
            }
        })
        .collect();
    let trimmed = cleaned.trim();
    if contains_local_filesystem_path(trimmed) {
        return Err(format!(
            "Field '{field}' must not contain local filesystem paths"
        ));
    }
    let redacted = dc_redact::redact_secrets(trimmed);
    if redacted.chars().count() > max_chars {
        return Err(format!(
            "Field '{field}' exceeds maximum length of {max_chars} characters"
        ));
    }
    Ok(redacted)
}

/// Validates an ISO-8601 calendar date (`YYYY-MM-DD`).
pub fn validate_due_date(raw: &str) -> Result<String, String> {
    let s = raw.trim();
    let bytes = s.as_bytes();
    if bytes.len() != 10
        || bytes[4] != b'-'
        || bytes[7] != b'-'
        || !bytes[0..4].iter().all(u8::is_ascii_digit)
        || !bytes[5..7].iter().all(u8::is_ascii_digit)
        || !bytes[8..10].iter().all(u8::is_ascii_digit)
    {
        return Err("due_date must be formatted as YYYY-MM-DD".to_string());
    }
    let month: u32 = s[5..7].parse().unwrap_or(0);
    let day: u32 = s[8..10].parse().unwrap_or(0);
    if !(1..=12).contains(&month) || !(1..=31).contains(&day) {
        return Err("due_date contains an out-of-range month or day".to_string());
    }
    Ok(s.to_string())
}

/// Validates a pull request URL (`https://` only, no embedded credentials, no
/// local paths).
pub fn validate_pr_url(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    let parsed =
        url::Url::parse(trimmed).map_err(|_| format!("Invalid pull request URL: '{trimmed}'"))?;
    if parsed.scheme() != "https" {
        return Err("Pull request links must use https://".to_string());
    }
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return Err("Pull request links must not contain credentials".to_string());
    }
    if parsed.host_str().is_none() {
        return Err("Pull request links must have a valid host".to_string());
    }
    let normalized = parsed.to_string();
    if dc_redact::redact_secrets(&normalized) != normalized {
        return Err("Pull request URL matched a secret pattern and was rejected".to_string());
    }
    Ok(normalized)
}

/// Builds a sanitized, schema-validated [`SpaceTaskRecord`] from user input.
pub fn build_task_record(
    space_id: &str,
    task_uid: &str,
    input: &SpaceTaskInput,
    actor: &str,
    now_iso: &str,
    existing: Option<&SpaceTaskRecord>,
) -> Result<SpaceTaskRecord, String> {
    if !is_valid_id(space_id) {
        return Err(format!("Invalid space_id '{space_id}'"));
    }
    if !is_valid_id(task_uid) {
        return Err(format!("Invalid task_uid '{task_uid}'"));
    }
    if !is_valid_account(actor) {
        return Err("Invalid actor account identifier".to_string());
    }

    let title = sanitize_text_field("title", &input.title, MAX_TITLE_CHARS, false)?;
    if title.is_empty() {
        return Err("Task title must not be empty".to_string());
    }

    let description = sanitize_text_field(
        "description",
        &input.description,
        MAX_DESCRIPTION_BYTES,
        true,
    )?;
    if description.len() > MAX_DESCRIPTION_BYTES {
        return Err(format!(
            "Task description exceeds {MAX_DESCRIPTION_BYTES} bytes"
        ));
    }

    let kind = input
        .kind
        .as_deref()
        .unwrap_or(existing.map_or("feature", |e| e.kind.as_str()))
        .trim()
        .to_ascii_lowercase();
    if !ALLOWED_KINDS.contains(&kind.as_str()) {
        return Err(format!(
            "Invalid task kind '{kind}'; expected one of {}",
            ALLOWED_KINDS.join(", ")
        ));
    }

    let status = input
        .status
        .as_deref()
        .unwrap_or(existing.map_or("backlog", |e| e.status.as_str()))
        .trim()
        .to_ascii_lowercase();
    if !ALLOWED_STATUSES.contains(&status.as_str()) {
        return Err(format!(
            "Invalid task status '{status}'; expected one of {}",
            ALLOWED_STATUSES.join(", ")
        ));
    }

    let priority = input
        .priority
        .unwrap_or_else(|| existing.map_or(2, |e| e.priority));
    if priority > 4 {
        return Err("Task priority must be between 0 and 4".to_string());
    }

    let assignee = match input.assignee.as_deref().map(str::trim) {
        None | Some("") => None,
        Some(a) => {
            if !is_valid_account(a) {
                return Err(format!("Invalid assignee identifier '{a}'"));
            }
            Some(a.to_string())
        }
    };

    if input.labels.len() > MAX_LABELS {
        return Err(format!("At most {MAX_LABELS} labels are allowed"));
    }
    let mut label_set = BTreeSet::new();
    for raw in &input.labels {
        let l = sanitize_text_field("label", raw, MAX_LABEL_CHARS, false)?;
        if !l.is_empty() {
            label_set.insert(l);
        }
    }
    let labels: Vec<String> = label_set.into_iter().collect();

    let due_date = match input.due_date.as_deref().map(str::trim) {
        None | Some("") => None,
        Some(d) => Some(validate_due_date(d)?),
    };

    if input.acceptance_criteria.len() > MAX_CRITERIA {
        return Err(format!(
            "At most {MAX_CRITERIA} acceptance criteria are allowed"
        ));
    }
    let mut acceptance_criteria = Vec::with_capacity(input.acceptance_criteria.len());
    for raw in &input.acceptance_criteria {
        let item = sanitize_text_field("acceptance_criteria", raw, MAX_CRITERION_CHARS, false)?;
        if !item.is_empty() {
            acceptance_criteria.push(item);
        }
    }

    if input.checklist.len() > MAX_CHECKLIST {
        return Err(format!(
            "At most {MAX_CHECKLIST} checklist items are allowed"
        ));
    }
    let mut seen_check_ids = BTreeSet::new();
    let mut checklist = Vec::with_capacity(input.checklist.len());
    for item in &input.checklist {
        if !is_valid_id(&item.id) {
            return Err(format!("Invalid checklist item id '{}'", item.id));
        }
        if !seen_check_ids.insert(item.id.clone()) {
            return Err(format!("Duplicate checklist item id '{}'", item.id));
        }
        let text = sanitize_text_field(
            "checklist.text",
            &item.text,
            MAX_CHECKLIST_ITEM_CHARS,
            false,
        )?;
        if text.is_empty() {
            return Err(format!(
                "Checklist item '{}' text must not be empty",
                item.id
            ));
        }
        checklist.push(SpaceChecklistItem {
            id: item.id.clone(),
            text,
            done: item.done,
        });
    }

    if input.relations.len() > MAX_RELATIONS {
        return Err(format!(
            "At most {MAX_RELATIONS} task relations are allowed"
        ));
    }
    let mut rel_set = BTreeSet::new();
    for rel in &input.relations {
        let rkind = rel.kind.trim().to_ascii_lowercase();
        if !ALLOWED_RELATION_KINDS.contains(&rkind.as_str()) {
            return Err(format!("Invalid relation kind '{}'", rel.kind));
        }
        if !is_valid_id(&rel.target_task_uid) {
            return Err(format!(
                "Invalid relation target_task_uid '{}'",
                rel.target_task_uid
            ));
        }
        if rel.target_task_uid == task_uid {
            return Err("A task cannot relate to itself".to_string());
        }
        rel_set.insert(SpaceTaskRelation {
            kind: rkind,
            target_task_uid: rel.target_task_uid.clone(),
        });
    }
    let relations: Vec<SpaceTaskRelation> = rel_set.into_iter().collect();

    if input.pr_links.len() > MAX_PR_LINKS {
        return Err(format!("At most {MAX_PR_LINKS} PR links are allowed"));
    }
    let mut pr_set = BTreeSet::new();
    for link in &input.pr_links {
        let url = validate_pr_url(&link.url)?;
        let title = match link.title.as_deref() {
            Some(t) if !t.trim().is_empty() => Some(sanitize_text_field(
                "pr_link.title",
                t,
                MAX_TITLE_CHARS,
                false,
            )?),
            _ => None,
        };
        let state = match link.state.as_deref() {
            Some(s) if !s.trim().is_empty() => {
                Some(sanitize_text_field("pr_link.state", s, 32, false)?)
            }
            _ => None,
        };
        pr_set.insert(SpacePrLink { url, title, state });
    }
    let pr_links: Vec<SpacePrLink> = pr_set.into_iter().collect();

    let repo_hint = match input.repo_hint.as_deref().map(str::trim) {
        None | Some("") => None,
        Some(raw) => {
            if raw.contains('\\') || raw.starts_with('/') || contains_local_filesystem_path(raw) {
                return Err(
                    "repo_hint must be a repository slug (e.g. 'owner/repo'), never a local filesystem path"
                        .to_string(),
                );
            }
            Some(sanitize_text_field(
                "repo_hint",
                raw,
                MAX_REPO_HINT_CHARS,
                false,
            )?)
        }
    };

    let record = SpaceTaskRecord {
        schema_version: TASK_SCHEMA_VERSION,
        task_uid: task_uid.to_string(),
        space_id: space_id.to_string(),
        title,
        description,
        kind,
        status,
        priority,
        assignee,
        labels,
        due_date,
        acceptance_criteria,
        checklist,
        relations,
        pr_links,
        repo_hint,
        tombstone: existing.and_then(|e| e.tombstone.clone()),
        created_by: existing
            .map(|e| e.created_by.clone())
            .unwrap_or_else(|| actor.to_string()),
        created_at: existing
            .map(|e| e.created_at.clone())
            .unwrap_or_else(|| now_iso.to_string()),
        updated_by: actor.to_string(),
        updated_at: now_iso.to_string(),
    };
    validate_task_record(&record)?;
    Ok(record)
}

/// Applies an explicit `"archived"` or `"deleted"` tombstone to a task record.
pub fn apply_tombstone(
    existing: &SpaceTaskRecord,
    state: &str,
    actor: &str,
    now_iso: &str,
    reason: Option<&str>,
) -> Result<SpaceTaskRecord, String> {
    let state_norm = state.trim().to_ascii_lowercase();
    if !ALLOWED_TOMBSTONE_STATES.contains(&state_norm.as_str()) {
        return Err(format!(
            "Invalid tombstone state '{state}'; expected 'archived' or 'deleted'"
        ));
    }
    let sanitized_reason = match reason {
        Some(r) if !r.trim().is_empty() => Some(sanitize_text_field(
            "tombstone.reason",
            r,
            MAX_REASON_CHARS,
            false,
        )?),
        _ => None,
    };
    let mut updated = existing.clone();
    updated.tombstone = Some(SpaceTaskTombstone {
        state: state_norm,
        actor: actor.to_string(),
        at: now_iso.to_string(),
        reason: sanitized_reason,
    });
    updated.updated_by = actor.to_string();
    updated.updated_at = now_iso.to_string();
    validate_task_record(&updated)?;
    Ok(updated)
}

/// Validates a complete [`SpaceTaskRecord`] (used on both commit and sync).
pub fn validate_task_record(record: &SpaceTaskRecord) -> Result<(), String> {
    if record.schema_version != TASK_SCHEMA_VERSION {
        return Err(format!(
            "Unsupported task schema_version {}",
            record.schema_version
        ));
    }
    if !is_valid_id(&record.task_uid) || !is_valid_id(&record.space_id) {
        return Err("Invalid task_uid or space_id".to_string());
    }
    if record.title.trim().is_empty() {
        return Err("Task title must not be empty".to_string());
    }
    if !ALLOWED_KINDS.contains(&record.kind.as_str()) {
        return Err(format!("Invalid task kind '{}'", record.kind));
    }
    if !ALLOWED_STATUSES.contains(&record.status.as_str()) {
        return Err(format!("Invalid task status '{}'", record.status));
    }
    if record.priority > 4 {
        return Err("Task priority must be 0..=4".to_string());
    }
    if let Some(d) = &record.due_date {
        validate_due_date(d)?;
    }
    for link in &record.pr_links {
        validate_pr_url(&link.url)?;
    }
    if let Some(tomb) = &record.tombstone {
        if !ALLOWED_TOMBSTONE_STATES.contains(&tomb.state.as_str()) {
            return Err(format!("Invalid tombstone state '{}'", tomb.state));
        }
    }
    if let Some(hint) = &record.repo_hint {
        if hint.starts_with('/') || hint.contains('\\') || contains_local_filesystem_path(hint) {
            return Err("repo_hint must not contain a local filesystem path".to_string());
        }
    }
    Ok(())
}

/// Serializes a validated [`SpaceTaskRecord`] to canonical pretty-printed JSON
/// for commit to the orphan Git ref, failing closed if any secret pattern or
/// local filesystem path survived into the serialized payload.
pub fn serialize_task_for_commit(record: &SpaceTaskRecord) -> Result<Vec<u8>, String> {
    validate_task_record(record)?;
    let mut json = serde_json::to_string_pretty(record)
        .map_err(|e| format!("failed to serialize SpaceTaskRecord: {e}"))?;
    json.push('\n');
    if contains_local_filesystem_path(&json) {
        return Err(
            "Refusing to commit Space task: serialized payload contains a local filesystem path"
                .to_string(),
        );
    }
    if dc_redact::redact_secrets(&json) != json {
        return Err(
            "Refusing to commit Space task: serialized payload matched a secret redaction pattern"
                .to_string(),
        );
    }
    Ok(json.into_bytes())
}
