// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Small charts. A drawing is not in the accessibility tree, so each takes the
//! sentence that says what it shows.

use gpui::{
    canvas, div, fill, point, prelude::*, px, size, Bounds, Div, Hsla, PathBuilder, Pixels, Role,
    SharedString, Stateful,
};

/// Where `values` fall between the axis and the top, from 0 to 1. A value that
/// is not a number has no place, which is not the same as zero.
pub fn scaled(values: &[Option<f64>]) -> Vec<Option<f32>> {
    let known = values.iter().flatten().copied().filter(|v| v.is_finite());
    let top = known.fold(0_f64, f64::max);
    let scale = |value: f64| {
        if top > 0. {
            (value.max(0.) / top) as f32
        } else {
            0.
        }
    };
    let finite = |value: &Option<f64>| value.filter(|v| v.is_finite()).map(scale);
    values.iter().map(finite).collect()
}

fn frame(
    id: impl Into<SharedString>,
    says: impl Into<SharedString>,
    height: Pixels,
) -> Stateful<Div> {
    div()
        .id(id.into())
        .role(Role::Figure)
        .aria_label(says.into())
        .w_full()
        .flex_none()
        .h(height)
}

/// Upright bars from zero. A missing value leaves a gap with a mark on the
/// axis.
pub fn bars(
    id: impl Into<SharedString>,
    says: impl Into<SharedString>,
    values: Vec<Option<f64>>,
    color: Hsla,
    axis: Hsla,
    height: Pixels,
) -> Stateful<Div> {
    frame(id, says, height).child(
        canvas(
            |_, _, _| {},
            move |bounds, (), window, _| {
                let places = scaled(&values);
                let step = bounds.size.width / places.len().max(1) as f32;
                let gap = (step * 0.2).min(px(2.));
                for (at, place) in places.iter().enumerate() {
                    let left = bounds.left() + step * at as f32;
                    let (tall, ink) = match place {
                        // A small value is still seen.
                        Some(part) if *part > 0. => {
                            ((bounds.size.height * *part).max(px(1.)), color)
                        }
                        Some(_) => continue,
                        None => (px(1.), axis),
                    };
                    let bar = Bounds::new(
                        point(left, bounds.bottom() - tall),
                        size((step - gap).max(px(0.5)), tall),
                    );
                    window.paint_quad(fill(bar, ink));
                }
            },
        )
        .size_full(),
    )
}

/// A line through the values, broken where one is missing.
pub fn sparkline(
    id: impl Into<SharedString>,
    says: impl Into<SharedString>,
    values: Vec<Option<f64>>,
    color: Hsla,
    height: Pixels,
) -> Stateful<Div> {
    frame(id, says, height).child(
        canvas(
            |_, _, _| {},
            move |bounds, (), window, _| {
                let places = scaled(&values);
                let step = bounds.size.width / places.len().saturating_sub(1).max(1) as f32;
                let room = bounds.size.height - px(2.);
                let mut runs: Vec<Vec<gpui::Point<Pixels>>> = vec![Vec::new()];
                for (at, place) in places.iter().enumerate() {
                    match (place, runs.last_mut()) {
                        (Some(part), Some(run)) => run.push(point(
                            bounds.left() + step * at as f32,
                            bounds.bottom() - px(1.) - room * *part,
                        )),
                        _ => runs.push(Vec::new()),
                    }
                }
                for run in runs {
                    match run.as_slice() {
                        [] => {}
                        [only] => {
                            let dot = Bounds::centered_at(*only, size(px(2.), px(2.)));
                            window.paint_quad(fill(dot, color));
                        }
                        [first, rest @ ..] => {
                            let mut path = PathBuilder::stroke(px(1.5));
                            path.move_to(*first);
                            for next in rest {
                                path.line_to(*next);
                            }
                            if let Ok(path) = path.build() {
                                window.paint_path(path, color);
                            }
                        }
                    }
                }
            },
        )
        .size_full(),
    )
}

#[cfg(test)]
mod tests {
    use super::scaled;

    #[test]
    fn a_missing_value_is_not_zero() {
        let places = scaled(&[Some(2.), None, Some(4.), Some(f64::NAN), Some(-1.)]);
        assert_eq!(places, [Some(0.5), None, Some(1.), None, Some(0.)]);
        assert_eq!(scaled(&[Some(0.)]), [Some(0.)]);
    }
}
