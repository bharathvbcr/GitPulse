// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! How the width of the page is shared between its parts.

use serde::{Deserialize, Serialize};

pub const TREE_WIDTH: f32 = 288.;
pub const PULSE_WIDTH: f32 = 320.;
pub const EDITOR_MIN_WIDTH: f32 = 420.;
/// What the space around a side pane takes.
pub const GUTTERS: f32 = 12.;
pub const GROUP_MIN_WIDTH: f32 = 300.;
pub const TREE_MIN_WIDTH: f32 = 180.;
pub const TREE_STEP: f32 = 16.;
pub const TREE_PREF: &str = "gitpulse_file_tree_column";
const TREE_MOST: f32 = 4000.;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum SidePane {
    #[default]
    Tree,
    Pulse,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LayoutMode {
    Unmeasured,
    Wide,
    Single,
    /// One pane at a time has the whole page.
    Compact,
}

#[derive(Clone, Copy, Debug)]
pub struct Wanted {
    pub width: f32,
    pub tree: bool,
    pub pulse: bool,
    /// The side asked for last, which stays when only one fits.
    pub preferred: SidePane,
    /// A side that takes the page while none fits beside the editor.
    pub compact: Option<SidePane>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PaneLayout {
    pub mode: LayoutMode,
    pub tree: bool,
    pub pulse: bool,
    pub editor: bool,
}

/// The editor keeps its least width before either side gets any.
pub fn pane_layout(wanted: Wanted) -> PaneLayout {
    let layout = |mode, side: Option<SidePane>, editor| PaneLayout {
        mode,
        tree: side == Some(SidePane::Tree),
        pulse: side == Some(SidePane::Pulse),
        editor,
    };
    if !wanted.width.is_finite() || wanted.width <= 0. {
        return layout(LayoutMode::Unmeasured, None, true);
    }
    let (tree, pulse) = (TREE_WIDTH + GUTTERS, PULSE_WIDTH + GUTTERS);
    let both = if wanted.tree { tree } else { 0. } + if wanted.pulse { pulse } else { 0. };
    if wanted.width >= EDITOR_MIN_WIDTH + both {
        return PaneLayout {
            mode: LayoutMode::Wide,
            tree: wanted.tree,
            pulse: wanted.pulse,
            editor: true,
        };
    }
    let asked = |side| match side {
        SidePane::Tree => wanted.tree,
        SidePane::Pulse => wanted.pulse,
    };
    let fits = |side| {
        let takes = if side == SidePane::Tree { tree } else { pulse };
        asked(side) && wanted.width >= EDITOR_MIN_WIDTH + takes
    };
    if let Some(side) = wanted.compact.filter(|it| asked(*it) && !fits(*it)) {
        return layout(LayoutMode::Compact, Some(side), false);
    }
    let order = match wanted.preferred {
        SidePane::Tree => [SidePane::Tree, SidePane::Pulse],
        SidePane::Pulse => [SidePane::Pulse, SidePane::Tree],
    };
    match order.into_iter().find(|side| fits(*side)) {
        Some(side) => layout(LayoutMode::Single, Some(side), true),
        None => layout(LayoutMode::Compact, None, true),
    }
}

/// The width of each group, or `None` when one is shown at a time.
pub fn group_widths(width: f32, shares: &[f64]) -> Option<Vec<f32>> {
    let count = shares.len();
    if count < 2 || !width.is_finite() || width < count as f32 * GROUP_MIN_WIDTH {
        return None;
    }
    let usable = |it: &f64| {
        if it.is_finite() && *it > 0. {
            *it as f32
        } else {
            0.
        }
    };
    let shares: Vec<f32> = shares.iter().map(usable).collect();
    let mut pinned = vec![false; count];
    loop {
        let fixed = pinned.iter().filter(|it| **it).count();
        let room = width - fixed as f32 * GROUP_MIN_WIDTH;
        let free: f32 = (0..count).filter(|i| !pinned[*i]).map(|i| shares[i]).sum();
        let widths: Vec<f32> = (0..count)
            .map(|i| {
                if pinned[i] {
                    GROUP_MIN_WIDTH
                } else if free > 0. {
                    room * shares[i] / free
                } else {
                    room / (count - fixed) as f32
                }
            })
            .collect();
        match (0..count).find(|&i| !pinned[i] && widths[i] < GROUP_MIN_WIDTH) {
            Some(short) => pinned[short] = true,
            None => return Some(widths),
        }
    }
}

/// A width of the tree that leaves the rest of the row `reserve`.
pub fn clamp_tree_width(wanted: f32, row: f32, reserve: f32) -> f32 {
    if !wanted.is_finite() {
        return TREE_WIDTH;
    }
    let most = if row.is_finite() && row > 0. {
        let room = (row - reserve.max(0.)).floor();
        (row / 2.)
            .floor()
            .min(room)
            .clamp(TREE_MIN_WIDTH, TREE_MOST)
    } else {
        TREE_MOST
    };
    wanted.round().clamp(TREE_MIN_WIDTH, most)
}

#[derive(Serialize, Deserialize)]
pub struct KeptWidth {
    pub width: f32,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn wanted(width: f32) -> Wanted {
        Wanted {
            width,
            tree: true,
            pulse: true,
            preferred: SidePane::Tree,
            compact: None,
        }
    }

    fn shape(wanted: Wanted) -> (LayoutMode, bool, bool, bool) {
        let it = pane_layout(wanted);
        (it.mode, it.tree, it.pulse, it.editor)
    }

    #[test]
    fn both_sides_show_only_when_the_editor_keeps_its_width() {
        let all = TREE_WIDTH + PULSE_WIDTH + 2. * GUTTERS + EDITOR_MIN_WIDTH;
        assert_eq!(shape(wanted(all)), (LayoutMode::Wide, true, true, true));
        assert_eq!(
            shape(wanted(all - 1.)),
            (LayoutMode::Single, true, false, true)
        );
        assert_eq!(
            shape(wanted(0.)),
            (LayoutMode::Unmeasured, false, false, true)
        );
    }

    #[test]
    fn the_side_asked_for_last_stays() {
        let pulse = Wanted {
            preferred: SidePane::Pulse,
            ..wanted(900.)
        };
        assert_eq!(shape(pulse), (LayoutMode::Single, false, true, true));
        // The pulse does not fit here, and the tree does.
        let least = TREE_WIDTH + GUTTERS + EDITOR_MIN_WIDTH;
        let pulse = Wanted {
            width: least,
            ..pulse
        };
        assert_eq!(shape(pulse), (LayoutMode::Single, true, false, true));
        let asked = Wanted {
            compact: Some(SidePane::Pulse),
            ..pulse
        };
        assert_eq!(shape(asked), (LayoutMode::Compact, false, true, false));
    }

    #[test]
    fn a_side_takes_the_page_when_none_fits() {
        let narrow = wanted(TREE_WIDTH + GUTTERS + EDITOR_MIN_WIDTH - 1.);
        assert_eq!(shape(narrow), (LayoutMode::Compact, false, false, true));
        let asked = Wanted {
            compact: Some(SidePane::Tree),
            ..narrow
        };
        assert_eq!(shape(asked), (LayoutMode::Compact, true, false, false));
        let hidden = Wanted {
            tree: false,
            ..asked
        };
        assert_eq!(shape(hidden), (LayoutMode::Compact, false, false, true));
    }

    #[test]
    fn a_group_below_the_least_width_takes_from_the_wider_ones() {
        assert_eq!(group_widths(1000., &[1.]), None);
        assert_eq!(group_widths(599., &[0.5, 0.5]), None);
        assert_eq!(group_widths(1000., &[0.5, 0.5]), Some(vec![500., 500.]));
        assert_eq!(group_widths(1000., &[0.1, 0.9]), Some(vec![300., 700.]));
        let three = group_widths(1000., &[0.05, 0.05, 0.9]).unwrap();
        assert_eq!(three, [300., 300., 400.]);
        assert_eq!(group_widths(800., &[f64::NAN, 0.]), Some(vec![400., 400.]));
    }

    #[test]
    fn the_tree_leaves_room_for_the_rest() {
        assert_eq!(clamp_tree_width(f32::NAN, 0., 0.), TREE_WIDTH);
        assert_eq!(clamp_tree_width(10., 1000., 0.), TREE_MIN_WIDTH);
        assert_eq!(clamp_tree_width(900., 1000., 180.), 500.);
        assert_eq!(clamp_tree_width(900., 1000., 700.), 300.);
        assert_eq!(clamp_tree_width(900., 200., 700.), TREE_MIN_WIDTH);
        assert_eq!(clamp_tree_width(9000., 0., 0.), TREE_MOST);
    }
}
