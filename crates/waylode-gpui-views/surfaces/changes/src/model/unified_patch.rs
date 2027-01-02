// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! A patch of many files, split for the folding list. Ported from
//! `src/lib/diff/unifiedPatch.ts` and `src/lib/diff/lineSelection.ts`.

use waylode_gpui_views::diff::git_paths::{decode_quoted_git_path, is_dev_null};

use super::patch_builder::read_hunk_header;
use super::review_comments::Side;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PatchLineKind {
    Add,
    Del,
    Context,
    Meta,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PatchLine {
    pub kind: PatchLineKind,
    pub old_line: Option<u32>,
    pub new_line: Option<u32>,
    pub text: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PatchHunk {
    pub header: String,
    pub old_start: u32,
    pub new_start: u32,
    pub lines: Vec<PatchLine>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum PatchFileStatus {
    Added,
    Deleted,
    Renamed,
    Binary,
    #[default]
    Modified,
}

impl PatchFileStatus {
    pub fn label(self) -> &'static str {
        match self {
            Self::Added => "added",
            Self::Deleted => "deleted",
            Self::Renamed => "renamed",
            Self::Binary => "binary",
            Self::Modified => "modified",
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PatchFile {
    pub path: String,
    pub old_path: Option<String>,
    pub status: PatchFileStatus,
    pub additions: usize,
    pub deletions: usize,
    pub binary: bool,
    /// The blob of the new side, when the patch names one.
    pub sha: Option<String>,
    pub hunks: Vec<PatchHunk>,
}

impl PatchFile {
    pub fn lines(&self) -> impl Iterator<Item = &PatchLine> {
        self.hunks.iter().flat_map(|hunk| &hunk.lines)
    }

    pub fn line_count(&self) -> usize {
        self.hunks.iter().map(|hunk| hunk.lines.len()).sum()
    }
}

fn unquote(raw: &str) -> String {
    let raw = raw.trim();
    match raw.strip_prefix('"').and_then(|r| r.strip_suffix('"')) {
        Some(inner) => decode_quoted_git_path(inner),
        None => raw.to_string(),
    }
}

fn side_path(raw: &str, prefix: &str) -> String {
    let path = unquote(raw);
    path.strip_prefix(prefix).unwrap_or(&path).to_string()
}

fn header_paths(line: &str) -> Option<(String, String)> {
    let rest = line.strip_prefix("diff --git ")?.trim();
    let (old, new) = if rest.starts_with('"') && rest[1..].contains("\" ") {
        rest.split_at(rest[1..].find("\" ")? + 2)
    } else if let Some(at) = rest.find(" b/").filter(|at| *at > 0) {
        rest.split_at(at)
    } else {
        rest.split_once(char::is_whitespace)?
    };
    Some((side_path(old, "a/"), side_path(new, "b/")))
}

#[derive(Default)]
struct Reader {
    files: Vec<PatchFile>,
    current: Option<PatchFile>,
    created: bool,
    deleted: bool,
    renamed: (Option<String>, Option<String>),
}

impl Reader {
    fn finish(&mut self) {
        let created = std::mem::take(&mut self.created);
        let deleted = std::mem::take(&mut self.deleted);
        let renamed = std::mem::take(&mut self.renamed);
        let Some(mut file) = self.current.take() else {
            return;
        };
        if file.binary {
            file.status = PatchFileStatus::Binary;
        } else if let (Some(from), Some(to)) = renamed {
            if from != to {
                file.status = PatchFileStatus::Renamed;
                file.old_path = Some(from);
                file.path = to;
            }
        } else if deleted {
            file.status = PatchFileStatus::Deleted;
        } else if created {
            file.status = PatchFileStatus::Added;
        }
        self.files.push(file);
    }

    fn file(&mut self) -> &mut PatchFile {
        self.current.get_or_insert_with(|| PatchFile {
            path: "patch".into(),
            ..PatchFile::default()
        })
    }
}

/// Splits a unified patch into files. Counts in the hunk headers say where a
/// hunk ends, so a removed line that reads `-- a/x` is not taken for a header.
pub fn split_unified_patch(patch: &str) -> Vec<PatchFile> {
    let mut read = Reader::default();
    if patch.is_empty() {
        return Vec::new();
    }
    // Next numbers and rows left on each side of the open hunk.
    let mut open: Option<[u32; 4]> = None;
    for raw in patch.split('\n') {
        let line = raw.strip_suffix('\r').unwrap_or(raw);
        if line.starts_with("diff --git ") {
            read.finish();
            open = None;
            let (old, new) = header_paths(line).unwrap_or(("patch".into(), "patch".into()));
            read.current = Some(PatchFile {
                old_path: (old != new).then_some(old),
                path: new,
                ..PatchFile::default()
            });
            continue;
        }
        if let Some([mut old, mut new, mut old_left, mut new_left]) = open {
            if line.starts_with('\\') {
                push(&mut read, PatchLineKind::Meta, None, None, line);
                continue;
            }
            let kind = match line.as_bytes().first() {
                _ if old_left == 0 && new_left == 0 => None,
                Some(b'+') => Some(PatchLineKind::Add),
                Some(b'-') => Some(PatchLineKind::Del),
                Some(b' ') | None => Some(PatchLineKind::Context),
                _ => None,
            };
            if let Some(kind) = kind {
                let text = line.get(1..).unwrap_or_default();
                let old_no = (kind != PatchLineKind::Add).then_some(old);
                let new_no = (kind != PatchLineKind::Del).then_some(new);
                push(&mut read, kind, old_no, new_no, text);
                if old_no.is_some() {
                    (old, old_left) = (old.saturating_add(1), old_left.saturating_sub(1));
                }
                if new_no.is_some() {
                    (new, new_left) = (new.saturating_add(1), new_left.saturating_sub(1));
                }
                let file = read.file();
                file.additions += usize::from(kind == PatchLineKind::Add);
                file.deletions += usize::from(kind == PatchLineKind::Del);
                open = Some([old, new, old_left, new_left]);
                continue;
            }
            open = None;
        }
        header_line(&mut read, &mut open, line);
    }
    read.finish();
    read.files
}

fn push(read: &mut Reader, kind: PatchLineKind, old: Option<u32>, new: Option<u32>, text: &str) {
    if let Some(hunk) = read.file().hunks.last_mut() {
        hunk.lines.push(PatchLine {
            kind,
            old_line: old,
            new_line: new,
            text: text.to_string(),
        });
    }
}

fn header_line(read: &mut Reader, open: &mut Option<[u32; 4]>, line: &str) {
    if let Some(ids) = line.strip_prefix("index ") {
        let new = ids.trim_start().split_once("..").map(|(_, new)| new);
        let id = new
            .and_then(|new| new.split(' ').next())
            .unwrap_or_default();
        if id.bytes().any(|b| b != b'0') && id.bytes().all(|b| b.is_ascii_hexdigit()) {
            read.file().sha = Some(id.to_string());
        }
    } else if line.starts_with("new file mode ") {
        read.file();
        read.created = true;
    } else if line.starts_with("deleted file mode ") {
        read.file();
        read.deleted = true;
    } else if let Some(from) = line.strip_prefix("rename from ") {
        read.file();
        read.renamed.0 = Some(unquote(from));
    } else if let Some(to) = line.strip_prefix("rename to ") {
        read.file();
        read.renamed.1 = Some(unquote(to));
    } else if line == "GIT binary patch"
        || (line.starts_with("Binary files ") && line.ends_with(" differ"))
    {
        read.file().binary = true;
    } else if let Some(from) = line.strip_prefix("--- ") {
        if read.current.as_ref().is_some_and(|f| !f.hunks.is_empty()) {
            read.finish();
        }
        let from = side_path(from, "a/");
        let fresh = read.current.is_none();
        if is_dev_null(&from) {
            read.file();
            read.created = true;
            return;
        }
        let file = read.file();
        if fresh {
            file.path.clone_from(&from);
        }
        file.old_path.get_or_insert(from);
    } else if let Some(to) = line.strip_prefix("+++ ") {
        let to = side_path(to, "b/");
        if is_dev_null(&to) {
            read.deleted = true;
            let file = read.file();
            if let Some(old) = file.old_path.clone() {
                file.path = old;
            }
        } else {
            read.file().path = to;
        }
    } else if line.starts_with("@@ ") {
        if let Some(n) = read_hunk_header(line) {
            *open = Some([n.old_start, n.new_start, n.old_lines, n.new_lines]);
            read.file().hunks.push(PatchHunk {
                header: line.to_string(),
                old_start: n.old_start,
                new_start: n.new_start,
                lines: Vec::new(),
            });
        }
    }
}

/// The two ends of a selection, in order and never below 1.
pub fn line_range(a: u32, b: u32) -> (u32, u32) {
    (a.min(b).max(1), a.max(b).max(1))
}

/// A row's number on a side; `None` when it is not on that side.
pub fn line_number(line: &PatchLine, side: Side) -> Option<u32> {
    match side {
        Side::Old if line.kind != PatchLineKind::Add => line.old_line,
        Side::New | Side::Ctx if line.kind != PatchLineKind::Del => line.new_line.or(line.old_line),
        _ => None,
    }
}

pub fn range_snippet<'a>(
    lines: impl IntoIterator<Item = &'a PatchLine>,
    side: Side,
    start: u32,
    end: u32,
) -> String {
    let rows: Vec<String> = lines
        .into_iter()
        .filter(|line| line_number(line, side).is_some_and(|n| (start..=end).contains(&n)))
        .map(|line| {
            let sign = match line.kind {
                PatchLineKind::Add => '+',
                PatchLineKind::Del => '-',
                _ => ' ',
            };
            format!("{sign} {}", line.text)
        })
        .collect();
    rows.join("\n")
}

pub fn format_line_range(path: &str, start: u32, end: u32) -> String {
    if end > start {
        format!("{path}:{start}-{end}")
    } else {
        format!("{path}:{start}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    type Row<'a> = (PatchLineKind, Option<u32>, Option<u32>, &'a str);

    fn rows(file: &PatchFile) -> Vec<Row<'_>> {
        file.lines()
            .map(|l| (l.kind, l.old_line, l.new_line, l.text.as_str()))
            .collect()
    }

    use PatchLineKind::{Add, Context, Del, Meta};

    #[test]
    fn each_kind_of_file_is_read_with_its_line_numbers() {
        assert!(split_unified_patch("").is_empty());
        let patch = "diff --git a/src/app.ts b/src/app.ts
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
\\ No newline at end of file
diff --git a/removed.txt b/removed.txt
deleted file mode 100644
--- a/removed.txt
+++ /dev/null
@@ -1 +0,0 @@
-gone
diff --git a/logo.png b/logo.png
Binary files a/logo.png and b/logo.png differ
";
        let files = split_unified_patch(patch);
        let summary: Vec<_> = files
            .iter()
            .map(|f| (f.path.as_str(), f.status.label(), f.additions, f.deletions))
            .collect();
        assert_eq!(
            summary,
            [
                ("src/app.ts", "modified", 2, 1),
                ("docs/new.md", "renamed", 0, 0),
                ("added.txt", "added", 2, 0),
                ("removed.txt", "deleted", 0, 1),
                ("logo.png", "binary", 0, 0),
            ]
        );
        assert_eq!(files[0].sha.as_deref(), Some("2222222"));
        assert_eq!(files[1].old_path.as_deref(), Some("docs/old.md"));
        assert_eq!(
            rows(&files[0]),
            [
                (Context, Some(10), Some(10), "  const a = 1;"),
                (Del, Some(11), None, "  return a;"),
                (Add, None, Some(11), "  const b = 2;"),
                (Add, None, Some(12), "  return a + b;"),
                (Context, Some(12), Some(13), "}"),
            ]
        );
        assert_eq!(
            rows(&files[2])[2],
            (Meta, None, None, "\\ No newline at end of file")
        );
    }

    #[test]
    fn names_with_spaces_quotes_and_bytes_are_whole() {
        let quoted = "diff --git \"a/dir with b/file.ts\" \"b/dir with b/file.ts\"\n--- \"a/dir with b/file.ts\"\n+++ \"b/dir with b/file.ts\"\n@@ -1 +1 @@\n-a\n+b";
        let files = split_unified_patch(quoted);
        assert_eq!(files.len(), 1);
        assert_eq!(
            (files[0].path.as_str(), files[0].additions),
            ("dir with b/file.ts", 1)
        );
        let patch = "diff --git \"a/caf\\303\\251.ts\" \"b/caf\\303\\251.ts\"
--- \"a/caf\\303\\251.ts\"
+++ \"b/caf\\303\\251.ts\"
@@ -1,3 +1,3 @@
 a

-b
+c
--- a/plain-one.txt
+++ /dev/null
@@ -1 +0,0 @@
-old
--- /dev/null
+++ b/plain-two.txt
@@ -0,0 +1,2 @@
+first
+second
";
        let files = split_unified_patch(patch);
        let summary: Vec<_> = files
            .iter()
            .map(|f| (f.path.as_str(), f.status.label()))
            .collect();
        assert_eq!(
            summary,
            [
                ("café.ts", "modified"),
                ("plain-one.txt", "deleted"),
                ("plain-two.txt", "added")
            ]
        );
        // A blank context line that lost its space is still a line.
        assert_eq!(rows(&files[0])[1], (Context, Some(2), Some(2), ""));
        assert_eq!(rows(&files[0])[3], (Add, None, Some(3), "c"));
    }

    #[test]
    fn a_removed_line_that_looks_like_a_header_stays_a_line() {
        let files = split_unified_patch("--- a/x\n+++ b/x\n@@ -1,2 +1,1 @@\n--- a/y\n keep\n");
        assert_eq!(files.len(), 1);
        assert_eq!(rows(&files[0])[0], (Del, Some(1), None, "-- a/y"));
    }

    #[test]
    fn a_range_is_ordered_and_quotes_one_side() {
        assert_eq!(line_range(13, 11), (11, 13));
        assert_eq!(line_range(0, 0), (1, 1));
        let patch = "--- a/src/calc.ts\n+++ b/src/calc.ts\n@@ -10,3 +10,5 @@ fn\n   const base = 1;\n-  return x + base;\n+  const clamped = 0;\n+  const doubled = 2;\n+  return doubled;\n }";
        let file = &split_unified_patch(patch)[0];
        let removed = file.lines().nth(1).expect("row");
        assert_eq!(line_number(removed, Side::Old), Some(11));
        assert_eq!(line_number(removed, Side::New), None);
        assert_eq!(
            range_snippet(file.lines(), Side::New, 10, 12),
            "    const base = 1;\n+   const clamped = 0;\n+   const doubled = 2;"
        );
        assert_eq!(
            format_line_range("src/calc.ts", 10, 13),
            "src/calc.ts:10-13"
        );
        assert_eq!(format_line_range("src/calc.ts", 11, 11), "src/calc.ts:11");
    }
}
