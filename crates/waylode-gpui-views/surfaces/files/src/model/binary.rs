// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! What a file that is not text holds: archives, notebook output, PDF pages
//! and the facts of an asset. Ported from `archiveModel.ts`,
//! `notebookModel.ts`, `pdfInfo.ts` and `assets.ts` in `src/lib/files`.

use fancy_regex::Regex;
use std::sync::LazyLock;
use waylode_explorer::formats::{ArchiveEntry, NotebookOutput};

use super::grouped;
use crate::wire::{AssetInspection, AssetListing, AssetPreview};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ArchiveSort {
    #[default]
    Archive,
    Path,
    Size,
}

pub fn archive_view(entries: &[ArchiveEntry], filter: &str, sort: ArchiveSort) -> Vec<usize> {
    let needle = filter.trim().to_lowercase();
    let mut view: Vec<usize> = (0..entries.len())
        .filter(|&i| needle.is_empty() || entries[i].path.to_lowercase().contains(&needle))
        .collect();
    match sort {
        ArchiveSort::Archive => {}
        ArchiveSort::Path => view.sort_by(|&a, &b| entries[a].path.cmp(&entries[b].path)),
        ArchiveSort::Size => view.sort_by_key(|&i| std::cmp::Reverse(entries[i].size)),
    }
    view
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ArchiveTotals {
    pub files: usize,
    pub bytes: u64,
    pub unsafe_paths: usize,
}

pub fn archive_totals(entries: &[ArchiveEntry]) -> ArchiveTotals {
    let mut out = ArchiveTotals::default();
    for entry in entries {
        if !entry.is_dir {
            out.files += 1;
            out.bytes = out.bytes.saturating_add(entry.size);
        }
        out.unsafe_paths += usize::from(entry.unsafe_path);
    }
    out
}

/// A name with the characters that would disguise it spelled out.
pub fn visible_path(path: &str) -> String {
    let hides = |ch: char| {
        ch.is_control()
            || matches!(ch, '\u{200b}'..='\u{200f}' | '\u{2028}'..='\u{202e}' | '\u{2060}'..='\u{2069}' | '\u{feff}')
    };
    path.chars()
        .map(|ch| {
            if hides(ch) {
                format!("\\u{:04x}", ch as u32)
            } else {
                ch.to_string()
            }
        })
        .collect()
}

/// Output without the codes that colour it in a terminal.
pub fn plain_output(text: &str) -> String {
    static CODES: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"\x1b(?:\][^\x07\x1b]*(?:\x07|\x1b\\)|\[[0-?]*[ -/]*[@-~]|[@-Z\\-_])")
            .expect("the pattern is fixed")
    });
    CODES.replace_all(text, "").into_owned()
}

/// A picture a cell printed, if it is a kind that only holds pixels.
pub fn output_image(output: &NotebookOutput) -> Option<(String, Vec<u8>)> {
    let mime = output.mime.trim().to_lowercase();
    let raster = [
        "image/png",
        "image/jpeg",
        "image/gif",
        "image/webp",
        "image/bmp",
    ];
    if output.output_type != "image" || !raster.contains(&mime.as_str()) {
        return None;
    }
    let data: String = output.data.split_whitespace().collect();
    let bytes = waylode_gpui_views::explorer::text::decode_base64(&data)?;
    (!bytes.is_empty()).then_some((mime, bytes))
}

const MAX_PAGE_NODES: usize = 2_000;

fn find(text: &[u8], needle: &[u8], from: usize) -> Option<usize> {
    let rest = text.get(from..)?;
    rest.windows(needle.len())
        .position(|it| it == needle)
        .map(|at| from + at)
}

fn rfind(text: &[u8], needle: &[u8]) -> Option<usize> {
    text.windows(needle.len()).rposition(|it| it == needle)
}

/// The number after `/Name` and spaces, unless it points at another object.
fn number_after(object: &[u8], name: &[u8]) -> Option<usize> {
    let mut from = 0;
    while let Some(at) = find(object, name, from) {
        from = at + name.len();
        let rest = &object[from..];
        let spaces = rest
            .iter()
            .take_while(|it| it.is_ascii_whitespace())
            .count();
        let digits = rest[spaces..]
            .iter()
            .take_while(|it| it.is_ascii_digit())
            .count();
        if spaces == 0 || digits == 0 || digits > 9 {
            continue;
        }
        let after = &rest[spaces + digits..];
        let text = String::from_utf8_lossy(&after[..after.len().min(16)]).into_owned();
        let mut words = text.split_whitespace();
        let second = words
            .next()
            .is_some_and(|it| it.bytes().all(|b| b.is_ascii_digit()));
        if second && words.next().is_some_and(|it| it.starts_with('R')) {
            continue;
        }
        return std::str::from_utf8(&rest[spaces..spaces + digits])
            .ok()?
            .parse()
            .ok();
    }
    None
}

/// The pages a PDF says it has; `None` rather than a guess.
pub fn pdf_pages(bytes: &[u8]) -> Option<usize> {
    find(&bytes[..bytes.len().min(1024)], b"%PDF-", 0)?;
    let mut count = None;
    let (mut from, mut examined) = (0, 0);
    while let Some(at) = find(bytes, b"/Type", from) {
        from = at + 5;
        let rest = &bytes[from..];
        let spaces = rest
            .iter()
            .take_while(|it| it.is_ascii_whitespace())
            .count();
        let Some(after) = rest[spaces..].strip_prefix(b"/Pages") else {
            continue;
        };
        if after
            .first()
            .is_some_and(|it| it.is_ascii_alphanumeric() || *it == b'_')
        {
            continue;
        }
        examined += 1;
        if examined > MAX_PAGE_NODES {
            return None;
        }
        let before = &bytes[at.saturating_sub(65_536)..at];
        let start = at - before.len() + rfind(before, b" obj").unwrap_or(0);
        let window = (at + 65_536).min(bytes.len());
        let end = find(&bytes[..window], b"endobj", at).unwrap_or(window);
        let object = &bytes[start..end];
        if find(object, b"/Parent", 0).is_none() {
            count = number_after(object, b"/Count").or(count);
        }
    }
    if count.is_some() {
        return count;
    }
    let head = &bytes[..bytes.len().min(2048)];
    let linear = find(head, b"/Linearized", 0)?;
    let end = find(head, b">", linear).unwrap_or(head.len());
    let ends = bytes.windows(5).filter(|it| *it == b"%%EOF").count();
    // A third end mark means the file was edited after it was linearized.
    (ends <= 2)
        .then(|| number_after(&head[linear..end], b"/N"))
        .flatten()
}

pub const MAX_PREVIEW_BYTES: u64 = 64 * 1024 * 1024;
pub const AUTO_PREVIEW_BYTES: u64 = 16 * 1024 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PreviewPlan {
    None,
    Auto,
    Ask,
    TooLarge,
}

pub fn preview_plan(preview: AssetPreview, size: u64) -> PreviewPlan {
    match size {
        _ if preview == AssetPreview::None => PreviewPlan::None,
        size if size <= AUTO_PREVIEW_BYTES => PreviewPlan::Auto,
        size if size <= MAX_PREVIEW_BYTES => PreviewPlan::Ask,
        _ => PreviewPlan::TooLarge,
    }
}

/// Why this window cannot show a kind of preview the web view can.
pub fn cannot_show(asset: &AssetInspection) -> Option<&'static str> {
    match asset.preview {
        AssetPreview::Audio | AssetPreview::Video => {
            Some("Sound and video do not play here. Open the file in another app to play it.")
        }
        AssetPreview::Font => {
            Some("This font has no sample here. Open it in another app to see it.")
        }
        AssetPreview::Model => {
            Some("This model is not drawn here. Open it in another app to turn it around.")
        }
        _ => None,
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Texture {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
}

/// Splits what `cmd_read_asset_texture` returns: two sizes, then pixels.
pub fn decode_texture(payload: &[u8]) -> Result<Texture, String> {
    let size = |at: usize| {
        let bytes = payload.get(at..at + 4)?;
        Some(u32::from_le_bytes(bytes.try_into().ok()?))
    };
    let broken = || "Couldn't read this texture.".to_string();
    let (width, height) = size(0).zip(size(4)).ok_or_else(broken)?;
    let pixels = u64::from(width) * u64::from(height) * 4;
    if pixels == 0 || (payload.len() - 8) as u64 != pixels {
        return Err(broken());
    }
    Ok(Texture {
        width,
        height,
        rgba: payload[8..].to_vec(),
    })
}

/// How much of an archive's listing is here.
pub fn listing_summary(listing: &AssetListing) -> String {
    let shown = listing.entries.len();
    let files = |count: usize| if count == 1 { "file" } else { "files" };
    let total = listing.total.map(|it| it as usize);
    match (listing.truncated, total) {
        (false, total) => {
            let count = total.unwrap_or(shown);
            format!("{} {}", grouped(count), files(count))
        }
        (true, Some(total)) if total > shown => {
            format!("First {} of {} files", grouped(shown), grouped(total))
        }
        (true, _) => format!("First {} {}; there are more", grouped(shown), files(shown)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::wire::AssetEntry;

    fn entry(path: &str, size: u64) -> ArchiveEntry {
        ArchiveEntry {
            path: path.into(),
            size,
            is_dir: path.ends_with('/'),
            unsafe_path: path.starts_with(".."),
        }
    }

    #[test]
    fn archives_filter_and_sort_without_losing_their_order() {
        let entries = [entry("b.txt", 5), entry("Dir/", 0), entry("../a", 9)];
        assert_eq!(archive_view(&entries, "", ArchiveSort::Archive), [0, 1, 2]);
        assert_eq!(archive_view(&entries, "", ArchiveSort::Size), [2, 0, 1]);
        assert_eq!(archive_view(&entries, "", ArchiveSort::Path), [2, 1, 0]);
        assert_eq!(archive_view(&entries, "dir", ArchiveSort::Archive), [1]);
        let totals = ArchiveTotals {
            files: 2,
            bytes: 14,
            unsafe_paths: 1,
        };
        assert_eq!(archive_totals(&entries), totals);
    }

    #[test]
    fn a_disguised_name_is_spelled_out() {
        assert_eq!(visible_path("photo\u{202e}gpj.exe"), "photo\\u202egpj.exe");
        assert_eq!(visible_path("a\nb"), "a\\u000ab");
        assert_eq!(visible_path("naïve/ファイル.txt"), "naïve/ファイル.txt");
    }

    #[test]
    fn output_loses_terminal_codes_and_only_pixels_become_a_picture() {
        let text = "\u{1b}[0;31mError\u{1b}[0m \u{1b}]8;;http://x\u{7}link";
        assert_eq!(plain_output(text), "Error link");
        let image = |mime: &str, data: &str, kind: &str| {
            output_image(&NotebookOutput {
                output_type: kind.into(),
                mime: mime.into(),
                data: data.into(),
            })
        };
        let found = image("image/png", "aGk=\n", "image").unwrap();
        assert_eq!(found, ("image/png".into(), b"hi".to_vec()));
        for (mime, data, kind) in [
            ("image/svg+xml", "aGk=", "image"),
            ("text/html", "aGk=", "image"),
            ("image/png", "\"><script>", "image"),
            ("image/png", "aGk=", "omitted"),
        ] {
            assert!(image(mime, data, kind).is_none(), "{mime} {data} {kind}");
        }
    }

    #[test]
    fn counts_pdf_pages_or_says_nothing() {
        let tree = |count: usize, extra: &str| {
            format!("2 0 obj\n<< /Type /Pages{extra} /Kids [3 0 R] /Count {count} >>\nendobj\n")
        };
        let pages = |text: String| pdf_pages(text.as_bytes());
        let child = tree(3, " /Parent 2 0 R");
        assert_eq!(
            pages(format!("%PDF-1.4\n{}{child}%%EOF", tree(7, ""))),
            Some(7)
        );
        assert_eq!(
            pages("%PDF-1.4\n1 0 obj<</Count 4/Kids[]/Type/Pages>>endobj".into()),
            Some(4)
        );
        let edited = format!("%PDF-1.4\n{}%%EOF\n{}%%EOF", tree(7, ""), tree(8, ""));
        assert_eq!(pages(edited), Some(8));
        let linear = "%PDF-1.5\n1 0 obj<</Linearized 1/L 9/N 12/T 5>>endobj %%EOF %%EOF";
        assert_eq!(pages(linear.into()), Some(12));
        assert_eq!(pages(format!("{linear} %%EOF")), None);
        assert_eq!(
            pages("%PDF-1.7\n5 0 obj<</Type/ObjStm>>stream".into()),
            None
        );
        assert_eq!(pages(format!("not a pdf {}", tree(7, ""))), None);
        assert_eq!(
            pages(format!("%PDF-1.4 {}", "/Type/Pages ".repeat(5000))),
            None
        );
        assert_eq!(pages(String::new()), None);
    }

    #[test]
    fn plans_a_preview_by_its_size() {
        let plan = |size| preview_plan(AssetPreview::Image, size);
        assert_eq!(plan(AUTO_PREVIEW_BYTES), PreviewPlan::Auto);
        assert_eq!(plan(AUTO_PREVIEW_BYTES + 1), PreviewPlan::Ask);
        assert_eq!(plan(MAX_PREVIEW_BYTES), PreviewPlan::Ask);
        assert_eq!(plan(MAX_PREVIEW_BYTES + 1), PreviewPlan::TooLarge);
        assert_eq!(preview_plan(AssetPreview::None, 1), PreviewPlan::None);
    }

    #[test]
    fn refuses_a_texture_whose_size_disagrees_with_its_header() {
        let payload = |width: u32, height: u32, pixels: usize| {
            let mut out = width.to_le_bytes().to_vec();
            out.extend(height.to_le_bytes());
            out.extend(vec![200; pixels]);
            out
        };
        let texture = decode_texture(&payload(2, 1, 8)).unwrap();
        assert_eq!(
            (texture.width, texture.height, texture.rgba.len()),
            (2, 1, 8)
        );
        for bad in [
            vec![0; 4],
            payload(0, 0, 0),
            payload(2, 2, 8),
            payload(1, 1, 8),
        ] {
            assert_eq!(
                decode_texture(&bad).unwrap_err(),
                "Couldn't read this texture."
            );
        }
    }

    #[test]
    fn never_calls_a_cut_listing_whole() {
        let listing = |count, total, truncated| {
            let entry = AssetEntry {
                name: "a".into(),
                size_bytes: Some(1),
            };
            listing_summary(&AssetListing {
                entries: vec![entry; count],
                total,
                truncated,
            })
        };
        assert_eq!(listing(1, Some(1), false), "1 file");
        assert_eq!(listing(1, Some(12345), true), "First 1 of 12,345 files");
        assert_eq!(listing(2, Some(2), true), "First 2 files; there are more");
        assert_eq!(listing(2, None, true), "First 2 files; there are more");
    }
}
