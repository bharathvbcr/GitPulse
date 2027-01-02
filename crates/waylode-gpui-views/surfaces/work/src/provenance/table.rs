// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! The freshness of the revisions on screen, one call for a whole list. Ported
//! from `provenance/store.ts`; a view holds one repository, so nothing here
//! switches.

use std::collections::{HashMap, HashSet};

use crate::wire::ProvenanceFreshness;

/// The most revisions asked for in one call.
pub const MAX_REVISIONS: usize = 400;

/// What one list knows of its own requests. Another list's failure is not its.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Consumer {
    pub loading: bool,
    /// Why the newest load failed. The answers from before it stay.
    pub error: Option<String>,
    /// Rows past the limit have no entry, which looks like "nothing recorded".
    pub truncated: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Request {
    consumer: &'static str,
    number: u64,
    pub asked: Vec<String>,
    pub base: Option<String>,
}

#[derive(Default)]
pub struct FreshnessTable {
    /// By the revision as it was asked for: a name stays a name.
    answers: HashMap<String, ProvenanceFreshness>,
    consumers: HashMap<&'static str, Consumer>,
    /// The newest request of each list, and the newest that named a revision.
    tokens: HashMap<&'static str, u64>,
    newest: HashMap<String, u64>,
    out: Vec<Request>,
    number: u64,
}

impl FreshnessTable {
    pub fn get(&self, revision: &str) -> Option<&ProvenanceFreshness> {
        self.answers.get(revision)
    }

    pub fn consumer(&self, name: &str) -> Consumer {
        self.consumers.get(name).cloned().unwrap_or_default()
    }

    /// What to ask, or `None` when there is nothing to ask or the same
    /// question of this list is still out.
    pub fn ask<'a>(
        &mut self,
        consumer: &'static str,
        revisions: impl IntoIterator<Item = &'a str>,
        base: Option<&str>,
    ) -> Option<Request> {
        let mut seen = HashSet::new();
        let named = revisions
            .into_iter()
            .filter(|rev| !rev.is_empty() && seen.insert(*rev));
        let mut asked: Vec<String> = named.map(Into::into).collect();
        if asked.is_empty() {
            return None;
        }
        let truncated = asked.len() > MAX_REVISIONS;
        asked.truncate(MAX_REVISIONS);
        let sorted = |list: &[String]| {
            let mut list = list.to_vec();
            list.sort();
            list
        };
        let same = |request: &Request| {
            request.consumer == consumer
                && request.base.as_deref() == base
                && sorted(&request.asked) == sorted(&asked)
        };
        if self.out.iter().any(same) {
            return None;
        }
        self.number += 1;
        let request = Request {
            consumer,
            number: self.number,
            asked,
            base: base.map(Into::into),
        };
        self.tokens.insert(consumer, self.number);
        self.newest
            .extend(request.asked.iter().map(|rev| (rev.clone(), self.number)));
        self.consumers.insert(
            consumer,
            Consumer {
                loading: true,
                error: None,
                truncated,
            },
        );
        self.out.push(request.clone());
        Some(request)
    }

    pub fn answer(&mut self, request: &Request, rows: Result<Vec<ProvenanceFreshness>, String>) {
        self.out.retain(|out| out.number != request.number);
        let asked = &request.asked;
        let rows = rows.and_then(|rows| {
            // One row for each, in order. A short answer would put every row
            // after the gap on the wrong revision.
            if rows.len() == asked.len() {
                Ok(rows)
            } else {
                Err(format!(
                    "freshness: asked for {} revisions and got {}",
                    asked.len(),
                    rows.len()
                ))
            }
        });
        // Only the newest request of a list speaks for it.
        if self.tokens.get(request.consumer) == Some(&request.number) {
            if let Some(state) = self.consumers.get_mut(request.consumer) {
                state.loading = false;
                state.error = rows.as_ref().err().cloned();
            }
        }
        for (revision, row) in asked.iter().zip(rows.unwrap_or_default()) {
            if self.newest.get(revision) == Some(&request.number) {
                self.answers.insert(revision.clone(), row);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rows(shas: &[&str]) -> Result<Vec<ProvenanceFreshness>, String> {
        let row = |sha: &&str| ProvenanceFreshness {
            commit_sha: (*sha).into(),
            ..Default::default()
        };
        Ok(shas.iter().map(row).collect())
    }

    fn sha<'a>(table: &'a FreshnessTable, revision: &str) -> Option<&'a str> {
        table.get(revision).map(|row| row.commit_sha.as_str())
    }

    #[test]
    fn answers_are_kept_by_what_was_asked() {
        let mut table = FreshnessTable::default();
        let request = table
            .ask("branches", ["main", "topic", "main", ""], Some("develop"))
            .unwrap();
        assert_eq!(
            (request.asked.len(), request.base.as_deref()),
            (2, Some("develop"))
        );
        assert!(table.consumer("branches").loading);
        table.answer(&request, rows(&["aaa", "bbb"]));
        assert_eq!(
            (sha(&table, "main"), sha(&table, "topic")),
            (Some("aaa"), Some("bbb"))
        );
        assert_eq!(table.consumer("branches"), Consumer::default());
    }

    #[test]
    fn a_short_answer_is_refused_and_a_failed_one_keeps_the_last() {
        let mut table = FreshnessTable::default();
        let request = table.ask("branches", ["main", "x"], None).unwrap();
        table.answer(&request, rows(&["aaa"]));
        assert_eq!(sha(&table, "main"), None);
        assert!(table
            .consumer("branches")
            .error
            .unwrap()
            .contains("asked for 2"));

        let request = table.ask("branches", ["main"], None).unwrap();
        table.answer(&request, rows(&["aaa"]));
        let request = table.ask("branches", ["main"], None).unwrap();
        table.answer(&request, Err("the notes are locked".into()));
        assert_eq!(sha(&table, "main"), Some("aaa"));
        assert_eq!(
            table.consumer("branches").error.as_deref(),
            Some("the notes are locked")
        );
    }

    #[test]
    fn the_same_question_is_out_once() {
        let mut table = FreshnessTable::default();
        let request = table
            .ask("branches", ["main", "topic"], Some("main"))
            .unwrap();
        assert_eq!(
            table.ask("branches", ["topic", "main", "main"], Some("main")),
            None
        );
        table.answer(&request, rows(&["aaa", "bbb"]));
        assert!(table
            .ask("branches", ["main", "topic"], Some("main"))
            .is_some());
        assert_eq!(table.ask("branches", [], None), None);
        assert_eq!(table.ask("branches", ["", ""], None), None);
    }

    #[test]
    fn two_lists_keep_their_answers_and_their_own_state() {
        let mut table = FreshnessTable::default();
        let first = table.ask("branches", ["tip", "shared"], None).unwrap();
        let second = table.ask("pulls", ["pr", "shared"], None).unwrap();
        table.answer(&second, rows(&["pr", "shared-newer"]));
        assert!(table.consumer("branches").loading && !table.consumer("pulls").loading);
        table.answer(&first, rows(&["tip", "shared-older"]));
        assert_eq!(
            (sha(&table, "tip"), sha(&table, "shared")),
            (Some("tip"), Some("shared-newer"))
        );

        let first = table.ask("pulls", ["pr"], None).unwrap();
        let second = table.ask("branches", ["tip"], None).unwrap();
        table.answer(&first, Err("unreadable".into()));
        table.answer(&second, rows(&["tip"]));
        assert_eq!(table.consumer("pulls").error.as_deref(), Some("unreadable"));
        assert_eq!(table.consumer("branches").error, None);
    }

    #[test]
    fn only_the_newest_request_of_a_list_speaks_for_it() {
        let mut table = FreshnessTable::default();
        let older = table.ask("branches", ["a"], None).unwrap();
        let newer = table.ask("branches", ["a", "b"], None).unwrap();
        table.answer(&older, rows(&["a-old"]));
        assert!(table.consumer("branches").loading);
        assert_eq!(sha(&table, "a"), None);
        table.answer(&newer, rows(&["a-new", "b"]));
        assert!(!table.consumer("branches").loading);
        assert_eq!(sha(&table, "a"), Some("a-new"));
    }

    #[test]
    fn a_trimmed_request_says_so() {
        let names: Vec<String> = (0..MAX_REVISIONS + 5).map(|n| format!("r{n}")).collect();
        let mut table = FreshnessTable::default();
        let request = table
            .ask("branches", names.iter().map(String::as_str), None)
            .unwrap();
        assert_eq!(request.asked.len(), MAX_REVISIONS);
        let shas: Vec<&str> = request.asked.iter().map(String::as_str).collect();
        table.answer(&request, rows(&shas));
        assert!(table.consumer("branches").truncated);
        assert_eq!(sha(&table, "r400"), None);
    }
}
