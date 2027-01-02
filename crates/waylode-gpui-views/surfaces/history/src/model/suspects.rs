// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! The question "which commit broke it?" and its answer.
//! Ported from `src/lib/codeintel/suspectsQuery.ts`.

use std::collections::HashMap;

use waylode_gpui_views::kit::{load::Turn, widgets::Tone};

use crate::wire::{CodeintelSuspect, CodeintelSuspectScope, CodeintelSuspectsPayload};

pub const MAX_DEPTH: u32 = 10;
pub const DEFAULT_SINCE: &str = "HEAD~20";
pub const DEFAULT_DEPTH: u32 = 3;
pub const MAX_SYMPTOM: usize = 512;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Answer {
    pub symptom: String,
    pub since: String,
    pub available: bool,
    pub reason: Option<String>,
    pub items: Vec<CodeintelSuspect>,
    pub total: usize,
    pub truncated: bool,
    pub walk_incomplete: Option<String>,
    pub scope: Option<CodeintelSuspectScope>,
}

fn said(text: Option<String>) -> Option<String> {
    text.map(|text| text.trim().to_string())
        .filter(|text| !text.is_empty())
}

impl Answer {
    pub fn new(payload: CodeintelSuspectsPayload, symptom: &str, since: &str) -> Self {
        let response = payload.response;
        let available = response.available;
        let items = if available {
            response.items
        } else {
            Vec::new()
        };
        Self {
            symptom: symptom.into(),
            since: since.into(),
            available,
            reason: (!available).then(|| {
                said(response.reason).unwrap_or_else(|| "the suspects walk did not run".into())
            }),
            total: if available {
                (response.total as usize).max(items.len())
            } else {
                0
            },
            items,
            truncated: available && response.truncated,
            walk_incomplete: said(response.walk_incomplete),
            scope: payload.scope,
        }
    }
}

/// A question as it was asked.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Question {
    pub symptom: String,
    pub since: String,
    pub depth: u32,
}

#[derive(Clone, Debug)]
pub struct Query {
    pub symptom: String,
    pub since: String,
    /// `None` while the field holds something that is not a whole number.
    pub depth: Option<u32>,
    pub loading: bool,
    pub error: Option<String>,
    pub answer: Option<Answer>,
    turn: Turn,
}

impl Default for Query {
    fn default() -> Self {
        Self {
            symptom: String::new(),
            since: DEFAULT_SINCE.into(),
            depth: Some(DEFAULT_DEPTH),
            loading: false,
            error: None,
            answer: None,
            turn: Turn::default(),
        }
    }
}

impl Query {
    fn question(&self) -> Option<Question> {
        let symptom = self.symptom.trim();
        let since = self.since.trim();
        let depth = self.depth.filter(|depth| (1..=MAX_DEPTH).contains(depth))?;
        (!symptom.is_empty() && !since.is_empty()).then(|| Question {
            symptom: symptom.chars().take(MAX_SYMPTOM).collect(),
            since: since.into(),
            depth,
        })
    }

    pub fn can_run(&self) -> bool {
        !self.loading && self.question().is_some()
    }

    /// Starts the walk; a walk under way is no longer waited for.
    pub fn start(&mut self) -> Option<(Question, u64)> {
        let question = self.question()?;
        self.loading = true;
        self.error = None;
        Some((question, self.turn.next()))
    }

    /// Takes an answer unless a newer question was asked. A failure is no
    /// answer, so the last one goes too.
    pub fn finish(
        &mut self,
        turn: u64,
        question: &Question,
        result: Result<CodeintelSuspectsPayload, String>,
    ) {
        if !self.turn.is_current(turn) {
            return;
        }
        self.loading = false;
        match result {
            Ok(payload) => {
                self.answer = Some(Answer::new(payload, &question.symptom, &question.since));
            }
            Err(problem) => {
                self.error = Some(problem);
                self.answer = None;
            }
        }
    }

    /// For another repository: the inputs and the answer are this one's.
    pub fn clear(&mut self) {
        let mut turn = self.turn;
        turn.next();
        *self = Self {
            turn,
            ..Self::default()
        };
    }

    pub fn marks(&self) -> HashMap<String, Mark> {
        let mut marks = HashMap::new();
        let Some(answer) = self.answer.as_ref().filter(|answer| answer.available) else {
            return marks;
        };
        for (at, suspect) in answer.items.iter().enumerate() {
            let rank = at + 1;
            marks.entry(suspect.commit.clone()).or_insert_with(|| Mark {
                rank,
                suspect: suspect.clone(),
                title: format!(
                    "Suspect #{rank} of {} for {}, since {} ({}, {} from the symptom). Ranked by what the call graph reaches, not by date; cleared when the answer is.",
                    answer.total,
                    answer.symptom,
                    answer.since,
                    evidence_label(&suspect.evidence),
                    hops(suspect.nearest_distance),
                ),
            });
        }
        marks
    }
}

/// What a suspect commit carries in the graph and the details pane.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Mark {
    pub rank: usize,
    pub suspect: CodeintelSuspect,
    pub title: String,
}

pub fn evidence_label(evidence: &str) -> &str {
    match evidence {
        "body_changed" => "body changed",
        "moved_only" => "moved only",
        other => other,
    }
}

pub fn evidence_tone(evidence: &str) -> Tone {
    match evidence {
        "body_changed" => Tone::Danger,
        "moved_only" => Tone::Warn,
        _ => Tone::Info,
    }
}

pub fn evidence_title(evidence: &str) -> &'static str {
    match evidence {
        "body_changed" => "The commit changed the body of a symbol the symptom reaches.",
        "moved_only" => "The commit moved these lines without changing the body — a reformat or a move, not a behavior change on its own.",
        _ => "Whether the body changed couldn't be established. Not the same as unchanged.",
    }
}

pub fn body_changed(changed: Option<bool>) -> &'static str {
    match changed {
        Some(true) => "changed",
        Some(false) => "moved",
        None => "couldn't tell",
    }
}

pub fn hops(distance: u32) -> String {
    format!("{distance} hop{}", if distance == 1 { "" } else { "s" })
}

/// A score against the best one, 0 to 1.
pub fn share(score: u64, best: u64) -> f32 {
    if best == 0 {
        0.0
    } else {
        score as f32 / best as f32
    }
}

pub fn best_score(items: &[CodeintelSuspect]) -> u64 {
    items.iter().map(|item| item.score).max().unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::wire::SuspectsResponse;

    fn suspect(commit: &str) -> CodeintelSuspect {
        CodeintelSuspect {
            commit: commit.into(),
            author: "ada".into(),
            author_time: 1,
            evidence: "body_changed".into(),
            score: 10,
            nearest_distance: 1,
            touched: Vec::new(),
        }
    }
    fn payload(commits: &[&str]) -> CodeintelSuspectsPayload {
        CodeintelSuspectsPayload {
            response: SuspectsResponse {
                available: true,
                items: commits.iter().map(|id| suspect(id)).collect(),
                total: commits.len() as u32,
                ..Default::default()
            },
            scope: None,
        }
    }
    fn refused(reason: &str) -> CodeintelSuspectsPayload {
        let mut payload = payload(&["a"]);
        payload.response.available = false;
        payload.response.truncated = true;
        payload.response.reason = Some(reason.into());
        payload
    }
    fn asking(symptom: &str) -> Query {
        Query {
            symptom: symptom.into(),
            ..Default::default()
        }
    }

    #[test]
    fn never_claims_fewer_than_it_lists() {
        let mut two = payload(&["a", "b"]);
        two.response.total = 1;
        assert_eq!(Answer::new(two, "f", "HEAD~5").total, 2);
    }

    #[test]
    fn a_refusal_is_not_an_empty_walk() {
        let answer = Answer::new(refused("no index"), "f", "x");
        assert!(!answer.available && !answer.truncated && answer.items.is_empty());
        assert_eq!(answer.total, 0);
        assert_eq!(answer.reason.as_deref(), Some("no index"));
        assert_eq!(
            Answer::new(refused("  "), "f", "x").reason.as_deref(),
            Some("the suspects walk did not run")
        );
        let empty = Answer::new(payload(&[]), "f", "x");
        assert!(empty.available && empty.reason.is_none());
    }

    #[test]
    fn needs_a_symptom_a_base_and_a_depth_the_host_takes() {
        assert!(asking("f").can_run());
        assert!(!asking("  ").can_run());
        for query in [
            Query {
                since: String::new(),
                ..asking("f")
            },
            Query {
                loading: true,
                ..asking("f")
            },
            Query {
                depth: None,
                ..asking("f")
            },
            Query {
                depth: Some(0),
                ..asking("f")
            },
            Query {
                depth: Some(MAX_DEPTH + 1),
                ..asking("f")
            },
        ] {
            assert!(!query.can_run());
        }
        assert!(Query {
            depth: Some(MAX_DEPTH),
            ..asking("f")
        }
        .can_run());
    }

    #[test]
    fn asks_as_typed_and_keeps_the_answer() {
        let mut query = Query {
            since: "v1".into(),
            depth: Some(4),
            ..asking("  pkg::f  ")
        };
        let (question, turn) = query.start().unwrap();
        assert_eq!(
            question,
            Question {
                symptom: "pkg::f".into(),
                since: "v1".into(),
                depth: 4
            }
        );
        query.finish(turn, &question, Ok(payload(&["a"])));
        assert!(!query.loading);
        assert_eq!(query.answer.unwrap().items[0].commit, "a");
        assert!(asking("").start().is_none());
    }

    #[test]
    fn only_the_newest_answer_lands_and_none_after_another_repository() {
        let mut query = asking("f");
        let (first, old) = query.start().unwrap();
        let (second, new) = query.start().unwrap();
        query.finish(new, &second, Ok(payload(&["second"])));
        query.finish(old, &first, Ok(payload(&["first"])));
        assert_eq!(query.answer.as_ref().unwrap().items[0].commit, "second");
        let (question, turn) = query.start().unwrap();
        query.clear();
        query.finish(turn, &question, Ok(payload(&["late"])));
        assert!(query.answer.is_none() && !query.loading && query.symptom.is_empty());
    }

    #[test]
    fn a_failure_is_no_answer_and_clears_the_marks() {
        let mut query = asking("f");
        let (question, turn) = query.start().unwrap();
        query.finish(turn, &question, Ok(payload(&["a", "b"])));
        let marks = query.marks();
        assert_eq!((marks["a"].rank, marks["b"].rank), (1, 2));
        assert!(marks["b"].title.contains("since HEAD~20"));
        let (question, turn) = query.start().unwrap();
        query.finish(turn, &question, Err("ipc down".into()));
        assert_eq!(query.error.as_deref(), Some("ipc down"));
        assert!(query.marks().is_empty());
        let (question, turn) = query.start().unwrap();
        query.finish(turn, &question, Ok(refused("x")));
        assert!(query.marks().is_empty());
    }

    #[test]
    fn words_keep_three_states() {
        assert_eq!(body_changed(Some(true)), "changed");
        assert_eq!(body_changed(Some(false)), "moved");
        assert_eq!(body_changed(None), "couldn't tell");
        assert_eq!(evidence_label("new_class"), "new_class");
        assert_eq!(share(5, 10), 0.5);
        assert_eq!(share(0, 0), 0.0);
        assert_eq!(hops(1), "1 hop");
    }
}
