// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Moves of HEAD and agent operations. Ported from
//! `src/lib/branches/reflogFilter.ts` and the rules inside `ReflogViewer.svelte`.

use crate::wire::{OpRefEntry, OpSnapshotSummary, OpUndoExpectation, OpUndoPlan, ReflogEntry};

/// The entries that hold every word of the filter.
pub fn filter<'a>(entries: &'a [ReflogEntry], query: &str) -> Vec<&'a ReflogEntry> {
    let query = query.to_lowercase();
    let words: Vec<&str> = query.split_whitespace().collect();
    entries
        .iter()
        .filter(|entry| {
            let text = format!(
                "{}\n{}\n{}\n{}",
                entry.selector, entry.commit_id, entry.action, entry.message
            )
            .to_lowercase();
            words.iter().all(|word| text.contains(word))
        })
        .collect()
}

/// The snapshots that hold the query in their command, references or number.
pub fn filter_snapshots<'a>(
    snapshots: &'a [OpSnapshotSummary],
    query: &str,
) -> Vec<&'a OpSnapshotSummary> {
    let query = query.trim().to_lowercase();
    let has = |text: &str| text.to_lowercase().contains(&query);
    snapshots
        .iter()
        .filter(|snapshot| {
            query.is_empty()
                || has(&snapshot.command)
                || has(&snapshot.op_ref)
                || has(&format!("#{}", snapshot.seq))
                || snapshot.head_ref.as_deref().is_some_and(has)
                || snapshot.refs.iter().any(|entry| has(&entry.refname))
        })
        .collect()
}

/// The refs an undo would change, as the snapshot and the repository stand.
pub fn changed_refs(snapshot: &OpSnapshotSummary) -> Vec<&OpRefEntry> {
    snapshot
        .refs
        .iter()
        .filter(|entry| entry.current_oid.as_deref() != Some(entry.oid.as_str()))
        .collect()
}

/// What the host is asked to undo: every ref must still be where it was when
/// the plan was read.
pub fn undo_plan(snapshot: &OpSnapshotSummary, confirm_dirty: bool) -> OpUndoPlan {
    OpUndoPlan {
        seq: snapshot.seq,
        expected_refs: snapshot
            .refs
            .iter()
            .map(|entry| OpUndoExpectation {
                refname: entry.refname.clone(),
                expected_oid: entry.current_oid.clone(),
            })
            .collect(),
        confirm_dirty,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(index: usize, commit: &str, action: &str, message: &str) -> ReflogEntry {
        ReflogEntry {
            index,
            commit_id: commit.into(),
            selector: format!("HEAD@{{{index}}}"),
            action: action.into(),
            message: message.into(),
            timestamp: 0,
        }
    }

    #[test]
    fn every_word_must_match_somewhere() {
        let entries = [
            entry(0, "ff072cf2156d", "reset", "moving to HEAD~1"),
            entry(1, "8236ad3c8eb3", "commit", "Fix the parser"),
            entry(2, "ff072cf2156d", "commit (initial)", "one"),
        ];
        let found = |query: &str| {
            filter(&entries, query)
                .iter()
                .map(|entry| entry.index)
                .collect::<Vec<_>>()
        };
        assert_eq!(found(""), [0, 1, 2]);
        assert_eq!(found("   "), [0, 1, 2]);
        assert_eq!(found("PARSER"), [1]);
        assert_eq!(found("reset"), [0]);
        assert_eq!(found("8236ad3"), [1]);
        assert_eq!(found("HEAD@{2}"), [2]);
        assert_eq!(found("commit one"), [2]);
        assert!(found("commit nothing-like-this").is_empty());
    }

    #[test]
    fn a_plan_expects_every_ref_where_it_was_read() {
        let at = |name: &str, oid: &str, now: Option<&str>| OpRefEntry {
            refname: name.into(),
            oid: oid.into(),
            current_oid: now.map(Into::into),
        };
        let snapshot = OpSnapshotSummary {
            seq: 7,
            refs: vec![
                at("refs/heads/main", "a", Some("b")),
                at("refs/heads/same", "c", Some("c")),
                at("refs/heads/gone", "d", None),
            ],
            ..Default::default()
        };
        let changed: Vec<&str> = changed_refs(&snapshot)
            .iter()
            .map(|entry| entry.refname.as_str())
            .collect();
        assert_eq!(changed, ["refs/heads/main", "refs/heads/gone"]);
        let plan = undo_plan(&snapshot, true);
        assert_eq!(plan.expected_refs.len(), 3);
        assert_eq!(plan.expected_refs[2].expected_oid, None);
        assert!(plan.confirm_dirty && plan.seq == 7);
    }

    #[test]
    fn a_snapshot_is_found_by_command_number_or_reference() {
        let list = [
            OpSnapshotSummary {
                seq: 7,
                command: "git Reset".into(),
                ..Default::default()
            },
            OpSnapshotSummary {
                seq: 8,
                refs: vec![OpRefEntry {
                    refname: "refs/heads/topic".into(),
                    ..Default::default()
                }],
                ..Default::default()
            },
        ];
        let found = |query: &str| -> Vec<u64> {
            filter_snapshots(&list, query)
                .iter()
                .map(|snapshot| snapshot.seq)
                .collect()
        };
        assert_eq!(found(" "), [7, 8]);
        assert_eq!(found("reset"), [7]);
        assert_eq!(found("#8"), [8]);
        assert_eq!(found("TOPIC"), [8]);
        assert!(found("nothing").is_empty());
    }
}
