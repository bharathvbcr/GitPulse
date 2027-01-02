// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Which viewer a file gets, by its name. Ported from
//! `src/lib/files/preview/formats.ts`.

use serde::{Deserialize, Serialize};
use waylode_gpui_views::kit::Prefs;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum TextFormat {
    Table,
    Json,
    Notebook,
    Markdown,
    Html,
    Svg,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BinaryFormat {
    Archive,
    Audio,
    Video,
    Font,
    Pdf,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PreviewMode {
    Preview,
    Split,
    Source,
}

pub fn extension(path: &str) -> String {
    let name = path
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or_default()
        .to_lowercase();
    if name.len() > 7 && name.ends_with(".tar.gz") {
        return "tar.gz".into();
    }
    match name.rfind('.') {
        Some(dot) if dot > 0 => name[dot + 1..].into(),
        _ => String::new(),
    }
}

pub fn text_format(path: &str) -> Option<TextFormat> {
    Some(match extension(path).as_str() {
        "csv" | "tsv" | "tab" | "psv" => TextFormat::Table,
        "json" | "jsonc" | "ndjson" | "jsonl" | "geojson" | "webmanifest" | "code-workspace" => {
            TextFormat::Json
        }
        "ipynb" => TextFormat::Notebook,
        "md" | "markdown" | "mdx" => TextFormat::Markdown,
        "html" | "htm" | "xhtml" => TextFormat::Html,
        "svg" => TextFormat::Svg,
        _ => return None,
    })
}

const ZIPS: &[&str] = &[
    "zip", "jar", "war", "ear", "aar", "apk", "ipa", "vsix", "xpi", "nupkg", "whl", "docx", "docm",
    "xlsx", "xlsm", "pptx", "pptm", "odt", "ods", "odp", "epub", "wmod",
];

pub fn binary_format(path: &str) -> Option<BinaryFormat> {
    let ext = extension(path);
    Some(match ext.as_str() {
        it if ZIPS.contains(&it) => BinaryFormat::Archive,
        "tar" | "tgz" | "crate" | "tar.gz" => BinaryFormat::Archive,
        "mp3" | "wav" | "ogg" | "oga" | "opus" | "flac" | "m4a" | "aac" => BinaryFormat::Audio,
        "mp4" | "m4v" | "mov" | "webm" | "ogv" => BinaryFormat::Video,
        "ttf" | "otf" | "woff" | "woff2" => BinaryFormat::Font,
        "pdf" => BinaryFormat::Pdf,
        _ => return None,
    })
}

/// One JSON value on each line.
pub fn is_json_lines(path: &str) -> bool {
    matches!(extension(path).as_str(), "ndjson" | "jsonl")
}

impl TextFormat {
    /// What a file opens as until the person picks. An HTML page opens as
    /// source because nothing here draws one.
    pub fn default_mode(self) -> PreviewMode {
        match self {
            Self::Json | Self::Html => PreviewMode::Source,
            _ => PreviewMode::Preview,
        }
    }

    /// The source and the preview can stand side by side.
    pub fn can_split(self) -> bool {
        matches!(self, Self::Markdown | Self::Svg)
    }

    fn key(self) -> &'static str {
        match self {
            Self::Table => "gitpulse.explorer.previewMode.table",
            Self::Json => "gitpulse.explorer.previewMode.json",
            Self::Notebook => "gitpulse.explorer.previewMode.notebook",
            Self::Markdown => "gitpulse.explorer.previewMode.markdown",
            Self::Html => "gitpulse.explorer.previewMode.html",
            Self::Svg => "gitpulse.explorer.previewMode.svg",
        }
    }

    pub fn mode(self, prefs: &(dyn Prefs + 'static)) -> PreviewMode {
        let kept: Option<PreviewMode> = prefs.get(self.key());
        kept.filter(|it| *it != PreviewMode::Split || self.can_split())
            .unwrap_or(self.default_mode())
    }

    pub fn remember(self, prefs: &(dyn Prefs + 'static), mode: PreviewMode) -> Result<(), String> {
        prefs.set(self.key(), &mode)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use waylode_gpui_views::kit::MemoryPrefs;

    #[test]
    fn reads_the_extension_and_not_the_folder_or_a_dotfile() {
        for (path, ext) in [
            ("a/b.d/File.CSV", "csv"),
            ("a\\x.tar.gz", "tar.gz"),
            ("dir.csv/readme", ""),
            (".json", ""),
        ] {
            assert_eq!(extension(path), ext, "{path}");
        }
    }

    #[test]
    fn sorts_files_into_viewers_and_leaves_the_rest_alone() {
        assert_eq!(text_format("a.tsv"), Some(TextFormat::Table));
        assert_eq!(text_format("a.jsonl"), Some(TextFormat::Json));
        assert_eq!(text_format("a.ipynb"), Some(TextFormat::Notebook));
        assert_eq!(text_format("README.MD"), Some(TextFormat::Markdown));
        assert_eq!(binary_format("a.tar.gz"), Some(BinaryFormat::Archive));
        assert_eq!(binary_format("a.woff2"), Some(BinaryFormat::Font));
        for path in ["a.ts", "a", "a.constructor", "a.gz"] {
            assert_eq!(
                (text_format(path), binary_format(path)),
                (None, None),
                "{path}"
            );
        }
        assert!(is_json_lines("a.ndjson") && !is_json_lines("a.json"));
        // The reader must be able to read whatever is offered as an archive.
        for ext in ZIPS
            .iter()
            .copied()
            .chain(["tar", "tgz", "crate", "tar.gz", "csv", "ipynb"])
        {
            assert!(
                waylode_explorer::formats::has_preview(&format!("a.{ext}")),
                "{ext}"
            );
        }
    }

    #[test]
    fn a_mode_is_kept_for_each_format_and_damage_means_the_default() {
        let prefs = MemoryPrefs::shared();
        let prefs = prefs.as_ref();
        TextFormat::Table
            .remember(prefs, PreviewMode::Source)
            .unwrap();
        assert_eq!(TextFormat::Table.mode(prefs), PreviewMode::Source);
        assert_eq!(TextFormat::Notebook.mode(prefs), PreviewMode::Preview);
        assert_eq!(TextFormat::Json.mode(prefs), PreviewMode::Source);
        prefs.set(TextFormat::Table.key(), &"sideways").unwrap();
        assert_eq!(TextFormat::Table.mode(prefs), PreviewMode::Preview);
        prefs.set(TextFormat::Table.key(), &"split").unwrap();
        assert_eq!(TextFormat::Table.mode(prefs), PreviewMode::Preview);
    }
}
