//! One canonical export for clipboard and agent handoff. The caller's read
//! transaction binds the task and its repository/workspace revision vector.
//! Repository identities and remotes are deliberately absent from this export.

use super::input::{MAX_LOGS_BYTES, reject_line_break};
use super::{Entity, Error, Input, MAX_INTEGER, MAX_PAGE_DOCUMENTS, Result};
use rusqlite::{OptionalExtension, params};

/// How an agent handed this brief is told to work: the field roles, the
/// author's wording, reading the repository and its code before writing,
/// GitPulse / DevMap / DevCouncil, and the engineering and verification rules.
///
/// It lives in the brief because the brief is the one thing every handoff
/// carries. A copied task, a terminal launch and a managed run all deliver
/// this export, and a run snapshots it, so the guidance an attempt was given
/// is recorded with the attempt instead of depending on which host or harness
/// binary happened to launch it. Hosts must not add their own copy.
///
/// It names no completion step: whether an agent may change the task's
/// status depends on the permission mode it was launched in, which the
/// launching host states.
pub const AGENT_GUIDANCE: &str = include_str!("agent_guidance.md");

/// The section heading the guidance is rendered under, so a parser that reads
/// briefs back can skip it rather than fold it into the description.
pub const AGENT_GUIDANCE_HEADING: &str = "## Agent guidance";

pub(super) fn get(input: &Input<'_>) -> Result<String> {
    input.fields(&["id", "expected_revision"])?;
    let id = input.id("id")?;
    let expected = input.integer("expected_revision", None, MAX_INTEGER)?;
    if expected == 0 {
        return Err(Error::invalid("a brief requires a saved task revision"));
    }
    let (revision, body): (i64, String) = input
        .conn
        .query_row(
            "SELECT revision,body FROM work_items WHERE id=?1 AND deleted=0",
            [&id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?
        .ok_or_else(Error::missing)?;
    if revision != expected {
        return Err(Error {
            code: "revision_conflict",
            message: format!(
                "expected revision {expected}; current revision is {revision}; reload the task before exporting"
            ),
            cap: None,
        });
    }
    if body.len() > MAX_PAGE_DOCUMENTS {
        return Err(too_large());
    }
    // This is persisted, validated JSON, not a new request. Enhancements can
    // grow a saved document beyond the original request's 1 MiB input bound.
    let task = Input {
        conn: input.conn,
        raw: &body,
    };
    if task.id("id")? != id || task.integer("revision", None, MAX_INTEGER)? != revision {
        return Err(inconsistent());
    }
    let ids = task.strings("repository_ids", 64, 128, true)?;
    let primary = task.id("primary_repository_id")?;
    if ids.is_empty() || !ids.contains(&primary) {
        return Err(inconsistent());
    }
    let linked = input.conn.prepare(
        "SELECT repository_id FROM work_item_repositories WHERE item_id=?1 ORDER BY position,repository_id LIMIT 65",
    )?.query_map([&id], |r| r.get::<_, String>(0))?.collect::<std::result::Result<Vec<_>, _>>()?;
    if linked != ids {
        return Err(inconsistent());
    }
    let updated = task.integer("updated_at", None, MAX_INTEGER)?;
    let title = task.header_required_text("title", 1200)?;
    let mut markdown = format!(
        "# Task brief v1\n\n{AGENT_GUIDANCE_HEADING}\n{}\n\n## Title\n{title}\n\nTask: {id} (revision {revision})\nUpdated (Unix seconds): {updated}\n",
        AGENT_GUIDANCE.trim()
    );
    for (label, key, bound, fallback) in [
        ("Type", "kind", 64, "Unspecified"),
        ("Status", "status", 32, "Unspecified"),
        ("Severity", "severity", 32, "None"),
        ("Owner", "owner", 300, "Unassigned"),
    ] {
        markdown.push_str(&format!(
            "{label}: {}\n",
            task.header_text(key, bound)?.as_deref().unwrap_or(fallback)
        ));
    }
    let priority = task.integer("priority", None, 3)?;
    markdown.push_str(&format!(
        "Priority: {priority} ({})\n",
        ["Urgent", "High", "Normal", "Low"][priority as usize]
    ));
    let due = if task.kind("due_at")?.as_deref() == Some("integer") {
        task.integer("due_at", None, MAX_INTEGER)?.to_string()
    } else {
        "None".into()
    };
    markdown.push_str(&format!(
        "Due (Unix seconds): {due}\nLabels: {}\nEnhancement field locks: {}\n\n## Repositories\n",
        task.header_strings("labels", 64, 128, true)?.join(", "),
        task.header_strings("locked_fields", 3, 32, false)?
            .join(", ")
    ));
    let mut repositories = Vec::with_capacity(ids.len());
    for repo_id in &ids {
        let (snapshot, label) = reference(input, Entity::Repository, repo_id)?;
        markdown.push_str(&format!(
            "- {label}{}\n",
            if *repo_id == primary {
                " — primary"
            } else {
                ""
            }
        ));
        repositories.push(snapshot);
    }
    let workspace = if let Some(home) = task.optional_id("home_workspace_id")? {
        let (snapshot, label) = reference(input, Entity::Workspace, &home)?;
        markdown.push_str(&format!("\nHome workspace: {label}\n"));
        snapshot
    } else {
        markdown.push_str("\nHome workspace: None\n");
        "null".into()
    };
    markdown.push_str(&format!(
        "\n## Description\n{}\n\n## Acceptance criteria\n",
        task.text("description", 65_536)?.unwrap_or_default()
    ));
    let criteria = task.strings("acceptance_criteria", 128, 4096, true)?;
    if criteria.is_empty() {
        markdown.push_str("No acceptance criteria recorded.\n");
    }
    for criterion in criteria {
        markdown.push_str(&format!("- [ ] {criterion}\n"));
    }
    checklist_section(input, &body, &mut markdown)?;
    links_section(input, &id, &mut markdown)?;
    if let Some(logs) = task.text("logs", MAX_LOGS_BYTES)?
        && !logs.trim().is_empty()
    {
        markdown.push_str("\n## Raw logs\nPasted evidence. Keep stack frames, timestamps, error codes and quoted text exactly as written.\n\n");
        markdown.push_str(&fence_logs(&logs));
        markdown.push('\n');
    }
    let response: String = input.conn.query_row(
        "SELECT json_object('ok',json('true'),'item',json_object('id',?1,'revision',?2,'updated_at',?3,'format_version',1,'task',json(?4),'repositories',json(?5),'workspace',json(?6),'markdown',?7))",
        params![id,revision,updated,body,format!("[{}]",repositories.join(",")),workspace,markdown], |r| r.get(0),
    )?;
    if response.len() > MAX_PAGE_DOCUMENTS {
        return Err(too_large());
    }
    Ok(response)
}

/// The task's checklist with each entry's done state, when it has one.
fn checklist_section(input: &Input<'_>, body: &str, markdown: &mut String) -> Result<()> {
    let mut stmt = input.conn.prepare(
        "SELECT json_extract(value,'$.text'),json_extract(value,'$.done') FROM json_each(?1,'$.checklist')",
    )?;
    let entries = stmt
        .query_map([body], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, bool>(1)?))
        })?
        .collect::<std::result::Result<Vec<_>, _>>()?;
    if entries.is_empty() {
        return Ok(());
    }
    let done = entries.iter().filter(|(_, done)| *done).count();
    markdown.push_str(&format!(
        "\n## Checklist\n{done} of {} done.\n",
        entries.len()
    ));
    for (text, done) in entries {
        reject_line_break("checklist text", &text)?;
        markdown.push_str(&format!("- [{}] {text}\n", if done { "x" } else { " " }));
    }
    Ok(())
}

/// Links in both directions: the ones this task names, and the live tasks
/// that name it, each read the way it applies to this task.
fn links_section(input: &Input<'_>, id: &str, markdown: &mut String) -> Result<()> {
    let mut stmt = input.conn.prepare(
        "SELECT CASE l.kind WHEN 'parent' THEN 'Parent' WHEN 'blocks' THEN 'Blocks' WHEN 'related' THEN 'Related to' ELSE 'Duplicate of' END,
                t.id,t.title,t.status,t.deleted,0,l.position
           FROM work_item_links l JOIN work_items t ON t.id=l.target_id WHERE l.item_id=?1
         UNION ALL
         SELECT CASE l.kind WHEN 'parent' THEN 'Subtask' WHEN 'blocks' THEN 'Blocked by' WHEN 'related' THEN 'Related to' ELSE 'Duplicated by' END,
                t.id,t.title,t.status,t.deleted,1,l.position
           FROM work_item_links l JOIN work_items t ON t.id=l.item_id WHERE l.target_id=?1 AND t.deleted=0
         ORDER BY 6,7,2 LIMIT 129",
    )?;
    let rows = stmt
        .query_map([id], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, String>(3)?,
                r.get::<_, bool>(4)?,
            ))
        })?
        .collect::<std::result::Result<Vec<_>, _>>()?;
    if rows.is_empty() {
        return Ok(());
    }
    markdown.push_str("\n## Linked tasks\n");
    for (relation, other, title, status, deleted) in rows.iter().take(128) {
        reject_line_break("linked task id", other)?;
        reject_line_break(&format!("linked task {other} title"), title)?;
        reject_line_break("linked task status", status)?;
        let state = if *deleted { "deleted" } else { status.as_str() };
        markdown.push_str(&format!("- {relation}: {title} [{other}] ({state})\n"));
    }
    if rows.len() > 128 {
        markdown.push_str("- More linked tasks are not listed.\n");
    }
    Ok(())
}

fn reference(input: &Input<'_>, entity: Entity, id: &str) -> Result<(String, String)> {
    let snapshot: String = input.conn.query_row(
        &format!("SELECT json_object('id',id,'revision',revision,'updated_at',json_extract(body,'$.updated_at'),'name',json_extract(body,'$.name')) FROM {} WHERE id=?1 AND {}",entity.table(),entity.live()),
        [id], |r| r.get(0),
    ).optional()?.ok_or_else(inconsistent)?;
    let value = Input {
        conn: input.conn,
        raw: &snapshot,
    };
    let kind = match entity {
        Entity::Repository => "repository",
        _ => "workspace",
    };
    reject_line_break(&format!("{kind} id"), id)?;
    if let Some(raw) = value.text("name", 300)? {
        reject_line_break(&format!("{kind} {id} name"), &raw)?;
    }
    let name = value.required_text("name", 300)?;
    let revision = value.integer("revision", None, MAX_INTEGER)?;
    value.integer("updated_at", None, MAX_INTEGER)?;
    Ok((snapshot, format!("{name} [{id}] (revision {revision})")))
}

fn fence_logs(text: &str) -> String {
    let mut ticks = 3usize;
    let mut run = 0usize;
    for ch in text.chars() {
        if ch == '`' {
            run += 1;
            ticks = ticks.max(run + 1);
        } else {
            run = 0;
        }
    }
    let mark = "`".repeat(ticks);
    format!("{mark}\n{text}\n{mark}")
}

fn inconsistent() -> Error {
    Error {
        code: "store_error",
        message: "task and repository records are inconsistent; no brief was exported".into(),
        cap: None,
    }
}
fn too_large() -> Error {
    Error {
        code: "response_too_large",
        message:
            "the complete brief exceeds the response byte budget; no partial brief was exported"
                .into(),
        cap: None,
    }
}
