// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! No production code slices by `len() - N` on text it did not write.
//!
//! `text[text.len() - 4..]` panics when the cut lands inside a multi-byte
//! character, and the text that reaches those slices (remote URLs from
//! `.git/config`, file names in `tasks/`, `.git/HEAD`) is not ours. The fix is
//! `fs_entry::strip_suffix_ascii_ci`, which compares bytes and returns a cut
//! that is a boundary by construction. This test fails when a production file
//! gains a slice of that subtractive shape that is not listed below with the
//! reason it is safe, and when a listed entry has gone stale.
//!
//! The scanner is `tests/common/slice_guard.rs` (shared with the adversarial
//! tests, so there is one copy). It matches the shape, not the type: a
//! `Vec`/slice index of the same shape is listed too. It reads multi-line
//! indexes, nested indexes and `saturating_sub`/`checked_sub`, but not an offset
//! computed into a variable first; those sites were swept by hand against
//! `clippy::string_slice` (too many sites to allow-list), so a new such site is
//! for review.
//!
//! Vendored DevCouncil crates are scanned in report mode: they are not ours to
//! edit, so each hit is listed in `VENDORED_ALLOWED` with a verdict until
//! DevCouncil fixes it upstream.

mod common;
#[path = "common/slice_guard.rs"]
mod slice_guard;

use std::collections::BTreeMap;
use std::path::Path;

/// file (relative to `src/`) -> (matches allowed, why each is safe).
const ALLOWED: &[(&str, usize, &str)] = &[
    ("ai/prompt.rs", 1, "both ends were just checked to be the ASCII bytes b'\"' or b'\\'', so `[1..len - 1]` cuts on boundaries"),
    ("ledger/mod.rs", 1, "`serde_json::json!({..}).to_string()` always starts with `{` and ends with `}`"),
    ("harness/mod.rs", 1, "`ShellToken::word`: `closing` counts the unquoted ')' bytes that `scan_shell_tokens` put at the very end of `text` (any other unquoted byte sets it back to 0), so the tail is ASCII and never longer than the text"),
    ("engine/worktree_hooks.rs", 1, "guarded by starts_with('[') and ends_with(']'), both ASCII"),
    ("analyzer/deps.rs", 1, "cfg(windows) only: guarded by ends_with(\".exe\") on an ASCII-lowercased copy, so the tail is ASCII"),
    ("analyzer/language.rs", 1, "slice of a Vec<&str>, not a str"),
    ("workspace_registry.rs", 1, "slice of a Vec<&str>, not a str"),
    ("analyzer/cargo_supply.rs", 1, "slice of a Vec<u8> read window, not a str"),
    ("engine/file_save.rs", 1, "slice of a Vec<String> of lines (`new`), not a str; `same_end` counts lines of `new[same_start..]`, so the end is never before `same_start`"),
    ("engine/git_writer.rs", 2, "both slice a Vec: `lines[lines.len().saturating_sub(20)..]` (Vec<&str>) and `prefix[1..prefix.len() - 1]` (Vec<String>)"),
    ("secrets/report.rs", 1, "slice of a Vec<&str> (`parts`), not a str"),
    ("terminal/ring.rs", 1, "slice of a `&[u8]` ring chunk, not a str"),
    ("storage/mod.rs", 1, "slice of a Vec<Component> (`parts`), not a str"),
    ("github/mod.rs", 1, "slice of a Vec<char> (`after`), not a str; `tail` counts characters of `after[head..]`, so the end is never before `head`"),
];

/// file (relative to `vendored/`) -> (matches, "upstream DevCouncil" verdict).
/// Vendored code is DevCouncil's and is not edited here; every site below was
/// read. All are safe but the one whose verdict says DEFECT, which is for DevCouncil
/// to fix.
const VENDORED_ALLOWED: &[(&str, usize, &str)] = &[
    ("dc-glob/src/lib.rs", 1, "upstream DevCouncil: slice of a Vec of chunks (`chunks[k - 1][..len - 1]`), not a str"),
    ("dc-redact/src/lib.rs", 2, "upstream DevCouncil: both guarded. `v_trimmed[1..len - 1]` runs only after len >= 2 and the same ASCII quote at both ends; `head` ends in a matched ASCII quote char so `len - 1` is a boundary"),
    ("devmap-extract/src/csproj.rs", 1, "upstream DevCouncil: slice of a &[u8] (`file_name.as_bytes()`), not a str, after `len > \".csproj\".len()`"),
    ("devmap-extract/src/embedded.rs", 2, "upstream DevCouncil: `each_collection_shape` cuts `[1..len - 1]` only when `top_level` (char_indices, so byte offsets) found exactly two brackets, an ASCII one at 0 and an ASCII one at len - 1; two entries mean two offsets, so len >= 2"),
    ("devmap-extract/src/framework_registry.rs", 1, "upstream DevCouncil: guarded, `parse_js_plugin_array_body` cuts `[1..len - 1]` only after starts_with('[') and ends_with(']'): two different ASCII bytes, so len >= 2 and both cuts are boundaries"),
    ("devmap-extract/src/pyfacts.rs", 1, "upstream DevCouncil: guarded, len >= 2 * delim.len() and `body` starts and ends with `delim`, which is all ASCII quotes, so both cuts are boundaries and in order"),
    ("devmap-extract/src/seams.rs", 2, "upstream DevCouncil: the first is guarded (len >= 2, the same ASCII quote at both ends). The second is a DEFECT to fix there: in `unquote_string_literal` one quote can satisfy both `starts_with('\"')` and `ends_with(&suffix)`, so an unfinished raw string (only its prefix and one quote) gives a range that ends before it starts, and that panics. It needs `after_hashes.len() > suffix.len()`. Vendored files are not edited here"),
    ("devmap-query/src/merge_queue.rs", 1, "upstream DevCouncil: slice of a &[u8] (git's stdout), not a str, after the empty output returned"),
    ("devmap-resolve/src/resolver/receiver_types.rs", 1, "upstream DevCouncil: guarded, `s.ends_with('>')` and `lt` is the offset of a '<' before it, both ASCII, so `lt + 1 <= len - 1` and both cuts are boundaries"),
    ("devmap-extract/src/kotlinsemi.rs", 3, "upstream DevCouncil: all three cut a &[u8], not a str (`last_char` decodes the tail itself); `saturating_sub(4)`, `len - 1` after `last_char` returned Some, and `stem.len() - 1` after `stem.last()` matched"),
    ("devmap-extract/src/frameworks.rs", 2,"upstream DevCouncil: guarded, `[1..len - 1]` after the first char is an ASCII quote and ends_with(open); and a slice of a Vec<(usize, &str)>"),
    ("devmap-extract/src/languages.rs", 2, "upstream DevCouncil: both slice a &[&str] of path segments (`segments`, `directories`) with `saturating_sub(1)`, not a str"),
    ("devmap-extract/src/lib.rs", 1, "upstream DevCouncil: slices a Vec<PathBuf> (`target.chain`, the ignore walk's directory chain) with `saturating_sub(1)`, not a str"),
    ("devmap-extract/src/markup.rs", 1, "upstream DevCouncil: guarded, first byte b'[' and ends_with(']')"),
    ("devmap-extract/src/rustsig.rs", 1, "upstream DevCouncil: guarded, `matching_close` returned the index of an ASCII close bracket equal to len - 1"),
    ("devmap-query/src/doc_drift.rs", 4, "upstream DevCouncil: three slice a Vec (`segments`, `owners` twice, the last after `owners.len() >= qualifier.len()`); `span_content` cuts `[1..len - 1]` only after len >= 2, starts_with(' ') and ends_with(' '), both ASCII"),
    ("devmap-query/src/artifacts.rs", 1, "upstream DevCouncil: test code only (`a_shorter_and_a_longer_replacement_are_both_exact` in `mod patch_tests`, the file's third test module, under cfg(all(test, unix)), which the scan does not recognise as test code); `old` is a Vec<u8> from `pattern(BLOCKS)`, not a str"),
    ("devmap-query/src/cypher.rs", 1,"upstream DevCouncil: guarded, `ends_with(open)` so the `len - open.len_utf8()` tail is exactly one char"),
    ("devmap-analyze/src/scoping.rs", 3, "upstream DevCouncil: all three are safe, read at scoping.rs:232-238. `pattern[..len - 1]` and `pattern[..len - 2]` run only after `pattern.ends_with(\"/*\")`, and `target[..len - 2]` only after `target.ends_with(\"/*\")`; both tail chars are one-byte ASCII, so each cut is a boundary and len >= 2 (no underflow). The `specifier[prefix.len() + 1..]` that follows is not a len-N cut: `specifier.starts_with(pattern[..len - 1])` makes prefix.len() + 1 a boundary within specifier"),
    ("dc-store/src/workbench/vacuum.rs", 1, "upstream DevCouncil: guarded, `parse_df` slices `word[..word.len() - 1]` only after `word.ends_with('%')` (short-circuit &&), and '%' is one ASCII byte, so the cut is a boundary"),
    ("devmap-resolve/src/lsp.rs", 1, "upstream DevCouncil: slice of a Vec<&str> of stderr lines (`all[all.len().saturating_sub(N)..]`), not a str"),
    ("devmap-resolve/src/resolver/cpp_using.rs", 2, "upstream DevCouncil: both slice a Vec<String> of namespace segments (`clean[..clean.len() - 1]` inside `if !clean.is_empty()`, `cur[..cur.len() - 1]` inside `while !cur.is_empty()`), not a str, so there is no char boundary and the guard rules out underflow"),
    ("devmap-resolve/src/resolver/rust_site_scope.rs", 4, "upstream DevCouncil: all four slice a Vec of path segments (`decl_path`, `inst.path`, `target_inline_chain`, `t_full`), not a str, so there is no char boundary; each is guarded against underflow (`hops > decl_path.len()` returns first, `!inst.path.is_empty()`, `target_inline_chain.is_empty()` and `t_full.is_empty()` are checked before the cut)"),
];

fn check(
    root: &Path,
    allowed: &[(&str, usize, &str)],
    min_files: usize,
    unlisted: &str,
) -> Vec<String> {
    let (found, walked) = slice_guard::scan_tree(root);
    assert!(
        walked > min_files,
        "the scan of {} found {walked} files",
        root.display()
    );
    let allowed: BTreeMap<&str, usize> = allowed.iter().map(|(f, n, _)| (*f, *n)).collect();
    let found: BTreeMap<String, Vec<usize>> = found.into_iter().collect();
    let mut problems = Vec::new();
    for (file, lines) in &found {
        let n = lines.len();
        match allowed.get(file.as_str()) {
            None => problems.push(format!("{file}:{lines:?}: {unlisted}")),
            Some(max) if n > *max => {
                problems.push(format!("{file}:{lines:?}: {n} slices, {max} allowed"))
            }
            Some(max) if n < *max => problems.push(format!(
                "{file}: only {n} slices; lower its allowance from {max}"
            )),
            Some(_) => {}
        }
    }
    for file in allowed.keys() {
        if !found.contains_key(*file) {
            problems.push(format!(
                "{file}: listed as safe but has no such slice; remove it"
            ));
        }
    }
    problems
}

#[test]
fn no_production_str_is_sliced_by_len_minus_n_unlisted() {
    let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let problems = check(
        &src,
        ALLOWED,
        100,
        "slice cut by len() - N; use fs_entry::strip_suffix_ascii_ci or prove the cut is a boundary and list it",
    );
    assert!(problems.is_empty(), "{}", problems.join("\n"));
}

#[test]
fn vendored_devcouncil_slices_are_all_reported_with_a_verdict() {
    let vendored = Path::new(env!("CARGO_MANIFEST_DIR")).join("vendored");
    let problems = check(
        &vendored,
        VENDORED_ALLOWED,
        50,
        "new vendored slice cut by len() - N; give it a verdict (upstream DevCouncil)",
    );
    assert!(problems.is_empty(), "{}", problems.join("\n"));
}

/// The scan must be able to fail: the two shipped bugs and their mirror images
/// are flagged, safe shapes and test code are not.
#[test]
fn the_scan_flags_the_shapes_that_panicked_and_skips_test_code() {
    for bad in [
        "if path[path.len() - 4..].eq_ignore_ascii_case(\".git\") {",
        "let stem = &name[..name.len() - 3];",
        "name[name.len() - 3..].eq_ignore_ascii_case(\".md\")",
        "let t = &s[1..s.len() - 1];",
    ] {
        assert_eq!(slice_guard::hits(bad).len(), 1, "{bad}");
    }
    for fine in [
        "let head = &text[..text.floor_char_boundary(cap)];",
        "&sha[..sha.len().min(12)]",
        "// name[name.len() - 3..] is the shape this guards against",
        "let n = v.len() - 3;",
        "let m = \"s[s.len() - 3..]\";",
    ] {
        assert!(slice_guard::hits(fine).is_empty(), "{fine}");
    }
    let inline = "fn a() {}\n#[cfg(test)]\nmod tests { fn t(s: &str) { &s[s.len() - 1..]; } }\n";
    assert!(slice_guard::hits(inline).is_empty());
    let out_of_line = "#[cfg(test)]\nmod tests;\nfn p(s: &str) -> &str { &s[s.len() - 1..] }\n";
    assert_eq!(slice_guard::hits(out_of_line), [3]);
}
