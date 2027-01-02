// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! The rules of the surface, without GPUI.

pub mod agent_text;
pub mod agents;
pub mod binary;
pub mod blame;
pub mod discard;
pub mod file_ops;
pub mod file_query;
pub mod file_status;
pub mod file_tree;
pub mod formats;
pub mod hex;
pub mod json_tree;
pub mod layout;
pub mod line_search;
pub mod markdown;
pub mod replace;
pub mod search;
pub mod svg;
pub mod table;
pub mod tabs;
pub mod text_diff;
pub mod web_page;

/// `12,345`.
pub fn grouped(count: usize) -> String {
    waylode_gpui_views::kit::format::grouped(count as u64)
}
