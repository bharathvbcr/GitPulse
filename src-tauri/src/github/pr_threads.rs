//! Pull-request conversation and review-thread visibility seam.
//!
//! Provides stable data types and an entry point behind
//! [`super::PrVisibilityProvider`] so conversation/thread branches can land
//! inside this module without contending on `github/mod.rs`.

use serde::{Deserialize, Serialize};

use crate::ipc_error::CommandError;

/// One comment inside a pull request conversation or inline review thread.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PrThreadComment {
    pub id: String,
    pub author: String,
    pub body: String,
    pub created_at: String,
}

/// One review thread anchored to a file/line or top-level conversation.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PrReviewThread {
    pub id: String,
    pub path: Option<String>,
    pub line: Option<u64>,
    pub is_resolved: bool,
    pub comments: Vec<PrThreadComment>,
}

/// Aggregated conversation/thread view for a single pull request.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct PrThreadsView {
    pub number: u64,
    pub threads: Vec<PrReviewThread>,
    pub truncated: bool,
}

/// Default seam implementation for fetching pull request conversation threads.
///
/// Validates the pull request number and returns an empty view until the
/// canonical conversation/threads branch populates the `gh` GraphQL query.
pub fn fetch_pull_request_threads(
    _repo_path: &str,
    number: u64,
) -> Result<PrThreadsView, CommandError> {
    if number == 0 {
        return Err("Invalid pull request number".into());
    }
    Ok(PrThreadsView {
        number,
        threads: Vec::new(),
        truncated: false,
    })
}
