// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Bounded previews of structured files. Every cap is reported, never silent.

mod archive;
mod notebook;
mod table;
#[cfg(test)]
pub(crate) mod testzip;
pub(crate) mod zip;

use serde::{Deserialize, Serialize};

/// Largest file any preview is built from. Hosts read less than this already
/// (`budget::MAX_FILE_BYTES`); it bounds a caller that does not.
pub const MAX_PREVIEW_BYTES: usize = 32 * 1024 * 1024;

/// Zip containers whose file list is worth showing.
const ZIP_EXTENSIONS: &[&str] = &[
    ".zip", ".jar", ".war", ".ear", ".aar", ".apk", ".ipa", ".vsix", ".xpi", ".nupkg", ".whl",
    ".docx", ".docm", ".xlsx", ".xlsm", ".pptx", ".pptm", ".odt", ".ods", ".odp", ".epub", ".wmod",
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Format {
    /// `None` when the delimiter has to be worked out from the content.
    Table(Option<char>),
    Notebook,
    Zip,
    Tar,
    TarGz,
}

fn format_of(path: &str) -> Option<Format> {
    let name = path.rsplit(['/', '\\']).next().unwrap_or(path);
    let name = name.to_ascii_lowercase();
    let has = |suffix: &str| name.ends_with(suffix);
    if has(".csv") {
        Some(Format::Table(None))
    } else if has(".tsv") || has(".tab") {
        Some(Format::Table(Some('\t')))
    } else if has(".psv") {
        Some(Format::Table(Some('|')))
    } else if has(".ipynb") {
        Some(Format::Notebook)
    } else if has(".tar.gz") || has(".tgz") || has(".crate") {
        Some(Format::TarGz)
    } else if has(".tar") {
        Some(Format::Tar)
    } else if ZIP_EXTENSIONS.iter().any(|ext| has(ext)) {
        Some(Format::Zip)
    } else {
        None
    }
}

/// Whether [`preview`] would do anything for a file of this name, so a host can
/// skip reading the ones it would not.
pub fn has_preview(path: &str) -> bool {
    format_of(path).is_some()
}

/// Builds the structured preview of one file. The name picks the format and
/// the bytes have to agree with it: a mismatch is `Unreadable` with a reason.
/// Archives are listed, never extracted.
pub fn preview(path: &str, bytes: &[u8]) -> FilePreview {
    let Some(format) = format_of(path) else {
        return FilePreview::None;
    };
    if bytes.len() > MAX_PREVIEW_BYTES {
        return FilePreview::Unreadable {
            reason: format!(
                "The file is larger than the {} MB a preview is built from.",
                MAX_PREVIEW_BYTES / (1024 * 1024)
            ),
        };
    }
    let built = match format {
        Format::Table(delimiter) => table::read(bytes, delimiter).map(FilePreview::Table),
        Format::Notebook => notebook::read(bytes).map(FilePreview::Notebook),
        Format::Zip => archive::list_zip(bytes).map(FilePreview::Archive),
        Format::Tar => archive::list_tar(bytes).map(FilePreview::Archive),
        Format::TarGz => archive::list_tar_gz(bytes).map(FilePreview::Archive),
    };
    built.unwrap_or_else(|reason| FilePreview::Unreadable { reason })
}

/// Cuts `text` to `max` characters and marks the cut with an ellipsis. Returns
/// whether anything was dropped.
pub(crate) fn clip(text: &mut String, max: usize) -> bool {
    if text.len() <= max {
        return false;
    }
    match text.char_indices().nth(max) {
        Some((at, _)) => {
            text.truncate(at);
            text.push('\u{2026}');
            true
        }
        None => false,
    }
}

/// What `cmd_get_file_preview` answers. TypeScript twin: `src/lib/files/preview/types.ts`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum FilePreview {
    Table(TablePreview),
    Notebook(NotebookPreview),
    Archive(ArchivePreview),
    /// Recognised by name, but the content could not be read as that format.
    Unreadable {
        reason: String,
    },
    /// No structured preview exists for this file.
    None,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TablePreview {
    /// `","`, `";"`, `"|"` or a tab.
    pub delimiter: String,
    /// The first record. The viewer decides whether to show it as a header.
    pub header: Vec<String>,
    pub rows: Vec<Vec<String>>,
    /// Records after the header in the whole file, or a floor when `truncated`.
    pub total_rows: usize,
    pub truncated: bool,
    /// Records whose field count differs from the header's.
    pub ragged_rows: usize,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct NotebookPreview {
    pub language: String,
    pub cells: Vec<NotebookCell>,
    pub total_cells: usize,
    pub truncated: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct NotebookCell {
    /// `code`, `markdown` or `raw`.
    pub cell_type: String,
    pub source: String,
    pub execution_count: Option<u64>,
    pub outputs: Vec<NotebookOutput>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct NotebookOutput {
    /// `text`, `image` (raster only, `data` is base64), `error` or `omitted`.
    /// HTML, SVG and JavaScript outputs are never carried: they are `omitted`.
    pub output_type: String,
    pub mime: String,
    pub data: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ArchivePreview {
    /// `zip`, `tar` or `tar.gz`.
    pub format: String,
    pub entries: Vec<ArchiveEntry>,
    pub total_entries: usize,
    pub truncated: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ArchiveEntry {
    pub path: String,
    pub size: u64,
    pub is_dir: bool,
    /// Absolute, drive-qualified or `..` path: shown with a warning.
    pub unsafe_path: bool,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_name_picks_the_format_and_the_bytes_must_agree() {
        assert_eq!(preview("src/main.rs", b"fn main() {}"), FilePreview::None);
        assert!(!has_preview("README.md"));
        assert!(has_preview("dir.zip/Data.CSV"));
        for name in ["a.zip", "a.docx", "a.tar", "a.tgz", "a.ipynb", "a.csv"] {
            assert!(
                matches!(
                    preview(name, b"\x00\x01plainly not one"),
                    FilePreview::Unreadable { .. }
                ),
                "{name}"
            );
        }
    }

    #[test]
    fn a_file_over_the_preview_limit_says_so() {
        let big = vec![b'a'; MAX_PREVIEW_BYTES + 1];
        let FilePreview::Unreadable { reason } = preview("a.csv", &big) else {
            panic!("expected a refusal");
        };
        assert!(reason.contains("32 MB"), "{reason}");
    }

    #[test]
    fn the_wire_shape_is_a_kind_beside_the_fields() {
        let json = serde_json::to_value(preview("a.csv", b"x,y\n1,2\n")).unwrap();
        assert_eq!(json["kind"], "table");
        assert_eq!(json["rows"][0][1], "2");
        assert_eq!(
            serde_json::to_value(FilePreview::None).unwrap()["kind"],
            "none"
        );
    }

    /// Every truncation and every single-byte corruption of a valid file of
    /// each format must come back as an answer, never as a panic.
    #[test]
    fn damaged_files_never_panic() {
        let samples = [
            (
                "a.zip",
                testzip::build(&[("a/b.txt", b"hello hello hello"), ("c", b"")]),
            ),
            (
                "a.tar",
                archive::tests::tar(&[("a.txt", b"hello"), ("d/", b"")]),
            ),
            (
                "a.tgz",
                archive::tests::gz(&archive::tests::tar(&[("a.txt", b"hello")])),
            ),
            ("a.csv", b"a,b\n\"x\ny\",2\n".to_vec()),
            ("a.ipynb", notebook::tests::SAMPLE.as_bytes().to_vec()),
        ];
        for (name, bytes) in samples {
            assert!(!matches!(
                preview(name, &bytes),
                FilePreview::Unreadable { .. } | FilePreview::None
            ));
            for cut in 0..bytes.len() {
                let _ = preview(name, &bytes[..cut]);
            }
            for at in 0..bytes.len() {
                for value in [0x00, 0x7f, 0xff] {
                    let mut bad = bytes.clone();
                    bad[at] = value;
                    let _ = preview(name, &bad);
                }
            }
        }
    }
}
