// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Hostile shapes and random edits against the public API.

use std::collections::HashMap;

use waylode_explorer::buffer::{Direction, Motion, Position, TextBuffer};
use waylode_explorer::groups::{EditorGroups, TabKey, MAX_GROUPS};
use waylode_explorer::tree::{ExplorerTree, FileStatus, FilterMode};

/// Deterministic, so a failure names a seed that replays.
struct Rng(u64);

impl Rng {
    fn below(&mut self, bound: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 % bound.max(1) as u64) as usize
    }
}

/// Test threads get 2 MiB of stack, so recursion over this depth would abort.
#[test]
fn ten_thousand_nested_folders() {
    let deep = vec!["d"; 10_000].join("/");
    let paths = [format!("{deep}/leaf.rs"), format!("{deep}/other.rs")];
    let mut tree = ExplorerTree::new(&paths);
    assert_eq!(tree.visible_len(), 1, "one compacted row");
    assert_eq!(tree.reveal(&paths[0]), Some(1));
    assert_eq!(tree.row(1).unwrap().name, "leaf.rs");
    tree.set_compact(false);
    assert_eq!(tree.visible_len(), 10_002);
    assert_eq!(tree.row(10_000).unwrap().depth, 10_000);
    tree.set_statuses(HashMap::from([(paths[0].clone(), FileStatus::Modified)]));
    assert_eq!(tree.row(0).unwrap().status, Some(FileStatus::Modified));
    assert_eq!(tree.set_filter(FilterMode::Substring, "leaf"), 1);
    assert_eq!(tree.set_filter(FilterMode::Fuzzy, "dddleaf"), 1);
    assert_eq!(tree.visible_len(), 10_001);
    tree.update_paths(&paths[..1]);
    assert_eq!(tree.visible_len(), 10_001);
    tree.collapse_all();
    assert_eq!(tree.visible_len(), 1);
    tree.clear_filter();
    assert!(tree.toggle_row(0).is_some());
    assert_eq!(tree.visible_len(), 1);
}

#[test]
fn random_folding_matches_a_fresh_build() {
    let mut rng = Rng(0x9e37_79b9_7f4a_7c15);
    let names = ["a", "B", "c", "ä", "Z z", "0"];
    for round in 0..60 {
        let paths: Vec<String> = (0..80)
            .map(|_| {
                let depth = 1 + rng.below(5);
                let parts: Vec<_> = (0..depth).map(|_| names[rng.below(names.len())]).collect();
                parts.join("/")
            })
            .collect();
        let mut tree = ExplorerTree::new(&paths);
        tree.set_compact(rng.below(2) == 0);
        for _ in 0..60 {
            let path = &paths[rng.below(paths.len())];
            match rng.below(8) {
                0 => {
                    if let Some(row) = tree.reveal(path) {
                        assert_eq!(tree.index_of(path), Some(row));
                    }
                }
                1 => {
                    tree.set_filter(FilterMode::Substring, names[rng.below(names.len())]);
                }
                2 => tree.clear_filter(),
                _ => {
                    let row = rng.below(tree.visible_len());
                    tree.toggle_row(row);
                }
            }
            // The same listing again rebuilds the rows from the folds alone.
            let before = tree.visible_rows();
            tree.update_paths(&paths);
            assert_eq!(before, tree.visible_rows(), "round {round}");
        }
    }
}

#[test]
fn random_group_moves_keep_every_invariant() {
    let mut rng = Rng(42);
    let mut state = EditorGroups::new();
    for _ in 0..20_000 {
        let groups: Vec<_> = state.groups().iter().map(|group| group.id()).collect();
        let from = groups[rng.below(groups.len())];
        let to = groups[rng.below(groups.len())];
        let name = rng.below(6).to_string();
        let key = if rng.below(3) == 0 {
            TabKey::diff(name)
        } else {
            TabKey::file(name)
        };
        let index = Some(rng.below(5)).filter(|index| *index > 0);
        match rng.below(12) {
            0..=2 => state.open_preview(key, |path| path == "3"),
            3 => state.open_pinned(key),
            4 => drop(state.split(from)),
            5 => drop(state.move_tab(from, &key, to, index)),
            6 => drop(state.copy_tab(from, &key, to, index)),
            7 => drop(state.reorder(from, &key, rng.below(5))),
            8 => drop(state.reopen_last_closed()),
            9 => drop(state.resize(rng.below(3), rng.below(200) as f64 / 100.0 - 1.0)),
            10 => drop(state.focus(from)),
            _ => drop(state.close(from, &key)),
        }
        let groups = state.groups();
        assert!((1..=MAX_GROUPS).contains(&groups.len()));
        let width: f64 = groups.iter().map(|group| group.fraction()).sum();
        assert!((width - 1.0).abs() < 1e-6, "{width}");
        for group in groups {
            assert!(groups.len() == 1 || !group.tabs().is_empty());
            assert!(group.tabs().iter().filter(|tab| tab.preview).count() <= 1);
            assert_eq!(group.active().is_some(), !group.tabs().is_empty());
            for (at, tab) in group.tabs().iter().enumerate() {
                assert_eq!(group.position(&tab.key), Some(at), "duplicate tab");
            }
            if let Some(active) = group.active() {
                assert!(group.position(active).is_some());
            }
        }
    }
}

#[test]
fn random_edits_undo_to_the_original_bytes() {
    let original = "fn a() {\r\n\tlet é = \"👩\u{200d}💻\";\n\r\n    }\u{301}\r\nend";
    let motions = [
        Motion::Left,
        Motion::Right,
        Motion::Up,
        Motion::Down,
        Motion::WordLeft,
        Motion::WordRight,
        Motion::LineStart,
        Motion::LineEnd,
    ];
    let texts = ["x", " ", "\u{301}", "\r\n", "a\nb\n", "🇫", "}", ""];
    for seed in 1..=150u64 {
        let mut rng = Rng(seed * 7_919);
        let mut buffer = TextBuffer::new(original);
        for _ in 0..120 {
            let motion = motions[rng.below(motions.len())];
            let text = texts[rng.below(texts.len())];
            let direction = [Direction::Up, Direction::Down][rng.below(2)];
            match rng.below(16) {
                0..=3 => buffer.move_cursor(motion, rng.below(2) == 0),
                4 => buffer.set_cursor(Position::new(rng.below(9), rng.below(40))),
                5..=7 => buffer.insert(text),
                8 => buffer.delete(motion),
                9 => buffer.newline(),
                10 => buffer.move_lines(direction),
                11 => buffer.duplicate_lines(direction),
                12 => buffer.toggle_line_comment("//"),
                13 => match rng.below(2) {
                    0 => buffer.tab(),
                    _ => buffer.outdent(),
                },
                14 => {
                    let start = rng.below(60);
                    let span = start..start + rng.below(8);
                    let range = (rng.below(2) == 0).then_some(span);
                    buffer.replace_and_mark_utf16(range, text, Some(0..1));
                }
                _ => {
                    if rng.below(2) == 0 {
                        buffer.undo();
                    } else {
                        buffer.redo();
                    }
                }
            }
            let shown = buffer.text();
            assert_eq!(buffer.utf16_len(), shown.encode_utf16().count());
            for position in [buffer.selection().anchor, buffer.selection().head] {
                assert!(buffer.line(position.line).is_char_boundary(position.column));
            }
            let (range, _) = buffer.selection_utf16();
            assert_eq!(buffer.text_in_utf16(range), buffer.selected_text());
            assert_eq!(buffer.is_dirty(), buffer.to_saved() != original, "{seed}");
        }
        let last = buffer.to_saved();
        let mut steps = 0;
        while buffer.undo() {
            steps += 1;
        }
        assert_eq!(buffer.to_saved(), original, "seed {seed}");
        assert!(!buffer.is_dirty());
        for _ in 0..steps {
            buffer.redo();
        }
        // Redo may reach past `last` when the walk itself had undone some.
        if !buffer.can_redo() {
            assert_eq!(buffer.to_saved(), last, "seed {seed}");
        }
    }
}
