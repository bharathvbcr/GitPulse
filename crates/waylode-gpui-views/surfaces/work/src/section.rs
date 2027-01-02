// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

/// The parts of the work view, in the order of the tabs.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Section {
    #[default]
    Dashboard,
    Worktrees,
    Conflicts,
    Stack,
    Campaigns,
    Checkpoints,
    Cleanup,
}

impl Section {
    pub const ALL: [Self; 7] = [
        Self::Dashboard,
        Self::Worktrees,
        Self::Conflicts,
        Self::Stack,
        Self::Campaigns,
        Self::Checkpoints,
        Self::Cleanup,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::Dashboard => "Dashboard",
            Self::Worktrees => "Worktrees",
            Self::Conflicts => "Conflicts",
            Self::Stack => "Branch chains",
            Self::Campaigns => "Campaigns",
            Self::Checkpoints => "Turn checkpoints",
            Self::Cleanup => "Cleanup",
        }
    }

    /// The part of a selector that names it.
    pub fn key(self) -> &'static str {
        match self {
            Self::Dashboard => "overview",
            Self::Worktrees => "worktrees",
            Self::Conflicts => "conflicts",
            Self::Stack => "stack",
            Self::Campaigns => "campaigns",
            Self::Checkpoints => "checkpoints",
            Self::Cleanup => "cleanup",
        }
    }

    pub fn from_key(key: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|section| section.key() == key)
    }
}
