//! Structured field-level three-way merge driver for Git-native Space task files.
//!
//! Aligns Space backlog collaboration with Git merge semantics:
//! - Disjoint field edits (e.g. Engineer A updates `priority` + `labels`,
//!   Engineer B updates `due_date` + `checklist`) auto-merge cleanly.
//! - Same-field divergent edits (and edit-vs-tombstone) emit structured
//!   [`SpaceBacklogFieldConflict`] entries and block silent overwrites.
//! - Set-like collections (`labels`, `acceptance_criteria`, `relations`,
//!   `pr_links`) perform 3-way set-delta merges; `checklist` merges per item `id`.

use super::types::{
    SpaceBacklogFieldConflict, SpaceBacklogFieldResolution, SpaceChecklistItem, SpacePrLink,
    SpaceTaskFieldDiff, SpaceTaskRecord, SpaceTaskRelation,
};
use serde::Serialize;
use std::collections::{BTreeMap, BTreeSet};

/// Outcome of merging one Space task across `(base, ours, theirs)`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TaskMergeOutcome {
    pub merged: SpaceTaskRecord,
    pub conflicts: Vec<SpaceBacklogFieldConflict>,
}

fn to_json_opt<T: Serialize>(v: Option<&T>) -> Option<String> {
    v.and_then(|val| serde_json::to_string(val).ok())
}

fn merge_scalar<T: Clone + PartialEq + Serialize>(
    field: &str,
    base: Option<&T>,
    ours: &T,
    theirs: &T,
    conflicts: &mut Vec<SpaceBacklogFieldConflict>,
) -> T {
    if ours == theirs {
        return ours.clone();
    }
    if let Some(b) = base {
        if ours == b {
            return theirs.clone();
        }
        if theirs == b {
            return ours.clone();
        }
    }
    conflicts.push(SpaceBacklogFieldConflict {
        field: field.to_string(),
        base_json: to_json_opt(base),
        ours_json: to_json_opt(Some(ours)),
        theirs_json: to_json_opt(Some(theirs)),
    });
    ours.clone()
}

/// Three-way set-delta merge for ordered deduplicated collections.
/// Items added by either side are kept; items removed by either side (that were
/// present in `base`) are removed.
fn merge_set<T: Clone + Ord>(base: Option<&[T]>, ours: &[T], theirs: &[T]) -> Vec<T> {
    let base_set: BTreeSet<T> = base.unwrap_or(&[]).iter().cloned().collect();
    let ours_set: BTreeSet<T> = ours.iter().cloned().collect();
    let theirs_set: BTreeSet<T> = theirs.iter().cloned().collect();

    let mut result = BTreeSet::new();
    for item in base_set.union(&ours_set).cloned().collect::<Vec<_>>() {
        let in_base = base_set.contains(&item);
        let in_ours = ours_set.contains(&item);
        let in_theirs = theirs_set.contains(&item);
        if (in_ours && in_theirs) || (!in_base && (in_ours || in_theirs)) {
            result.insert(item);
        }
    }
    for item in &theirs_set {
        if !base_set.contains(item) {
            result.insert(item.clone());
        }
    }
    result.into_iter().collect()
}

/// Three-way ID-keyed merge for checklist items: disjoint item additions,
/// deletions, or toggles auto-merge; divergent edits to the same item `id`
/// produce a `checklist:<id>` conflict.
fn merge_checklist(
    base: Option<&[SpaceChecklistItem]>,
    ours: &[SpaceChecklistItem],
    theirs: &[SpaceChecklistItem],
    conflicts: &mut Vec<SpaceBacklogFieldConflict>,
) -> Vec<SpaceChecklistItem> {
    let base_map: BTreeMap<&str, &SpaceChecklistItem> = base
        .unwrap_or(&[])
        .iter()
        .map(|i| (i.id.as_str(), i))
        .collect();
    let ours_map: BTreeMap<&str, &SpaceChecklistItem> =
        ours.iter().map(|i| (i.id.as_str(), i)).collect();
    let theirs_map: BTreeMap<&str, &SpaceChecklistItem> =
        theirs.iter().map(|i| (i.id.as_str(), i)).collect();

    let mut all_ids = BTreeSet::new();
    all_ids.extend(base_map.keys().copied());
    all_ids.extend(ours_map.keys().copied());
    all_ids.extend(theirs_map.keys().copied());

    let mut out = Vec::new();
    for id in all_ids {
        let b = base_map.get(id).copied();
        let o = ours_map.get(id).copied();
        let t = theirs_map.get(id).copied();
        match (b, o, t) {
            (_, Some(ov), Some(tv)) if ov == tv => out.push(ov.clone()),
            (Some(bv), Some(ov), Some(tv)) if ov == bv => out.push(tv.clone()),
            (Some(bv), Some(ov), Some(tv)) if tv == bv => out.push(ov.clone()),
            (Some(bv), None, Some(tv)) if tv == bv => {
                // Deleted in ours, unchanged in theirs -> delete.
            }
            (Some(bv), Some(ov), None) if ov == bv => {
                // Deleted in theirs, unchanged in ours -> delete.
            }
            (None, Some(ov), None) => out.push(ov.clone()),
            (None, None, Some(tv)) => out.push(tv.clone()),
            (Some(_), None, None) => {}
            _ => {
                conflicts.push(SpaceBacklogFieldConflict {
                    field: format!("checklist:{id}"),
                    base_json: to_json_opt(b),
                    ours_json: to_json_opt(o),
                    theirs_json: to_json_opt(t),
                });
                if let Some(ov) = o {
                    out.push(ov.clone());
                } else if let Some(tv) = t {
                    out.push(tv.clone());
                }
            }
        }
    }
    out
}

/// Checks whether a side modified any content field relative to `base`.
fn content_changed_from(base: &SpaceTaskRecord, side: &SpaceTaskRecord) -> bool {
    base.title != side.title
        || base.description != side.description
        || base.kind != side.kind
        || base.status != side.status
        || base.priority != side.priority
        || base.assignee != side.assignee
        || base.labels != side.labels
        || base.due_date != side.due_date
        || base.acceptance_criteria != side.acceptance_criteria
        || base.checklist != side.checklist
        || base.relations != side.relations
        || base.pr_links != side.pr_links
        || base.repo_hint != side.repo_hint
}

/// Performs a structured field-level three-way merge of a Space task file.
pub fn three_way_merge_task(
    base: Option<&SpaceTaskRecord>,
    ours: &SpaceTaskRecord,
    theirs: &SpaceTaskRecord,
    merge_actor: &str,
    now_iso: &str,
) -> TaskMergeOutcome {
    let mut conflicts = Vec::new();

    let title = merge_scalar(
        "title",
        base.map(|b| &b.title),
        &ours.title,
        &theirs.title,
        &mut conflicts,
    );
    let description = merge_scalar(
        "description",
        base.map(|b| &b.description),
        &ours.description,
        &theirs.description,
        &mut conflicts,
    );
    let kind = merge_scalar(
        "kind",
        base.map(|b| &b.kind),
        &ours.kind,
        &theirs.kind,
        &mut conflicts,
    );
    let status = merge_scalar(
        "status",
        base.map(|b| &b.status),
        &ours.status,
        &theirs.status,
        &mut conflicts,
    );
    let priority = merge_scalar(
        "priority",
        base.map(|b| &b.priority),
        &ours.priority,
        &theirs.priority,
        &mut conflicts,
    );
    let assignee = merge_scalar(
        "assignee",
        base.map(|b| &b.assignee),
        &ours.assignee,
        &theirs.assignee,
        &mut conflicts,
    );
    let due_date = merge_scalar(
        "due_date",
        base.map(|b| &b.due_date),
        &ours.due_date,
        &theirs.due_date,
        &mut conflicts,
    );
    let repo_hint = merge_scalar(
        "repo_hint",
        base.map(|b| &b.repo_hint),
        &ours.repo_hint,
        &theirs.repo_hint,
        &mut conflicts,
    );

    let labels = merge_set(
        base.map(|b| b.labels.as_slice()),
        &ours.labels,
        &theirs.labels,
    );
    let acceptance_criteria = merge_set(
        base.map(|b| b.acceptance_criteria.as_slice()),
        &ours.acceptance_criteria,
        &theirs.acceptance_criteria,
    );
    let relations: Vec<SpaceTaskRelation> = merge_set(
        base.map(|b| b.relations.as_slice()),
        &ours.relations,
        &theirs.relations,
    );
    let pr_links: Vec<SpacePrLink> = merge_set(
        base.map(|b| b.pr_links.as_slice()),
        &ours.pr_links,
        &theirs.pr_links,
    );
    let checklist = merge_checklist(
        base.map(|b| b.checklist.as_slice()),
        &ours.checklist,
        &theirs.checklist,
        &mut conflicts,
    );

    // Tombstone merge: explicitly detect delete/archive vs concurrent edit!
    let mut tombstone = merge_scalar(
        "tombstone",
        base.map(|b| &b.tombstone),
        &ours.tombstone,
        &theirs.tombstone,
        &mut conflicts,
    );
    if let Some(b) = base {
        let ours_tombstoned = b.tombstone.is_none() && ours.tombstone.is_some();
        let theirs_tombstoned = b.tombstone.is_none() && theirs.tombstone.is_some();
        let already_conflicted = conflicts.iter().any(|c| c.field == "tombstone");
        if !already_conflicted
            && ((ours_tombstoned && content_changed_from(b, theirs))
                || (theirs_tombstoned && content_changed_from(b, ours)))
        {
            conflicts.push(SpaceBacklogFieldConflict {
                field: "tombstone".to_string(),
                base_json: to_json_opt(Some(&b.tombstone)),
                ours_json: to_json_opt(Some(&ours.tombstone)),
                theirs_json: to_json_opt(Some(&theirs.tombstone)),
            });
            tombstone = ours.tombstone.clone();
        }
    }

    let merged = SpaceTaskRecord {
        schema_version: ours.schema_version,
        task_uid: ours.task_uid.clone(),
        space_id: ours.space_id.clone(),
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
        tombstone,
        created_by: base
            .map(|b| b.created_by.clone())
            .unwrap_or_else(|| ours.created_by.clone()),
        created_at: base
            .map(|b| b.created_at.clone())
            .unwrap_or_else(|| ours.created_at.clone()),
        updated_by: merge_actor.to_string(),
        updated_at: now_iso.to_string(),
    };

    TaskMergeOutcome { merged, conflicts }
}

/// Applies explicit user choices (`"ours"`, `"theirs"`, or `"custom"`) to all
/// conflicting fields of a [`TaskMergeOutcome`]. Fails closed if any conflict
/// lacks a resolution.
pub fn apply_field_resolutions(
    outcome: &TaskMergeOutcome,
    ours: &SpaceTaskRecord,
    theirs: &SpaceTaskRecord,
    resolutions: &[SpaceBacklogFieldResolution],
) -> Result<SpaceTaskRecord, String> {
    let mut resolved = outcome.merged.clone();
    for conflict in &outcome.conflicts {
        let Some(res) = resolutions
            .iter()
            .find(|r| r.task_uid == resolved.task_uid && r.field == conflict.field)
        else {
            return Err(format!(
                "Missing conflict resolution for task '{}' field '{}'",
                resolved.task_uid, conflict.field
            ));
        };
        let use_theirs = match res.choice.as_str() {
            "ours" => false,
            "theirs" => true,
            "custom" => {
                let Some(custom) = res.custom_json.as_deref() else {
                    return Err(format!(
                        "Custom resolution for '{}.{}' requires custom_json",
                        resolved.task_uid, conflict.field
                    ));
                };
                apply_custom_field_json(&mut resolved, &conflict.field, custom)?;
                continue;
            }
            other => {
                return Err(format!(
                    "Invalid conflict choice '{other}'; expected 'ours', 'theirs', or 'custom'"
                ))
            }
        };
        let src = if use_theirs { theirs } else { ours };
        match conflict.field.as_str() {
            "title" => resolved.title = src.title.clone(),
            "description" => resolved.description = src.description.clone(),
            "kind" => resolved.kind = src.kind.clone(),
            "status" => resolved.status = src.status.clone(),
            "priority" => resolved.priority = src.priority,
            "assignee" => resolved.assignee = src.assignee.clone(),
            "due_date" => resolved.due_date = src.due_date.clone(),
            "repo_hint" => resolved.repo_hint = src.repo_hint.clone(),
            "tombstone" => resolved.tombstone = src.tombstone.clone(),
            f if f.starts_with("checklist:") => {
                let id = &f["checklist:".len()..];
                resolved.checklist.retain(|i| i.id != id);
                if let Some(item) = src.checklist.iter().find(|i| i.id == id) {
                    resolved.checklist.push(item.clone());
                }
                resolved.checklist.sort_by(|a, b| a.id.cmp(&b.id));
            }
            other => {
                return Err(format!("Unsupported conflict field '{other}'"));
            }
        }
    }
    Ok(resolved)
}

fn apply_custom_field_json(
    target: &mut SpaceTaskRecord,
    field: &str,
    raw_json: &str,
) -> Result<(), String> {
    match field {
        "title" => target.title = serde_json::from_str(raw_json).map_err(|e| e.to_string())?,
        "description" => {
            target.description = serde_json::from_str(raw_json).map_err(|e| e.to_string())?
        }
        "kind" => target.kind = serde_json::from_str(raw_json).map_err(|e| e.to_string())?,
        "status" => target.status = serde_json::from_str(raw_json).map_err(|e| e.to_string())?,
        "priority" => {
            target.priority = serde_json::from_str(raw_json).map_err(|e| e.to_string())?
        }
        "assignee" => {
            target.assignee = serde_json::from_str(raw_json).map_err(|e| e.to_string())?
        }
        "due_date" => {
            target.due_date = serde_json::from_str(raw_json).map_err(|e| e.to_string())?
        }
        "repo_hint" => {
            target.repo_hint = serde_json::from_str(raw_json).map_err(|e| e.to_string())?
        }
        "tombstone" => {
            target.tombstone = serde_json::from_str(raw_json).map_err(|e| e.to_string())?
        }
        f if f.starts_with("checklist:") => {
            let id = &f["checklist:".len()..];
            let item: Option<SpaceChecklistItem> =
                serde_json::from_str(raw_json).map_err(|e| e.to_string())?;
            target.checklist.retain(|i| i.id != id);
            if let Some(it) = item {
                target.checklist.push(it);
            }
            target.checklist.sort_by(|a, b| a.id.cmp(&b.id));
        }
        other => return Err(format!("Unsupported custom conflict field '{other}'")),
    }
    Ok(())
}

/// Computes exact field-level diffs between two versions of a task record
/// (used for auditable task history logs).
pub fn compute_task_field_diffs(
    before: Option<&SpaceTaskRecord>,
    after: &SpaceTaskRecord,
) -> Vec<SpaceTaskFieldDiff> {
    let mut diffs = Vec::new();
    macro_rules! check_field {
        ($name:expr, $field:ident) => {
            let b_val = before.map(|b| serde_json::to_string(&b.$field).unwrap_or_default());
            let a_val = Some(serde_json::to_string(&after.$field).unwrap_or_default());
            if b_val != a_val {
                diffs.push(SpaceTaskFieldDiff {
                    field: $name.to_string(),
                    before: b_val,
                    after: a_val,
                });
            }
        };
    }
    check_field!("title", title);
    check_field!("description", description);
    check_field!("kind", kind);
    check_field!("status", status);
    check_field!("priority", priority);
    check_field!("assignee", assignee);
    check_field!("labels", labels);
    check_field!("due_date", due_date);
    check_field!("acceptance_criteria", acceptance_criteria);
    check_field!("checklist", checklist);
    check_field!("relations", relations);
    check_field!("pr_links", pr_links);
    check_field!("repo_hint", repo_hint);
    check_field!("tombstone", tombstone);
    diffs
}
