// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! The Lucide icons the Svelte app uses, compiled in. `icon_data.rs` is written
//! by `scripts/gen-gpui-icons.mjs`.

use gpui::{prelude::*, svg, Hsla, Pixels, Svg};

macro_rules! icons {
    ($($name:ident, $slug:literal, $shape:literal;)*) => {
        #[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
        pub enum Icon { $($name,)* }

        impl Icon {
            pub const ALL: &'static [Icon] = &[$(Icon::$name,)*];

            /// The name Lucide and the Svelte app use, such as `git-branch`.
            pub fn slug(self) -> &'static str {
                match self { $(Icon::$name => $slug,)* }
            }

            pub(super) fn markup(self) -> &'static str {
                match self {
                    $(Icon::$name => concat!(
                        "<svg xmlns=\"http://www.w3.org/2000/svg\" viewBox=\"0 0 24 24\" ",
                        "fill=\"none\" stroke=\"#000\" stroke-width=\"2\" ",
                        "stroke-linecap=\"round\" stroke-linejoin=\"round\">",
                        $shape,
                        "</svg>"
                    ),)*
                }
            }
        }
    };
}
pub(super) use icons;

pub use super::icon_data::Icon;

/// An icon of one colour. It carries no name of its own: put the words on the
/// control that holds it.
pub fn icon(icon: Icon, size: Pixels, color: Hsla) -> Svg {
    svg()
        .data(icon.markup().as_bytes())
        .size(size)
        .flex_none()
        .text_color(color)
}

#[cfg(test)]
mod tests {
    use super::Icon;

    #[test]
    fn every_icon_has_a_shape_and_its_own_name() {
        let mut slugs: Vec<_> = Icon::ALL.iter().map(|icon| icon.slug()).collect();
        for icon in Icon::ALL {
            assert!(icon.markup().contains("/>"), "{} is empty", icon.slug());
        }
        slugs.sort_unstable();
        slugs.dedup();
        assert_eq!(slugs.len(), Icon::ALL.len());
    }
}
