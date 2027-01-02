// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Colours of the native explorer, copied from the `--c-*` and `--c-syntax-*`
//! tokens in `src/app.css` (OKLCH values converted to sRGB).

use gpui::{rgb, rgba, Hsla, Window, WindowAppearance};
use waylode_explorer::tree::FileStatus;

/// Token classes `waylode_lib::syntax` reports.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TokenKind {
    Keyword,
    String,
    Number,
    Comment,
    Function,
    Type,
    Variable,
    Operator,
    Punctuation,
    Attribute,
}

impl TokenKind {
    /// `None` for plain text and for classes this view does not colour.
    pub fn parse(kind: &str) -> Option<Self> {
        Some(match kind {
            "keyword" => Self::Keyword,
            "string" => Self::String,
            "number" => Self::Number,
            "comment" => Self::Comment,
            "function" => Self::Function,
            "type" => Self::Type,
            "variable" => Self::Variable,
            "operator" => Self::Operator,
            "punctuation" => Self::Punctuation,
            "attribute" => Self::Attribute,
            _ => return None,
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Palette {
    pub bg: Hsla,
    pub surface: Hsla,
    pub hover: Hsla,
    pub border: Hsla,
    pub accent: Hsla,
    pub on_accent: Hsla,
    pub text: Hsla,
    pub muted: Hsla,
    pub ok: Hsla,
    pub warn: Hsla,
    pub danger: Hsla,
    pub info: Hsla,
    /// Selected text and the selected tree row.
    pub selection: Hsla,
    pub current_line: Hsla,
    pub added: Hsla,
    pub removed: Hsla,
    pub added_word: Hsla,
    pub removed_word: Hsla,
    syntax: [Hsla; 9],
}

fn c(value: u32) -> Hsla {
    rgb(value).into()
}

fn ca(value: u32) -> Hsla {
    rgba(value).into()
}

impl Palette {
    pub fn dark() -> Self {
        Self {
            bg: c(0x0b0e17),
            surface: c(0x141a29),
            hover: c(0x1f273a),
            border: c(0x2c364e),
            accent: c(0x809eff),
            on_accent: c(0x030306),
            text: c(0xe9edf8),
            muted: c(0x94a1be),
            ok: c(0x67d283),
            warn: c(0xefa831),
            danger: c(0xff9495),
            info: c(0x64c1ff),
            selection: ca(0x809eff40),
            current_line: ca(0x809eff14),
            added: ca(0x67d28324),
            removed: ca(0xff949524),
            added_word: ca(0x67d28359),
            removed_word: ca(0xff949559),
            syntax: [
                0xd0a9fe, 0x83d494, 0xfab45f, 0x92c1fd, 0x56d2df, 0xb1b7fd, 0xfe9ead, 0xa8b1c5,
                0xd5c66f,
            ]
            .map(c),
        }
    }

    pub fn light() -> Self {
        Self {
            bg: c(0xf3f4fa),
            surface: c(0xffffff),
            hover: c(0xeceef8),
            border: c(0xcfd2de),
            accent: c(0x3040af),
            on_accent: c(0xffffff),
            text: c(0x22283e),
            muted: c(0x636c86),
            ok: c(0x007131),
            warn: c(0x7e5400),
            danger: c(0x9d343b),
            info: c(0x006495),
            selection: ca(0x3040af33),
            current_line: ca(0x3040af0f),
            added: ca(0x00713118),
            removed: ca(0x9d343b18),
            added_word: ca(0x00713140),
            removed_word: ca(0x9d343b40),
            syntax: [
                0x7241a0, 0x09672e, 0x7e4f04, 0x0558aa, 0x0a626a, 0x4f4dad, 0x9f2d4a, 0x4d5566,
                0x655902,
            ]
            .map(c),
        }
    }

    pub fn of(window: &Window) -> Self {
        match window.appearance() {
            WindowAppearance::Light | WindowAppearance::VibrantLight => Self::light(),
            WindowAppearance::Dark | WindowAppearance::VibrantDark => Self::dark(),
        }
    }

    pub fn token(&self, kind: TokenKind) -> Hsla {
        match kind {
            TokenKind::Comment => self.muted,
            TokenKind::Keyword => self.syntax[0],
            TokenKind::String => self.syntax[1],
            TokenKind::Number => self.syntax[2],
            TokenKind::Function => self.syntax[3],
            TokenKind::Type => self.syntax[4],
            TokenKind::Variable => self.syntax[5],
            TokenKind::Operator => self.syntax[6],
            TokenKind::Punctuation => self.syntax[7],
            TokenKind::Attribute => self.syntax[8],
        }
    }

    pub fn status(&self, status: FileStatus) -> Hsla {
        match status {
            FileStatus::Ignored => self.muted,
            FileStatus::Untracked | FileStatus::Added => self.ok,
            FileStatus::Renamed => self.info,
            FileStatus::Modified => self.warn,
            FileStatus::Deleted | FileStatus::Conflicted => self.danger,
        }
    }
}

/// The letter beside a changed file, and the word a screen reader says.
pub fn status_mark(status: FileStatus) -> (&'static str, &'static str) {
    match status {
        FileStatus::Ignored => ("", "ignored"),
        FileStatus::Untracked => ("U", "untracked"),
        FileStatus::Added => ("A", "added"),
        FileStatus::Renamed => ("R", "renamed"),
        FileStatus::Modified => ("M", "modified"),
        FileStatus::Deleted => ("D", "deleted"),
        FileStatus::Conflicted => ("!", "conflicted"),
    }
}
