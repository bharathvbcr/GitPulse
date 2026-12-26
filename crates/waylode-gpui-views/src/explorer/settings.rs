// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! What every editor in the explorer shows beside its code. The choices are
//! shared by all panes and hold until the window closes.

/// What stands on the left of the code.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MarginSide {
    Off,
    Changes,
    /// Blame as a strip whose colour and width show the age.
    BlameStrip,
    /// Blame with the author's name and the age.
    BlameNames,
}

impl MarginSide {
    pub const ALL: [Self; 4] = [Self::Off, Self::Changes, Self::BlameStrip, Self::BlameNames];

    pub fn label(self) -> &'static str {
        match self {
            Self::Off => "Nothing",
            Self::Changes => "Changes",
            Self::BlameStrip => "Blame, colour strip",
            Self::BlameNames => "Blame, author and age",
        }
    }

    pub fn id(self) -> &'static str {
        match self {
            Self::Off => "margin-side-off",
            Self::Changes => "margin-side-changes",
            Self::BlameStrip => "margin-side-strip",
            Self::BlameNames => "margin-side-names",
        }
    }

    pub fn short(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::Changes => "changes",
            Self::BlameStrip | Self::BlameNames => "blame",
        }
    }

    pub fn is_blame(self) -> bool {
        matches!(self, Self::BlameStrip | Self::BlameNames)
    }
}

pub struct EditorSettings {
    pub side: MarginSide,
    /// The whole file at a glance, on the right of the code.
    pub overview: bool,
    /// Language checks while editing.
    pub checks: bool,
}

impl Default for EditorSettings {
    fn default() -> Self {
        Self {
            side: MarginSide::Changes,
            overview: true,
            checks: true,
        }
    }
}
