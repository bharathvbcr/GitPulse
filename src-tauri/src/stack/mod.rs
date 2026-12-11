pub mod stack_tree;
pub mod sync;

pub use stack_tree::{
    parse_stack_config_bytes, parse_stack_metadata_from_config, parse_stack_metadata_with_bases,
    BranchAncestryChain, ParsedStackConfig, StackBranchMeta, StackHierarchyPayload,
    StackTreeEngine, StackedBranchNode,
};
pub use sync::{sync_stack, StackSyncBranchOutcome, StackSyncRequest, StackSyncResult};
