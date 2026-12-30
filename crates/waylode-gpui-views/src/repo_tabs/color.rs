// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! The closed set of tab colours, and the tile that stands for a repository
//! without a logo. The rules are those of `src/lib/repos/tabColors.ts` and
//! `repoLogo.ts`.

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum TabColor {
    Red,
    Orange,
    Amber,
    Green,
    Teal,
    Blue,
    Violet,
    Pink,
}

impl TabColor {
    pub const ALL: [Self; 8] = [
        Self::Red,
        Self::Orange,
        Self::Amber,
        Self::Green,
        Self::Teal,
        Self::Blue,
        Self::Violet,
        Self::Pink,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::Red => "Red",
            Self::Orange => "Orange",
            Self::Amber => "Amber",
            Self::Green => "Green",
            Self::Teal => "Teal",
            Self::Blue => "Blue",
            Self::Violet => "Violet",
            Self::Pink => "Pink",
        }
    }

    /// The solid colour, as `0xRRGGBB`.
    pub fn ink(self) -> u32 {
        match self {
            Self::Red => 0xe11d48,
            Self::Orange => 0xea580c,
            Self::Amber => 0xd97706,
            Self::Green => 0x059669,
            Self::Teal => 0x0d9488,
            Self::Blue => 0x2563eb,
            Self::Violet => 0x7c3aed,
            Self::Pink => 0xdb2777,
        }
    }

    /// Text that reads on [`Self::ink`].
    pub fn on_ink(self) -> u32 {
        match self {
            Self::Orange | Self::Amber | Self::Green | Self::Teal => 0x030306,
            Self::Red | Self::Blue | Self::Violet | Self::Pink => 0xffffff,
        }
    }

    /// A colour by its stored name. Anything else is not one: a saved
    /// workspace is not trusted.
    pub fn from_name(name: &str) -> Option<Self> {
        let name = name.trim().to_lowercase();
        Self::ALL
            .into_iter()
            .find(|color| color.label().to_lowercase() == name)
    }

    /// The tile of a repository without a colour of its own: picked by its
    /// name, so two repositories rarely share one.
    pub fn of_name(name: &str) -> Self {
        // FNV-1a over UTF-16 units, as the app hashes it.
        let hash = name
            .to_lowercase()
            .encode_utf16()
            .fold(0x811c_9dc5_u32, |hash, unit| {
                (hash ^ u32::from(unit)).wrapping_mul(0x0100_0193)
            });
        Self::ALL[hash as usize % Self::ALL.len()]
    }
}

/// One or two letters for a repository: the first of each of its first two
/// words, where a capital after a small letter starts a word.
pub fn initials(name: &str) -> String {
    let stem = match name.len().checked_sub(4) {
        Some(at) if name.is_char_boundary(at) && name[at..].eq_ignore_ascii_case(".git") => {
            &name[..at]
        }
        _ => name,
    };
    let mut words: Vec<String> = vec![String::new()];
    let mut last: Option<char> = None;
    for c in stem.chars() {
        let starts = c.is_uppercase() && last.is_some_and(|l| l.is_lowercase() || l.is_numeric());
        if starts || c.is_whitespace() || matches!(c, '-' | '_' | '.') {
            words.push(String::new());
        }
        if c.is_alphanumeric() {
            words.last_mut().expect("a word").push(c);
        }
        last = Some(c);
    }
    let mut firsts = words.iter().filter_map(|word| word.chars().next()).take(2);
    match firsts.next() {
        None => "?".to_string(),
        Some(first) => firsts.fold(first.to_uppercase().to_string(), |text, c| {
            text + &c.to_uppercase().to_string()
        }),
    }
}
