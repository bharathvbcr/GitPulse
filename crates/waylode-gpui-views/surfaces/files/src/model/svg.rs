// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! An SVG picture: whether it can be drawn, its size, and the zoom. Ported
//! from `src/lib/files/svgPreview.ts`.

use std::borrow::Cow;
use std::sync::LazyLock;

use fancy_regex::{Captures, Regex};

pub const MAX_BYTES: usize = 1024 * 1024;
pub const ZOOM_STEPS: [f32; 13] = [
    25., 50., 75., 100., 125., 150., 200., 300., 400., 600., 800., 1200., 1600.,
];
const DEFAULT_SIZE: (f32, f32) = (300., 150.);

fn fixed(pattern: &str) -> Regex {
    Regex::new(pattern).expect("the pattern is fixed")
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct SvgStats {
    pub bytes: usize,
    pub lines: usize,
    pub width: f32,
    pub height: f32,
    /// Where the size came from: the attributes, the view box, or a default.
    pub sized_by: &'static str,
    pub view_box: Option<[f32; 4]>,
    pub elements: usize,
    pub paths: usize,
    pub has_script: bool,
    pub has_animation: bool,
    /// Pictures and references outside the file, which are not loaded.
    pub outside: usize,
}

/// What can be drawn, or why nothing can.
#[derive(Clone, Debug)]
pub struct Prepared {
    pub stats: SvgStats,
    pub xml: Result<String, String>,
}

pub fn prepare(text: &str) -> Prepared {
    static ROOT: LazyLock<Regex> = LazyLock::new(|| {
        fixed(
            r#"(?s)^(?:\s|<\?.*?\?>|<!--.*?-->|<!DOCTYPE(?:[^>\[]|\[.*?\])*>)*<([A-Za-z_][\w.:-]*)((?:[^>"']|"[^"]*"|'[^']*')*)(>?)"#,
        )
    });
    let mut stats = SvgStats {
        bytes: text.len(),
        lines: text.split('\n').count(),
        width: DEFAULT_SIZE.0,
        height: DEFAULT_SIZE.1,
        sized_by: "a default",
        ..Default::default()
    };
    let refuse = |stats, why: String| Prepared {
        stats,
        xml: Err(why),
    };
    if text.len() > MAX_BYTES {
        let why = "This SVG is over 1 MB, so it is not drawn. Its code is still here.";
        return refuse(stats, why.into());
    }
    if text.trim().is_empty() {
        return refuse(stats, "This SVG is empty.".into());
    }
    let text = text.trim_start_matches('\u{feff}');
    let root = match ROOT.captures(text) {
        Ok(Some(root)) => root,
        _ => return refuse(stats, "Missing root <svg> element.".into()),
    };
    let group = |i: usize| root.get(i).map_or("", |it| it.as_str());
    let name = group(1).to_string();
    if name.rsplit(':').next() != Some("svg") {
        let why = format!("Missing root <svg> element. Document root is <{name}>.");
        return refuse(stats, why);
    }
    if group(3).is_empty() {
        return refuse(stats, "Unclosed <svg> start tag.".into());
    }
    let attributes = group(2).to_string();
    let end = root.get(2).map_or(0, |it| it.end());
    measure(&attributes, &mut stats);
    count(text, &mut stats);
    if !attributes.ends_with('/') && !text.contains(&format!("</{name}")) {
        return refuse(stats, "Unclosed <svg> element (missing </svg>).".into());
    }
    let prefix = name.strip_suffix(":svg");
    let space = match prefix {
        Some(prefix) => format!("xmlns:{prefix}"),
        None => "xmlns".to_string(),
    };
    let mut drawn = text.to_string();
    match attribute(&attributes, &space) {
        Some(uri) if uri != "http://www.w3.org/2000/svg" => {
            let why = "Root <svg> element must use the SVG namespace (http://www.w3.org/2000/svg).";
            return refuse(stats, why.into());
        }
        Some(_) => {}
        // A file written for a page often leaves it out.
        None => {
            let at = end - usize::from(attributes.ends_with('/'));
            drawn.insert_str(at, &format!(" {space}=\"http://www.w3.org/2000/svg\""));
        }
    }
    let (drawn, outside) = without_outside(&drawn);
    stats.outside = outside;
    Prepared {
        stats,
        xml: Ok(drawn),
    }
}

fn attribute(attributes: &str, name: &str) -> Option<String> {
    let pattern = format!(
        r#"(?:^|\s){}\s*=\s*(?:"([^"]*)"|'([^']*)')"#,
        fancy_regex::escape(name)
    );
    let found = Regex::new(&pattern).ok()?.captures(attributes).ok()??;
    found
        .get(1)
        .or(found.get(2))
        .map(|it| it.as_str().trim().to_string())
}

fn length(text: &str) -> Option<f32> {
    let end = text
        .find(|it: char| !(it.is_ascii_digit() || matches!(it, '.' | '+' | '-')))
        .unwrap_or(text.len());
    let value: f32 = text[..end].parse().ok()?;
    let scale = match text[end..].trim() {
        "" | "px" => 1.,
        "pt" => 4. / 3.,
        "pc" => 16.,
        "in" => 96.,
        "cm" => 96. / 2.54,
        "mm" => 96. / 25.4,
        "em" | "rem" => 16.,
        _ => return None,
    };
    (value > 0. && value.is_finite()).then_some(value * scale)
}

fn measure(attributes: &str, stats: &mut SvgStats) {
    stats.view_box = attribute(attributes, "viewBox").and_then(|it| {
        let numbers = it
            .split([' ', ',', '\t', '\n', '\r'])
            .filter(|it| !it.is_empty());
        let numbers: Vec<f32> = numbers.map_while(|it| it.parse().ok()).collect();
        let four: [f32; 4] = numbers.try_into().ok()?;
        (four[2] > 0. && four[3] > 0.).then_some(four)
    });
    let side = |name| attribute(attributes, name).as_deref().and_then(length);
    let (width, height) = (side("width"), side("height"));
    let ratio = stats.view_box.map(|it| it[2] / it[3]);
    let (size, by) = match (width, height, stats.view_box) {
        (Some(width), Some(height), _) => ((width, height), "its width and height"),
        (Some(width), None, Some(_)) => {
            ((width, width / ratio.unwrap_or(1.)), "its width and height")
        }
        (None, Some(height), Some(_)) => (
            (height * ratio.unwrap_or(1.), height),
            "its width and height",
        ),
        (None, None, Some(view)) => ((view[2], view[3]), "its view box"),
        _ => return,
    };
    (stats.width, stats.height) = size;
    stats.sized_by = by;
}

fn count(text: &str, stats: &mut SvgStats) {
    static TAGS: LazyLock<Regex> = LazyLock::new(|| fixed(r"<([A-Za-z_][\w.:-]*)"));
    static COMMENTS: LazyLock<Regex> = LazyLock::new(|| fixed(r"(?s)<!--.*?-->"));
    for tag in TAGS
        .captures_iter(&COMMENTS.replace_all(text, ""))
        .flatten()
    {
        let name = tag.get(1).map_or("", |it| it.as_str());
        stats.elements += 1;
        match name.rsplit(':').next().unwrap_or_default() {
            "path" => stats.paths += 1,
            "script" => stats.has_script = true,
            "animate" | "animateTransform" | "animateMotion" | "set" => stats.has_animation = true,
            _ => {}
        }
    }
}

/// Empties every address that is not in the file itself, so that drawing a
/// picture never reads another file or the network.
fn without_outside(text: &str) -> (String, usize) {
    static LINKS: LazyLock<Regex> = LazyLock::new(|| {
        fixed(r#"(?i)(\b(?:[\w-]+:)?(?:href|src)\s*=\s*)(?:"([^"]*)"|'([^']*)')"#)
    });
    static URLS: LazyLock<Regex> = LazyLock::new(|| {
        fixed(r#"(?i)url\(\s*(?:"|'|&quot;|&apos;|&#3[49];)?\s*([^)"'&\s]*)[^)]*\)"#)
    });
    static IMPORTS: LazyLock<Regex> = LazyLock::new(|| fixed(r"(?i)@import[^;]*;?"));
    let mut outside = 0;
    let inside = |it: &str| {
        let it = it.trim();
        it.starts_with('#') || it.to_lowercase().starts_with("data:image/")
    };
    let first = LINKS.replace_all(text, |it: &Captures| {
        let value = it.get(2).or(it.get(3)).map_or("", |it| it.as_str());
        if inside(value) || value.is_empty() {
            return it.get(0).map_or("", |it| it.as_str()).to_string();
        }
        outside += 1;
        format!("{}\"\"", it.get(1).map_or("", |it| it.as_str()))
    });
    let first: Cow<str> = first;
    let second = URLS.replace_all(&first, |it: &Captures| {
        if inside(it.get(1).map_or("", |it| it.as_str())) {
            return it.get(0).map_or("", |it| it.as_str()).to_string();
        }
        outside += 1;
        "none".to_string()
    });
    let third = IMPORTS.replace_all(&second, |_: &Captures| {
        outside += 1;
        String::new()
    });
    (third.into_owned(), outside)
}

/// The size to draw at, and the zoom that is.
pub fn display_size(size: (f32, f32), stage: (f32, f32), zoom: Option<f32>) -> (f32, f32, f32) {
    let good = |it: f32, or: f32| if it.is_finite() && it > 0. { it } else { or };
    let (width, height) = (good(size.0, DEFAULT_SIZE.0), good(size.1, DEFAULT_SIZE.1));
    let scale = match zoom {
        Some(zoom) if zoom.is_finite() => clamp_zoom(zoom) / 100.,
        Some(_) => 1.,
        None if good(stage.0, 0.) == 0. || good(stage.1, 0.) == 0. => 1.,
        None => {
            let room = |stage: f32| (stage - 48.).max(1.);
            (room(stage.0) / width).min(room(stage.1) / height).min(16.)
        }
    };
    let side = |it: f32| {
        let it = it * scale;
        if zoom.is_none() {
            (it + 1e-3).floor()
        } else {
            it.round()
        }
        .max(1.)
    };
    (side(width), side(height), (scale * 100.).round().max(1.))
}

pub fn clamp_zoom(zoom: f32) -> f32 {
    zoom.clamp(ZOOM_STEPS[0], ZOOM_STEPS[ZOOM_STEPS.len() - 1])
}

pub fn step_zoom(current: f32, closer: bool) -> f32 {
    let current = if current.is_finite() {
        clamp_zoom(current)
    } else {
        100.
    };
    let next = if closer {
        ZOOM_STEPS.into_iter().find(|&it| it > current)
    } else {
        ZOOM_STEPS.into_iter().rev().find(|&it| it < current)
    };
    next.unwrap_or(current)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn refusal(text: &str) -> String {
        prepare(text).xml.unwrap_err()
    }

    #[test]
    fn says_why_a_file_is_not_a_picture() {
        assert_eq!(refusal(" \n"), "This SVG is empty.");
        assert_eq!(refusal("hello"), "Missing root <svg> element.");
        assert_eq!(
            refusal("<html></html>"),
            "Missing root <svg> element. Document root is <html>."
        );
        assert_eq!(refusal("<svg width='1'"), "Unclosed <svg> start tag.");
        assert_eq!(
            refusal("<svg><g/>"),
            "Unclosed <svg> element (missing </svg>)."
        );
        assert!(refusal("<svg xmlns='http://x'/>").contains("must use the SVG namespace"));
        assert!(refusal(&format!("<svg>{}</svg>", " ".repeat(MAX_BYTES))).contains("over 1 MB"));
    }

    #[test]
    fn finds_the_root_past_what_may_come_before_it() {
        let text = "\u{feff}<?xml version='1.0'?>\n<!-- <html> -->\n<!DOCTYPE svg PUBLIC \"a\" \"b\" [<!ENTITY x 'y'>]>\n<svg viewBox='0 0 20 10'><path d='M0 0'/></svg>";
        let found = prepare(text);
        assert!(found
            .xml
            .unwrap()
            .contains("<svg viewBox='0 0 20 10' xmlns=\"http://www.w3.org/2000/svg\">"));
        assert_eq!(
            (found.stats.width, found.stats.height, found.stats.sized_by),
            (20., 10., "its view box")
        );
        assert_eq!((found.stats.elements, found.stats.paths), (2, 1));
    }

    #[test]
    fn measures_in_every_unit_and_keeps_the_ratio() {
        let size = |attributes: &str| {
            let stats = prepare(&format!("<svg {attributes}/>")).stats;
            (stats.width.round(), stats.height.round())
        };
        assert_eq!(size("width='24' height='12px'"), (24., 12.));
        assert_eq!(size("width='1in' height='3pt'"), (96., 4.));
        assert_eq!(size("width='100' viewBox='0,0,20,10'"), (100., 50.));
        assert_eq!(
            size("width='100%' height='100%' viewBox='0 0 8 4'"),
            (8., 4.)
        );
        assert_eq!(size("stroke-width='9'"), (300., 150.));
        assert_eq!(size("viewBox='0 0 0 4'"), (300., 150.));
    }

    #[test]
    fn drawing_reaches_nothing_outside_the_file() {
        let text = r##"<svg xmlns="http://www.w3.org/2000/svg" xmlns:xlink="http://www.w3.org/1999/xlink">
<style>@import "http://a/b.css"; a { fill: url(http://a/x) }</style>
<image href="/etc/passwd"/><image xlink:href='file:///x'/><image HREF = "&#47;etc"/>
<use href="#ok"/><image href="data:image/png;base64,AAAA"/><path fill="url(#grad)"/></svg>"##;
        let found = prepare(text);
        let xml = found.xml.unwrap();
        for gone in ["passwd", "file:", "http://a", "&#47;"] {
            assert!(!xml.contains(gone), "{gone} in {xml}");
        }
        for kept in ["\"#ok\"", "data:image/png", "url(#grad)", "1999/xlink"] {
            assert!(xml.contains(kept), "{kept} not in {xml}");
        }
        assert_eq!(found.stats.outside, 5);
        let live = prepare("<svg><script>x</script><animate/></svg>").stats;
        assert!(live.has_script && live.has_animation);
    }

    #[test]
    fn fits_the_stage_or_keeps_the_zoom() {
        assert_eq!(
            display_size((100., 50.), (248., 248.), None),
            (200., 100., 200.)
        );
        assert_eq!(display_size((10., 10.), (9000., 9000.), None).2, 1600.);
        assert_eq!(display_size((100., 50.), (0., 0.), None), (100., 50., 100.));
        assert_eq!(
            display_size((100., 50.), (1., 1.), Some(150.)),
            (150., 75., 150.)
        );
        assert_eq!(display_size((100., 50.), (1., 1.), Some(9e9)).2, 1600.);
        assert_eq!(
            display_size((f32::NAN, 0.), (0., 0.), Some(100.)),
            (300., 150., 100.)
        );
        assert_eq!(
            (step_zoom(100., true), step_zoom(110., false)),
            (125., 100.)
        );
        assert_eq!(
            (step_zoom(1600., true), step_zoom(25., false)),
            (1600., 25.)
        );
        assert_eq!(step_zoom(f32::NAN, true), 125.);
    }
}
