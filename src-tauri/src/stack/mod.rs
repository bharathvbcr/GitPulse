pub mod hierarchy;
pub mod stack_tree;

pub use hierarchy::{
    stack_hierarchy, StackWalkBudget, MCP_STACK_HISTORY_WINDOW, STACK_HISTORY_WINDOW,
};
pub use stack_tree::{
    parse_stack_config_bytes, parse_stack_metadata_from_config, parse_stack_metadata_with_bases,
    BranchAncestryChain, ParsedStackConfig, StackBranchMeta, StackHierarchyPayload,
    StackTreeEngine, StackedBranchNode,
};
