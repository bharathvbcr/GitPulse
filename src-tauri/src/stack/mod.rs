// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

pub mod stack_tree;

pub use stack_tree::{
    parse_stack_config_bytes, parse_stack_metadata_from_config, parse_stack_metadata_with_bases,
    BranchAncestryChain, ParsedStackConfig, StackBranchMeta, StackHierarchyPayload,
    StackTreeEngine, StackedBranchNode,
};
