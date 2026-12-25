//! Composable bitflags for non-GFM Markdown syntax extensions.
//!
//! MarkDev's default dialect enables every Obsidian extension (see
//! [`SyntaxExtensions::obsidian_vault`]). Embedders that render portable
//! Markdown such as Git repository READMEs or commit messages can select
//! [`SyntaxExtensions::strict_gfm`] or compose individual visual extensions
//! with bitwise operators (e.g.
//! `SyntaxExtensions::strict_gfm() | SyntaxExtensions::HIGHLIGHTS | SyntaxExtensions::TAGS`).

use std::ops::{
    BitAnd, BitAndAssign, BitOr, BitOrAssign, BitXor, BitXorAssign, Not, Sub, SubAssign,
};

use serde::{Deserialize, Serialize};

/// Bitflags selecting which non-GFM Markdown syntax extensions are active.
///
/// Standard CommonMark + GFM constructs (tables, footnotes, strikethrough,
/// standard `- [ ]`/`- [x]` task lists, math, GFM alerts, definition lists,
/// and frontmatter) are always parsed; these flags govern Obsidian-specific
/// extensions that may otherwise rewrite portable Markdown prose.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct SyntaxExtensions(u16);

impl SyntaxExtensions {
    /// `[[wikilink]]`, `[[note|alias]]`, and `![[embed]]` syntax.
    pub const WIKILINKS: Self = Self(1 << 0);
    /// Obsidian `%%comment%%` spans (hidden in the editor, stripped in HTML).
    pub const COMMENTS: Self = Self(1 << 1);
    /// Trailing `^block-id` anchors on lines and headings.
    pub const BLOCK_IDS: Self = Self(1 << 2);
    /// Inline footnotes written as `^[text]`.
    pub const INLINE_FOOTNOTES: Self = Self(1 << 3);
    /// Inline `#tag` and `#nested/tag` pills.
    pub const TAGS: Self = Self(1 << 4);
    /// Inline and cross-run `==highlight==` spans.
    pub const HIGHLIGHTS: Self = Self(1 << 5);
    /// Non-standard single-character task statuses such as `- [/]` or `- [-]`.
    pub const CUSTOM_TASKS: Self = Self(1 << 6);
    /// Obsidian image display size suffixes (`![alt|300](img.png)`, `![[img.png|300x200]]`).
    pub const IMAGE_SIZE_SYNTAX: Self = Self(1 << 7);
    /// Extended Obsidian callouts (extra types, custom titles, and `+`/`-` folding).
    ///
    /// Standard GitHub alerts (`> [!NOTE]`, `> [!TIP]`, `> [!IMPORTANT]`,
    /// `> [!WARNING]`, `> [!CAUTION]`) remain active even when this flag is off.
    pub const OBSIDIAN_CALLOUTS: Self = Self(1 << 8);

    const ALL_BITS: u16 = Self::WIKILINKS.0
        | Self::COMMENTS.0
        | Self::BLOCK_IDS.0
        | Self::INLINE_FOOTNOTES.0
        | Self::TAGS.0
        | Self::HIGHLIGHTS.0
        | Self::CUSTOM_TASKS.0
        | Self::IMAGE_SIZE_SYNTAX.0
        | Self::OBSIDIAN_CALLOUTS.0;

    /// Returns an empty flag set with all Obsidian extensions disabled.
    #[inline]
    pub const fn empty() -> Self {
        Self(0)
    }

    /// Returns a flag set with every Obsidian extension enabled.
    #[inline]
    pub const fn all() -> Self {
        Self(Self::ALL_BITS)
    }

    /// Preset for portable GitHub Flavored Markdown with zero Obsidian rewrites.
    #[inline]
    pub const fn strict_gfm() -> Self {
        Self::empty()
    }

    /// Preset for MarkDev's full Obsidian-compatible vault dialect.
    #[inline]
    pub const fn obsidian_vault() -> Self {
        Self::all()
    }

    /// Returns the underlying bit representation.
    #[inline]
    pub const fn bits(self) -> u16 {
        self.0
    }

    /// Constructs flags from raw bits, ignoring any unknown high bits.
    #[inline]
    pub const fn from_bits_truncate(bits: u16) -> Self {
        Self(bits & Self::ALL_BITS)
    }

    /// Returns `true` if no extension flags are set.
    #[inline]
    pub const fn is_empty(self) -> bool {
        self.0 == 0
    }

    /// Returns `true` if every flag in `other` is set in `self`.
    #[inline]
    pub const fn contains(self, other: Self) -> bool {
        (self.0 & other.0) == other.0
    }

    /// Returns `true` if any flag in `other` is set in `self`.
    #[inline]
    pub const fn intersects(self, other: Self) -> bool {
        (self.0 & other.0) != 0
    }

    /// Returns the union of `self` and `other`.
    #[inline]
    pub const fn union(self, other: Self) -> Self {
        Self(self.0 | other.0)
    }

    /// Returns the intersection of `self` and `other`.
    #[inline]
    pub const fn intersection(self, other: Self) -> Self {
        Self(self.0 & other.0)
    }

    /// Returns the flags in `self` that are not in `other`.
    #[inline]
    pub const fn difference(self, other: Self) -> Self {
        Self(self.0 & !other.0)
    }

    /// Enables all flags in `other`.
    #[inline]
    pub fn insert(&mut self, other: Self) {
        self.0 |= other.0;
    }

    /// Disables all flags in `other`.
    #[inline]
    pub fn remove(&mut self, other: Self) {
        self.0 &= !other.0;
    }

    /// Sets or clears all flags in `other` according to `enabled`.
    #[inline]
    pub fn set(&mut self, other: Self, enabled: bool) {
        if enabled {
            self.insert(other);
        } else {
            self.remove(other);
        }
    }
}

impl Default for SyntaxExtensions {
    fn default() -> Self {
        Self::obsidian_vault()
    }
}

impl BitOr for SyntaxExtensions {
    type Output = Self;

    #[inline]
    fn bitor(self, rhs: Self) -> Self {
        Self(self.0 | rhs.0)
    }
}

impl BitOrAssign for SyntaxExtensions {
    #[inline]
    fn bitor_assign(&mut self, rhs: Self) {
        self.0 |= rhs.0;
    }
}

impl BitAnd for SyntaxExtensions {
    type Output = Self;

    #[inline]
    fn bitand(self, rhs: Self) -> Self {
        Self(self.0 & rhs.0)
    }
}

impl BitAndAssign for SyntaxExtensions {
    #[inline]
    fn bitand_assign(&mut self, rhs: Self) {
        self.0 &= rhs.0;
    }
}

impl BitXor for SyntaxExtensions {
    type Output = Self;

    #[inline]
    fn bitxor(self, rhs: Self) -> Self {
        Self(self.0 ^ rhs.0)
    }
}

impl BitXorAssign for SyntaxExtensions {
    #[inline]
    fn bitxor_assign(&mut self, rhs: Self) {
        self.0 ^= rhs.0;
    }
}

impl Sub for SyntaxExtensions {
    type Output = Self;

    #[inline]
    fn sub(self, rhs: Self) -> Self {
        Self(self.0 & !rhs.0)
    }
}

impl SubAssign for SyntaxExtensions {
    #[inline]
    fn sub_assign(&mut self, rhs: Self) {
        self.0 &= !rhs.0;
    }
}

impl Not for SyntaxExtensions {
    type Output = Self;

    #[inline]
    fn not(self) -> Self {
        Self(!self.0 & Self::ALL_BITS)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn presets_and_default_match_contract() {
        assert_eq!(
            SyntaxExtensions::default(),
            SyntaxExtensions::obsidian_vault()
        );
        assert!(SyntaxExtensions::strict_gfm().is_empty());
        assert_eq!(SyntaxExtensions::strict_gfm(), SyntaxExtensions::empty());
        assert_eq!(SyntaxExtensions::obsidian_vault(), SyntaxExtensions::all());
        assert_eq!(
            !SyntaxExtensions::strict_gfm(),
            SyntaxExtensions::obsidian_vault()
        );
    }

    #[test]
    fn bitwise_composition_works() {
        let mut custom =
            SyntaxExtensions::strict_gfm() | SyntaxExtensions::HIGHLIGHTS | SyntaxExtensions::TAGS;
        assert!(custom.contains(SyntaxExtensions::HIGHLIGHTS));
        assert!(custom.contains(SyntaxExtensions::TAGS));
        assert!(!custom.contains(SyntaxExtensions::COMMENTS));
        assert!(!custom.contains(SyntaxExtensions::WIKILINKS));

        custom |= SyntaxExtensions::COMMENTS;
        assert!(custom.contains(SyntaxExtensions::COMMENTS));

        custom -= SyntaxExtensions::TAGS;
        assert!(!custom.contains(SyntaxExtensions::TAGS));

        let removed = SyntaxExtensions::obsidian_vault() - SyntaxExtensions::COMMENTS;
        assert!(!removed.contains(SyntaxExtensions::COMMENTS));
        assert!(removed.contains(SyntaxExtensions::HIGHLIGHTS));
    }
}
