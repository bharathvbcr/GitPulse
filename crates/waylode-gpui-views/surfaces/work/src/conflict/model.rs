// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! The rules of a conflicted file, from `conflict.ts` and the script of
//! `ConflictEditor.svelte`.

use crate::text::count;
use crate::wire::*;

pub use crate::wire::ConflictResolutionChoice as Choice;

/// Whether a line of `text` is a conflict marker, as the host decides it.
pub fn has_markers(text: &str, marker_size: usize) -> bool {
    let width = marker_size.clamp(1, 256);
    text.split('\n').any(|line| {
        let line = line.strip_suffix('\r').unwrap_or(line).as_bytes();
        let Some(mark) = line.first().filter(|c| matches!(c, b'<' | b'>' | b'|')) else {
            return false;
        };
        let run = line.iter().take_while(|c| *c == mark).count();
        run == width && matches!(line.get(width), None | Some(b' ' | b'\t'))
    })
}

pub fn chunks(document: &ConflictDocument) -> impl Iterator<Item = &ConflictChunk> {
    document
        .segments
        .iter()
        .filter_map(|segment| match segment {
            FileSegment::Conflict(chunk) => Some(chunk.as_ref()),
            FileSegment::Normal(_) => None,
        })
}

/// The document with these choices in it. A conflict without one stays open.
pub fn with_choices(document: &ConflictDocument, choices: &[Choice]) -> ConflictDocument {
    let mut document = document.clone();
    for segment in &mut document.segments {
        if let FileSegment::Conflict(chunk) = segment {
            chunk.resolution = choices.get(chunk.chunk_index).cloned().unwrap_or_default();
        }
    }
    document
}

/// Choices hold only for the same source, line endings included. The common
/// ancestor read from the index is not part of the source.
pub fn same_source(a: &ConflictDocument, b: &ConflictDocument) -> bool {
    let plain = |document: &ConflictDocument| {
        let mut document = with_choices(document, &[]);
        for segment in &mut document.segments {
            if let FileSegment::Conflict(chunk) = segment {
                chunk.stage_base = None;
            }
        }
        document
    };
    plain(a) == plain(b)
}

pub fn resolution_label(choice: &Choice) -> &'static str {
    match choice {
        Choice::Unresolved => "Needs resolution",
        Choice::AcceptOurs => "Current selected",
        Choice::AcceptTheirs => "Incoming selected",
        Choice::AcceptBothOursFirst => "Both \u{b7} current first",
        Choice::AcceptBothTheirsFirst => "Both \u{b7} incoming first",
        Choice::Custom(text) if text.is_empty() => "Custom \u{b7} empty",
        Choice::Custom(_) => "Custom",
    }
}

/// `choice` for each conflict without one, or for all when `replace`.
pub fn resolve_all(choices: &mut [Choice], choice: &Choice, replace: bool) {
    for one in choices {
        if replace || *choice == Choice::Unresolved || *one == Choice::Unresolved {
            *one = choice.clone();
        }
    }
}

/// The next conflict from `at` in one direction; past the end it starts over.
pub fn next_conflict(
    choices: &[Choice],
    at: Option<usize>,
    forward: bool,
    unresolved_only: bool,
) -> Option<usize> {
    let fits = |i: &usize| !unresolved_only || choices[*i] == Choice::Unresolved;
    let all: Vec<usize> = (0..choices.len()).filter(fits).collect();
    if forward {
        let next = all.iter().find(|i| at.is_none_or(|at| **i > at));
        next.or(all.first()).copied()
    } else {
        let before = all.iter().rev().find(|i| at.is_some_and(|at| **i < at));
        before.or(all.last()).copied()
    }
}

pub fn tier_label(tier: Option<ResolutionTier>) -> &'static str {
    match tier {
        Some(ResolutionTier::Tier1Imports) => "Tier 1 \u{b7} Imports",
        Some(ResolutionTier::Tier1ManifestJson) => "Tier 1 \u{b7} JSON manifest",
        Some(ResolutionTier::Tier1ManifestToml) => "Tier 1 \u{b7} TOML manifest",
        Some(ResolutionTier::Tier1Lockfile) => "Tier 1 \u{b7} Lockfile",
        Some(ResolutionTier::Tier2DevMapSymbolDisjoint) => "Tier 2 \u{b7} DevMap symbols",
        None => "Manual review",
    }
}

/// Applies what was previewed, each file only at the revision that was shown.
pub fn apply_request(preview: &AutoResolveAllOutcome) -> AutoResolveAllRequest {
    let resolved = preview.files.iter().filter(|file| file.resolved);
    let expected = resolved.map(|file| AutoResolveBatchFileInput {
        file_path: file.file_path.clone(),
        revision: file.revision.clone(),
    });
    AutoResolveAllRequest {
        apply: true,
        expected_revisions: expected.collect(),
    }
}

pub fn summarize_auto(outcome: &AutoResolveAllOutcome) -> String {
    if outcome.apply {
        let files = count(outcome.resolved_count, "resolved file");
        let left = outcome.unresolved_count;
        return format!(
            "{} of {files} staged \u{b7} {left} remaining for manual review",
            outcome.applied_count
        );
    }
    let files = count(outcome.total_conflicted, "conflicted file");
    format!(
        "{} of {files} deterministically resolvable \u{b7} {} require manual review",
        outcome.resolved_count, outcome.unresolved_count
    )
}

/// The conflicts that stop a file from being saved by block.
pub fn unresolved(choices: &[Choice]) -> usize {
    choices
        .iter()
        .filter(|choice| **choice == Choice::Unresolved)
        .count()
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    pub fn chunk(index: usize, ours: &str, theirs: &str) -> FileSegment {
        FileSegment::Conflict(Box::new(ConflictChunk {
            chunk_index: index,
            start_line: 1,
            end_line: 5,
            ours_label: "main".into(),
            theirs_label: "topic".into(),
            ours_content: ours.into(),
            theirs_content: theirs.into(),
            ours_crlf: vec![false],
            theirs_crlf: vec![false],
            ..Default::default()
        }))
    }

    pub fn document(file: &str, pairs: &[(&str, &str)]) -> ConflictDocument {
        let segments = pairs.iter().enumerate();
        ConflictDocument {
            file_path: file.into(),
            segments: segments.map(|(at, (a, b))| chunk(at, a, b)).collect(),
            total_conflicts: pairs.len(),
            trailing_newline: true,
            marker_size: 7,
            ..Default::default()
        }
    }

    fn document_with_ancestor(text: &str) -> ConflictDocument {
        let mut document = document("a", &[("o", "t")]);
        if let FileSegment::Conflict(chunk) = &mut document.segments[0] {
            chunk.stage_base = Some(text.into());
        }
        document
    }

    #[test]
    fn markers_are_found_as_the_host_finds_them() {
        for clean in [
            "clean\nexport const x = 1;\n",
            "=======\nalone\n",
            "<<<<<<<HEAD\nno space\n",
            "",
        ] {
            assert!(!has_markers(clean, 7), "{clean:?}");
        }
        for marked in [
            "<<<<<<< HEAD\nours\n",
            ">>>>>>> feature\n",
            "|||||||\nbase\n",
            "<<<<<<<\tx\n",
            "a\r\n<<<<<<<\r\n",
        ] {
            assert!(has_markers(marked, 7), "{marked:?}");
        }
        assert!(!has_markers("<<<<<<< HEAD\n", 9) && has_markers("<<<<<<<<< HEAD\n", 9));
    }

    #[test]
    fn choices_hold_only_for_the_same_source() {
        let old = document("a", &[("o", "t")]);
        assert!(same_source(
            &old,
            &with_choices(&old, &[Choice::AcceptOurs])
        ));
        assert!(same_source(&old, &document_with_ancestor("before")));
        assert!(!same_source(&old, &document("a", &[("other", "t")])));
        assert!(!same_source(
            &old,
            &ConflictDocument {
                crlf: true,
                ..old.clone()
            }
        ));
        let mut around = old.clone();
        around
            .segments
            .insert(0, FileSegment::Normal("context".into()));
        assert!(!same_source(&old, &around));
        assert_eq!(chunks(&old).next().unwrap().resolution, Choice::Unresolved);
    }

    #[test]
    fn resolving_all_keeps_what_was_chosen() {
        let custom = Choice::Custom("x".into());
        let mut choices = vec![Choice::Unresolved, custom.clone()];
        resolve_all(&mut choices, &Choice::AcceptOurs, false);
        assert_eq!(choices, [Choice::AcceptOurs, custom]);
        resolve_all(&mut choices, &Choice::AcceptTheirs, true);
        assert_eq!(choices, [Choice::AcceptTheirs, Choice::AcceptTheirs]);
        resolve_all(&mut choices, &Choice::Unresolved, false);
        assert_eq!(unresolved(&choices), 2);
        assert_eq!(
            resolution_label(&Choice::Custom(String::new())),
            "Custom \u{b7} empty"
        );
    }

    #[test]
    fn jumping_goes_round() {
        let choices = [Choice::Unresolved, Choice::AcceptOurs, Choice::Unresolved];
        let go = |at, forward, open| next_conflict(&choices, at, forward, open);
        assert_eq!(go(Some(0), true, false), Some(1));
        assert_eq!(go(Some(0), true, true), Some(2));
        assert_eq!(go(Some(2), true, false), Some(0));
        assert_eq!(go(Some(0), false, false), Some(2));
        assert_eq!(go(Some(2), false, true), Some(0));
        assert_eq!(next_conflict(&[], None, true, false), None);
        assert_eq!(next_conflict(&[Choice::AcceptOurs], None, true, true), None);
    }

    #[test]
    fn only_resolved_files_are_applied_at_their_revision() {
        let file = |path: &str, resolved| AutoResolveFileOutcome {
            file_path: path.into(),
            revision: format!("rev-{path}"),
            resolved,
            ..Default::default()
        };
        let mut preview = AutoResolveAllOutcome {
            total_conflicted: 2,
            resolved_count: 1,
            unresolved_count: 1,
            files: vec![file("a", true), file("b", false)],
            ..Default::default()
        };
        let request = apply_request(&preview);
        assert!(request.apply);
        assert_eq!(request.expected_revisions.len(), 1);
        assert_eq!(request.expected_revisions[0].revision, "rev-a");
        assert_eq!(
            summarize_auto(&preview),
            "1 of 2 conflicted files deterministically resolvable \u{b7} 1 require manual review"
        );
        (preview.apply, preview.applied_count) = (true, 1);
        assert_eq!(
            summarize_auto(&preview),
            "1 of 1 resolved file staged \u{b7} 1 remaining for manual review"
        );
        assert_eq!(tier_label(None), "Manual review");
        assert_eq!(
            tier_label(Some(ResolutionTier::Tier1Lockfile)),
            "Tier 1 \u{b7} Lockfile"
        );
    }
}
