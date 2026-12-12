//! Pure headless subset of `ingest` needed by `ledger::freshness` without
//! pulling `tree-sitter` or `tree-sitter-javascript` into `waylode-radar-core`.

pub const UNLISTED_TRUNCATION_PREFIX: &str = "catch-up truncated: the transcript walk left";

/// Whether an ingest error reports only that a tool name was unlisted.
pub fn is_unlisted_only_error(error: &str) -> bool {
    error
        .split("; ")
        .all(|part| part.starts_with(UNLISTED_TRUNCATION_PREFIX))
}
