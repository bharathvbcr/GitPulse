// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Holds a session's file edits to the limits of the handoffs it accepted
//! ([`crate::engine::agent_bus::authority`]).
//!
//! It runs before every other check of an edit and outside [`super::under_bypass`]: the limit is a
//! term of the work the session took on, not a question to the person, so a mode that stops asking
//! does not lift it. Shell commands are not held to it, a read-only limit included, because what a
//! command will write can't be known from its text; `command-gate` adds nothing about that, and the
//! answer to the offer says so to the agent that made it.

use super::{
    canonical_enough, decision, find_git_root, first_notice_in_session, repo_relative,
    within_budget, HookInput, HookOutput, PermissionDecision, PRE_TOOL_USE,
};
use crate::engine::agent_bus::authority::{allows_edit, limits_on_session, refusal, Limit};
use crate::engine::git_cli::resolve_git_common_dir;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

/// What the check may take, inside [`super::TOTAL_BUDGET`]: two reads of small files.
const AUTHORITY_BUDGET: Duration = Duration::from_secs(1);

/// What the limits say of one edit.
enum Held {
    /// No limit speaks against it.
    No,
    Refused(String),
    /// Why the limits are not known. The edit goes on, and that is said.
    Unknown(String),
}

/// The most files of one patch that are judged. A patch of more is refused to a limited session.
const MAX_PATCH_FILES: usize = 200;

const UPDATE_FILE: &str = "*** Update File: ";
const MOVE_TO: &str = "*** Move to: ";

/// The files a call edits. Codex names them in the text of its patch and not beside it.
fn edited_files(input: &HookInput) -> Vec<String> {
    if !input.file_path.is_empty() {
        return vec![input.file_path.clone()];
    }
    if input.tool_name != "apply_patch" {
        return Vec::new();
    }
    let headers = ["*** Add File: ", UPDATE_FILE, "*** Delete File: ", MOVE_TO];
    let mut files = Vec::new();
    // In an update, a line that starts with a space is unchanged text of the file, whatever it says.
    let mut in_update = false;
    for line in input.command.lines() {
        if in_update && line.starts_with(' ') {
            continue;
        }
        let line = line.trim_start();
        if line.starts_with("*** End Patch") {
            in_update = false;
        }
        let Some((header, path)) = headers
            .iter()
            .find_map(|h| Some((*h, line.strip_prefix(*h)?)))
        else {
            continue;
        };
        if header != MOVE_TO {
            in_update = header == UPDATE_FILE;
        }
        files.push(path.trim_end().to_string());
        if files.len() > MAX_PATCH_FILES {
            break;
        }
    }
    files
}

/// Refuses an edit that no open limited handoff of the session allows. Silent for a session under
/// none, and a notice where that could not be told.
pub(super) fn judge(input: &HookInput) -> HookOutput {
    let files = edited_files(input);
    if files.is_empty() || input.cwd.is_empty() {
        // The collision check says that it did not run.
        return HookOutput::silent();
    }
    let (cwd, session) = (
        PathBuf::from(&input.cwd),
        input.session_id.trim().to_string(),
    );
    let now = crate::engine::agent_bus::now_epoch_ms();
    let held = within_budget(AUTHORITY_BUDGET, move || held(&cwd, &files, &session, now))
        .unwrap_or_else(|| Held::Unknown("the check did not finish in time".into()));
    match held {
        Held::No => HookOutput::silent(),
        Held::Refused(why) => HookOutput {
            hook_specific_output: Some(decision(PRE_TOOL_USE, PermissionDecision::Deny, why)),
            system_message: None,
        },
        Held::Unknown(why) => {
            let note = format!(
                "Waylode could not check edits against the limits of a handoff this session may have accepted: {why}. They were not held to any."
            );
            if first_notice_in_session(&input.session_id, &input.cwd, &note) {
                HookOutput::notice(note)
            } else {
                HookOutput::silent()
            }
        }
    }
}

/// The limits of each repository looked at, by its Git folder.
type Known = BTreeMap<PathBuf, Result<Vec<Limit>, String>>;

fn held(cwd: &Path, files: &[String], session: &str, now: u64) -> Held {
    let mut known = Known::new();
    let mut unknown = None;
    for (nth, file) in files.iter().enumerate() {
        match held_file(cwd, file, nth >= MAX_PATCH_FILES, session, now, &mut known) {
            Held::No => {}
            Held::Unknown(why) => unknown = Some(why),
            refused => return refused,
        }
    }
    unknown.map_or(Held::No, Held::Unknown)
}

/// [`held`] for one file. With `unjudged` it is one too many, and no limit allows it.
fn held_file(
    cwd: &Path,
    file: &str,
    unjudged: bool,
    session: &str,
    now: u64,
    known: &mut Known,
) -> Held {
    // Links are followed first, so a link inside the allowed folder is judged as what it leads to.
    // One that cannot be followed is a file no limit on paths allows.
    let real = canonical_enough(&cwd.join(file)).ok();
    let owner = real
        .as_deref()
        .and_then(|real| real.ancestors().skip(1).find(|dir| dir.is_dir()))
        .and_then(find_git_root);
    // The handoffs of the repository the session is in, and of the one the file is in: a session
    // that only changes its folder keeps its limits.
    let mut families: Vec<(PathBuf, PathBuf)> = Vec::new();
    for root in [owner, find_git_root(cwd)].into_iter().flatten() {
        let Ok(common) = resolve_git_common_dir(&root) else {
            continue;
        };
        let common = common.canonicalize().unwrap_or(common);
        if families.iter().all(|(seen, _)| *seen != common) {
            families.push((common, root));
        }
    }
    let mut limits: Vec<Limit> = Vec::new();
    let mut unknown = None;
    for (common, root) in families {
        let found = known
            .entry(common)
            .or_insert_with_key(|common| limits_on_session(common, session, now));
        match found {
            Ok(found) => {
                let target = real
                    .as_deref()
                    .filter(|_| !unjudged)
                    .and_then(|real| repo_relative(&root, real));
                if !found.is_empty() && allows_edit(found, target.as_deref()) {
                    return Held::No;
                }
                limits.extend(found.iter().cloned());
            }
            Err(why) => unknown = Some(why.clone()),
        }
    }
    match unknown {
        _ if !limits.is_empty() => Held::Refused(refusal(&limits, file)),
        Some(why) => Held::Unknown(why),
        None => Held::No,
    }
}

#[cfg(test)]
#[path = "authority_gate_tests.rs"]
mod tests;
