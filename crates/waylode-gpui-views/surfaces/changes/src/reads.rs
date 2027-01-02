// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Reads that take more than one command. They block.

use std::sync::OnceLock;

use regex::Regex;
use waylode_gpui_views::explorer::text::decode_base64;

use crate::backend::ChangesBackend;
use crate::model::lfs_pointer::{transfer_bytes, LfsPointer, LfsPointerDiff};
use crate::model::patch_builder::HunkNumbers;
use crate::model::selection::{is_svg_path, Selection};
use crate::model::symbol_groups::symbol_for_hunk;
use crate::model::symbols::{best_definition, same_tail};
use crate::wire::FileBlob;

/// One side of an image diff. Neither field is set when the file is not there.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ImageSide {
    pub picture: Option<Picture>,
    pub error: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Picture {
    pub mime: String,
    pub bytes: Vec<u8>,
}

impl ImageSide {
    fn failed(why: impl Into<String>) -> Self {
        Self {
            picture: None,
            error: Some(why.into()),
        }
    }
}

/// An SVG may name other image files, and the renderer would open them.
fn names_other_files(svg: &str) -> bool {
    static IMAGE: OnceLock<Regex> = OnceLock::new();
    let image = IMAGE.get_or_init(|| {
        Regex::new(r#"(?is)<(?:\w+:)?(?:image|feImage)\b[^>]*?href\s*=\s*["']\s*([^"']*)"#)
            .expect("a pattern")
    });
    image.captures_iter(svg).any(|found| {
        let target = found[1].to_ascii_lowercase();
        !target.is_empty() && !target.starts_with("data:") && !target.starts_with('#')
    })
}

fn side_of(blob: FileBlob, path: &str) -> ImageSide {
    if blob.mime == "image/svg+xml" || is_svg_path(path) {
        let Some(text) = blob.text.filter(|text| !text.trim().is_empty()) else {
            return ImageSide::failed("This SVG has no text to draw.");
        };
        if names_other_files(&text) {
            return ImageSide::failed(
                "This SVG shows other image files, and they are not opened from a diff.",
            );
        }
        return ImageSide {
            picture: Some(Picture {
                mime: "image/svg+xml".into(),
                bytes: text.into_bytes(),
            }),
            error: None,
        };
    }
    match blob.base64.as_deref().map(decode_base64) {
        None => ImageSide::default(),
        Some(None) => ImageSide::failed("The image data is damaged."),
        Some(Some(bytes)) => ImageSide {
            picture: Some(Picture {
                mime: if blob.mime.is_empty() {
                    "image/png".into()
                } else {
                    blob.mime
                },
                bytes,
            }),
            error: None,
        },
    }
}

fn read_side(
    backend: &dyn ChangesBackend,
    repo: &str,
    path: &str,
    commit: Option<&str>,
) -> ImageSide {
    match backend.get_file_blob(repo, path, commit) {
        Ok(blob) => side_of(blob, path),
        Err(why) => ImageSide::failed(why),
    }
}

fn read_pointer(
    backend: &dyn ChangesBackend,
    repo: &str,
    path: &str,
    pointer: Option<&LfsPointer>,
) -> ImageSide {
    let Some(pointer) = pointer else {
        return ImageSide::default();
    };
    let preview = match backend.lfs_read_object_preview(repo, &pointer.oid, Some(path), true) {
        Ok(preview) => preview,
        Err(why) => return ImageSide::failed(why),
    };
    if !preview.downloaded {
        return ImageSide::failed(
            "Git LFS object is not downloaded locally. Use Pull LFS objects above to preview.",
        );
    }
    if preview.oversize {
        return ImageSide::failed(format!(
            "Git LFS object ({}) exceeds the {} preview limit.",
            transfer_bytes(preview.size_bytes.unwrap_or(pointer.size)),
            transfer_bytes(preview.max_bytes)
        ));
    }
    match preview.blob {
        Some(blob) => side_of(blob, path),
        None => ImageSide::failed("Local Git LFS object could not be decoded as an image."),
    }
}

/// Reads an image before and after a change. `parents` are those of the
/// commit, when they are known.
pub fn read_images(
    backend: &dyn ChangesBackend,
    repo: &str,
    path: &str,
    selection: &Selection,
    parents: &[String],
    pointers: Option<&LfsPointerDiff>,
) -> [ImageSide; 2] {
    if let Some(pointers) = pointers {
        return [&pointers.old, &pointers.new]
            .map(|pointer| read_pointer(backend, repo, path, pointer.as_ref()));
    }
    let read = |commit: Option<&str>| read_side(backend, repo, path, commit);
    match selection {
        Selection::Nothing => Default::default(),
        Selection::File { .. } => [read(Some("HEAD")), read(None)],
        Selection::Commit { oid, parent, .. } => {
            let parent = parent.unwrap_or(1);
            let before = match parents.get(parent.saturating_sub(1)) {
                Some(parent) => parent.clone(),
                None if parent > 1 => format!("{oid}^{parent}"),
                None => format!("{oid}^"),
            };
            [read(Some(&before)), read(Some(oid))]
        }
        Selection::Compare { base, target, .. } => [read(Some(base)), read(Some(target))],
        Selection::Range { from, to, .. } => {
            let start = backend.provenance_freshness(repo, to, Some(from));
            let before = match start.ok().and_then(|row| row.merge_base) {
                Some(start) => read(Some(&start)),
                None => ImageSide::failed("Couldn't tell which commit this range starts from."),
            };
            [before, read(Some(to))]
        }
        Selection::Stash { oid, .. } => {
            let before = read(Some(&format!("{oid}^")));
            let after = read(Some(oid));
            if after.picture.is_some() {
                return [before, after];
            }
            // A stash keeps files that were not tracked in its third parent.
            let untracked = read(Some(&format!("{oid}^3")));
            let found = untracked.picture.is_some();
            [before, if found { untracked } else { after }]
        }
    }
}

/// Who calls a symbol and what it calls.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SymbolCounts {
    pub callers: u32,
    pub callees: u32,
    pub incomplete: bool,
}

/// The symbol each hunk is in, and its counts when they could be read. A hunk
/// without an answer is left out: this only adds to what Git says.
pub fn read_hunk_symbols(
    backend: &dyn ChangesBackend,
    repo: &str,
    path: &str,
    selection: &Selection,
    hunks: &[HunkNumbers],
) -> Vec<(String, Option<SymbolCounts>)> {
    let revisions = match selection {
        Selection::Commit { oid, .. } => vec![format!("{oid}^"), oid.clone()],
        Selection::Compare { base, target, .. } => vec![base.clone(), target.clone()],
        _ => backend.get_head_id(repo).into_iter().collect(),
    };
    for revision in revisions.iter().filter(|revision| !revision.is_empty()) {
        let Ok(page) = backend.codeintel_symbols_for_file(repo, path, revision) else {
            return Vec::new();
        };
        if !page.available || !page.head_matches {
            continue;
        }
        let names: Vec<String> = hunks
            .iter()
            .map(|hunk| {
                let symbol = symbol_for_hunk(*hunk, &page.items);
                symbol.map_or_else(String::new, |symbol| symbol.symbol_name.clone())
            })
            .collect();
        let mut targets: Vec<String> = Vec::new();
        for name in names.iter().filter(|name| !name.is_empty()) {
            if targets.len() < 12 && !targets.contains(name) {
                targets.push(name.clone());
            }
        }
        let rows = if targets.is_empty() {
            Vec::new()
        } else {
            backend
                .codeintel_neighbors(repo, &targets)
                .unwrap_or_default()
        };
        let counts = |name: &str| {
            let row = rows.iter().find(|row| row.target == name)?;
            let cut = [&row.callers, &row.callees]
                .iter()
                .any(|side| side.truncated || side.walk_incomplete.is_some());
            Some(SymbolCounts {
                callers: row.callers.total,
                callees: row.callees.total,
                incomplete: cut,
            })
        };
        return names
            .into_iter()
            .map(|name| {
                let counts = counts(&name);
                (name, counts)
            })
            .collect();
    }
    Vec::new()
}

/// Where a name is defined, as a path and a line.
pub fn find_definition(
    backend: &dyn ChangesBackend,
    repo: &str,
    name: &str,
    current_path: &str,
) -> Result<Option<(String, usize)>, String> {
    let answer = backend.codeintel_search(repo, name, 20)?;
    if !answer.available {
        return Err(answer
            .reason
            .unwrap_or_else(|| "the code map is not available".into()));
    }
    let Some(best) = best_definition(&answer.items, name, current_path) else {
        return Ok(None);
    };
    let mut line = best.span_start_line;
    if line <= 1 {
        // The search knows the file but maybe not the line.
        let page = backend.codeintel_symbols_for_file(repo, &best.file_path, "HEAD");
        let symbols = page.map(|page| page.items).unwrap_or_default();
        let symbol = symbols.iter().find(|symbol| {
            symbol.qualified_name == best.symbol_name
                || same_tail(&symbol.symbol_name, &best.symbol_name)
        });
        line = symbol.map_or(line, |symbol| symbol.span_start_line);
    }
    Ok(Some((best.file_path.clone(), line.max(1) as usize)))
}

#[cfg(test)]
mod tests {
    use serde_json::{json, Value};

    use super::*;
    use crate::memory::MemoryBackend;
    use crate::wire::*;

    fn png(text: &str) -> FileBlob {
        FileBlob {
            mime: "image/png".into(),
            base64: Some(text.into()),
            ..FileBlob::default()
        }
    }

    fn bytes(side: &ImageSide) -> Option<&[u8]> {
        side.picture.as_ref().map(|picture| &picture.bytes[..])
    }

    #[test]
    fn each_side_of_an_image_is_read_at_its_own_version() {
        let host = MemoryBackend::new();
        let read = |selection: &Selection, parents: &[String]| {
            host.forget_calls();
            let sides = read_images(&host, "/r", "a.png", selection, parents, None);
            let asked: Vec<_> = host
                .called("get_file_blob")
                .iter()
                .map(|call| call["commit_id"].as_str().unwrap_or("disk").to_string())
                .collect();
            (sides, asked)
        };
        host.answer("get_file_blob", Value::Null, png("QQ=="));
        let commit = |parent| Selection::Commit {
            oid: "c".into(),
            path: None,
            parent,
        };
        assert_eq!(read(&commit(None), &[]).1, ["c^", "c"]);
        assert_eq!(read(&commit(Some(2)), &[]).1, ["c^2", "c"]);
        assert_eq!(
            read(&commit(Some(2)), &["p".into(), "q".into()]).1,
            ["q", "c"]
        );
        let file = Selection::File {
            path: "a.png".into(),
            staged: false,
        };
        assert_eq!(read(&file, &[]).1, ["HEAD", "disk"]);

        let range = Selection::Range {
            from: "main".into(),
            to: "x".into(),
            path: None,
        };
        let (sides, asked) = read(&range, &[]);
        assert_eq!(asked, ["x"]);
        assert!(sides[0]
            .error
            .as_deref()
            .is_some_and(|why| why.contains("starts from")));
        let fork = ProvenanceFreshness {
            merge_base: Some("fork".into()),
            ..ProvenanceFreshness::default()
        };
        host.answer("provenance_freshness", Value::Null, fork);
        assert_eq!(read(&range, &[]).1, ["fork", "x"]);
    }

    #[test]
    fn one_side_that_fails_leaves_the_other() {
        let host = MemoryBackend::new();
        host.fail("get_file_blob", Value::Null, "denied");
        host.answer("get_file_blob", json!({"commit_id": "s^3"}), png("QUI="));
        let stash = Selection::Stash {
            oid: "s".into(),
            name: "wip".into(),
            path: None,
        };
        let [before, after] = read_images(&host, "/r", "a.png", &stash, &[], None);
        assert_eq!(before.error.as_deref(), Some("denied"));
        assert_eq!(bytes(&after), Some(&b"AB"[..]), "the untracked file");
    }

    #[test]
    fn a_pointer_is_shown_once_its_object_is_here() {
        let host = MemoryBackend::new();
        let pointer = |oid: &str| LfsPointer {
            oid: oid.into(),
            size: 2048,
        };
        let pointers = LfsPointerDiff {
            old: Some(pointer("one")),
            new: Some(pointer("two")),
        };
        let preview = LfsObjectPreview::default();
        host.answer("lfs_read_object_preview", json!({"oid": "one"}), &preview);
        let large = LfsObjectPreview {
            downloaded: true,
            oversize: true,
            max_bytes: 1024,
            ..preview
        };
        host.answer("lfs_read_object_preview", json!({"oid": "two"}), large);
        let sides = read_images(
            &host,
            "/r",
            "a.png",
            &Selection::Nothing,
            &[],
            Some(&pointers),
        );
        let why: Vec<_> = sides
            .iter()
            .map(|side| side.error.clone().unwrap_or_default())
            .collect();
        assert!(why[0].starts_with("Git LFS object is not downloaded"));
        assert_eq!(
            why[1],
            "Git LFS object (2.0 KB) exceeds the 1.0 KB preview limit."
        );
    }

    #[test]
    fn an_svg_cannot_open_other_files() {
        for bad in [
            r#"<svg><image href="/etc/a.png"/></svg>"#,
            r#"<svg><image x="1" xlink:href='file:///a.png'/></svg>"#,
            r#"<svg><svg:feImage href="../b.png"/></svg>"#,
        ] {
            assert!(names_other_files(bad), "{bad}");
        }
        for good in [
            r##"<svg><use href="#a"/><image href="data:image/png;base64,QQ=="/></svg>"##,
            r#"<svg><a href="https://example.com"/></svg>"#,
        ] {
            assert!(!names_other_files(good), "{good}");
        }
    }

    #[test]
    fn a_hunk_is_named_only_from_an_index_of_this_version() {
        let host = MemoryBackend::new();
        let page = |matches| CodeintelFileSymbols {
            available: true,
            head_matches: matches,
            items: vec![CodeintelFileSymbol {
                symbol_name: "run".into(),
                span_start_line: 1,
                span_end_line: 9,
                ..CodeintelFileSymbol::default()
            }],
            ..CodeintelFileSymbols::default()
        };
        let commit = Selection::Commit {
            oid: "c".into(),
            path: None,
            parent: None,
        };
        let hunk = HunkNumbers {
            old_start: 2,
            old_lines: 1,
            new_start: 2,
            new_lines: 1,
        };
        let read = || read_hunk_symbols(&host, "/r", "a.rs", &commit, &[hunk]);
        host.answer("codeintel_symbols_for_file", Value::Null, page(false));
        assert!(read().is_empty());
        host.answer(
            "codeintel_symbols_for_file",
            json!({"head_sha": "c"}),
            page(true),
        );
        assert_eq!(
            read(),
            [("run".to_string(), None)],
            "the name stands without its counts"
        );
    }

    #[test]
    fn a_definition_gets_its_line_from_the_file_when_the_search_has_none() {
        let host = MemoryBackend::new();
        let answer = CodeintelResponse {
            available: true,
            items: vec![CodeintelSymbolHit {
                symbol_name: "Doc::run".into(),
                file_path: "doc.rs".into(),
                ..CodeintelSymbolHit::default()
            }],
            ..CodeintelResponse::default()
        };
        host.answer("codeintel_search", Value::Null, answer);
        let find = || find_definition(&host, "/r", "run", "a.rs");
        assert_eq!(find(), Ok(Some(("doc.rs".into(), 1))));
        let page = CodeintelFileSymbols {
            items: vec![CodeintelFileSymbol {
                symbol_name: "run".into(),
                span_start_line: 30,
                ..CodeintelFileSymbol::default()
            }],
            ..CodeintelFileSymbols::default()
        };
        host.answer("codeintel_symbols_for_file", Value::Null, page);
        assert_eq!(find(), Ok(Some(("doc.rs".into(), 30))));
        host.answer("codeintel_search", Value::Null, json!({
            "available": false, "reason": "no index", "items": [], "total": 0, "shown": 0, "truncated": false
        }));
        assert_eq!(find(), Err("no index".into()));
    }
}
