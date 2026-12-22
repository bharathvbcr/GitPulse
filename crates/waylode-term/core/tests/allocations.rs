// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! A frame allocates nothing once the buffers have their size.

mod support;

use support::{allocations, Case, Content, CountingAllocator, Scenario, CASES, ROWS};

#[global_allocator]
static ALLOCATOR: CountingAllocator = CountingAllocator;

#[test]
fn frames_do_not_allocate_after_warm_up() {
    let before = allocations();
    drop(std::hint::black_box(Box::new(0_u8)));
    assert_eq!(allocations() - before, 1, "the counter counts");

    for content in [Content::Log, Content::Dense] {
        for case in CASES {
            let mut scenario = Scenario::new(case, content);
            let before = allocations();
            let built = scenario.run(340);
            assert_eq!(allocations() - before, 0, "{case:?} {content:?}");
            let expected = match case {
                Case::Idle => 0,
                Case::OneDirtyRow | Case::ScrollRow => 340,
                // The screen and the overscan row above it.
                Case::FullRepaint => 340 * (ROWS as u64 + 1),
                Case::ScrollPixel => 10,
            };
            assert_eq!(built, expected, "{case:?} {content:?}");
        }
    }
}
