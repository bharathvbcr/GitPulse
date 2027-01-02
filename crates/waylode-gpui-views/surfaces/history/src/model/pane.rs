// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! The height of the commit pane. Ported from `src/lib/ui/paneHeight.ts`.

pub const MIN: f32 = 140.0;
pub const MAX: f32 = 1_600.0;
pub const DEFAULT: f32 = 256.0;
pub const STEP: f32 = 24.0;
/// What the list above keeps.
pub const MIN_VIEW: f32 = 160.0;

pub fn clamp(height: f32) -> f32 {
    if height.is_finite() {
        height.clamp(MIN, MAX).round()
    } else {
        DEFAULT
    }
}

/// The height that leaves the list its minimum. A room not measured yet is
/// not a room without space.
pub fn fit(asked: f32, room: f32) -> f32 {
    let asked = clamp(asked);
    if !room.is_finite() || room <= 0.0 {
        return asked;
    }
    asked.min((room - MIN_VIEW).round()).max(MIN)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stays_inside_its_bounds() {
        assert_eq!(clamp(300.4), 300.0);
        assert_eq!(clamp(300.6), 301.0);
        assert_eq!(clamp(0.0), MIN);
        assert_eq!(clamp(9_999.0), MAX);
        for odd in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
            assert_eq!(clamp(odd), DEFAULT);
        }
    }

    #[test]
    fn leaves_the_list_its_room() {
        assert_eq!(fit(300.0, 900.0), 300.0);
        assert_eq!(fit(500.0, 400.0), 240.0);
        assert_eq!(fit(400.0, 200.0), MIN);
        assert_eq!(fit(300.0, 0.0), 300.0);
        assert_eq!(fit(300.0, f32::NAN), 300.0);
    }
}
