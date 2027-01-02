// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! A pull request's patch: its files, its rows in either layout, and the lines
//! a comment or an annotation names.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::ops::Range;

use waylode_gpui_views::diff::git_paths::{
    decode_quoted_git_path, git_header_sides, parse_header_path, strip_side_prefix,
};
use waylode_gpui_views::kit::widgets::Tone;

use crate::wire::{
    CheckRunAnnotation, PullRequestFileContent, PullRequestFileDiff, PullRequestFileEntry,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LineKind {
    Add,
    Del,
    Ctx,
    Meta,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PatchLine {
    pub kind: LineKind,
    pub old: Option<u64>,
    pub new: Option<u64>,
    /// Without the patch's marker.
    pub text: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Hunk {
    pub header: String,
    pub old_start: u64,
    pub new_start: u64,
    /// How many lines of the new file the header announces.
    pub new_lines: u64,
    pub lines: Vec<PatchLine>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum FileStatus {
    Added,
    Deleted,
    Renamed,
    Binary,
    #[default]
    Modified,
}

impl FileStatus {
    pub fn letter(self) -> &'static str {
        match self {
            Self::Added => "A",
            Self::Deleted => "D",
            Self::Renamed => "R",
            Self::Binary | Self::Modified => "M",
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PatchFile {
    pub path: String,
    pub old_path: Option<String>,
    pub status: FileStatus,
    pub additions: u64,
    pub deletions: u64,
    pub binary: bool,
    /// The new side's blob, when the patch names one.
    pub sha: String,
    pub hunks: Vec<Hunk>,
    /// GitHub listed the file without its lines.
    pub missing: bool,
    /// The patch was cut; the whole has this many bytes.
    pub cut_of: Option<u64>,
}

fn header(line: &str) -> Option<[u64; 4]> {
    let (old, rest) = line.strip_prefix("@@ -")?.split_once(" +")?;
    let (new, _) = rest.split_once(" @@")?;
    let side = |text: &str| -> Option<(u64, u64)> {
        match text.split_once(',') {
            Some((start, count)) => Some((start.parse().ok()?, count.parse().ok()?)),
            None => Some((text.parse().ok()?, 1)),
        }
    };
    let ((old, old_lines), (new, new_lines)) = (side(old)?, side(new)?);
    Some([old, old_lines, new, new_lines])
}

/// The open hunk: where each side is, and how much of it is still to come.
struct Cursor {
    old: u64,
    new: u64,
    old_left: u64,
    new_left: u64,
}

#[derive(Default)]
struct Splitter {
    files: Vec<PatchFile>,
    file: Option<PatchFile>,
    cursor: Option<Cursor>,
    created: bool,
    removed: bool,
    rename: (Option<String>, Option<String>),
}

fn unquoted(raw: &str) -> String {
    let raw = raw.trim();
    match raw.strip_prefix('"').and_then(|r| r.strip_suffix('"')) {
        Some(quoted) => decode_quoted_git_path(quoted),
        None => raw.to_string(),
    }
}

impl Splitter {
    fn file(&mut self, fallback: &str) -> &mut PatchFile {
        self.file.get_or_insert_with(|| PatchFile {
            path: fallback.to_string(),
            ..Default::default()
        })
    }

    fn finish(&mut self) {
        let rename = std::mem::take(&mut self.rename);
        let (created, removed) = (self.created, self.removed);
        self.cursor = None;
        self.created = false;
        self.removed = false;
        let Some(mut file) = self.file.take() else {
            return;
        };
        if file.binary {
            file.status = FileStatus::Binary;
        } else if let (Some(from), Some(to)) = rename {
            if from != to {
                file.status = FileStatus::Renamed;
                file.old_path = Some(from);
                file.path = to;
            }
        } else if removed {
            file.status = FileStatus::Deleted;
        } else if created {
            file.status = FileStatus::Added;
        }
        self.files.push(file);
    }

    fn open_hunk(&mut self, line: &str) {
        let Some([old, old_lines, new, new_lines]) = header(line) else {
            return;
        };
        self.file("patch").hunks.push(Hunk {
            header: line.to_string(),
            old_start: old,
            new_start: new,
            new_lines,
            lines: Vec::new(),
        });
        self.cursor = Some(Cursor {
            old,
            new,
            old_left: old_lines,
            new_left: new_lines,
        });
    }

    /// Takes a line of the open hunk. `false`: the hunk is over, and the line
    /// is something else.
    fn body(&mut self, line: &str) -> bool {
        let Some(cursor) = self.cursor.as_mut() else {
            return false;
        };
        let Some(file) = self.file.as_mut() else {
            return false;
        };
        let Some(hunk) = file.hunks.last_mut() else {
            return false;
        };
        let (kind, text) = match line.as_bytes().first() {
            Some(b'\\') => {
                hunk.lines.push(PatchLine {
                    kind: LineKind::Meta,
                    old: None,
                    new: None,
                    text: line.to_string(),
                });
                return true;
            }
            _ if cursor.old_left == 0 && cursor.new_left == 0 => {
                self.cursor = None;
                return false;
            }
            Some(b'+') => (LineKind::Add, &line[1..]),
            Some(b'-') => (LineKind::Del, &line[1..]),
            Some(b' ') => (LineKind::Ctx, &line[1..]),
            None => (LineKind::Ctx, ""),
            _ => {
                self.cursor = None;
                return false;
            }
        };
        let (on_old, on_new) = (kind != LineKind::Add, kind != LineKind::Del);
        hunk.lines.push(PatchLine {
            kind,
            old: on_old.then_some(cursor.old),
            new: on_new.then_some(cursor.new),
            text: text.to_string(),
        });
        if on_old {
            cursor.old += 1;
            cursor.old_left = cursor.old_left.saturating_sub(1);
        }
        if on_new {
            cursor.new += 1;
            cursor.new_left = cursor.new_left.saturating_sub(1);
        }
        match kind {
            LineKind::Add => file.additions += 1,
            LineKind::Del => file.deletions += 1,
            _ => {}
        }
        true
    }

    fn line(&mut self, line: &str) {
        if line.starts_with("diff --git ") {
            self.finish();
            let (old, new) = git_header_sides(line)
                .map(|(old, new)| {
                    (
                        strip_side_prefix(&old).to_string(),
                        strip_side_prefix(&new).to_string(),
                    )
                })
                .unwrap_or_else(|| ("patch".into(), "patch".into()));
            self.file = Some(PatchFile {
                old_path: (old != new).then_some(old),
                path: new,
                ..Default::default()
            });
        } else if self.body(line) {
        } else if let Some(rest) = line.strip_prefix("index ") {
            let new = rest.split("..").nth(1).unwrap_or_default();
            let sha: String = new.chars().take_while(char::is_ascii_hexdigit).collect();
            if sha.bytes().any(|b| b != b'0') {
                self.file("patch").sha = sha;
            }
        } else if line.starts_with("new file mode ") {
            self.file("patch");
            self.created = true;
        } else if line.starts_with("deleted file mode ") {
            self.file("patch");
            self.removed = true;
        } else if let Some(path) = line.strip_prefix("rename from ") {
            self.file("patch");
            self.rename.0 = Some(unquoted(path));
        } else if let Some(path) = line.strip_prefix("rename to ") {
            self.file("patch");
            self.rename.1 = Some(unquoted(path));
        } else if line == "GIT binary patch"
            || (line.starts_with("Binary files ") && line.ends_with(" differ"))
        {
            self.file("patch").binary = true;
        } else if line.starts_with("--- ") {
            if self.file.as_ref().is_some_and(|f| !f.hunks.is_empty()) {
                self.finish();
            }
            let raw = parse_header_path(line);
            if raw == "/dev/null" {
                self.file("patch");
                self.created = true;
            } else {
                let path = strip_side_prefix(&raw).to_string();
                self.file(&path).old_path.get_or_insert(path);
            }
        } else if line.starts_with("+++ ") {
            let raw = parse_header_path(line);
            if raw == "/dev/null" {
                self.removed = true;
                let file = self.file("patch");
                if let Some(old) = &file.old_path {
                    file.path.clone_from(old);
                }
            } else {
                let path = strip_side_prefix(&raw).to_string();
                self.file(&path).path.clone_from(&path);
            }
        } else if line.starts_with("@@ ") {
            self.open_hunk(line);
        }
    }
}

/// The files of a patch. Lines are counted by the hunk headers, so a removed
/// line that reads `--- a/x` is never taken for a header.
pub fn split_patch(patch: &str) -> Vec<PatchFile> {
    if patch.is_empty() {
        return Vec::new();
    }
    let mut splitter = Splitter::default();
    let mut lines: Vec<&str> = patch.split('\n').collect();
    if lines.last() == Some(&"") {
        lines.pop();
    }
    for line in lines {
        splitter.line(line.strip_suffix('\r').unwrap_or(line));
    }
    splitter.finish();
    splitter.files
}

fn file_from_entry(entry: &PullRequestFileEntry) -> PatchFile {
    let patch = entry.patch.as_deref().unwrap_or_default();
    PatchFile {
        path: entry.filename.clone(),
        old_path: entry.previous_filename.clone(),
        status: match entry.status.as_str() {
            "added" => FileStatus::Added,
            "removed" => FileStatus::Deleted,
            "renamed" => FileStatus::Renamed,
            _ => FileStatus::Modified,
        },
        additions: entry.additions,
        deletions: entry.deletions,
        sha: entry.sha.clone(),
        hunks: split_patch(patch)
            .into_iter()
            .flat_map(|file| file.hunks)
            .collect(),
        missing: entry.patch.is_none(),
        ..Default::default()
    }
}

/// Adds a page of files. One already listed, and perhaps loaded, is kept.
pub fn append_files(files: &mut Vec<PatchFile>, entries: &[PullRequestFileEntry]) {
    let mut seen: BTreeSet<String> = files.iter().map(|file| file.path.clone()).collect();
    for entry in entries {
        if seen.insert(entry.filename.clone()) {
            files.push(file_from_entry(entry));
        }
    }
}

/// Fills in one file's lines. GitHub's own counts for it stay.
pub fn fill_file(files: &mut [PatchFile], loaded: &PullRequestFileDiff) {
    let parts = split_patch(&loaded.patch);
    let binary = parts.iter().any(|part| part.binary);
    for file in files
        .iter_mut()
        .filter(|file| file.path == loaded.file_path)
    {
        file.binary = binary;
        if binary {
            file.status = FileStatus::Binary;
        }
        file.hunks = parts.iter().flat_map(|part| part.hunks.clone()).collect();
        file.missing = false;
        file.cut_of = loaded.truncated.then_some(loaded.total_bytes);
    }
}

/// The side of a diff a comment is on.
#[derive(
    Clone, Copy, Debug, Default, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize,
)]
#[serde(rename_all = "snake_case")]
pub enum Side {
    Old,
    #[default]
    New,
    Ctx,
}

impl Side {
    /// GitHub has two sides; unchanged lines belong to the new one.
    pub fn is_left(self) -> bool {
        self == Self::Old
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RowKind {
    Header,
    Add,
    Del,
    Ctx,
    Meta,
    /// "Show more" under the last hunk.
    Footer,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Row {
    pub kind: RowKind,
    /// Without the patch's marker.
    pub text: String,
    pub old: Option<u64>,
    pub new: Option<u64>,
    pub hunk: usize,
    /// Fetched from the file, so GitHub takes no comment on it.
    pub revealed: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct HunkPlace {
    pub can_expand_above: bool,
    pub can_expand_below: bool,
    /// The first and last line of the new file now shown.
    pub new_start: u64,
    pub new_end: u64,
}

/// One row of the split layout.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SplitRow {
    Span(usize),
    Code {
        left: Option<usize>,
        right: Option<usize>,
    },
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct FileModel {
    pub rows: Vec<Row>,
    pub split: Vec<SplitRow>,
    pub hunks: Vec<HunkPlace>,
}

pub const EXPAND_STEP: u64 = 20;

/// Extra lines asked for around each hunk: above, below.
pub type Expanded = HashMap<usize, (u64, u64)>;

fn has_hidden_lines(file: &PatchFile) -> bool {
    let Some(first) = file.hunks.first() else {
        return false;
    };
    if file.status == FileStatus::Deleted || first.new_start == 0 {
        return false;
    }
    if file.status != FileStatus::Added || file.hunks.len() != 1 {
        return true;
    }
    let shown = first.lines.iter().filter(|line| line.new.is_some()).count();
    first.new_start > 1 || (shown as u64) < first.new_lines
}

pub fn file_lines(content: &str) -> Vec<String> {
    let mut lines: Vec<String> = content
        .split('\n')
        .map(|line| line.strip_suffix('\r').unwrap_or(line).to_string())
        .collect();
    if lines.last().is_some_and(String::is_empty) {
        lines.pop();
    }
    lines
}

/// The lines context is taken from: only a whole text file's.
pub fn context_lines(file: &PullRequestFileContent) -> Result<Vec<String>, String> {
    if file.is_binary {
        return Err(format!(
            "{} is binary and cannot expand text context.",
            file.path
        ));
    }
    if file.truncated {
        return Err(format!(
            "{} is too large to show more of its lines.",
            file.path
        ));
    }
    Ok(file_lines(&file.content))
}

impl FileModel {
    /// `content` is the whole new file, once it was fetched to show more of it.
    pub fn build(file: &PatchFile, content: Option<&[String]>, expanded: &Expanded) -> Self {
        let expandable = has_hidden_lines(file);
        let mut model = Self::default();
        let mut shown_to = 0;
        for (at, hunk) in file.hunks.iter().enumerate() {
            let (above, below) = expanded
                .get(&at)
                .copied()
                .filter(|_| expandable && content.is_some())
                .unwrap_or_default();
            let hidden_above = (hunk.new_start.saturating_sub(1)).saturating_sub(shown_to);
            let above = above.min(hidden_above);
            model.rows.push(Row {
                kind: RowKind::Header,
                text: hunk.header.clone(),
                old: None,
                new: None,
                hunk: at,
                revealed: false,
            });
            let revealed = |new: u64, old: Option<u64>| Row {
                kind: RowKind::Ctx,
                text: content
                    .and_then(|lines| lines.get(new as usize - 1))
                    .cloned()
                    .unwrap_or_default(),
                old: old.filter(|old| *old > 0),
                new: Some(new),
                hunk: at,
                revealed: true,
            };
            for offset in (1..=above).rev() {
                model.rows.push(revealed(
                    hunk.new_start - offset,
                    hunk.old_start.checked_sub(offset),
                ));
            }
            let mut ends = (
                hunk.old_start.saturating_sub(1),
                hunk.new_start.saturating_sub(1),
            );
            for line in &hunk.lines {
                ends = (line.old.unwrap_or(ends.0), line.new.unwrap_or(ends.1));
                model.rows.push(Row {
                    kind: match line.kind {
                        LineKind::Add => RowKind::Add,
                        LineKind::Del => RowKind::Del,
                        LineKind::Ctx => RowKind::Ctx,
                        LineKind::Meta => RowKind::Meta,
                    },
                    text: line.text.clone(),
                    old: line.old,
                    new: line.new,
                    hunk: at,
                    revealed: false,
                });
            }
            let next = file.hunks.get(at + 1);
            // The file's length is not known until it is fetched.
            let last = match (next, content) {
                (Some(next), _) => Some(next.new_start.saturating_sub(1)),
                (None, Some(lines)) => Some(lines.len() as u64),
                (None, None) => None,
            };
            let below = below.min(last.unwrap_or(ends.1).saturating_sub(ends.1));
            for offset in 1..=below {
                model
                    .rows
                    .push(revealed(ends.1 + offset, Some(ends.0 + offset)));
            }
            let new_end = ends.1 + below;
            let can_expand_below = expandable && last.is_none_or(|last| new_end < last);
            if next.is_none() && can_expand_below {
                model.rows.push(Row {
                    kind: RowKind::Footer,
                    text: String::new(),
                    old: None,
                    new: None,
                    hunk: at,
                    revealed: false,
                });
            }
            model.hunks.push(HunkPlace {
                can_expand_above: expandable && above < hidden_above,
                can_expand_below,
                new_start: hunk.new_start - above,
                new_end,
            });
            shown_to = shown_to.max(new_end);
        }
        model.split = split_rows(&model.rows);
        model
    }

    /// The row a line of the new file is on, or `None` when it is not shown.
    pub fn row_of(&self, line: u64, split: bool) -> Option<usize> {
        if !split {
            return self.rows.iter().position(|row| row.new == Some(line));
        }
        self.split.iter().position(|row| match row {
            SplitRow::Code {
                right: Some(right), ..
            } => self.rows[*right].new == Some(line),
            _ => false,
        })
    }

    /// The rows of `side` between two lines, as the patch wrote them.
    pub fn snippet(&self, side: Side, start: u64, end: u64) -> String {
        self.rows
            .iter()
            .filter(|row| {
                row.line_on(side)
                    .is_some_and(|line| (start..=end).contains(&line))
            })
            .map(Row::with_marker)
            .collect::<Vec<_>>()
            .join("\n")
    }
}

impl Row {
    /// The line a comment on this row would name, if it can have one.
    pub fn line_on(&self, side: Side) -> Option<u64> {
        if self.revealed {
            None
        } else if side.is_left() {
            self.old
        } else {
            self.new
        }
    }

    pub fn side(&self) -> Side {
        match self.kind {
            RowKind::Del => Side::Old,
            RowKind::Add => Side::New,
            _ => Side::Ctx,
        }
    }

    pub fn marker(&self) -> &'static str {
        match self.kind {
            RowKind::Add => "+",
            RowKind::Del => "-",
            RowKind::Ctx => " ",
            _ => "",
        }
    }

    pub fn with_marker(&self) -> String {
        format!("{}{}", self.marker(), self.text)
    }
}

/// Removed and added runs side by side.
fn split_rows(rows: &[Row]) -> Vec<SplitRow> {
    let run = |from: usize, kind: RowKind| -> Range<usize> {
        let len = rows[from..].iter().take_while(|r| r.kind == kind).count();
        from..from + len
    };
    let mut out = Vec::with_capacity(rows.len());
    let mut at = 0;
    while at < rows.len() {
        match rows[at].kind {
            RowKind::Ctx => {
                out.push(SplitRow::Code {
                    left: Some(at),
                    right: Some(at),
                });
                at += 1;
            }
            RowKind::Del | RowKind::Add => {
                let old = run(at, RowKind::Del);
                let new = run(old.end, RowKind::Add);
                for pair in 0..old.len().max(new.len()) {
                    out.push(SplitRow::Code {
                        left: old.clone().nth(pair),
                        right: new.clone().nth(pair),
                    });
                }
                at = new.end;
            }
            _ => {
                out.push(SplitRow::Span(at));
                at += 1;
            }
        }
    }
    out
}

/// The row a changed row is paired with, for marking the words that differ.
pub fn paired_row(model: &FileModel, row: usize) -> Option<usize> {
    let back = |mut at: usize, kind: RowKind| {
        while at > 0 && model.rows[at - 1].kind == kind {
            at -= 1;
        }
        at
    };
    let kind = model.rows.get(row)?.kind;
    let (old, new) = match kind {
        RowKind::Del => {
            let old = back(row, RowKind::Del);
            let len = model.rows[old..]
                .iter()
                .take_while(|r| r.kind == RowKind::Del)
                .count();
            (old, old + len)
        }
        RowKind::Add => {
            let new = back(row, RowKind::Add);
            (back(new, RowKind::Del), new)
        }
        _ => return None,
    };
    let (own, other, want) = if kind == RowKind::Del {
        (old, new, RowKind::Add)
    } else {
        (new, old, RowKind::Del)
    };
    let pair = other + (row - own);
    let in_run = kind == RowKind::Del || pair < new;
    (in_run
        && model.rows.get(pair)?.kind == want
        && model.rows[other..=pair].iter().all(|r| r.kind == want))
    .then_some(pair)
}

pub fn line_range(anchor: u64, target: u64) -> (u64, u64) {
    (anchor.min(target).max(1), anchor.max(target).max(1))
}

/// The next file not viewed yet, going round. `None` when there is no other.
pub fn step_unviewed(
    files: &[PatchFile],
    current: Option<&str>,
    viewed: &BTreeSet<String>,
    forward: bool,
) -> Option<usize> {
    let open = |at: &usize| !viewed.contains(&files[*at].path);
    let count = files.len();
    let Some(from) = current.and_then(|path| files.iter().position(|f| f.path == path)) else {
        let mut all = 0..count;
        return if forward {
            all.find(open)
        } else {
            all.rev().find(open)
        };
    };
    (1..count)
        .map(|step| {
            if forward {
                (from + step) % count
            } else {
                (from + count - step) % count
            }
        })
        .find(open)
}

pub fn annotation_tone(level: &str) -> Tone {
    match level {
        "failure" => Tone::Danger,
        "warning" => Tone::Warn,
        _ => Tone::Neutral,
    }
}

pub fn worst_tone(annotations: &[CheckRunAnnotation]) -> Tone {
    let has = |tone| {
        annotations
            .iter()
            .any(|a| annotation_tone(&a.annotation_level) == tone)
    };
    if has(Tone::Danger) {
        Tone::Danger
    } else if has(Tone::Warn) {
        Tone::Warn
    } else {
        Tone::Neutral
    }
}

pub fn annotations_by_path(
    annotations: &[CheckRunAnnotation],
) -> BTreeMap<String, Vec<CheckRunAnnotation>> {
    let mut out: BTreeMap<String, Vec<CheckRunAnnotation>> = BTreeMap::new();
    for annotation in annotations.iter().filter(|a| !a.path.is_empty()) {
        out.entry(annotation.path.clone())
            .or_default()
            .push(annotation.clone());
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn line(kind: LineKind, old: u64, new: u64, text: &str) -> PatchLine {
        PatchLine {
            kind,
            old: (old > 0).then_some(old),
            new: (new > 0).then_some(new),
            text: text.into(),
        }
    }

    const MANY: &str = r#"diff --git a/src/app.ts b/src/app.ts
index 1111111..2222222 100644
--- a/src/app.ts
+++ b/src/app.ts
@@ -10,3 +10,4 @@ export function run() {
   const a = 1;
-  return a;
+  const b = 2;
+  return a + b;
 }
diff --git a/docs/old.md b/docs/new.md
similarity index 100%
rename from docs/old.md
rename to docs/new.md
diff --git a/added.txt b/added.txt
new file mode 100644
--- /dev/null
+++ b/added.txt
@@ -0,0 +1,2 @@
+hello
+world
\ No newline at end of file
diff --git a/removed.txt b/removed.txt
deleted file mode 100644
--- a/removed.txt
+++ /dev/null
@@ -1 +0,0 @@
-gone
diff --git a/logo.png b/logo.png
Binary files a/logo.png and b/logo.png differ
"#;

    #[test]
    fn a_patch_is_split_into_its_files() {
        assert!(split_patch("").is_empty());
        let files = split_patch(MANY);
        let shape: Vec<_> = files
            .iter()
            .map(|f| (f.path.as_str(), f.status, f.additions, f.deletions))
            .collect();
        assert_eq!(
            shape,
            [
                ("src/app.ts", FileStatus::Modified, 2, 1),
                ("docs/new.md", FileStatus::Renamed, 0, 0),
                ("added.txt", FileStatus::Added, 2, 0),
                ("removed.txt", FileStatus::Deleted, 0, 1),
                ("logo.png", FileStatus::Binary, 0, 0),
            ]
        );
        assert_eq!(
            files[0].hunks[0].lines,
            [
                line(LineKind::Ctx, 10, 10, "  const a = 1;"),
                line(LineKind::Del, 11, 0, "  return a;"),
                line(LineKind::Add, 0, 11, "  const b = 2;"),
                line(LineKind::Add, 0, 12, "  return a + b;"),
                line(LineKind::Ctx, 12, 13, "}"),
            ]
        );
        assert_eq!(files[0].sha, "2222222");
        assert_eq!(files[1].old_path.as_deref(), Some("docs/old.md"));
        assert_eq!(files[2].hunks[0].lines[2].kind, LineKind::Meta);
        assert!(files[4].binary);
    }

    #[test]
    fn odd_paths_and_bare_headers_are_read() {
        let spaced = split_patch("diff --git \"a/dir with b/file.ts\" \"b/dir with b/file.ts\"\n--- \"a/dir with b/file.ts\"\n+++ \"b/dir with b/file.ts\"\n@@ -1 +1 @@\n-a\n+b");
        assert_eq!(spaced[0].path, "dir with b/file.ts");
        assert_eq!((spaced[0].additions, spaced[0].deletions), (1, 1));
        let bare = split_patch("diff --git \"a/caf\\303\\251.ts\" \"b/caf\\303\\251.ts\"\n--- \"a/caf\\303\\251.ts\"\n+++ \"b/caf\\303\\251.ts\"\n@@ -1,3 +1,3 @@\n a\n\n-b\n+c\n--- a/plain-one.txt\n+++ /dev/null\n@@ -1 +0,0 @@\n-old\n--- /dev/null\n+++ b/plain-two.txt\n@@ -0,0 +1,2 @@\n+first\n+second\n");
        assert_eq!(bare[0].path, "café.ts");
        assert_eq!(
            bare[0].hunks[0].lines,
            [
                line(LineKind::Ctx, 1, 1, "a"),
                line(LineKind::Ctx, 2, 2, ""),
                line(LineKind::Del, 3, 0, "b"),
                line(LineKind::Add, 0, 3, "c"),
            ]
        );
        assert_eq!(
            (bare[1].path.as_str(), bare[1].status),
            ("plain-one.txt", FileStatus::Deleted)
        );
        assert_eq!(
            (bare[2].path.as_str(), bare[2].additions),
            ("plain-two.txt", 2)
        );
    }

    const HEAD: &str =
        "diff --git a/src/a.ts b/src/a.ts\nindex 1..2 100644\n--- a/src/a.ts\n+++ b/src/a.ts\n";

    fn entry(filename: &str, patch: Option<&str>) -> PullRequestFileEntry {
        PullRequestFileEntry {
            filename: filename.into(),
            status: "modified".into(),
            additions: 1,
            deletions: 1,
            patch: patch.map(str::to_string),
            ..Default::default()
        }
    }

    const LISTED: &str =
        "@@ -10,2 +10,2 @@ fn\n keep\n--- old rule\n+++ new rule\n\\ No newline at end of file";

    #[test]
    fn a_listed_file_reads_as_it_does_in_the_whole_patch() {
        let listed = file_from_entry(&entry("src/a.ts", Some(LISTED)));
        assert_eq!(
            listed.hunks,
            split_patch(&format!("{HEAD}{LISTED}"))[0].hunks
        );
        assert_eq!(
            listed.hunks[0].lines[2],
            line(LineKind::Add, 0, 11, "++ new rule")
        );
        let removed = PullRequestFileEntry {
            status: "removed".into(),
            ..entry("a", None)
        };
        assert_eq!(file_from_entry(&removed).status, FileStatus::Deleted);
    }

    #[test]
    fn pages_add_files_and_keep_what_was_loaded() {
        let mut files = Vec::new();
        append_files(
            &mut files,
            &[entry("src/a.ts", Some(LISTED)), entry("big.ts", None)],
        );
        assert!(files[1].missing);
        let mut diff = PullRequestFileDiff {
            file_path: "big.ts".into(),
            patch: format!("{HEAD}@@ -1 +1 @@\n-a\n+b"),
            truncated: true,
            total_bytes: 9,
            found: true,
            ..Default::default()
        };
        fill_file(&mut files, &diff);
        append_files(
            &mut files,
            &[entry("big.ts", None), entry("last.ts", Some(LISTED))],
        );
        let paths: Vec<_> = files.iter().map(|f| f.path.as_str()).collect();
        assert_eq!(paths, ["src/a.ts", "big.ts", "last.ts"]);
        assert!(!files[1].missing);
        assert_eq!((files[1].hunks.len(), files[1].cut_of), (1, Some(9)));
        diff.patch =
            "diff --git a/big.ts b/big.ts\nBinary files a/big.ts and b/big.ts differ\n".into();
        fill_file(&mut files, &diff);
        assert!(files[1].binary && files[1].hunks.is_empty());
    }

    fn model(patch: &str, content: Option<&[String]>, expanded: &[(usize, u64, u64)]) -> FileModel {
        let expanded = expanded.iter().map(|(at, a, b)| (*at, (*a, *b))).collect();
        FileModel::build(&split_patch(patch)[0], content, &expanded)
    }

    fn strings(lines: &[&str]) -> Vec<String> {
        lines.iter().map(|l| l.to_string()).collect()
    }

    #[test]
    fn a_long_file_is_built_whole() {
        let mut patch =
            "diff --git a/h.ts b/h.ts\n--- /dev/null\n+++ b/h.ts\n@@ -0,0 +1,2500 @@\n".to_string();
        for i in 1..=2500 {
            patch.push_str(&format!("+line_{i}\n"));
        }
        let model = model(&patch, None, &[]);
        assert_eq!(model.rows.len(), 2501);
        assert_eq!(model.split.len(), 2501);
        assert_eq!(model.rows[2400].text, "line_2400");
    }

    #[test]
    fn a_hunk_expands_into_the_file_around_it() {
        let lines: Vec<String> = (1..=12).map(|i| format!("line {i}")).collect();
        let patch = "diff --git a/d.ts b/d.ts\n--- a/d.ts\n+++ b/d.ts\n@@ -5,3 +5,3 @@\n line 5\n-old 6\n+new 6\n line 7";
        let model = model(patch, Some(&lines), &[(0, 2, 3)]);
        let shown: Vec<_> = model
            .rows
            .iter()
            .filter(|r| r.kind == RowKind::Ctx)
            .filter_map(|r| r.new)
            .collect();
        assert_eq!(shown, [3, 4, 5, 7, 8, 9, 10]);
        assert!(model.hunks[0].can_expand_above && model.hunks[0].can_expand_below);
        assert_eq!((model.hunks[0].new_start, model.hunks[0].new_end), (3, 10));
    }

    #[test]
    fn two_hunks_have_their_own_bounds() {
        let model = model("diff --git a/m.ts b/m.ts\n--- a/m.ts\n+++ b/m.ts\n@@ -1,2 +1,2 @@\n-a\n+b\n c\n@@ -10,2 +10,2 @@\n d\n-e\n+f\n\\ No newline at end of file", None, &[]);
        assert!(!model.hunks[0].can_expand_above && model.hunks[0].can_expand_below);
        assert!(model.hunks[1].can_expand_above);
        assert!(model.rows.iter().any(|r| r.kind == RowKind::Meta));
        assert_eq!(model.rows.last().unwrap().kind, RowKind::Footer);
    }

    #[test]
    fn a_file_shown_whole_offers_no_more() {
        let deleted = "diff --git a/x.ts b/x.ts\ndeleted file mode 100644\n--- a/x.ts\n+++ /dev/null\n@@ -1,2 +0,0 @@\n-one\n-two";
        let added = "diff --git a/x.ts b/x.ts\nnew file mode 100644\n--- /dev/null\n+++ b/x.ts\n@@ -0,0 +1,2 @@\n+one\n+two";
        for patch in [deleted, added] {
            for model in [
                model(patch, None, &[]),
                model(patch, Some(&strings(&["one", "two"])), &[(0, 20, 20)]),
            ] {
                assert!(!model.hunks[0].can_expand_above && !model.hunks[0].can_expand_below);
                assert!(model
                    .rows
                    .iter()
                    .all(|r| r.kind != RowKind::Ctx && r.kind != RowKind::Footer));
            }
        }
        let cut = added.replace("+1,2 @@", "+1,3 @@");
        assert!(model(&cut, None, &[]).hunks[0].can_expand_below);
    }

    const COMMENTED: &str = "diff --git a/x.ts b/x.ts\n--- a/x.ts\n+++ b/x.ts\n@@ -1,3 +1,4 @@\n+one\n+two\n keep\n-gone\n last";

    #[test]
    fn a_comment_names_a_line_of_its_side() {
        let model = model(COMMENTED, None, &[]);
        let row = |text: &str| model.rows.iter().find(|r| r.text == text).unwrap();
        assert_eq!(row("keep").line_on(Side::Ctx), Some(3));
        assert_eq!(row("keep").line_on(Side::Old), Some(1));
        assert_eq!(row("one").line_on(Side::Old), None);
        assert_eq!(row("gone").line_on(Side::New), None);
        assert_eq!(model.snippet(Side::New, 2, 4), "+two\n keep\n last");
        assert_eq!(model.snippet(Side::Old, 1, 2), " keep\n-gone");
        assert_eq!(line_range(13, 11), (11, 13));
    }

    #[test]
    fn a_revealed_row_takes_no_comment() {
        let lines = strings(&["1", "2", "three", "4", "5", "6", "7", "eight", "9"]);
        let model = model("diff --git a/x.ts b/x.ts\n--- a/x.ts\n+++ b/x.ts\n@@ -3 +3 @@\n-3\n+three\n@@ -8 +8 @@\n-8\n+eight", Some(&lines), &[(0, 1, 1), (1, 0, 1)]);
        let code: Vec<_> = model
            .rows
            .iter()
            .filter(|r| r.kind != RowKind::Header)
            .map(|r| (r.with_marker(), r.hunk, r.revealed))
            .collect();
        let expected = [
            (" 2", 0, true),
            ("-3", 0, false),
            ("+three", 0, false),
            (" 4", 0, true),
            ("-8", 1, false),
            ("+eight", 1, false),
            (" 9", 1, true),
        ];
        assert_eq!(code, expected.map(|(t, h, r)| (t.to_string(), h, r)));
        for row in model.rows.iter().filter(|r| r.revealed) {
            assert_eq!(
                (row.line_on(Side::Ctx), row.line_on(Side::Old)),
                (None, None)
            );
        }
        assert_eq!(model.snippet(Side::New, 1, 9), "+three\n+eight");
    }

    #[test]
    fn context_comes_only_from_a_whole_text_file() {
        let file = |is_binary, truncated| PullRequestFileContent {
            path: "a.txt".into(),
            content: "one\r\ntwo\n".into(),
            is_binary,
            truncated,
            ..Default::default()
        };
        assert_eq!(context_lines(&file(false, false)).unwrap(), ["one", "two"]);
        assert!(context_lines(&file(false, true))
            .unwrap_err()
            .contains("too large"));
        assert!(context_lines(&file(true, false))
            .unwrap_err()
            .contains("is binary"));
    }

    #[test]
    fn changed_rows_are_paired_within_their_block() {
        let model = model(
            "diff --git a/x b/x\n--- a/x\n+++ b/x\n@@ -1,3 +1,3 @@\n-a\n-b\n+A\n keep\n+new\n",
            None,
            &[],
        );
        assert_eq!(paired_row(&model, 1), Some(3));
        assert_eq!(paired_row(&model, 3), Some(1));
        for none in [0, 2, 4, 5, 99] {
            assert_eq!(paired_row(&model, none), None, "{none}");
        }
        assert_eq!(
            model.split[1..],
            [
                SplitRow::Code {
                    left: Some(1),
                    right: Some(3)
                },
                SplitRow::Code {
                    left: Some(2),
                    right: None
                },
                SplitRow::Code {
                    left: Some(4),
                    right: Some(4)
                },
                SplitRow::Code {
                    left: None,
                    right: Some(5)
                },
                SplitRow::Span(6),
            ]
        );
    }

    #[test]
    fn stepping_skips_viewed_files_and_goes_round() {
        let files: Vec<PatchFile> = ["a", "b", "c", "d"]
            .iter()
            .map(|path| PatchFile {
                path: path.to_string(),
                ..Default::default()
            })
            .collect();
        let viewed = |paths: &[&str]| paths.iter().map(|p| p.to_string()).collect();
        let step = |from, done: &[&str], forward| {
            step_unviewed(&files, Some(from), &viewed(done), forward)
                .map(|at| files[at].path.clone())
        };
        assert_eq!(step("a", &["b", "d"], true).as_deref(), Some("c"));
        assert_eq!(step("c", &["b", "d"], true).as_deref(), Some("a"));
        assert_eq!(step("c", &["b", "d"], false).as_deref(), Some("a"));
        assert_eq!(step("a", &["b", "d"], false).as_deref(), Some("c"));
        assert_eq!(step("a", &["a", "b", "c", "d"], true), None);
        assert_eq!(step("a", &["b", "c", "d"], true), None);
        assert_eq!(step_unviewed(&files, None, &viewed(&["d"]), false), Some(2));
        assert_eq!(step_unviewed(&[], None, &viewed(&[]), true), None);
    }

    fn note(path: &str, start_line: u64, level: &str) -> CheckRunAnnotation {
        CheckRunAnnotation {
            path: path.into(),
            start_line,
            annotation_level: level.into(),
            ..Default::default()
        }
    }

    #[test]
    fn an_annotation_sits_on_the_new_line() {
        let model = model("diff --git a/a.ts b/a.ts\n--- a/a.ts\n+++ b/a.ts\n@@ -4,3 +4,3 @@\n four\n-old five\n+five\n six\n", None, &[]);
        assert_eq!(model.rows[model.row_of(5, false).unwrap()].text, "five");
        let SplitRow::Code {
            right: Some(right), ..
        } = model.split[model.row_of(5, true).unwrap()]
        else {
            panic!("no code row")
        };
        assert_eq!(model.rows[right].text, "five");
        assert_eq!(
            (model.row_of(40, false), model.row_of(40, true)),
            (None, None)
        );
    }

    #[test]
    fn annotations_are_grouped_and_the_worst_wins() {
        let grouped = annotations_by_path(&[
            note("a.ts", 1, "failure"),
            note("", 1, "failure"),
            note("b.ts", 1, "failure"),
            note("a.ts", 2, "failure"),
        ]);
        assert_eq!((grouped.len(), grouped["a.ts"].len()), (2, 2));
        let (notice, warning, failure) = (
            note("a", 1, "notice"),
            note("a", 1, "warning"),
            note("a", 1, "failure"),
        );
        assert_eq!(worst_tone(&[notice.clone(), warning.clone()]), Tone::Warn);
        assert_eq!(worst_tone(&[warning, failure]), Tone::Danger);
        assert_eq!(worst_tone(&[notice]), Tone::Neutral);
    }
}
