// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Panning the branch columns, and where the card of a commit opens.
//! Ported from `src/lib/canvas/graphInteraction.ts`. GPUI already turns line
//! and page wheels into pixels and scrolls the list itself.

const PAN_THRESHOLD: f32 = 5.0;

/// How far a wheel turn moves the columns sideways. `None` leaves it to the
/// list. Control is the zoom gesture, which must do neither.
pub fn wheel_pan(dx: f32, dy: f32, shift: bool, control: bool, scrolls: bool) -> Option<f32> {
    if control {
        return Some(0.0);
    }
    let finite = |value: f32| if value.is_finite() { value } else { 0.0 };
    let (dx, dy) = (finite(dx), finite(dy));
    if !scrolls {
        return None;
    }
    if shift {
        // Some platforms turn a shifted wheel sideways themselves.
        return Some(if dx.abs() > dy.abs() { dx } else { dy });
    }
    (dx.abs() > dy.abs()).then_some(dx)
}

/// Whether a press has moved far enough to be a drag and no longer a click.
pub fn is_pan(from: (f32, f32), to: (f32, f32)) -> bool {
    let (dx, dy) = (to.0 - from.0, to.1 - from.1);
    dx * dx + dy * dy >= PAN_THRESHOLD * PAN_THRESHOLD
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_shifted_or_sideways_wheel_pans_and_the_rest_scrolls() {
        assert_eq!(wheel_pan(0.0, 40.0, false, true, true), Some(0.0));
        assert_eq!(wheel_pan(0.0, 50.0, true, false, true), Some(50.0));
        assert_eq!(wheel_pan(30.0, 4.0, false, false, true), Some(30.0));
        assert_eq!(wheel_pan(0.0, 20.0, false, false, true), None);
        assert_eq!(wheel_pan(30.0, 4.0, false, false, false), None);
        assert_eq!(wheel_pan(f32::NAN, 4.0, false, false, true), None);
    }

    #[test]
    fn a_small_move_is_still_a_click() {
        assert!(!is_pan((100.0, 50.0), (103.0, 51.0)));
        assert!(is_pan((100.0, 50.0), (108.0, 50.0)));
    }
}
