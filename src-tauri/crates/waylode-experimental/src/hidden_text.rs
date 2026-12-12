//! Hidden/invisible Unicode code-point checks backed by the repository's
//! generated `scripts/fixtures/hidden-codepoints.json` table.

use std::sync::OnceLock;

fn drop_ranges() -> &'static [(u32, u32)] {
    static RANGES: OnceLock<Vec<(u32, u32)>> = OnceLock::new();
    RANGES.get_or_init(|| {
        let table: serde_json::Value = serde_json::from_str(include_str!(
            "../../../../scripts/fixtures/hidden-codepoints.json"
        ))
        .expect("scripts/fixtures/hidden-codepoints.json is JSON");
        table["drop"]
            .as_array()
            .expect("hidden-codepoints.json has no drop ranges")
            .iter()
            .map(|range| {
                let end = |at: usize| {
                    range[at]
                        .as_u64()
                        .and_then(|n| u32::try_from(n).ok())
                        .expect("a range bound is a code point")
                };
                (end(0), end(1))
            })
            .collect()
    })
}

/// Whether `c` is a format character (`Cf`) or private use (`Co`).
pub fn is_hidden(c: char) -> bool {
    let cp = c as u32;
    drop_ranges()
        .binary_search_by(|&(lo, hi)| {
            if cp < lo {
                std::cmp::Ordering::Greater
            } else if cp > hi {
                std::cmp::Ordering::Less
            } else {
                std::cmp::Ordering::Equal
            }
        })
        .is_ok()
}
