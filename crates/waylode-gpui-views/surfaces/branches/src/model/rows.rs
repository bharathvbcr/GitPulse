// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Branches and tags as the shared sidebar model takes them, and what the list
//! adds to it: folding everything at once and marking what a filter matched.

use waylode_gpui_views::sidebar::model::{Branch, Folder, Folds, Section, Tag};

use crate::wire::{BranchInfo, TagInfo};

pub fn branch(branch: &BranchInfo) -> Branch {
    Branch {
        name: branch.name.clone(),
        is_current: branch.is_current,
        is_default: branch.is_default,
        remote: branch
            .is_remote
            .then(|| branch.remote_name.clone().unwrap_or_default()),
        tip: branch.tip_commit_id.clone(),
        ahead: branch.ahead_count,
        behind: branch.behind_count,
        upstream_gone: branch.is_gone,
        timestamp: branch.last_commit_timestamp,
        author: branch.last_author.clone(),
        summary: branch.last_summary.clone(),
        churn: Some((branch.additions, branch.deletions)),
    }
}

pub fn tag(tag: &TagInfo) -> Tag {
    Tag {
        name: tag.name.clone(),
        commit: tag.commit_id.clone(),
        message: tag.message.clone(),
        ahead_of_base: tag
            .compared_to
            .is_some()
            .then_some(tag.commits_ahead_of_base),
    }
}

fn each_id(sections: &[Section], visit: &mut impl FnMut(&str)) {
    fn walk(folder: &Folder, visit: &mut impl FnMut(&str)) {
        visit(&folder.id);
        for folder in &folder.folders {
            walk(folder, visit);
        }
    }
    for section in sections {
        walk(&section.root, visit);
    }
}

/// Whether the button opens everything: it does when anything is closed.
/// `None` when there is nothing to fold.
pub fn offers_expand(sections: &[Section], folds: &Folds) -> Option<bool> {
    let (mut any, mut closed) = (false, false);
    each_id(sections, &mut |id| {
        any = true;
        closed |= !folds.is_open(id);
    });
    any.then_some(closed)
}

pub fn fold_all(sections: &[Section], folds: &mut Folds, open: bool) {
    each_id(sections, &mut |id| folds.set(id, open));
}

/// Opens every folder above a local branch.
pub fn reveal(name: &str, folds: &mut Folds) {
    let mut id = "local".to_string();
    folds.set(&id, true);
    let parts: Vec<_> = name.split('/').filter(|part| !part.is_empty()).collect();
    for part in parts.iter().take(parts.len().saturating_sub(1)) {
        id = format!("{id}/{part}");
        folds.set(&id, true);
    }
}

/// Byte ranges of `text` that a filter matched: the words as they are, else
/// their letters in order.
pub fn matches(text: &str, query: &str) -> Vec<std::ops::Range<usize>> {
    let wanted: Vec<char> = query.trim().to_lowercase().chars().collect();
    let letters: Vec<(usize, char)> = text.char_indices().collect();
    if wanted.is_empty() || letters.is_empty() {
        return Vec::new();
    }
    let same = |c: char, wanted: char| c.to_lowercase().eq(std::iter::once(wanted));
    let end = |at: usize| letters.get(at).map_or(text.len(), |(byte, _)| *byte);
    let whole = letters
        .windows(wanted.len())
        .position(|part| part.iter().zip(&wanted).all(|((_, c), w)| same(*c, *w)));
    if let Some(at) = whole {
        return std::iter::once(letters[at].0..end(at + wanted.len())).collect();
    }
    let mut ranges: Vec<std::ops::Range<usize>> = Vec::new();
    let mut next = 0;
    for (at, (byte, c)) in letters.iter().enumerate() {
        if next < wanted.len() && same(*c, wanted[next]) {
            next += 1;
            match ranges.last_mut() {
                Some(last) if last.end == *byte => last.end = end(at + 1),
                _ => ranges.push(*byte..end(at + 1)),
            }
        }
    }
    if next == wanted.len() {
        ranges
    } else {
        Vec::new()
    }
}

#[cfg(test)]
mod tests {
    use super::super::branch as sample;
    use super::*;
    use std::collections::BTreeSet;
    use waylode_gpui_views::sidebar::model::{flatten, group, Row};

    fn sections(names: &[&str]) -> Vec<Section> {
        let branches: Vec<_> = names.iter().map(|name| branch(&sample(name))).collect();
        group(&branches, &[], &BTreeSet::new())
    }

    #[test]
    fn any_closed_folder_offers_to_expand() {
        let all = sections(&["main", "feat/a", "feat/deep/b"]);
        let mut folds = Folds::default();
        assert_eq!(offers_expand(&all, &folds), Some(false));
        fold_all(&all, &mut folds, false);
        assert_eq!(offers_expand(&all, &folds), Some(true));
        assert!(flatten(&all, &folds)
            .iter()
            .all(|row| matches!(row, Row::Section { .. })));
        fold_all(&all, &mut folds, true);
        assert_eq!(offers_expand(&all, &folds), Some(false));
        assert_eq!(offers_expand(&[], &folds), None);
    }

    #[test]
    fn revealing_a_branch_opens_the_folders_above_it() {
        let all = sections(&["feat/deep/b", "fix/c"]);
        let mut folds = Folds::default();
        fold_all(&all, &mut folds, false);
        reveal("feat/deep/b", &mut folds);
        let rows = flatten(&all, &folds);
        assert!(rows.iter().any(|row| matches!(row, Row::Branch { .. })));
        assert_eq!(
            rows.iter()
                .filter(|row| matches!(row, Row::Branch { .. }))
                .count(),
            1
        );
    }

    #[test]
    fn a_match_is_the_word_or_its_letters_in_order() {
        let found = |text: &str, query: &str| -> Vec<String> {
            matches(text, query)
                .into_iter()
                .map(|range| text[range].to_string())
                .collect()
        };
        assert_eq!(found("Feature/Login", "login"), ["Login"]);
        assert_eq!(found("feature", "ftr"), ["f", "t", "r"]);
        assert_eq!(found("feature", "fea"), ["fea"]);
        assert!(found("feature", "xyz").is_empty());
        assert!(found("feature", " ").is_empty());
        assert_eq!(found("größe/İx", "öß"), ["öß"]);
    }
}
