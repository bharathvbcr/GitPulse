// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! A row of tabs that scrolls sideways, for every strip in this crate.

use gpui::{px, Pixels, ScrollHandle};

/// Part of an item that may be cut off before it counts as hidden.
const HIDDEN_BELOW: f32 = 0.98;

/// Where a strip is scrolled to, and the tab last brought into it. The
/// element must use [`Self::scroll`] and hold one child per item.
pub struct FollowStrip<K> {
    pub scroll: ScrollHandle,
    shown: Option<K>,
}

impl<K> Default for FollowStrip<K> {
    fn default() -> Self {
        Self {
            scroll: ScrollHandle::new(),
            shown: None,
        }
    }
}

impl<K: Clone + PartialEq> FollowStrip<K> {
    /// Brings the active tab into the strip when another one becomes active,
    /// and not otherwise: a strip scrolled by hand stays where it was put.
    pub fn follow(&mut self, active: Option<&K>, at: Option<usize>) {
        if self.shown.as_ref() == active {
            return;
        }
        if let Some(at) = at {
            self.scroll.scroll_to_item(at);
        }
        self.shown = active.cloned();
    }

    /// Brings the active tab back at the next [`Self::follow`].
    pub fn forget(&mut self) {
        self.shown = None;
    }
}

/// Which children of a strip cannot be seen, by the layout just made.
pub fn hidden_items(scroll: &ScrollHandle) -> Vec<usize> {
    let view = scroll.bounds();
    let shift = scroll.offset().x;
    let is_hidden = |left: Pixels, right: Pixels| {
        let seen = (right.min(view.right()) - left.max(view.left())).max(px(0.));
        seen < (right - left) * HIDDEN_BELOW
    };
    (0..)
        .map_while(|at| scroll.bounds_for_item(at))
        .enumerate()
        .filter(|(_, item)| is_hidden(item.left() + shift, item.right() + shift))
        .map(|(at, _)| at)
        .collect()
}
