// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! The planner's parsing and arithmetic, without a repository.

use super::plan::*;

fn oid(byte: u8) -> Oid {
    Oid::from_bytes_or_panic(&[byte; 20])
}

fn file(byte: u8) -> Entry {
    Entry {
        mode: 0o100644,
        oid: oid(byte),
    }
}

#[test]
fn flat_trees_are_ordered_by_number_and_leave_out_a_missing_base() {
    let edited = Content {
        path: b"z".to_vec(),
        base: Some(file(1)),
        a: file(2),
        b: file(3),
    };
    let added = Content {
        path: b"a".to_vec(),
        base: None,
        ..edited.clone()
    };
    // Given out of order, as a batch sorted by path is.
    let [base, a, _] = flat_trees(&[(12, &added), (3, &edited)]);
    let entry = |id: usize, byte: u8| {
        let mut raw = format!("100644 {}\0", flat_name(id)).into_bytes();
        raw.extend_from_slice(&[byte; 20]);
        raw
    };
    assert_eq!(base, entry(3, 1));
    assert_eq!(a, [entry(3, 2), entry(12, 2)].concat());
}

#[test]
fn names_sort_as_their_numbers_do() {
    let names: Vec<String> = [0, 9, 10, 255, 99_999, 1_000_000].map(flat_name).into();
    assert!(names.is_sorted(), "{names:?}");
}

#[test]
fn merge_bases_leave_out_a_common_ancestor_of_another() {
    // 1 <- 2 <- 3, and 2 <- 4: 2 is the base, 1 only its ancestor.
    let commits = [
        (oid(4), vec![oid(2)]),
        (oid(3), vec![oid(2)]),
        (oid(2), vec![oid(1)]),
        (oid(1), vec![]),
        (oid(9), vec![]),
    ];
    let found = merge_bases(&commits, &[oid(3), oid(4), oid(2), oid(9)]);
    assert_eq!(found[&(0, 1)], [oid(2)]);
    assert_eq!(found[&(0, 2)], [oid(2)], "a head that contains another");
    assert_eq!(found.get(&(0, 3)), None, "nothing in common");
}
