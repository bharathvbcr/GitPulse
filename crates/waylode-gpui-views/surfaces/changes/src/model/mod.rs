// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! The rules of the diff viewer, without GPUI.

pub mod ai_review;
pub mod blast;
pub mod context;
pub mod discard;
pub mod document;
pub mod drafts;
pub mod file_rail;
pub mod graph_rows;
pub mod history_rail;
pub mod lfs_pointer;
pub mod line_search;
pub mod patch_builder;
pub mod provenance;
pub mod rail_rows;
pub mod review_batches;
pub mod review_comments;
pub mod selection;
pub mod symbol_groups;
pub mod symbols;
pub mod turn_checkpoints;
pub mod unified_patch;
pub mod viewed_files;

/// Something to ask before acting, in words.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Question {
    pub title: String,
    pub message: String,
    pub confirm: String,
    pub destructive: bool,
}
