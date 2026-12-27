//! Start lines for the symbols an answer names.
//!
//! The index stores byte spans, so an edge row says which symbol calls and not
//! where a reader should open. This turns `(file, qualified name)` pairs into
//! one-based lines for a caller that is about to print them.

use crate::cancel::Cancel;
use crate::stacked::StackedStore;
use devmap_extract::model::LineIndex;
use devmap_store::{Store, StoredSymbol};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::Path;

/// The one-based line each wanted `(file, qualified_name)` definition starts on.
///
/// A pair is absent when no line is known to be right: the symbol is not in the
/// index (a module-level caller is named by its file), the file cannot be read,
/// or its text is no longer the text the span was measured on. Absent is never
/// a guess, so a reader who gets a line can open it.
///
/// Reads each named file once; callers pass only the rows they will send.
pub fn definition_lines(
    store: &Store,
    stacked: Option<&StackedStore>,
    wanted: &BTreeMap<String, BTreeSet<String>>,
    cancel: &Cancel,
) -> anyhow::Result<HashMap<(String, String), u32>> {
    let mut lines = HashMap::new();
    if wanted.is_empty() {
        return Ok(lines);
    }
    let root = match stacked {
        Some(stacked) => Some(stacked.worktree_root().to_string_lossy().into_owned()),
        None => store.latest_repo_root()?,
    };
    let mut indexed = match stacked {
        Some(_) => BTreeMap::new(),
        None => store
            .latest_symbols_for_files(&wanted.keys().collect::<Vec<_>>())?
            .map(|page| page.rows_by_path)
            .unwrap_or_default(),
    };
    for (path, names) in wanted {
        cancel.check()?;
        let rows: Vec<StoredSymbol> = match stacked {
            Some(stacked) => stacked.symbols_for_file(path)?,
            None => indexed.remove(path).unwrap_or_default(),
        };
        let Some(indexed_as) = rows.first().map(|row| row.content_hash) else {
            continue;
        };
        let Ok(source) = devmap_extract::safe_fs::read_repo_source(
            root.as_deref().map(Path::new),
            path,
            devmap_extract::MAX_SOURCE_BYTES,
        ) else {
            continue;
        };
        if devmap_extract::source_identity(&source) != indexed_as {
            continue;
        }
        let index = LineIndex::new(&source);
        for row in rows {
            if names.contains(&row.qualified_name) {
                let line = index.line_at(row.span_start);
                // One name can have several definitions in a file (`#[cfg]`
                // twins); the first is where a reader starts.
                lines
                    .entry((path.clone(), row.qualified_name))
                    .and_modify(|held: &mut u32| *held = (*held).min(line))
                    .or_insert(line);
            }
        }
    }
    Ok(lines)
}
