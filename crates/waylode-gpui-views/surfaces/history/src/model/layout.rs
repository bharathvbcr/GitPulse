// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! How wide the branch columns are beside the commits.
//! Ported from `src/lib/graph/graphLayout.ts` and `src/lib/dom/overflowHint.ts`.

use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum WidthMode {
    #[default]
    Balanced,
    Wide,
    Full,
}

impl WidthMode {
    fn limit(self) -> f32 {
        match self {
            Self::Balanced => 440.0,
            Self::Wide => 720.0,
            Self::Full => f32::INFINITY,
        }
    }
}

pub const MIN_CONTENT: f32 = 220.0;
pub const MAX_CONTENT: f32 = 4_096.0;
/// What the commits keep, however many branches there are.
pub const COMMIT_RESERVE: f32 = 480.0;

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Layout {
    pub content: f32,
    pub viewport: f32,
    pub remaining: f32,
    pub scrolls: bool,
    pub clipped: f32,
}

fn sane(value: f32, fallback: f32) -> f32 {
    if value.is_finite() && value >= 0.0 {
        value
    } else {
        fallback
    }
}

pub fn resolve(lanes: f32, avatar: f32, available: f32, mode: WidthMode) -> Layout {
    let available = sane(available, 0.0);
    let natural = sane(lanes, MIN_CONTENT) + sane(avatar, 0.0);
    let content = natural.min(MAX_CONTENT);
    let clipped = (natural - content).max(0.0);
    if available == 0.0 {
        return Layout {
            content,
            scrolls: content > 0.0,
            clipped,
            ..Default::default()
        };
    }
    let reserve = COMMIT_RESERVE.min(available * 0.55);
    let viewport = content
        .min(available)
        .min((available - reserve).max(0.0))
        .min(mode.limit());
    Layout {
        content,
        viewport,
        remaining: (available - viewport).max(0.0),
        scrolls: content > viewport + 0.5,
        clipped,
    }
}

/// Says that branch columns are not drawn, when some are not.
pub fn clip_notice(clipped: f32, lane: f32) -> Option<String> {
    if clipped.is_nan() || clipped <= 0.0 {
        return None;
    }
    if lane <= 0.0 {
        return Some(
            "Some branch columns extend past the 4,096 px the graph can draw and are not shown."
                .into(),
        );
    }
    let lanes = (clipped / lane).ceil().max(1.0) as usize;
    let (s, extend, are) = if lanes == 1 {
        ("", "extends", "is")
    } else {
        ("s", "extend", "are")
    };
    Some(format!(
        "{lanes} branch column{s} {extend} past the 4,096 px the graph can draw and {are} not shown."
    ))
}

/// Which sides of the columns still hide something: (left, right).
pub fn overflow(scroll: f32, viewport: f32, content: f32) -> (bool, bool) {
    let most = (sane(content, 0.0) - sane(viewport, 0.0)).max(0.0);
    if most <= 0.5 {
        return (false, false);
    }
    let at = clamp_scroll(scroll, viewport, content);
    let edge = (most / 2.0).min(1.0);
    (at > edge, most - at > edge)
}

pub fn clamp_scroll(scroll: f32, viewport: f32, content: f32) -> f32 {
    let most = (sane(content, 0.0) - sane(viewport, 0.0)).max(0.0);
    if scroll.is_finite() {
        scroll.clamp(0.0, most)
    } else {
        0.0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn caps_a_wide_graph_before_it_starves_the_commits() {
        let layout = resolve(1_900.0, 28.0, 1_840.0, WidthMode::Balanced);
        assert_eq!(layout.content, 1_928.0);
        assert_eq!(layout.viewport, 440.0);
        assert_eq!(layout.remaining, 1_400.0);
        assert!(layout.scrolls);
    }

    #[test]
    fn keeps_the_reserve_in_full_width() {
        let layout = resolve(2_400.0, 0.0, 1_840.0, WidthMode::Full);
        assert_eq!((layout.viewport, layout.remaining), (1_360.0, 480.0));
    }

    #[test]
    fn uses_the_packed_width_of_ordinary_repositories() {
        let tight = resolve(72.0, 24.0, 1_200.0, WidthMode::Wide);
        assert_eq!(
            (
                tight.content,
                tight.viewport,
                tight.remaining,
                tight.scrolls
            ),
            (96.0, 96.0, 1_104.0, false)
        );
        let wider = resolve(260.0, 24.0, 1_200.0, WidthMode::Wide);
        assert_eq!((wider.content, wider.remaining), (284.0, 916.0));
    }

    #[test]
    fn stays_finite_for_corrupt_measurements() {
        let odd = resolve(f32::INFINITY, f32::NAN, 1_000.0, WidthMode::Balanced);
        assert_eq!(odd.content, 220.0);
        assert!(odd.viewport.is_finite());
        let huge = resolve(f32::MAX, 50.0, 1_000.0, WidthMode::Full);
        assert_eq!(huge.content, MAX_CONTENT);
        assert!(huge.viewport < 1_000.0);
    }

    #[test]
    fn shrinks_in_step_in_a_narrow_pane() {
        let layout = resolve(900.0, 0.0, 320.0, WidthMode::Full);
        assert!((layout.viewport - 144.0).abs() < 0.01);
        assert!((layout.remaining - 176.0).abs() < 0.01);
    }

    #[test]
    fn cues_only_the_side_that_hides_lanes() {
        assert_eq!(overflow(0.0, 440.0, 1_200.0), (false, true));
        assert_eq!(overflow(400.0, 440.0, 1_200.0), (true, true));
        assert_eq!(overflow(760.0, 440.0, 1_200.0), (true, false));
        assert_eq!(overflow(0.0, 440.0, 440.0), (false, false));
    }

    #[test]
    fn clamps_a_stale_pan() {
        assert_eq!(clamp_scroll(900.0, 440.0, 1_200.0), 760.0);
        assert_eq!(clamp_scroll(-12.0, 440.0, 1_200.0), 0.0);
        assert_eq!(clamp_scroll(f32::NAN, 440.0, 200.0), 0.0);
    }

    #[test]
    fn says_what_is_not_drawn() {
        assert_eq!(
            resolve(MAX_CONTENT + 600.0, 0.0, 1_840.0, WidthMode::Full).clipped,
            600.0
        );
        assert_eq!(
            resolve(300.0, 28.0, 1_840.0, WidthMode::Balanced).clipped,
            0.0
        );
        assert_eq!(
            resolve(9_000.0, 0.0, 0.0, WidthMode::Full).clipped,
            9_000.0 - MAX_CONTENT
        );
        assert_eq!(clip_notice(0.0, 30.0), None);
        assert_eq!(clip_notice(f32::NAN, 30.0), None);
        let many = clip_notice(600.0, 30.0).unwrap();
        assert!(many.contains("20 branch columns extend past the 4,096 px"));
        assert!(clip_notice(10.0, 30.0)
            .unwrap()
            .contains("1 branch column extends"));
        assert!(clip_notice(600.0, 0.0)
            .unwrap()
            .contains("Some branch columns extend"));
    }
}
