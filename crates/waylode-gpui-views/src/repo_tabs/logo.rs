// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Which file in a repository is its logo. The ranking is that of
//! `src/lib/repos/repoLogo.ts`, whose corpus `tests/repo_tabs_parity.rs` runs.

use std::cmp::Reverse;

/// How many candidates are read before a repository is said to have no logo.
pub const MAX_ATTEMPTS: usize = 4;
const MAX_PATH: usize = 1024;

/// Dependencies, build output and test material.
const NEVER: &[&str] = &[
    "node_modules",
    "vendor",
    "vendored",
    "third_party",
    "third-party",
    "external",
    "target",
    "dist",
    "out",
    ".next",
    ".svelte-kit",
    "coverage",
    "pods",
    "deriveddata",
    "test",
    "tests",
    "__tests__",
    "__snapshots__",
    "fixtures",
    "fixture",
    "testdata",
    "spec",
    "examples",
    "example",
    "samples",
    "screenshots",
    "harness",
];
/// Where a project keeps its artwork.
const ART: &[&str] = &[
    ".github",
    "assets",
    "asset",
    "public",
    "static",
    "docs",
    "doc",
    "images",
    "image",
    "img",
    "media",
    "branding",
    "brand",
    "art",
    "artwork",
    "resources",
    "res",
    "icons",
    "logo",
    "logos",
    "web",
    "app",
];
/// Where projects with logos of their own sit.
const SUBPROJECTS: &[&str] = &[
    "plugins",
    "packages",
    "crates",
    "extensions",
    "addons",
    "libs",
    "modules",
    "integrations",
    "tools",
];
const NOT_A_LOGO: &[&str] = &[
    "banner",
    "screenshot",
    "screen-shot",
    "social",
    "og-image",
    "og_image",
    "opengraph",
    "preview",
    "background",
    "backdrop",
    "splash",
    "wallpaper",
    "hero",
    "cover",
    "demo",
    "header",
    "footer",
    "badge",
    "sponsor",
    "placeholder",
    "example",
];
const VARIANTS: &[&str] = &[
    "dark",
    "light",
    "white",
    "black",
    "inverted",
    "mono",
    "monochrome",
    "outline",
];

fn is_word(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || byte == b'_'
}

fn is_mark(byte: u8) -> bool {
    matches!(byte, b'-' | b'_' | b'.')
}

fn all_digits(text: &str) -> bool {
    !text.is_empty() && text.bytes().all(|b| b.is_ascii_digit())
}

/// `text` without one leading `-`, `_` or `.`.
fn past_mark(text: &str) -> &str {
    text.strip_prefix(['-', '_', '.']).unwrap_or(text)
}

/// `12x34`, each side of `sides` digits.
fn is_pair(text: &str, sides: std::ops::RangeInclusive<usize>) -> bool {
    text.split_once('x').is_some_and(|(a, b)| {
        [a, b]
            .iter()
            .all(|n| all_digits(n) && sides.contains(&n.len()))
    })
}

/// `@2x`, or nothing.
fn without_scale(stem: &str) -> &str {
    let bytes = stem.as_bytes();
    match bytes {
        [.., b'@', digit, b'x'] if digit.is_ascii_digit() => &stem[..stem.len() - 3],
        _ => stem,
    }
}

/// Ends in `word`, at the start or after a mark, then what `tail` accepts.
fn ends_with_word(stem: &str, word: &str, tail: impl Fn(&str) -> bool) -> bool {
    stem.match_indices(word).any(|(at, _)| {
        (at == 0 || is_mark(stem.as_bytes()[at - 1])) && tail(&stem[at + word.len()..])
    })
}

fn is_icon(stem: &str) -> bool {
    let named = stem
        .strip_prefix("app")
        .map(|rest| rest.strip_prefix(['-', '_']).unwrap_or(rest))
        .filter(|rest| rest.starts_with("icon"))
        .unwrap_or(stem);
    let Some(rest) = without_scale(named).strip_prefix("icon") else {
        return false;
    };
    let size = past_mark(rest);
    rest.is_empty() || all_digits(size) || is_pair(size, 1..=usize::MAX)
}

fn name_score(stem: &str, dirs: &[String]) -> Option<i32> {
    let dir = dirs.join("/");
    let square = stem
        .strip_prefix("square")
        .and_then(|rest| rest.strip_suffix("logo"));
    Some(if dir == ".idea" && stem == "icon" {
        140
    } else if square.is_some_and(|size| is_pair(size, 1..=usize::MAX)) || stem == "storelogo" {
        70
    } else if stem == "logomark"
        || ends_with_word(stem, "logo", |rest| {
            let kind = past_mark(rest);
            rest.is_empty()
                || all_digits(kind)
                || matches!(kind, "icon" | "mark" | "square" | "small")
        })
    {
        100
    } else if stem.starts_with("logo") || stem.ends_with("logo") {
        88
    } else if is_icon(stem) {
        80
    } else if dirs.last().is_some_and(|dir| dir == "icons") && is_pair(without_scale(stem), 2..=4) {
        78
    } else if stem == "apple-touch-icon"
        || stem
            .strip_prefix("android-chrome-")
            .is_some_and(|rest| rest.starts_with(|c: char| c.is_ascii_digit()))
        || ends_with_word(stem, "mark", |rest| {
            rest.is_empty() || all_digits(past_mark(rest))
        })
    {
        72
    } else if dir.ends_with(".appiconset") {
        70
    } else if stem == "ic_launcher" {
        66
    } else if stem == "ic_launcher_round" {
        62
    } else if stem.starts_with("favicon") {
        60
    } else if stem == "ic_launcher_foreground" {
        30
    } else {
        return None;
    })
}

/// The pixel size a file name gives.
fn advertised_size(stem: &str) -> Option<u32> {
    let bytes = stem.as_bytes();
    let digits_at = |at: usize| {
        let rest = &bytes[at..];
        rest.iter().take_while(|b| b.is_ascii_digit()).count()
    };
    for at in 0..bytes.len() {
        // As the pattern is matched, two to four digits next to the `x`.
        let run = digits_at(at);
        if (2..=4).contains(&run)
            && bytes.get(at + run) == Some(&b'x')
            && digits_at(at + run + 1) >= 2
        {
            return stem[at..at + run].parse().ok();
        }
    }
    for at in 0..bytes.len() {
        let run = digits_at(at);
        let starts = at == 0 || matches!(bytes[at - 1], b'-' | b'_' | b'@');
        let ends = matches!(bytes.get(at + run), None | Some(b'-' | b'_' | b'@' | b'x'));
        if starts && ends && (2..=4).contains(&run) {
            return stem[at..at + run].parse().ok();
        }
    }
    None
}

/// `-dark` and the like: a variant for one theme.
fn is_variant(stem: &str) -> bool {
    let bytes = stem.as_bytes();
    VARIANTS.iter().any(|variant| {
        stem.match_indices(variant).any(|(at, _)| {
            at > 0
                && is_mark(bytes[at - 1])
                && !bytes.get(at + variant.len()).is_some_and(|b| is_word(*b))
        })
    })
}

/// The MIME type of an image a logo can be drawn from.
pub fn mime(path: &str) -> Option<&'static str> {
    let name = path.rsplit('/').next()?;
    let (stem, ext) = name.rsplit_once('.')?;
    if stem.is_empty() {
        return None;
    }
    Some(match ext.to_lowercase().as_str() {
        "svg" => "image/svg+xml",
        "png" => "image/png",
        "webp" => "image/webp",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "ico" => "image/x-icon",
        _ => return None,
    })
}

fn score(path: &str) -> Option<i32> {
    let format = match mime(path)? {
        "image/svg+xml" => 6,
        "image/png" => 4,
        "image/webp" => 3,
        "image/jpeg" => -2,
        "image/gif" => -4,
        _ => 0,
    };
    let lower = path.to_lowercase();
    let mut dirs: Vec<String> = lower
        .split('/')
        .filter(|part| !part.is_empty())
        .map(str::to_string)
        .collect();
    let file = dirs.pop()?;
    let has = |list: &[&str]| dirs.iter().any(|dir| list.contains(&dir.as_str()));
    if has(NEVER) {
        return None;
    }
    let (stem, _) = file.rsplit_once('.')?;
    let base = name_score(stem, &dirs)?;
    if NOT_A_LOGO.iter().any(|word| stem.contains(word)) {
        return None;
    }
    let place = if dirs.is_empty() {
        20
    } else if !has(ART) {
        0
    } else if dirs.len() == 1 {
        14
    } else {
        6
    };
    let is_app_art = |dir: &String| {
        dir.ends_with(".xcassets")
            || matches!(dir.as_str(), "src-tauri" | "mipmap-xxhdpi" | "mipmap-xhdpi")
    };
    let size = match advertised_size(stem) {
        None => 0,
        Some(64..=256) => 6,
        Some(32..=63) => 1,
        Some(257..=512) => 0,
        Some(513..) => -3,
        Some(_) => -4,
    };
    let depth = i32::try_from(dirs.len().saturating_sub(1)).unwrap_or(i32::MAX / 8);
    Some(
        base + place + 4 * i32::from(dirs.iter().any(is_app_art))
            - 4 * depth
            - 14 * i32::from(has(SUBPROJECTS))
            - 6 * i32::from(is_variant(stem))
            + format
            + size,
    )
}

/// A listing's likeliest logos, best first. Ties go to the shorter path, then
/// to the listing's order.
pub fn rank_candidates(paths: &[String], limit: usize) -> Vec<String> {
    let units = |path: &str| path.encode_utf16().count();
    let mut scored: Vec<(Reverse<i32>, usize, String)> = paths
        .iter()
        .filter(|path| !path.is_empty() && units(path) <= MAX_PATH)
        .filter_map(|path| {
            let path = path.replace('\\', "/");
            Some((Reverse(score(&path)?), units(&path), path))
        })
        .collect();
    scored.sort_by_key(|(score, length, _)| (*score, *length));
    scored
        .into_iter()
        .take(limit)
        .map(|(_, _, path)| path)
        .collect()
}
