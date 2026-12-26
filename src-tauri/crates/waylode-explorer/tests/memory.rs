// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! How much memory a hostile file can make the readers hold.
//!
//! The input limits count bytes of text, and a small JSON object costs close to
//! a hundred times its text once parsed. One test, so nothing else in this
//! process adds to what is measured.

use std::alloc::{GlobalAlloc, Layout, System};
use std::collections::BTreeMap;
use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};
use waylode_explorer::{formats, guards, vscode};

struct Counting;
static NOW: AtomicUsize = AtomicUsize::new(0);
static PEAK: AtomicUsize = AtomicUsize::new(0);

// SAFETY: every call is passed to `System` unchanged; only sizes are counted.
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        let now = NOW.fetch_add(layout.size(), Relaxed) + layout.size();
        PEAK.fetch_max(now, Relaxed);
        // SAFETY: the caller's contract is `System`'s own.
        unsafe { System.alloc(layout) }
    }
    unsafe fn dealloc(&self, block: *mut u8, layout: Layout) {
        NOW.fetch_sub(layout.size(), Relaxed);
        // SAFETY: `block` came from `System.alloc` with this layout.
        unsafe { System.dealloc(block, layout) }
    }
}

#[global_allocator]
static ALLOCATOR: Counting = Counting;

const MB: usize = 1024 * 1024;

/// Megabytes held at the worst moment of `work`, over what was held before it.
fn peak_mb(work: impl FnOnce()) -> usize {
    let before = NOW.load(Relaxed);
    PEAK.store(before, Relaxed);
    work();
    (PEAK.load(Relaxed) - before) / MB
}

fn tiny_objects(bytes: usize) -> String {
    let mut text = r#"{"":0},"#.repeat(bytes / 7);
    text.pop();
    text
}

#[test]
fn small_hostile_json_does_not_grow_into_gigabytes() {
    let mut theme = BTreeMap::from([(
        "package.json".to_string(),
        br#"{"publisher":"a","name":"b","version":"1","contributes":{"themes":[{"path":"0"}]}}"#
            .to_vec(),
    )]);
    for depth in 0..7 {
        let text = format!(
            r#"{{"include":"{}","x":[{}]}}"#,
            depth + 1,
            tiny_objects(3 * MB)
        );
        theme.insert(depth.to_string(), text.into_bytes());
    }
    let peak = peak_mb(|| assert!(vscode::read_folder(&theme).unwrap().themes.is_empty()));
    assert!(peak < 150, "a chain of themes held {peak} MB");

    let mut other = BTreeMap::new();
    for key in ["contributes", "x"] {
        let manifest = format!(
            r#"{{"publisher":"a","name":"b","version":"1","{key}":[{}]}}"#,
            tiny_objects(3 * MB)
        );
        other.insert("package.json".to_string(), manifest.into_bytes());
        let peak = peak_mb(|| assert!(vscode::read_folder(&other).is_err()));
        assert!(peak < 150, "a manifest held {peak} MB");
    }

    for text in [
        format!(
            r#"{{"nbformat":4,"cells":[],"x":[{}]}}"#,
            tiny_objects(7 * MB)
        ),
        format!(r#"{{"nbformat":4,"cells":[{}]}}"#, tiny_objects(7 * MB)),
        format!(
            r#"{{"nbformat":4,"cells":[{{"cell_type":"code","outputs":[{}]}}]}}"#,
            r#"{"text":""},"#.repeat(7 * MB / 12).trim_end_matches(',')
        ),
        format!(
            r#"{{"nbformat":4,"cells":[{{"source":[{}]}}]}}"#,
            r#""a","#.repeat(7 * MB / 4).trim_end_matches(',')
        ),
    ] {
        let peak = peak_mb(|| {
            let book = formats::preview("a.ipynb", text.as_bytes());
            assert!(matches!(book, formats::FilePreview::Notebook(_)));
        });
        assert!(peak < 150, "a notebook held {peak} MB: {}", &text[..60]);
    }

    // Lists that add up across worksheets and lines.
    for text in [
        format!(
            r#"{{"nbformat":3,"worksheets":[{}]}}"#,
            r#"{"cells":[{}]},"#.repeat(7 * MB / 15).trim_end_matches(',')
        ),
        format!(
            r#"{{"nbformat":4,"cells":[{{"cell_type":"code","outputs":[{{"output_type":"error","traceback":[{}]}}]}}]}}"#,
            r#""","#.repeat(7 * MB / 3).trim_end_matches(',')
        ),
    ] {
        let peak = peak_mb(|| {
            let book = formats::preview("a.ipynb", text.as_bytes());
            assert!(matches!(book, formats::FilePreview::Notebook(_)));
        });
        assert!(peak < 40, "a notebook held {peak} MB: {}", &text[..60]);
    }

    let commas = ",}".repeat(MB / 2 - 1);
    let peak = peak_mb(|| assert!(guards::check("a.json", &commas).truncated));
    assert!(peak < 40, "findings held {peak} MB");
}
