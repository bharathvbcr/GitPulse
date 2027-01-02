// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Which files agents edited, newest last. Ported from
//! `src/lib/files/agentFileActivity.ts`; the host tells of each edit.

use std::collections::{HashMap, VecDeque};

use waylode_gpui_views::kit::format::date_time;

pub const MAX_EDITED_FILES: usize = 2000;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AgentEdit {
    pub agent: String,
    pub at: i64,
}

impl AgentEdit {
    pub fn title(&self) -> String {
        format!("Edited by {} at {}", self.agent, date_time(self.at))
    }
}

#[derive(Clone, Debug, Default)]
pub struct AgentEdits {
    files: HashMap<String, AgentEdit>,
    order: VecDeque<String>,
    dropped: usize,
}

impl AgentEdits {
    pub fn record(&mut self, path: &str, agent: &str, at: i64) {
        let path = path.replace('\\', "/");
        let edit = AgentEdit {
            agent: agent.into(),
            at,
        };
        if self.files.insert(path.clone(), edit).is_some() {
            self.order.retain(|it| *it != path);
        }
        self.order.push_back(path);
        if self.order.len() > MAX_EDITED_FILES {
            if let Some(oldest) = self.order.pop_front() {
                self.files.remove(&oldest);
                self.dropped += 1;
            }
        }
    }

    pub fn get(&self, path: &str) -> Option<&AgentEdit> {
        self.files.get(path)
    }

    /// Files whose edit is no longer marked.
    pub fn dropped(&self) -> usize {
        self.dropped
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keeps_the_last_edit_of_a_file_and_counts_what_it_drops() {
        let mut edits = AgentEdits::default();
        edits.record("src\\a.rs", "one", 10);
        edits.record("src/a.rs", "two", 20);
        assert_eq!(edits.get("src/a.rs").unwrap().agent, "two");
        assert!(edits
            .get("src/a.rs")
            .unwrap()
            .title()
            .contains("1970-01-01 00:00 UTC"));
        for i in 0..MAX_EDITED_FILES {
            edits.record(&format!("{i}"), "x", 1);
        }
        assert_eq!(edits.dropped(), 1);
        assert!(edits.get("src/a.rs").is_none() && edits.get("0").is_some());
    }
}
