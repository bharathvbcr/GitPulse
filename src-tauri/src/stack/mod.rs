// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

mod hierarchy;
pub mod stack_tree;

#[cfg(test)]
pub(crate) use hierarchy::STACK_DEADLINE;
pub(crate) use hierarchy::{
    repaired_hierarchy, stack_hierarchy, stack_hierarchy_for_repo, StackWalkBudget,
};
pub use stack_tree::{
    parse_stack_config_bytes, parse_stack_metadata_from_config, parse_stack_metadata_with_bases,
    BranchAncestryChain, ParsedStackConfig, StackBranchMeta, StackHierarchyPayload,
    StackTreeEngine, StackedBranchNode,
};
