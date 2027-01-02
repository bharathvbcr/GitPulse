// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! What the sidebar remembers of its shape. Port of
//! `src/lib/sidebar/layoutStore.ts`, over the same keys.

use super::Store;
use serde::{Deserialize, Serialize};
use serde_json::Value;

pub const LAYOUT_KEY: &str = "gitpulse_sidebar_layout";
pub const SECTIONS_KEY: &str = "gitpulse_sidebar_sections";
pub const MIN_WIDTH: f32 = 264.;
pub const MAX_WIDTH: f32 = 560.;
pub const DEFAULT_WIDTH: f32 = 360.;
pub const RAIL_WIDTH: f32 = 44.;
pub const STEP: f32 = 16.;

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct Layout {
    pub width: f32,
    pub collapsed: bool,
}

impl Default for Layout {
    fn default() -> Self {
        Self {
            width: DEFAULT_WIDTH,
            collapsed: false,
        }
    }
}

pub fn clamp_width(width: f32) -> f32 {
    if width.is_finite() {
        width.round().clamp(MIN_WIDTH, MAX_WIDTH)
    } else {
        DEFAULT_WIDTH
    }
}

impl Layout {
    pub fn load(prefs: &Store) -> Self {
        let saved = prefs.read(LAYOUT_KEY).unwrap_or(Value::Null);
        Self {
            width: saved["width"]
                .as_f64()
                .map_or(DEFAULT_WIDTH, |width| clamp_width(width as f32)),
            collapsed: saved["collapsed"].as_bool().unwrap_or(false),
        }
    }

    pub fn save(self, prefs: &Store) -> Result<(), String> {
        prefs.set(LAYOUT_KEY, &self)
    }
}

/// Which of the two lists of changes are closed.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Closed {
    pub staged: bool,
    pub unstaged: bool,
}

impl Closed {
    pub fn load(prefs: &Store) -> Self {
        let saved = prefs.read(SECTIONS_KEY).unwrap_or(Value::Null);
        Self {
            staged: saved["staged"].as_bool().unwrap_or(false),
            unstaged: saved["unstaged"].as_bool().unwrap_or(false),
        }
    }

    pub fn save(self, prefs: &Store) -> Result<(), String> {
        prefs.set(SECTIONS_KEY, &self)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use waylode_gpui_views::kit::MemoryPrefs;

    #[test]
    fn a_width_stays_in_bounds() {
        assert_eq!(clamp_width(10.), MIN_WIDTH);
        assert_eq!(clamp_width(9_999.), MAX_WIDTH);
        assert_eq!(clamp_width(300.4), 300.);
        assert_eq!(clamp_width(f32::NAN), DEFAULT_WIDTH);
    }

    #[test]
    fn the_shape_comes_back_and_a_broken_one_is_the_default() {
        let prefs = MemoryPrefs::shared();
        let layout = Layout {
            width: 300.,
            collapsed: true,
        };
        layout.save(&*prefs).unwrap();
        assert_eq!(Layout::load(&*prefs), layout);
        for bad in [
            json!("x"),
            json!([1]),
            json!({"width": "wide", "collapsed": 1}),
        ] {
            prefs.write(LAYOUT_KEY, Some(bad.clone())).unwrap();
            prefs.write(SECTIONS_KEY, Some(bad)).unwrap();
            assert_eq!(Layout::load(&*prefs), Layout::default());
            assert_eq!(Closed::load(&*prefs), Closed::default());
        }
        prefs
            .write(SECTIONS_KEY, Some(json!({"staged": true})))
            .unwrap();
        assert!(Closed::load(&*prefs).staged && !Closed::load(&*prefs).unstaged);
    }
}
