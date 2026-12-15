//! In-pane terminal search engine with query cap, highlight cap, case toggle,
//! and find-bar overlay clearance.
//!
//! Mirrors `src/lib/terminal/viewControls.ts:L8-L9,L247-L252` and
//! `src/lib/components/TerminalSession.svelte:L2776-L2850`.

use serde::{Deserialize, Serialize};

/// Maximum highlighted matches before reporting `"1000+ matches"` (`viewControls.ts:8`).
pub const SEARCH_HIGHLIGHT_LIMIT: usize = 1000;
/// Maximum search query length in characters (`viewControls.ts:9`).
pub const SEARCH_QUERY_LIMIT: usize = 256;

/// A single match location in 0-based grid row/column coordinates.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SearchMatch {
    pub row: usize,
    pub start_col: usize,
    pub end_col: usize,
}

/// Structured snapshot of search results for parity testing and UI rendering.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SearchState {
    pub query: String,
    pub case_sensitive: bool,
    pub matches: Vec<SearchMatch>,
    pub active_index: Option<usize>,
    pub capped: bool,
}

impl SearchState {
    /// Truncates `query` to [`SEARCH_QUERY_LIMIT`] Unicode scalar values.
    pub fn clamp_query(query: &str) -> String {
        query.chars().take(SEARCH_QUERY_LIMIT).collect()
    }

    /// Formats the match counter identically to `terminalSearchSummary` (`viewControls.ts:247`).
    pub fn summary(&self) -> String {
        let index = self.active_index.map_or(-1, |i| i as isize);
        terminal_search_summary(index, self.matches.len())
    }

    /// Executes a search over `lines`, capping stored matches at [`SEARCH_HIGHLIGHT_LIMIT`].
    pub fn run(&mut self, lines: &[String], query: &str, case_sensitive: bool) {
        let clamped = Self::clamp_query(query);
        self.query = clamped;
        self.case_sensitive = case_sensitive;
        self.matches.clear();
        self.active_index = None;
        self.capped = false;

        if self.query.is_empty() {
            return;
        }

        let needle = if case_sensitive {
            self.query.clone()
        } else {
            self.query.to_lowercase()
        };
        let needle_chars = needle.chars().count();
        if needle_chars == 0 {
            return;
        }

        'outer: for (row, line) in lines.iter().enumerate() {
            let haystack = if case_sensitive {
                line.as_str().to_owned()
            } else {
                line.to_lowercase()
            };
            let mut search_from = 0usize;
            while search_from <= haystack.len() {
                let Some(rel) = haystack[search_from..].find(&needle) else {
                    break;
                };
                let byte_start = search_from + rel;
                let start_col = haystack[..byte_start].chars().count();
                let end_col = start_col + needle_chars;
                self.matches.push(SearchMatch {
                    row,
                    start_col,
                    end_col,
                });
                if self.matches.len() >= SEARCH_HIGHLIGHT_LIMIT {
                    self.capped = true;
                    break 'outer;
                }
                // Advance past the matched substring (non-overlapping, matching xterm SearchAddon).
                search_from = byte_start + needle.len();
            }
        }

        if !self.matches.is_empty() {
            self.active_index = Some(0);
        }
    }

    /// Advances to the next match (wrapping around).
    pub fn find_next(&mut self) -> Option<&SearchMatch> {
        if self.matches.is_empty() {
            self.active_index = None;
            return None;
        }
        let next = match self.active_index {
            Some(i) => (i + 1) % self.matches.len(),
            None => 0,
        };
        self.active_index = Some(next);
        self.matches.get(next)
    }

    /// Moves to the previous match (wrapping around).
    pub fn find_previous(&mut self) -> Option<&SearchMatch> {
        if self.matches.is_empty() {
            self.active_index = None;
            return None;
        }
        let prev = match self.active_index {
            Some(0) | None => self.matches.len() - 1,
            Some(i) => i - 1,
        };
        self.active_index = Some(prev);
        self.matches.get(prev)
    }

    /// Returns the currently active match, if any.
    pub fn active_match(&self) -> Option<&SearchMatch> {
        self.active_index.and_then(|i| self.matches.get(i))
    }

    /// Clears all matches and active index.
    pub fn clear(&mut self) {
        self.query.clear();
        self.matches.clear();
        self.active_index = None;
        self.capped = false;
    }
}

/// Formats the search result summary identically to `viewControls.ts:247-252`.
pub fn terminal_search_summary(index: isize, count: usize) -> String {
    if count == 0 {
        return "No matches".to_owned();
    }
    if count >= SEARCH_HIGHLIGHT_LIMIT {
        return format!("{SEARCH_HIGHLIGHT_LIMIT}+ matches");
    }
    if index < 0 {
        return format!("{count} matches");
    }
    format!("{} of {count}", index + 1)
}

/// Computes how many rows to scroll up so a match hidden beneath the floating
/// find bar becomes visible (`TerminalSession.svelte:2841-2850`).
pub fn lines_to_clear_overlay(
    match_viewport_row: isize,
    overlay_rows: usize,
    viewport_y: usize,
) -> usize {
    if match_viewport_row < 0 {
        return 0;
    }
    let row = match_viewport_row as usize;
    if row >= overlay_rows {
        return 0;
    }
    (overlay_rows - row).min(viewport_y)
}
