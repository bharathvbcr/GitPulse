//! Scrollback depth policy and streaming bottom-pin protection.
//!
//! Mirrors `src/lib/terminal/viewControls.ts:L34-L58` and
//! `src/lib/terminal/scrollFeel.ts:L53-L234` so the GPUI terminal pane
//! matches xterm.js behavior identically.

use serde::{Deserialize, Serialize};

/// Minimum allowed scrollback rows (`viewControls.ts:34`).
pub const TERMINAL_SCROLLBACK_MIN: usize = 100;
/// Maximum allowed scrollback rows (`viewControls.ts:35`).
pub const TERMINAL_SCROLLBACK_MAX: usize = 50_000;
/// Default scrollback rows for interactive shell sessions (`viewControls.ts:36`).
pub const TERMINAL_SCROLLBACK_DEFAULT: usize = 10_000;
/// Default scrollback rows for coding agent sessions (`viewControls.ts:37`).
pub const TERMINAL_AGENT_SCROLLBACK_DEFAULT: usize = 4_000;

/// How long one wheel notch takes to glide, in ms (`scrollFeel.ts:53`).
pub const SMOOTH_SCROLL_MS: u64 = 150;
/// One notch in legacy `wheelDeltaY` units (`scrollFeel.ts:55`).
pub const WHEEL_NOTCH_UNITS: i32 = 120;
/// Pause in ms that ends a scroll gesture (`scrollFeel.ts:57`).
pub const GESTURE_GAP_MS: f64 = 250.0;
/// Below this many pixels a wheel event is resting trackpad jitter (`scrollFeel.ts:59`).
pub const MIN_WHEEL_DELTA: f64 = 1.0;

/// Clamps a scrollback setting to `[100, 50_000]`, falling back when missing or non-finite.
pub fn clamp_terminal_scrollback(value: Option<f64>, fallback: usize) -> usize {
    match value {
        Some(v) if v.is_finite() => {
            let rounded = v.round();
            if rounded <= TERMINAL_SCROLLBACK_MIN as f64 {
                TERMINAL_SCROLLBACK_MIN
            } else if rounded >= TERMINAL_SCROLLBACK_MAX as f64 {
                TERMINAL_SCROLLBACK_MAX
            } else {
                rounded as usize
            }
        }
        _ => fallback,
    }
}

/// Computes the scrollback row budget for a session (`viewControls.ts:49-58`).
pub fn terminal_scrollback_for(
    launcher: &str,
    has_task_run_id: bool,
    shell_setting: Option<f64>,
    agent_setting: Option<f64>,
) -> usize {
    let is_agent = launcher != "shell" || has_task_run_id;
    if is_agent {
        clamp_terminal_scrollback(agent_setting, TERMINAL_AGENT_SCROLLBACK_DEFAULT)
    } else {
        clamp_terminal_scrollback(shell_setting, TERMINAL_SCROLLBACK_DEFAULT)
    }
}

/// A wheel event normalized across platforms and test fixtures (`scrollFeel.ts:95`).
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WheelEventInput {
    pub delta_y: f64,
    #[serde(default)]
    pub delta_mode: u8,
    #[serde(default)]
    pub wheel_delta_y: Option<i32>,
    #[serde(default)]
    pub at_ms: f64,
}

/// `WheelEvent.DOM_DELTA_LINE` (`scrollFeel.ts:103`).
pub const DOM_DELTA_LINE: u8 = 1;

/// Returns whether a single wheel event is a physical mouse-wheel notch (`scrollFeel.ts:110`).
pub fn is_wheel_notch(event: &WheelEventInput) -> bool {
    if !event.delta_y.is_finite() || event.delta_y.abs() < MIN_WHEEL_DELTA {
        return false;
    }
    if event.delta_mode == DOM_DELTA_LINE {
        return true;
    }
    if let Some(legacy) = event.wheel_delta_y {
        return legacy != 0 && legacy.abs() % WHEEL_NOTCH_UNITS == 0;
    }
    event.delta_y.fract() == 0.0
}

/// Classified wheel sample (`scrollFeel.ts:119`).
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WheelSample {
    pub at: f64,
    pub delta_y: f64,
    pub wheel_delta_y: Option<i32>,
    pub delta_mode: u8,
    pub notch: bool,
    pub gesture_notch: bool,
}

/// Per-gesture notch classifier (`scrollFeel.ts:137`).
#[derive(Debug, Clone)]
pub struct GestureClassifier {
    gap_ms: f64,
    last_at: f64,
    gesture: bool,
}

impl Default for GestureClassifier {
    fn default() -> Self {
        Self::new(GESTURE_GAP_MS)
    }
}

impl GestureClassifier {
    pub fn new(gap_ms: f64) -> Self {
        Self {
            gap_ms,
            last_at: f64::NEG_INFINITY,
            gesture: false,
        }
    }

    pub fn classify(&mut self, event: &WheelEventInput) -> WheelSample {
        let notch = is_wheel_notch(event);
        if event.at_ms - self.last_at > self.gap_ms {
            self.gesture = notch;
        } else if !notch {
            self.gesture = false;
        }
        self.last_at = event.at_ms;
        WheelSample {
            at: event.at_ms,
            delta_y: event.delta_y,
            wheel_delta_y: event.wheel_delta_y,
            delta_mode: event.delta_mode,
            notch,
            gesture_notch: self.gesture,
        }
    }
}

/// Returns whether a scrollback-bound wheel event should immediately leave the bottom
/// so streaming output cannot snap the viewport back down (`scrollFeel.ts:181`).
pub fn should_leave_bottom(
    delta_y: f64,
    alternate_screen: bool,
    mouse_tracking: bool,
    history_rows: usize,
    display_offset: usize,
) -> bool {
    delta_y < 0.0 && !alternate_screen && !mouse_tracking && history_rows > 0 && display_offset == 0
}
