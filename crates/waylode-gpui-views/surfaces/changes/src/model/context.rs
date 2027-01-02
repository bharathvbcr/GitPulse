// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! More of the file around a hunk. Ported from `expandDiffLinesWithContext` in
//! `DiffViewer.svelte`.
//!
//! The added lines are written into the text of the diff, which is then parsed
//! again, so every other rule sees one ordinary diff.

use std::collections::HashMap;
use std::sync::Arc;

use waylode_gpui_views::diff::outline::DiffOutline;
use waylode_gpui_views::diff::parse::ParsedDiff;

use super::patch_builder::{is_hunk_header, read_hunk_header};

/// Lines added for one press.
pub const CONTEXT_EXPAND_STEP: u64 = 20;

/// A hunk, by its file and its place in that file.
pub type HunkKey = (String, usize);

/// How many lines were asked for around a hunk.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Asked {
    pub above: u64,
    pub below: u64,
}

/// What can still be shown around a hunk.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HunkMeta {
    pub key: HunkKey,
    pub above: u64,
    /// `None` when nothing can follow; `Some(None)` while the length of the
    /// file is not known.
    pub below: Option<Option<u64>>,
}

pub struct Expanded {
    pub diff: ParsedDiff,
    /// By the row of the `@@` line.
    pub hunks: HashMap<usize, HunkMeta>,
}

pub fn expand_context(
    base: &ParsedDiff,
    outline: &DiffOutline,
    fallback_path: Option<&str>,
    files: &HashMap<String, Vec<String>>,
    asked: &HashMap<HunkKey, Asked>,
) -> Expanded {
    let mut hunks = HashMap::new();
    // Text written before the row, and the header that replaces it.
    let mut edits: Vec<Edit> = Vec::new();
    let mut shift = 0;
    for section in &outline.files {
        let path = match section.path.as_str() {
            "" => fallback_path,
            path => Some(path),
        };
        let Some(path) = path.filter(|_| !section.binary) else {
            continue;
        };
        let lines = files.get(path);
        let mut previous_end = 0;
        for (at, hunk) in section.hunks.iter().enumerate() {
            let header = base.content(hunk.index);
            let Some(n) = read_hunk_header(header) else {
                continue;
            };
            let end = section
                .hunks
                .get(at + 1)
                .map_or(section.end, |next| next.index);
            let first_new = u64::from(n.new_start);
            let first_old = u64::from(n.old_start);
            let last_new = first_new + u64::from(n.new_lines).saturating_sub(1);
            let key = (path.to_string(), at);
            let want = asked.get(&key).copied().unwrap_or_default();

            let gap = first_new
                .saturating_sub(previous_end + 1)
                .min(first_old.saturating_sub(1));
            let gap = if section.deleted { 0 } else { gap };
            let above = lines.map_or(0, |_| want.above.min(gap));
            let last = at + 1 == section.hunks.len() && !section.deleted && last_new > 0;
            let rest = lines.map(|lines| (lines.len() as u64).saturating_sub(last_new));
            let below = if last {
                want.below.min(rest.unwrap_or(0))
            } else {
                0
            };
            hunks.insert(
                hunk.index + shift,
                HunkMeta {
                    key,
                    above: gap - above,
                    below: (last && rest != Some(below)).then(|| rest.map(|rest| rest - below)),
                },
            );
            previous_end = last_new;
            if above + below == 0 {
                continue;
            }
            let lines = lines.map(Vec::as_slice).unwrap_or_default();
            let taken = |from: u64, count: u64| -> String {
                let from = from as usize;
                let rows = lines.iter().skip(from).take(count as usize);
                rows.map(|line| format!(" {line}\n")).collect()
            };
            let more = (above + below) as u32;
            let suffix = header
                .get(2..)
                .and_then(|h| h.split_once("@@"))
                .map_or("", |(_, s)| s);
            edits.push(Edit {
                row: hunk.index,
                replaced: true,
                text: format!(
                    "@@ -{},{} +{},{} @@{suffix}\n{}",
                    first_old - above,
                    n.old_lines + more,
                    first_new - above,
                    n.new_lines + more,
                    taken(first_new - 1 - above, above)
                ),
            });
            edits.push(Edit {
                row: end,
                replaced: false,
                text: taken(last_new, below),
            });
            shift += (above + below) as usize;
        }
    }
    let diff = if edits.is_empty() {
        base.clone()
    } else {
        rewrite(base, &edits)
    };
    debug_assert!(hunks.keys().all(|row| is_hunk_header(&diff, *row)));
    Expanded { diff, hunks }
}

struct Edit {
    row: usize,
    /// The row itself is replaced, not only preceded.
    replaced: bool,
    text: String,
}

fn rewrite(base: &ParsedDiff, edits: &[Edit]) -> ParsedDiff {
    let mut text = String::with_capacity(base.text().len());
    let mut edits = edits.iter().peekable();
    for row in 0..=base.lines.len() {
        let mut replaced = false;
        while let Some(edit) = edits.next_if(|edit| edit.row == row) {
            text += &edit.text;
            replaced |= edit.replaced;
        }
        if row < base.lines.len() && !replaced {
            text += base.content(row);
            text.push('\n');
        }
    }
    ParsedDiff::parse(Arc::from(text))
}

#[cfg(test)]
mod tests {
    use super::*;

    const TEXT: &str = "diff --git a/f b/f\nindex 1111111..2222222 100644\n--- a/f\n+++ b/f\n@@ -5,3 +5,3 @@ fn a()\n l5\n-old\n+l6\n l7\n@@ -50,1 +50,2 @@\n l50\n+l51\n";

    fn expand(text: &str, count: Option<usize>, asked: &[(usize, u64, u64)]) -> Expanded {
        let base = ParsedDiff::parse(Arc::from(text));
        let files = count
            .map(|count| (1..=count).map(|n| format!("l{n}")).collect())
            .map(|lines| HashMap::from([("f".to_string(), lines)]))
            .unwrap_or_default();
        let asked = asked
            .iter()
            .map(|(at, above, below)| {
                let asked = Asked {
                    above: *above,
                    below: *below,
                };
                (("f".to_string(), *at), asked)
            })
            .collect();
        expand_context(&base, &DiffOutline::build(&base), None, &files, &asked)
    }

    fn metas(expanded: &Expanded) -> Vec<(u64, Option<Option<u64>>)> {
        let mut rows: Vec<_> = expanded.hunks.iter().collect();
        rows.sort_by_key(|(row, _)| **row);
        rows.into_iter()
            .map(|(_, meta)| (meta.above, meta.below))
            .collect()
    }

    #[test]
    fn a_hunk_says_how_much_there_is_around_it() {
        // Lines 1 to 4, and 8 to 49. The end of the file is not known yet.
        assert_eq!(
            metas(&expand(TEXT, None, &[])),
            [(4, None), (42, Some(None))]
        );
        assert_eq!(
            metas(&expand(TEXT, Some(60), &[])),
            [(4, None), (42, Some(Some(9)))]
        );
        assert_eq!(metas(&expand(TEXT, Some(51), &[])), [(4, None), (42, None)]);
    }

    #[test]
    fn added_lines_are_numbered_and_the_header_counts_them() {
        let expanded = expand(TEXT, Some(60), &[(0, 20, 20), (1, 2, 20)]);
        let diff = &expanded.diff;
        assert_eq!(metas(&expanded), [(0, None), (40, None)]);
        assert_eq!(diff.content(4), "@@ -1,7 +1,7 @@ fn a()");
        assert_eq!((diff.content(5), diff.lines[5].new_no), (" l1", Some(1)));
        let header = (0..diff.lines.len())
            .rfind(|row| is_hunk_header(diff, *row))
            .expect("hunk");
        assert_eq!(diff.content(header), "@@ -48,12 +48,13 @@");
        assert_eq!(diff.content(header + 1), " l48");
        let last = diff.lines.len() - 1;
        assert_eq!(
            (diff.content(last), diff.lines[last].new_no),
            (" l60", Some(60))
        );
        assert_eq!(diff.lines[last].old_no, Some(59));
    }

    #[test]
    fn nothing_is_shown_around_a_created_or_deleted_file() {
        let created = "diff --git a/f b/f\nnew file mode 100644\n--- /dev/null\n+++ b/f\n@@ -0,0 +1,2 @@\n+l1\n+l2\n";
        assert_eq!(
            metas(&expand(created, Some(2), &[(0, 20, 20)])),
            [(0, None)]
        );
        let deleted = "diff --git a/f b/f\ndeleted file mode 100644\n--- a/f\n+++ /dev/null\n@@ -1,2 +0,0 @@\n-l1\n-l2\n";
        assert_eq!(metas(&expand(deleted, None, &[(0, 20, 20)])), [(0, None)]);
    }

    #[test]
    fn asking_before_the_file_is_read_adds_nothing() {
        let expanded = expand(TEXT, None, &[(0, 20, 0)]);
        assert_eq!(&**expanded.diff.text(), TEXT);
    }
}
