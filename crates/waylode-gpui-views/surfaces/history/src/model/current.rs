// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Which commit is the current one once a page of the graph has been read.

use crate::wire::VisualCommitRow;

/// The commit last chosen while the page still has it, or while it was chosen
/// from HEAD's moves or Suspects, which may name commits outside the graph.
/// Otherwise the newest row, so the details never describe a hidden commit.
pub fn after_load(
    chosen: Option<&str>,
    pinned: Option<&str>,
    rows: &[VisualCommitRow],
) -> Option<String> {
    chosen
        .filter(|id| pinned == Some(id) || rows.iter().any(|row| row.id == *id))
        .or_else(|| rows.first().map(|row| row.id.as_str()))
        .map(str::to_string)
}

#[cfg(test)]
mod tests {
    use super::after_load;
    use crate::model::fixture::row;

    #[test]
    fn keeps_the_choice_while_it_is_loaded_or_pinned() {
        let rows = [row("a"), row("b")];
        assert_eq!(after_load(Some("b"), None, &rows).as_deref(), Some("b"));
        assert_eq!(after_load(Some("x"), None, &rows).as_deref(), Some("a"));
        assert_eq!(
            after_load(Some("x"), Some("x"), &rows).as_deref(),
            Some("x")
        );
        assert_eq!(after_load(None, None, &rows).as_deref(), Some("a"));
        assert_eq!(after_load(Some("x"), Some("x"), &[]).as_deref(), Some("x"));
        assert_eq!(after_load(Some("b"), None, &[]), None);
    }
}
