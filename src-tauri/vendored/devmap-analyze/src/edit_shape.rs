//! Whether an edit left everything the analysis reads in place, and where the
//! bytes it moved went.
//!
//! Most edits change a comment, a literal or an expression: every later
//! declaration moves, and nothing the dead-code, cluster or unwired passes read
//! is different. [`same_shape`] recognises that case, and [`ByteShift`] carries
//! the one position those passes store, [`crate::model::DeadEvidence`]'s
//! `first_byte`, to where the same site is now.

use std::collections::HashMap;

use devmap_extract::model::{Extraction, ParseOutcome, Span};

/// Whether both were read from the same bytes with the same outcome. Most files a
/// build re-resolves are: only something they refer to was edited.
pub(crate) fn same_source(old: &Extraction, new: &Extraction) -> bool {
    old.content_hash == new.content_hash && old.parse_outcome == new.parse_outcome
}

/// Whether the analysis passes read the same facts from `old` and `new`, byte
/// positions aside.
///
/// The facts are [`Extraction::into_liveness_projection`]'s, so a field a pass
/// starts reading is compared here once the projection keeps it. A partially
/// parsed file never matches: its error regions are judged against declaration
/// spans, so there a moved byte is a different fact.
pub(crate) fn same_shape(old: &Extraction, new: &Extraction) -> bool {
    if same_source(old, new) {
        return true;
    }
    if matches!(old.parse_outcome, ParseOutcome::Partial { .. })
        || matches!(new.parse_outcome, ParseOutcome::Partial { .. })
    {
        return false;
    }
    match (position_free(old), position_free(new)) {
        (Ok(old), Ok(new)) => old == new,
        _ => false,
    }
}

fn position_free(ext: &Extraction) -> serde_json::Result<Vec<u8>> {
    // Heritage segments are grouped by the byte they share, so the grouping is
    // kept as an ordinal once the byte itself is gone.
    let mut groups: HashMap<usize, usize> = HashMap::new();
    let mut shape = ext.clone().into_liveness_projection();
    shape.content_hash = 0;
    for symbol in &mut shape.symbols {
        clear(&mut symbol.span);
    }
    for import in &mut shape.imports {
        clear(&mut import.span);
    }
    for export in &mut shape.exports {
        clear(&mut export.span);
    }
    for reference in &mut shape.references {
        let next = groups.len();
        let group = *groups.entry(reference.span.start_byte).or_insert(next);
        clear(&mut reference.span);
        reference.span.start_byte = group;
    }
    serde_json::to_vec(&shape)
}

fn clear(span: &mut Span) {
    span.start_byte = 0;
    span.end_byte = 0;
}

/// Where each declaration, call and reference start in one file went.
pub(crate) struct ByteShift(Vec<(usize, usize)>);

impl ByteShift {
    /// `None` when the two extractions do not list the same sites in the same
    /// order, so no byte of one is known to be a byte of the other.
    pub(crate) fn between(old: &Extraction, new: &Extraction) -> Option<Self> {
        // The stored side dropped the references that duplicate `calls`.
        let (old, new) = (old.for_durable_store(), new.for_durable_store());
        if old.symbols.len() != new.symbols.len()
            || old.calls.len() != new.calls.len()
            || old.references.len() != new.references.len()
        {
            return None;
        }
        let mut moves =
            Vec::with_capacity(old.symbols.len() + old.calls.len() + old.references.len());
        for (a, b) in old.symbols.iter().zip(&new.symbols) {
            if a.qualified_name != b.qualified_name {
                return None;
            }
            moves.push((a.span.start_byte, b.span.start_byte));
        }
        for (a, b) in old.calls.iter().zip(&new.calls) {
            if a.callee_name != b.callee_name || a.caller_symbol != b.caller_symbol {
                return None;
            }
            moves.push((a.span.start_byte, b.span.start_byte));
        }
        for (a, b) in old.references.iter().zip(&new.references) {
            if a.name != b.name || a.enclosing_symbol != b.enclosing_symbol {
                return None;
            }
            moves.push((a.span.start_byte, b.span.start_byte));
        }
        moves.sort_unstable();
        moves.dedup();
        // The stored byte is the smallest of its candidates, so it is the same
        // candidate afterwards only if the order survived. Sites that shared a
        // byte may part (a header comment moves the first declaration and not
        // the file); `moved` refuses that byte.
        moves
            .windows(2)
            .all(|pair| pair[0].0 == pair[1].0 || pair[0].1 < pair[1].1)
            .then_some(Self(moves))
    }

    /// Where the site at `byte` is now; `None` when no one site answers.
    pub(crate) fn moved(&self, byte: u32) -> Option<u32> {
        let old = usize::try_from(byte).ok()?;
        let first = self.0.partition_point(|(from, _)| *from < old);
        let mut at = self.0[first..].iter().take_while(|(from, _)| *from == old);
        let (_, now) = at.next()?;
        at.next().is_none().then(|| u32::try_from(*now).ok())?
    }
}

#[cfg(all(test, feature = "parse"))]
mod tests {
    use super::*;
    use devmap_extract::extract_file;

    fn shift(old: &str, new: &str) -> Option<ByteShift> {
        ByteShift::between(&extract_file("a.py", old), &extract_file("a.py", new))
    }

    #[test]
    fn a_site_is_followed_and_a_shared_byte_that_parts_is_refused() {
        let old = "def f():\n    return g()\n";
        let new = format!("# header\n{old}");
        let moves = shift(old, &new).expect("same sites");
        let at = |text: &str| u32::try_from(text.find("g()").unwrap()).unwrap();
        assert_eq!(moves.moved(at(old)), Some(at(&new)));
        // Byte 0 was the file and `f`; only `f` moved.
        assert_eq!(moves.moved(0), None);
        assert_eq!(moves.moved(at(old) + 1), None, "no site starts there");
    }

    #[test]
    fn sites_that_changed_or_swapped_have_no_shift() {
        let two = "def f():\n    g()\n    h()\n";
        assert!(shift(two, "def f():\n    h()\n    g()\n").is_none());
        assert!(shift(two, "def f():\n    g()\n").is_none());
    }
}
