// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Finds a diff of Git LFS pointers. Ported from `src/lib/diff/lfsPointer.ts`,
//! with the progress wording of `src/lib/repos/lfs.ts`.

use waylode_gpui_views::diff::parse::{LineKind, ParsedDiff};

use crate::wire::RepoTaskProgressEvent;

const VERSION_LINE: &str = "version https://git-lfs.github.com/spec/v1";
const MAX_POINTER_LINES: usize = 32;
/// The largest size a JavaScript number holds exactly, as in the web view.
const MAX_SIZE: u64 = (1 << 53) - 1;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LfsPointer {
    pub oid: String,
    pub size: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LfsPointerDiff {
    pub old: Option<LfsPointer>,
    pub new: Option<LfsPointer>,
}

impl LfsPointerDiff {
    pub fn kind(&self) -> &'static str {
        match (&self.old, &self.new) {
            (Some(_), Some(_)) => "Modified",
            (None, _) => "Added",
            (_, None) => "Deleted",
        }
    }
}

pub fn is_valid_oid(oid: &str) -> bool {
    oid.len() == 64 && oid.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

fn is_extension_line(line: &str) -> bool {
    let Some((key, value)) = line
        .strip_prefix("ext-")
        .and_then(|rest| rest.split_once(' '))
    else {
        return false;
    };
    let Some((number, name)) = key.split_once('-') else {
        return false;
    };
    !number.is_empty()
        && number.bytes().all(|b| b.is_ascii_digit())
        && !name.is_empty()
        && name
            .bytes()
            .all(|b| matches!(b, b'a'..=b'z' | b'0'..=b'9' | b'.' | b'-'))
        && !value.is_empty()
        && !value.contains(char::is_whitespace)
}

pub fn parse_pointer(lines: &[&str]) -> Option<LfsPointer> {
    if lines.len() > MAX_POINTER_LINES {
        return None;
    }
    let mut lines = lines
        .iter()
        .map(|line| line.strip_suffix('\r').unwrap_or(line))
        .filter(|line| !line.is_empty());
    if lines.next() != Some(VERSION_LINE) {
        return None;
    }
    let (mut oid, mut size) = (None, None);
    for line in lines {
        if let Some(value) = line.strip_prefix("oid sha256:") {
            if oid.is_some() || !is_valid_oid(value) {
                return None;
            }
            oid = Some(value.to_string());
        } else if let Some(value) = line.strip_prefix("size ") {
            let plain = value.bytes().all(|b| b.is_ascii_digit())
                && (value == "0" || !value.starts_with('0'));
            let value = value
                .parse()
                .ok()
                .filter(|size| plain && *size <= MAX_SIZE)?;
            if size.replace(value).is_some() {
                return None;
            }
        } else if !is_extension_line(line) {
            return None;
        }
    }
    Some(LfsPointer {
        oid: oid?,
        size: size?,
    })
}

/// The pointers a one-file diff changes. `None` for everything else, and for a
/// diff of ordinary text that is known at its first line.
pub fn detect_pointer_diff(diff: &ParsedDiff) -> Option<LfsPointerDiff> {
    let (mut old, mut new) = (Vec::new(), Vec::new());
    let mut files = 0;
    for (at, line) in diff.lines.iter().enumerate() {
        let sides: &mut [&mut Vec<&str>] = match line.kind {
            LineKind::Meta => {
                files += usize::from(diff.content(at).starts_with("diff --git "));
                if files > 1 {
                    return None;
                }
                continue;
            }
            LineKind::Header => continue,
            LineKind::Binary => return None,
            LineKind::Context => &mut [&mut old, &mut new],
            LineKind::Del => &mut [&mut old],
            LineKind::Add => &mut [&mut new],
        };
        let body = diff.body(at);
        for side in sides {
            if side.is_empty() && body.strip_suffix('\r').unwrap_or(body) != VERSION_LINE
                || side.len() == MAX_POINTER_LINES
            {
                return None;
            }
            side.push(body);
        }
    }
    let side = |lines: &[&str]| match lines {
        [] => Some(None),
        lines => parse_pointer(lines).map(Some),
    };
    let (old, new) = (side(&old)?, side(&new)?);
    (old.is_some() || new.is_some()).then_some(LfsPointerDiff { old, new })
}

pub fn transfer_bytes(bytes: u64) -> String {
    let kib = bytes as f64 / 1024.0;
    let scaled = |value: f64, unit: &str| {
        let digits = usize::from(value < 100.0);
        format!("{value:.digits$} {unit}")
    };
    if bytes < 1024 {
        format!("{bytes} B")
    } else if kib < 1024.0 {
        scaled(kib, "KB")
    } else if kib < 1024.0 * 1024.0 {
        scaled(kib / 1024.0, "MB")
    } else {
        format!("{:.2} GB", kib / 1024.0 / 1024.0)
    }
}

/// How far a transfer is, in as much detail as Git LFS gave.
pub fn task_metrics(event: &RepoTaskProgressEvent) -> String {
    let mut parts = Vec::new();
    match (event.bytes_done, event.bytes_total) {
        (Some(done), Some(total)) if total > 0 => {
            parts.push(format!(
                "{} / {}",
                transfer_bytes(done),
                transfer_bytes(total)
            ));
        }
        (Some(done), _) if done > 0 => parts.push(transfer_bytes(done)),
        _ => {}
    }
    if let (Some(done), Some(total)) = (event.files_done, event.files_total.filter(|n| *n > 0)) {
        parts.push(format!("{done} of {total} files"));
    }
    if let (true, Some(percent)) = (parts.is_empty(), event.percent) {
        parts.push(format!("{percent}%"));
    }
    parts.join(" · ")
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::*;

    fn old() -> String {
        "a".repeat(64)
    }

    fn new() -> String {
        "0123456789abcdef".repeat(4)
    }

    fn detect(text: &str) -> Option<LfsPointerDiff> {
        detect_pointer_diff(&ParsedDiff::parse(Arc::from(text)))
    }

    fn side(sign: char, oid: &str, size: u64) -> String {
        format!("{sign}{VERSION_LINE}\n{sign}oid sha256:{oid}\n{sign}size {size}\n")
    }

    #[test]
    fn only_a_plain_sha256_is_an_object_id() {
        assert!(is_valid_oid(&old()) && is_valid_oid(&new()));
        for bad in [
            "A".repeat(64),
            format!("../{}", "a".repeat(61)),
            "a".repeat(63),
            "a".repeat(65),
            format!("g{}", "a".repeat(63)),
            String::new(),
        ] {
            assert!(!is_valid_oid(&bad), "{bad}");
        }
    }

    #[test]
    fn a_pointer_has_one_id_and_one_plain_size() {
        let oid = format!("oid sha256:{}", new());
        let read = |rest: &[&str]| {
            let mut lines = vec![VERSION_LINE];
            lines.extend(rest);
            parse_pointer(&lines)
        };
        assert_eq!(read(&[&oid, "size 4096"]).map(|p| p.size), Some(4096));
        assert_eq!(
            read(&["ext-0-foo sha256:bar", &oid, "size 0"]).map(|p| p.size),
            Some(0)
        );
        for bad in ["size -5", "size 12.5", "size 01", "size ", "hello"] {
            assert_eq!(read(&[&oid, bad]), None, "{bad}");
        }
        assert_eq!(read(&[&oid, &oid, "size 1"]), None);
        assert_eq!(read(&["size 100"]), None);
        assert_eq!(parse_pointer(&["const x = 1;", &oid, "size 10"]), None);
        assert_eq!(parse_pointer(&[]), None);
    }

    #[test]
    fn an_added_changed_or_deleted_pointer_is_found() {
        let modified = format!(
            "diff --git a/h.png b/h.png\nindex 1..2 100644\n--- a/h.png\n+++ b/h.png\n@@ -1,3 +1,3 @@\n {VERSION_LINE}\n-oid sha256:{}\n-size 12345\n+oid sha256:{}\n+size 67890",
            old(),
            new()
        );
        let found = detect(&modified).expect("pointer");
        assert_eq!(found.kind(), "Modified");
        assert_eq!(found.old.map(|p| p.size), Some(12345));
        assert_eq!(found.new.map(|p| p.size), Some(67890));
        let added = detect(&format!(
            "--- /dev/null\n+++ b/s\n@@ -0,0 +1,3 @@\n{}",
            side('+', &new(), 5)
        ));
        assert_eq!(added.expect("pointer").kind(), "Added");
        let gone = detect(&format!(
            "--- a/s\n+++ /dev/null\n@@ -1,3 +0,0 @@\n{}",
            side('-', &old(), 5)
        ));
        assert_eq!(gone.expect("pointer").kind(), "Deleted");
    }

    #[test]
    fn several_files_and_ordinary_text_are_not_pointers() {
        let one = format!(
            "diff --git a/a b/a\n--- /dev/null\n+++ b/a\n@@ -0,0 +1,3 @@\n{}",
            side('+', &new(), 10)
        );
        assert!(detect(&one).is_some());
        assert_eq!(detect(&format!("{one}{one}")), None);
        assert_eq!(
            detect("--- a/x\n+++ b/x\n@@ -1 +1 @@\n-const a = 1;\n+const a = 2;"),
            None
        );
        assert_eq!(detect(""), None);
    }

    #[test]
    fn progress_says_what_is_known() {
        for (bytes, label) in [
            (1023, "1023 B"),
            (1024, "1.0 KB"),
            (100 * 1024, "100 KB"),
            (3 << 19, "1.5 MB"),
            (200 << 20, "200 MB"),
            (5 << 28, "1.25 GB"),
        ] {
            assert_eq!(transfer_bytes(bytes), label);
        }
        let event = |done, total, percent| RepoTaskProgressEvent {
            bytes_done: done,
            bytes_total: total,
            percent,
            ..RepoTaskProgressEvent::default()
        };
        let whole = RepoTaskProgressEvent {
            files_done: Some(1),
            files_total: Some(3),
            ..event(Some(1024), Some(2048), Some(50))
        };
        assert_eq!(task_metrics(&whole), "1.0 KB / 2.0 KB · 1 of 3 files");
        assert_eq!(task_metrics(&event(Some(2048), Some(0), None)), "2.0 KB");
        assert_eq!(task_metrics(&event(Some(0), None, Some(40))), "40%");
        assert_eq!(task_metrics(&event(None, None, None)), "");
    }
}
