// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Colours, type sizes and density of the native views.
//!
//! [`Theme::of`] answers for the window it is asked about: the person's choice
//! when the app stored one with [`Theme::set`], and the system's otherwise.

use gpui::{px, App, Global, Hsla, Pixels, Rgba, Window, WindowAppearance};

pub use crate::explorer::text::{CODE_FONT, UI_FONT};
pub use crate::explorer::theme::{Palette, TokenKind};

/// The type scale of `src/app.css`.
pub const TEXT_MICRO: Pixels = px(10.);
pub const TEXT_META: Pixels = px(11.);
pub const TEXT_BODY: Pixels = px(12.);
pub const TEXT_TITLE: Pixels = px(13.);
pub const TEXT_HEAD: Pixels = px(15.);
pub const TEXT_LARGE: Pixels = px(18.);
pub const TEXT_DISPLAY: Pixels = px(24.);

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Mode {
    #[default]
    System,
    Light,
    Dark,
}

/// How tall rows are.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Density {
    Compact,
    #[default]
    Comfortable,
}

/// What the person chose in Appearance.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Choice {
    pub mode: Mode,
    /// Replaces the accent of the palette.
    pub accent: Option<Hsla>,
    pub density: Density,
    /// Replaces the palette of each mode, for an imported theme.
    pub light: Option<Palette>,
    pub dark: Option<Palette>,
    pub ui_font: Option<String>,
    pub code_font: Option<String>,
}

impl Global for Choice {}

/// The theme of one window at one moment. Cheap to copy; ask for it in each
/// `render`.
#[derive(Clone, Copy, Debug)]
pub struct Theme {
    pub palette: Palette,
    pub is_dark: bool,
    pub density: Density,
}

impl std::ops::Deref for Theme {
    type Target = Palette;

    fn deref(&self) -> &Palette {
        &self.palette
    }
}

impl Theme {
    pub fn of(window: &Window, cx: &App) -> Self {
        let system = matches!(
            window.appearance(),
            WindowAppearance::Dark | WindowAppearance::VibrantDark
        );
        Self::from_choice(cx.try_global::<Choice>(), system)
    }

    fn from_choice(choice: Option<&Choice>, system_is_dark: bool) -> Self {
        let mode = choice.map_or(Mode::System, |choice| choice.mode);
        let is_dark = match mode {
            Mode::System => system_is_dark,
            Mode::Light => false,
            Mode::Dark => true,
        };
        let own = choice.and_then(|choice| if is_dark { choice.dark } else { choice.light });
        let mut palette = own.unwrap_or_else(|| {
            if is_dark {
                Palette::dark()
            } else {
                Palette::light()
            }
        });
        if let Some(accent) = choice.and_then(|choice| choice.accent) {
            palette.accent = accent;
            palette.on_accent = readable_on(accent);
            palette.selection = accent.opacity(if is_dark { 0.25 } else { 0.2 });
            palette.current_line = accent.opacity(0.07);
        }
        Self {
            palette,
            is_dark,
            density: choice.map_or(Density::default(), |choice| choice.density),
        }
    }

    /// Stores the person's choice and draws every window again.
    pub fn set(choice: Choice, cx: &mut App) {
        cx.set_global(choice);
        cx.refresh_windows();
    }

    /// The height of a one-line row.
    pub fn row_height(&self) -> Pixels {
        match self.density {
            Density::Compact => px(22.),
            Density::Comfortable => px(28.),
        }
    }

    /// A colour behind a chip or notice whose text is `ink`.
    pub fn tint(&self, ink: Hsla) -> Hsla {
        ink.opacity(if self.is_dark { 0.16 } else { 0.12 })
    }

    /// The colour of a series in a chart. Seven, then around again.
    pub fn series(&self, at: usize) -> Hsla {
        let tokens = [
            TokenKind::Function,
            TokenKind::String,
            TokenKind::Number,
            TokenKind::Keyword,
            TokenKind::Type,
            TokenKind::Operator,
            TokenKind::Attribute,
        ];
        self.palette.token(tokens[at % tokens.len()])
    }
}

/// Black or white, whichever reads better on `color`.
pub fn readable_on(color: Hsla) -> Hsla {
    let linear = |value: f32| {
        if value <= 0.040_45 {
            value / 12.92
        } else {
            ((value + 0.055) / 1.055).powf(2.4)
        }
    };
    let rgb = Rgba::from(color);
    let luminance = 0.2126 * linear(rgb.r) + 0.7152 * linear(rgb.g) + 0.0722 * linear(rgb.b);
    // Where black and white have the same contrast.
    if luminance > 0.179 {
        gpui::black()
    } else {
        gpui::white()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::rgb;

    #[test]
    fn a_choice_wins_over_the_system() {
        let choice = Choice {
            mode: Mode::Light,
            accent: Some(rgb(0xffcc00).into()),
            ..Choice::default()
        };
        let theme = Theme::from_choice(Some(&choice), true);
        assert!(!theme.is_dark);
        assert_eq!(theme.bg, Palette::light().bg);
        assert_eq!(theme.on_accent, gpui::black(), "text on yellow is dark");
        assert!(Theme::from_choice(None, true).is_dark);
    }
}
