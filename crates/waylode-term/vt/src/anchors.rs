// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Anchors: ids that follow a row of the normal buffer, like xterm.js's markers.
//!
//! They hold absolute rows, so output that scrolls the whole screen moves none of them.

use std::ops::Range;

/// Most anchors alive; one more drops the oldest.
const MAX_ANCHORS: usize = 1024;

#[derive(Clone, Copy, Debug)]
struct Anchor {
    id: u32,
    row: u64,
    /// The row the host knows.
    told: u64,
}

#[derive(Debug, Default)]
pub(crate) struct Anchors {
    live: Vec<Anchor>,
    /// Where the rows of the screen went since the width changed, until a shell draws its prompt again
    /// (see `prompt.rs`). The host knows nothing of it.
    pub(crate) before: Vec<Option<u64>>,
    last: u32,
    /// Ids that ended since the host was last told.
    gone: Vec<u32>,
}

impl Anchors {
    pub(crate) fn add(&mut self, row: u64) -> u32 {
        if self.live.len() == MAX_ANCHORS {
            self.end(0);
        }
        self.hold(row)
    }

    /// As [`add`](Self::add), for one that is dropped again at once: no other ends for it.
    pub(crate) fn hold(&mut self, row: u64) -> u32 {
        // 0 means none.
        self.last = self.last.checked_add(1).unwrap_or(1);
        self.live.push(Anchor {
            id: self.last,
            row,
            told: row,
        });
        self.last
    }

    fn end(&mut self, at: usize) {
        let anchor = self.live.remove(at);
        // A host that never asks must not make this grow for ever.
        if self.gone.len() < 16 * MAX_ANCHORS {
            self.gone.push(anchor.id);
        }
    }

    pub(crate) fn row(&self, id: u32) -> Option<u64> {
        self.live
            .iter()
            .find(|anchor| anchor.id == id)
            .map(|anchor| anchor.row)
    }

    /// Forgets an anchor without reporting it.
    pub(crate) fn drop(&mut self, id: u32) {
        self.live.retain(|anchor| anchor.id != id);
    }

    pub(crate) fn clear(&mut self) {
        self.before.clear();
        (0..self.live.len()).rev().for_each(|at| self.end(at));
    }

    /// Gives every anchor the row `to` says; `None` ends it.
    pub(crate) fn map(&mut self, to: impl Fn(u64) -> Option<u64>) {
        for row in &mut self.before {
            *row = row.and_then(&to);
        }
        for at in (0..self.live.len()).rev() {
            match to(self.live[at].row) {
                Some(row) => self.live[at].row = row,
                None => self.end(at),
            }
        }
    }

    /// Ends the anchors on `rows`.
    pub(crate) fn erase(&mut self, rows: Range<u64>) {
        self.map(|row| (!rows.contains(&row)).then_some(row));
    }

    /// The content of `rows` moved up by `by` rows and off its top.
    pub(crate) fn move_up(&mut self, rows: Range<u64>, by: u64) {
        self.map(|row| match rows.contains(&row) {
            true => (row - rows.start >= by).then(|| row - by),
            false => Some(row),
        });
    }

    /// The content of `rows` moved down by `by` rows and off its bottom.
    pub(crate) fn move_down(&mut self, rows: Range<u64>, by: u64) {
        self.map(|row| match rows.contains(&row) {
            true => Some(row + by).filter(|row| *row < rows.end),
            false => Some(row),
        });
    }

    /// Tells which anchors moved or ended since the last call; those before `first` have.
    pub(crate) fn report(&mut self, first: u64, mut each: impl FnMut(u32, Option<u64>)) {
        self.map(|row| (row >= first).then_some(row));
        self.gone.sort_unstable();
        self.gone.drain(..).for_each(|id| each(id, None));
        for anchor in self
            .live
            .iter_mut()
            .filter(|anchor| anchor.row != anchor.told)
        {
            anchor.told = anchor.row;
            each(anchor.id, Some(anchor.row));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn told(anchors: &mut Anchors, first: u64) -> Vec<(u32, Option<u64>)> {
        let mut out = Vec::new();
        anchors.report(first, |id, row| out.push((id, row)));
        out.sort_unstable();
        out
    }

    #[test]
    fn moves_and_ends_are_told_once() {
        let mut anchors = Anchors::default();
        let ids: Vec<u32> = (0..6).map(|row| anchors.add(row)).collect();
        assert!(told(&mut anchors, 0).is_empty());
        anchors.move_up(1..4, 1);
        anchors.move_down(4..6, 1);
        let rows: Vec<_> = ids.iter().map(|id| anchors.row(*id)).collect();
        assert_eq!(rows, [Some(0), None, Some(1), Some(2), Some(5), None]);
        let expected = [
            (ids[1], None),
            (ids[2], Some(1)),
            (ids[3], Some(2)),
            (ids[4], Some(5)),
            (ids[5], None),
        ];
        assert_eq!(told(&mut anchors, 0), expected);
        assert!(told(&mut anchors, 0).is_empty());
        assert_eq!(told(&mut anchors, 2), [(ids[0], None), (ids[2], None)]);
    }

    #[test]
    fn the_oldest_goes_when_there_are_too_many() {
        let mut anchors = Anchors::default();
        let first = anchors.add(0);
        (0..MAX_ANCHORS as u64).for_each(|row| {
            anchors.add(row);
        });
        assert_eq!(anchors.row(first), None);
        assert_eq!(told(&mut anchors, 0), [(first, None)]);
    }
}
