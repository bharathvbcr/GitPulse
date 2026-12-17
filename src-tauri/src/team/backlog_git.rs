//! Pure-ODB Git persistence for Team Space backlogs on dedicated orphan refs:
//! `refs/waylode/space/<space_id>/backlog`.
//!
//! # Guarantees
//! - **Zero working-tree or branch mutation**: every write uses `git hash-object`,
//!   `git mktree`, `git commit-tree`, and CAS `git update-ref --no-deref`.
//!   `HEAD`, the index, the working tree, and all `refs/heads/*` branches are
//!   never modified.
//! - **True orphan ref**: the initial commit has zero parents.
//! - **Allowlist + secret redaction**: every task blob passes through
//!   `backlog_schema::serialize_task_for_commit` before entering Git ODB.
//! - **Verified author attribution**: every commit records explicit author name
//!   and email plus sanitized single-line trailers (`Space-Id`, `Task-Uid`,
//!   `Space-Action`, `Roster-Account`).

use super::backlog_merge::{
    apply_field_resolutions, compute_task_field_diffs, three_way_merge_task,
};
use super::backlog_schema::{serialize_task_for_commit, validate_task_record};
use super::roster::{verify_roster_manifest, RosterVerification};
use super::state::is_valid_id;
use super::types::{
    SignedRosterManifest, SpaceBacklogFieldResolution, SpaceBacklogFileConflict,
    SpaceBacklogMergeResult, SpaceTaskHistoryEntry, SpaceTaskRecord,
};
use crate::engine::git_cli::{git_captured, git_captured_with_stdin, git_text, git_text_network};
use crate::engine::git_writer::{absent_oid_for_len, validate_ref_name};
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

pub const SPACE_REF_PREFIX: &str = "refs/waylode/space/";
pub const ROSTER_MANIFEST_PATH: &str = "manifest/roster.json";
pub const TASKS_DIR: &str = "tasks";

/// Constructs and validates `refs/waylode/space/<space_id>/backlog`.
pub fn backlog_ref_name(space_id: &str) -> Result<String, String> {
    if !is_valid_id(space_id) {
        return Err(format!("Invalid space_id '{space_id}' for backlog ref"));
    }
    let ref_name = format!("{SPACE_REF_PREFIX}{space_id}/backlog");
    validate_ref_name(&ref_name).map_err(|e| e.message().to_string())?;
    Ok(ref_name)
}

/// Constructs the remote tracking ref `refs/waylode/space/<space_id>/remote/<remote>`.
pub fn remote_tracking_ref_name(space_id: &str, remote: &str) -> Result<String, String> {
    if !is_valid_id(space_id) {
        return Err(format!("Invalid space_id '{space_id}'"));
    }
    if !is_valid_id(remote) {
        return Err(format!("Invalid Git remote name '{remote}'"));
    }
    let ref_name = format!("{SPACE_REF_PREFIX}{space_id}/remote/{remote}");
    validate_ref_name(&ref_name).map_err(|e| e.message().to_string())?;
    Ok(ref_name)
}

/// Relative path inside the orphan ref tree for one Space task.
pub fn task_file_path(task_uid: &str) -> Result<String, String> {
    if !is_valid_id(task_uid) {
        return Err(format!("Invalid task_uid '{task_uid}'"));
    }
    Ok(format!("{TASKS_DIR}/{task_uid}.json"))
}

/// Resolves a Git ref to its full commit OID, or `Ok(None)` if the ref does not exist.
pub fn resolve_ref_oid(repo: &Path, ref_name: &str) -> Result<Option<String>, String> {
    let run = git_captured(repo, &["rev-parse", "--verify", "--quiet", ref_name])
        .map_err(|e| e.message().to_string())?;
    if !run.success {
        return Ok(None);
    }
    let oid = String::from_utf8_lossy(&run.stdout).trim().to_string();
    if oid.is_empty() {
        Ok(None)
    } else {
        Ok(Some(oid))
    }
}

/// Reads a single blob from `<commit_oid>:<path>`, or `Ok(None)` if absent.
/// Returns `Err` if output was truncated/incomplete.
pub fn read_blob_at(repo: &Path, commit_oid: &str, path: &str) -> Result<Option<Vec<u8>>, String> {
    let spec = format!("{commit_oid}:{path}");
    let run =
        git_captured(repo, &["cat-file", "-p", &spec]).map_err(|e| e.message().to_string())?;
    if !run.success {
        return Ok(None);
    }
    if run.incomplete.is_some() {
        return Err(format!(
            "Incomplete blob output reading '{path}' at {commit_oid}"
        ));
    }
    Ok(Some(run.stdout))
}

/// Reads a listed blob from `<commit_oid>:<path>`, failing if `cat-file` fails
/// or returns incomplete output.
fn read_blob_required(repo: &Path, commit_oid: &str, path: &str) -> Result<Vec<u8>, String> {
    let spec = format!("{commit_oid}:{path}");
    let run =
        git_captured(repo, &["cat-file", "-p", &spec]).map_err(|e| e.message().to_string())?;
    if !run.success {
        return Err(format!(
            "Failed to read listed blob '{path}' at {commit_oid}: {}",
            String::from_utf8_lossy(&run.stderr).trim()
        ));
    }
    if run.incomplete.is_some() {
        return Err(format!(
            "Incomplete blob output reading listed entry '{path}' at {commit_oid}"
        ));
    }
    Ok(run.stdout)
}

/// Snapshot of all structured files in a Space backlog commit tree.
#[derive(Debug, Clone, Default)]
pub struct BacklogTreeSnapshot {
    pub roster: Option<SignedRosterManifest>,
    pub tasks: BTreeMap<String, SpaceTaskRecord>,
}

/// Reads `manifest/roster.json` and every `tasks/*.json` from `commit_oid`.
/// Fails closed if `ls-tree` or any listed blob read fails or is truncated.
pub fn read_tree_snapshot(repo: &Path, commit_oid: &str) -> Result<BacklogTreeSnapshot, String> {
    let ls = git_captured(repo, &["ls-tree", "-r", "--name-only", commit_oid])
        .map_err(|e| e.message().to_string())?;
    if !ls.success {
        return Err(format!(
            "Failed to inspect backlog tree {commit_oid}: {}",
            String::from_utf8_lossy(&ls.stderr).trim()
        ));
    }
    if ls.incomplete.is_some() {
        return Err(format!(
            "Incomplete ls-tree output while inspecting backlog tree {commit_oid}"
        ));
    }
    let mut snapshot = BacklogTreeSnapshot::default();
    let stdout = String::from_utf8_lossy(&ls.stdout);
    for line in stdout.lines() {
        let rel = line.trim();
        if rel == ROSTER_MANIFEST_PATH {
            let bytes = read_blob_required(repo, commit_oid, rel)?;
            let manifest: SignedRosterManifest = serde_json::from_slice(&bytes)
                .map_err(|e| format!("Malformed roster manifest at {commit_oid}: {e}"))?;
            snapshot.roster = Some(manifest);
        } else if let Some(rest) = rel.strip_prefix("tasks/") {
            if let Some(uid) = rest.strip_suffix(".json") {
                if is_valid_id(uid) {
                    let bytes = read_blob_required(repo, commit_oid, rel)?;
                    let task: SpaceTaskRecord = serde_json::from_slice(&bytes)
                        .map_err(|e| format!("Malformed task file '{rel}' at {commit_oid}: {e}"))?;
                    snapshot.tasks.insert(uid.to_string(), task);
                }
            }
        }
    }
    Ok(snapshot)
}

/// Validates that every task and roster manifest in `snapshot` belongs to
/// `space_id`, matches its tree key, and passes strict schema validation.
pub fn validate_backlog_snapshot(
    space_id: &str,
    snapshot: &BacklogTreeSnapshot,
) -> Result<(), String> {
    if let Some(roster) = &snapshot.roster {
        if roster.space_id != space_id {
            return Err(format!(
                "Incoming roster manifest space_id '{}' does not match Space '{space_id}'",
                roster.space_id
            ));
        }
    }
    for (uid, task) in &snapshot.tasks {
        if task.space_id != space_id {
            return Err(format!(
                "Incoming task '{uid}' has space_id '{}' which does not match Space '{space_id}'",
                task.space_id
            ));
        }
        if task.task_uid != *uid {
            return Err(format!(
                "Incoming task file 'tasks/{uid}.json' has mismatched task_uid '{}'",
                task.task_uid
            ));
        }
        validate_task_record(task)?;
    }
    Ok(())
}

/// Writes raw bytes as a Git blob via `git hash-object -w --stdin`.
fn write_blob(repo: &Path, bytes: &[u8]) -> Result<String, String> {
    let run = git_captured_with_stdin(repo, &["hash-object", "-w", "--stdin"], bytes)
        .map_err(|e| e.message().to_string())?;
    if !run.success {
        return Err(format!(
            "git hash-object failed: {}",
            String::from_utf8_lossy(&run.stderr).trim()
        ));
    }
    let oid = String::from_utf8_lossy(&run.stdout).trim().to_string();
    if oid.is_empty() {
        return Err("git hash-object returned empty OID".to_string());
    }
    Ok(oid)
}

/// Builds a Git tree object via `git mktree` from `(mode, kind, oid, name)` entries.
fn write_tree(repo: &Path, entries: &[(&str, &str, String, String)]) -> Result<String, String> {
    let mut buf = String::new();
    for (mode, kind, oid, name) in entries {
        buf.push_str(&format!("{mode} {kind} {oid}\t{name}\n"));
    }
    let run = git_captured_with_stdin(repo, &["mktree"], buf.as_bytes())
        .map_err(|e| e.message().to_string())?;
    if !run.success {
        return Err(format!(
            "git mktree failed: {}",
            String::from_utf8_lossy(&run.stderr).trim()
        ));
    }
    Ok(String::from_utf8_lossy(&run.stdout).trim().to_string())
}

/// Builds the full orphan-ref root tree (`manifest/roster.json` + `tasks/*.json`)
/// in Git ODB without touching the working tree or index.
fn write_backlog_tree(repo: &Path, snapshot: &BacklogTreeSnapshot) -> Result<String, String> {
    let mut root_entries: Vec<(&str, &str, String, String)> = Vec::new();

    if let Some(roster) = &snapshot.roster {
        let mut bytes = serde_json::to_vec_pretty(roster)
            .map_err(|e| format!("failed to serialize roster manifest: {e}"))?;
        bytes.push(b'\n');
        let roster_blob = write_blob(repo, &bytes)?;
        let manifest_tree = write_tree(
            repo,
            &[("100644", "blob", roster_blob, "roster.json".to_string())],
        )?;
        root_entries.push(("040000", "tree", manifest_tree, "manifest".to_string()));
    }

    if !snapshot.tasks.is_empty() {
        let mut task_entries = Vec::with_capacity(snapshot.tasks.len());
        for (uid, record) in &snapshot.tasks {
            let bytes = serialize_task_for_commit(record)?;
            let blob_oid = write_blob(repo, &bytes)?;
            task_entries.push(("100644", "blob", blob_oid, format!("{uid}.json")));
        }
        let tasks_tree = write_tree(repo, &task_entries)?;
        root_entries.push(("040000", "tree", tasks_tree, TASKS_DIR.to_string()));
    }

    write_tree(repo, &root_entries)
}

fn sanitize_single_line(raw: &str, fallback: &str) -> String {
    let cleaned: String = raw
        .chars()
        .filter(|c| !c.is_control() && !matches!(c, '\u{0085}' | '\u{2028}' | '\u{2029}'))
        .collect();
    let trimmed = cleaned.trim();
    if trimmed.is_empty() {
        fallback.to_string()
    } else {
        trimmed.to_string()
    }
}

/// Metadata for a commit on `refs/waylode/space/<space_id>/backlog`.
pub struct CommitMetadata<'a> {
    pub space_id: &'a str,
    pub action: &'a str,
    pub task_uid: Option<&'a str>,
    pub subject: &'a str,
    pub author_name: &'a str,
    pub author_email: &'a str,
    pub roster_account: &'a str,
}

/// Creates a pure-ODB commit (0 parents for initial orphan commit, 1 parent for
/// normal updates, 2 parents for merges) and atomically updates `ref_name` using
/// compare-and-swap (`git update-ref --no-deref <ref> <new> <expected_old>`).
pub fn commit_backlog_snapshot(
    repo: &Path,
    ref_name: &str,
    snapshot: &BacklogTreeSnapshot,
    expected_old_oid: Option<&str>,
    extra_parent_oid: Option<&str>,
    meta: &CommitMetadata<'_>,
) -> Result<String, String> {
    validate_ref_name(ref_name).map_err(|e| e.message().to_string())?;
    let tree_oid = write_backlog_tree(repo, snapshot)?;

    let author_name = sanitize_single_line(meta.author_name, "Waylode Member");
    let author_email = sanitize_single_line(meta.author_email, "member@waylode.local");
    let subject = sanitize_single_line(meta.subject, "Update Space backlog");
    let space_id = sanitize_single_line(meta.space_id, "unknown");
    let action = sanitize_single_line(meta.action, "update");
    let roster_account = sanitize_single_line(meta.roster_account, "unknown");

    let mut message = format!(
        "{subject}\n\nSpace-Id: {space_id}\nSpace-Action: {action}\nRoster-Account: {roster_account}\n"
    );
    if let Some(uid) = meta.task_uid {
        let uid_clean = sanitize_single_line(uid, "unknown");
        message.push_str(&format!("Task-Uid: {uid_clean}\n"));
    }

    let name_cfg = format!("user.name={author_name}");
    let email_cfg = format!("user.email={author_email}");
    let mut args: Vec<&str> = vec!["-c", &name_cfg, "-c", &email_cfg, "commit-tree", &tree_oid];
    if let Some(p1) = expected_old_oid {
        args.push("-p");
        args.push(p1);
    }
    if let Some(p2) = extra_parent_oid {
        args.push("-p");
        args.push(p2);
    }

    let run = git_captured_with_stdin(repo, &args, message.as_bytes())
        .map_err(|e| e.message().to_string())?;
    if !run.success {
        return Err(format!(
            "git commit-tree failed: {}",
            String::from_utf8_lossy(&run.stderr).trim()
        ));
    }
    let new_commit_oid = String::from_utf8_lossy(&run.stdout).trim().to_string();

    let cas_old = match expected_old_oid {
        Some(oid) => oid.to_string(),
        None => absent_oid_for_len(new_commit_oid.len()).to_string(),
    };
    let upd = git_captured(
        repo,
        &[
            "update-ref",
            "--no-deref",
            ref_name,
            &new_commit_oid,
            &cas_old,
        ],
    )
    .map_err(|e| e.message().to_string())?;
    if !upd.success {
        return Err(format!(
            "CAS update-ref on '{ref_name}' failed (concurrent modification): {}",
            String::from_utf8_lossy(&upd.stderr).trim()
        ));
    }
    Ok(new_commit_oid)
}

/// Returns the auditable Git commit history for a single task file on the
/// orphan backlog ref, including exact field diffs between successive commits.
pub fn task_commit_history(
    repo: &Path,
    space_id: &str,
    task_uid: &str,
    limit: usize,
) -> Result<Vec<SpaceTaskHistoryEntry>, String> {
    let ref_name = backlog_ref_name(space_id)?;
    let Some(tip) = resolve_ref_oid(repo, &ref_name)? else {
        return Ok(Vec::new());
    };
    let rel_path = task_file_path(task_uid)?;
    let limit_arg = format!("-n{}", limit.clamp(1, 200));
    let fmt = "--format=%H%x1f%an%x1f%ae%x1f%at%x1f%s%x1f%(trailers:key=Space-Action,valueonly,separator= )%x1f%(trailers:key=Roster-Account,valueonly,separator= )%x1e";
    let run = git_captured(repo, &["log", &limit_arg, fmt, &tip, "--", &rel_path])
        .map_err(|e| e.message().to_string())?;
    if !run.success {
        return Err(format!(
            "git log failed for '{rel_path}': {}",
            String::from_utf8_lossy(&run.stderr).trim()
        ));
    }
    let raw = String::from_utf8_lossy(&run.stdout);
    struct TaskLogRow {
        oid: String,
        author_name: String,
        author_email: String,
        timestamp: i64,
        subject: String,
        action: Option<String>,
        roster_account: Option<String>,
    }

    let mut rows: Vec<TaskLogRow> = Vec::new();
    for rec in raw.split('\x1e') {
        let rec = rec.trim();
        if rec.is_empty() {
            continue;
        }
        let parts: Vec<&str> = rec.split('\x1f').collect();
        if parts.len() < 7 {
            continue;
        }
        let oid = parts[0].trim().to_string();
        let author_name = parts[1].trim().to_string();
        let author_email = parts[2].trim().to_string();
        let timestamp = parts[3].trim().parse::<i64>().unwrap_or(0);
        let subject = parts[4].trim().to_string();
        let action = {
            let s = parts[5].trim();
            if s.is_empty() {
                None
            } else {
                Some(s.to_string())
            }
        };
        let roster_account = {
            let s = parts[6].trim();
            if s.is_empty() {
                None
            } else {
                Some(s.to_string())
            }
        };
        rows.push(TaskLogRow {
            oid,
            author_name,
            author_email,
            timestamp,
            subject,
            action,
            roster_account,
        });
    }

    // Load each commit's task snapshot so we can compute exact field diffs
    // chronologically (oldest -> newest), then return newest-first.
    let mut parsed_versions: Vec<Option<SpaceTaskRecord>> = Vec::with_capacity(rows.len());
    for row in &rows {
        let parsed = read_blob_at(repo, &row.oid, &rel_path)?
            .and_then(|b| serde_json::from_slice::<SpaceTaskRecord>(&b).ok());
        parsed_versions.push(parsed);
    }

    let mut entries = Vec::with_capacity(rows.len());
    for (i, row) in rows.into_iter().enumerate() {
        let after = parsed_versions[i].as_ref();
        let before = parsed_versions.get(i + 1).and_then(|v| v.as_ref());
        let diffs = match after {
            Some(a) => compute_task_field_diffs(before, a),
            None => Vec::new(),
        };
        entries.push(SpaceTaskHistoryEntry {
            commit_oid: row.oid,
            author_name: row.author_name,
            author_email: row.author_email,
            timestamp: row.timestamp,
            subject: row.subject,
            action: row.action,
            roster_account: row.roster_account,
            diffs,
        });
    }
    Ok(entries)
}

/// Checks if `ancestor` is an ancestor of `descendant`.
fn is_ancestor(repo: &Path, ancestor: &str, descendant: &str) -> Result<bool, String> {
    let run = git_captured(repo, &["merge-base", "--is-ancestor", ancestor, descendant])
        .map_err(|e| e.message().to_string())?;
    Ok(run.success)
}

/// Finds the merge base between two commits, or `Ok(None)` if they have no
/// common ancestor (e.g. independently initialized orphan refs).
fn merge_base(repo: &Path, a: &str, b: &str) -> Result<Option<String>, String> {
    let run = git_captured(repo, &["merge-base", a, b]).map_err(|e| e.message().to_string())?;
    if !run.success {
        return Ok(None);
    }
    let oid = String::from_utf8_lossy(&run.stdout).trim().to_string();
    if oid.is_empty() {
        Ok(None)
    } else {
        Ok(Some(oid))
    }
}

/// Merges `theirs_oid` into `refs/waylode/space/<space_id>/backlog` using the
/// structured field-level three-way merge driver.
///
/// - If fast-forwardable, advances the ref atomically via CAS.
/// - If disjoint fields were edited offline, auto-merges and writes a 2-parent
///   merge commit.
/// - If any field conflicts (and `resolutions` is `None`), returns
///   `merged: false` with the structured [`SpaceBacklogFileConflict`] list and
///   does NOT modify the ref.
/// - When `resolutions` is `Some(...)`, applies the user's choices, validates
///   every resulting task, and commits the 2-parent merge commit.
#[allow(clippy::too_many_arguments)]
pub fn merge_backlog_refs(
    repo: &Path,
    space_id: &str,
    theirs_oid: &str,
    pinned_identities: &BTreeMap<String, String>,
    actor_account: &str,
    actor_name: &str,
    actor_email: &str,
    now_iso: &str,
    resolutions: Option<&[SpaceBacklogFieldResolution]>,
    expected_ours_oid: Option<&str>,
) -> Result<SpaceBacklogMergeResult, String> {
    let ref_name = backlog_ref_name(space_id)?;
    // Validate the incoming snapshot before advancing or adopting any ref.
    let theirs_snap = read_tree_snapshot(repo, theirs_oid)?;
    validate_backlog_snapshot(space_id, &theirs_snap)?;

    let Some(ours_oid) = resolve_ref_oid(repo, &ref_name)? else {
        // Local ref does not exist yet: adopt validated theirs directly via CAS.
        let cas_zero = absent_oid_for_len(theirs_oid.len());
        let upd = git_captured(
            repo,
            &["update-ref", "--no-deref", &ref_name, theirs_oid, cas_zero],
        )
        .map_err(|e| e.message().to_string())?;
        if !upd.success {
            return Err("CAS update-ref failed while initializing backlog ref".to_string());
        }
        return Ok(SpaceBacklogMergeResult {
            space_id: space_id.to_string(),
            ref_name,
            merged: true,
            fast_forward: true,
            commit_oid: Some(theirs_oid.to_string()),
            base_oid: None,
            ours_oid: cas_zero.to_string(),
            theirs_oid: theirs_oid.to_string(),
            auto_merged_tasks: Vec::new(),
            conflicts: Vec::new(),
        });
    };

    if ours_oid == theirs_oid || is_ancestor(repo, theirs_oid, &ours_oid)? {
        return Ok(SpaceBacklogMergeResult {
            space_id: space_id.to_string(),
            ref_name,
            merged: true,
            fast_forward: false,
            commit_oid: Some(ours_oid.clone()),
            base_oid: Some(theirs_oid.to_string()),
            ours_oid,
            theirs_oid: theirs_oid.to_string(),
            auto_merged_tasks: Vec::new(),
            conflicts: Vec::new(),
        });
    }

    if is_ancestor(repo, &ours_oid, theirs_oid)? {
        let upd = git_captured(
            repo,
            &["update-ref", "--no-deref", &ref_name, theirs_oid, &ours_oid],
        )
        .map_err(|e| e.message().to_string())?;
        if !upd.success {
            return Err("CAS fast-forward update-ref failed".to_string());
        }
        return Ok(SpaceBacklogMergeResult {
            space_id: space_id.to_string(),
            ref_name,
            merged: true,
            fast_forward: true,
            commit_oid: Some(theirs_oid.to_string()),
            base_oid: Some(ours_oid.clone()),
            ours_oid,
            theirs_oid: theirs_oid.to_string(),
            auto_merged_tasks: Vec::new(),
            conflicts: Vec::new(),
        });
    }

    // If the caller submitted resolutions reviewed against an older local tip,
    // do not apply those stale choices — return a fresh conflict preview instead.
    let active_resolutions = match (resolutions, expected_ours_oid) {
        (Some(_), Some(expected)) if expected != ours_oid => None,
        (res, _) => res,
    };

    let base_oid = merge_base(repo, &ours_oid, theirs_oid)?;
    let base_snap = match base_oid.as_deref() {
        Some(b) => read_tree_snapshot(repo, b)?,
        None => BacklogTreeSnapshot::default(),
    };
    let ours_snap = read_tree_snapshot(repo, &ours_oid)?;

    // Merge signed roster manifest: accept higher verified version.
    let merged_roster = match (&ours_snap.roster, &theirs_snap.roster) {
        (Some(o), Some(t)) => {
            let t_ok = matches!(
                verify_roster_manifest(t, space_id, pinned_identities),
                RosterVerification::Verified { .. }
            );
            let o_ok = matches!(
                verify_roster_manifest(o, space_id, pinned_identities),
                RosterVerification::Verified { .. }
            );
            if t_ok && (!o_ok || t.version > o.version) {
                Some(t.clone())
            } else {
                Some(o.clone())
            }
        }
        (Some(o), None) => Some(o.clone()),
        (None, Some(t)) => Some(t.clone()),
        (None, None) => None,
    };

    let mut all_uids = BTreeSet::new();
    all_uids.extend(base_snap.tasks.keys().cloned());
    all_uids.extend(ours_snap.tasks.keys().cloned());
    all_uids.extend(theirs_snap.tasks.keys().cloned());

    let mut merged_tasks = BTreeMap::new();
    let mut auto_merged_tasks = Vec::new();
    let mut conflicts = Vec::new();

    for uid in all_uids {
        let b = base_snap.tasks.get(&uid);
        let o = ours_snap.tasks.get(&uid);
        let t = theirs_snap.tasks.get(&uid);
        match (b, o, t) {
            (_, Some(ov), Some(tv)) if ov == tv => {
                merged_tasks.insert(uid, ov.clone());
            }
            (Some(bv), Some(ov), Some(tv)) if ov == bv => {
                merged_tasks.insert(uid.clone(), tv.clone());
                auto_merged_tasks.push(uid);
            }
            (Some(bv), Some(ov), Some(tv)) if tv == bv => {
                merged_tasks.insert(uid, ov.clone());
            }
            (_, Some(ov), Some(tv)) => {
                let outcome = three_way_merge_task(b, ov, tv, actor_account, now_iso);
                if outcome.conflicts.is_empty() {
                    validate_task_record(&outcome.merged)?;
                    merged_tasks.insert(uid.clone(), outcome.merged);
                    auto_merged_tasks.push(uid);
                } else if let Some(res) = active_resolutions {
                    let resolved = apply_field_resolutions(&outcome, ov, tv, res)?;
                    validate_task_record(&resolved)?;
                    merged_tasks.insert(uid.clone(), resolved);
                    auto_merged_tasks.push(uid);
                } else {
                    conflicts.push(SpaceBacklogFileConflict {
                        task_uid: uid.clone(),
                        path: task_file_path(&uid)?,
                        field_conflicts: outcome.conflicts,
                    });
                }
            }
            (None, Some(ov), None) => {
                merged_tasks.insert(uid, ov.clone());
            }
            (None, None, Some(tv)) => {
                merged_tasks.insert(uid.clone(), tv.clone());
                auto_merged_tasks.push(uid);
            }
            (Some(_), Some(ov), None) => {
                merged_tasks.insert(uid, ov.clone());
            }
            (Some(_), None, Some(tv)) => {
                merged_tasks.insert(uid.clone(), tv.clone());
                auto_merged_tasks.push(uid);
            }
            (Some(_), None, None) | (None, None, None) => {}
        }
    }

    if !conflicts.is_empty() {
        return Ok(SpaceBacklogMergeResult {
            space_id: space_id.to_string(),
            ref_name,
            merged: false,
            fast_forward: false,
            commit_oid: None,
            base_oid,
            ours_oid,
            theirs_oid: theirs_oid.to_string(),
            auto_merged_tasks,
            conflicts,
        });
    }

    let merged_snap = BacklogTreeSnapshot {
        roster: merged_roster,
        tasks: merged_tasks,
    };
    let subject = format!(
        "Merge Space backlog ({} tasks merged)",
        auto_merged_tasks.len()
    );
    let commit_oid = commit_backlog_snapshot(
        repo,
        &ref_name,
        &merged_snap,
        Some(&ours_oid),
        Some(theirs_oid),
        &CommitMetadata {
            space_id,
            action: "merge",
            task_uid: None,
            subject: &subject,
            author_name: actor_name,
            author_email: actor_email,
            roster_account: actor_account,
        },
    )?;

    Ok(SpaceBacklogMergeResult {
        space_id: space_id.to_string(),
        ref_name,
        merged: true,
        fast_forward: false,
        commit_oid: Some(commit_oid),
        base_oid,
        ours_oid,
        theirs_oid: theirs_oid.to_string(),
        auto_merged_tasks,
        conflicts: Vec::new(),
    })
}

/// Pushes `refs/waylode/space/<space_id>/backlog` to `remote`.
pub fn push_backlog_ref(repo: &Path, space_id: &str, remote: &str) -> Result<String, String> {
    if !is_valid_id(remote) {
        return Err(format!("Invalid Git remote name '{remote}'"));
    }
    let ref_name = backlog_ref_name(space_id)?;
    let Some(local_oid) = resolve_ref_oid(repo, &ref_name)? else {
        return Err(format!("No local backlog ref '{ref_name}' to push"));
    };
    let refspec = format!("{ref_name}:{ref_name}");
    git_text_network(repo, &["push", remote, &refspec]).map_err(|e| e.message().to_string())?;
    Ok(local_oid)
}

/// Fetches `refs/waylode/space/<space_id>/backlog` from `remote` into
/// `refs/waylode/space/<space_id>/remote/<remote>` and returns the fetched OID.
pub fn fetch_backlog_ref(
    repo: &Path,
    space_id: &str,
    remote: &str,
) -> Result<Option<String>, String> {
    if !is_valid_id(remote) {
        return Err(format!("Invalid Git remote name '{remote}'"));
    }
    let ref_name = backlog_ref_name(space_id)?;
    let tracking = remote_tracking_ref_name(space_id, remote)?;
    let refspec = format!("+{ref_name}:{tracking}");
    let _ = git_text_network(repo, &["fetch", remote, &refspec])
        .map_err(|e| e.message().to_string())?;
    resolve_ref_oid(repo, &tracking)
}

/// Reads the repository's configured `user.name` / `user.email` as fallback
/// display labels (never failing if unset).
pub fn repo_git_identity_fallback(repo: &Path) -> (Option<String>, Option<String>) {
    let name = git_text(repo, &["config", "--get", "user.name"])
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    let email = git_text(repo, &["config", "--get", "user.email"])
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    (name, email)
}
