// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! A host that answers from memory, for tests and examples.

use std::sync::Mutex;

use serde::de::DeserializeOwned;
use serde::Serialize;
use serde_json::{json, Value};

use crate::backend::{with_commands, AgentOutlet, ChangesBackend, GraphQuery, OriginThread};
use crate::wire::*;

struct Answer {
    command: String,
    /// Arguments that must be equal for this answer to be given.
    when: Value,
    reply: Result<Value, String>,
}

/// Answers each command with what it was given, and keeps what it was asked.
/// A command without an answer fails and says so.
#[derive(Default)]
pub struct MemoryBackend {
    answers: Mutex<Vec<Answer>>,
    calls: Mutex<Vec<(String, Value)>>,
    progress: Mutex<Vec<RepoTaskProgressEvent>>,
}

fn holds(arguments: &Value, when: &Value) -> bool {
    when.as_object().is_none_or(|when| {
        when.iter()
            .all(|(key, value)| arguments.get(key) == Some(value))
    })
}

impl MemoryBackend {
    pub fn new() -> Self {
        Self::default()
    }

    /// Answers a command. `when` names arguments and the values they must
    /// have, or is `null`. The newest answer that fits is given.
    pub fn answer(&self, command: &str, when: Value, reply: impl Serialize) -> &Self {
        let reply = serde_json::to_value(reply).map_err(|error| error.to_string());
        self.put(command, when, reply)
    }

    pub fn fail(&self, command: &str, when: Value, why: &str) -> &Self {
        self.put(command, when, Err(why.to_string()))
    }

    fn put(&self, command: &str, when: Value, reply: Result<Value, String>) -> &Self {
        let mut answers = self.answers.lock().unwrap_or_else(|e| e.into_inner());
        answers.push(Answer {
            command: command.to_string(),
            when,
            reply,
        });
        drop(answers);
        self
    }

    /// What a pull reports before it ends.
    pub fn progress(&self, event: RepoTaskProgressEvent) -> &Self {
        let mut events = self.progress.lock().unwrap_or_else(|e| e.into_inner());
        events.push(event);
        drop(events);
        self
    }

    /// The arguments of every call of a command, oldest first.
    pub fn called(&self, command: &str) -> Vec<Value> {
        let calls = self.calls.lock().unwrap_or_else(|e| e.into_inner());
        let calls = calls.iter().filter(|(name, _)| name == command);
        calls.map(|(_, arguments)| arguments.clone()).collect()
    }

    pub fn forget_calls(&self) {
        self.calls.lock().unwrap_or_else(|e| e.into_inner()).clear();
    }

    fn call<T: DeserializeOwned>(&self, command: &str, arguments: Value) -> Result<T, String> {
        let reply = {
            let answers = self.answers.lock().unwrap_or_else(|e| e.into_inner());
            let mut answers = answers.iter().rev();
            answers
                .find(|a| a.command == command && holds(&arguments, &a.when))
                .map(|a| a.reply.clone())
        };
        let mut calls = self.calls.lock().unwrap_or_else(|e| e.into_inner());
        calls.push((command.to_string(), arguments));
        drop(calls);
        let reply = reply.unwrap_or_else(|| Err(format!("{command} has no answer")))?;
        serde_json::from_value(reply).map_err(|error| format!("{command}: {error}"))
    }
}

macro_rules! answer {
    ($($(#[$doc:meta])* fn $name:ident($($arg:ident: $type:ty),*) -> $answer:ty;)*) => {
        impl ChangesBackend for MemoryBackend {
            $(fn $name(&self, $($arg: $type),*) -> Result<$answer, String> {
                self.call(stringify!($name), json!({$((stringify!($arg)): $arg),*}))
            })*

            fn lfs_pull(
                &self,
                repo_path: &str,
                operation_id: &str,
                progress: &dyn Fn(RepoTaskProgressEvent),
            ) -> Result<Guarded<String>, String> {
                let events = self.progress.lock().unwrap_or_else(|e| e.into_inner()).clone();
                for event in events {
                    progress(event);
                }
                self.call("lfs_pull", json!({
                    "repo_path": repo_path,
                    "operation_id": operation_id,
                }))
            }
        }
    };
}
with_commands!(answer);

/// Keeps what would go to an agent.
#[derive(Default)]
pub struct MemoryOutlet {
    pub thread: Option<OriginThread>,
    /// No agent is at work.
    pub refuse: Option<String>,
    sent: Mutex<Vec<(String, String)>>,
}

impl MemoryOutlet {
    /// An outlet whose message box can also continue `thread`.
    pub fn with_thread(thread: OriginThread) -> Self {
        Self {
            thread: Some(thread),
            ..Self::default()
        }
    }

    pub fn refusing(why: &str) -> Self {
        Self {
            refuse: Some(why.to_string()),
            ..Self::default()
        }
    }

    /// Where each message went, and its text.
    pub fn sent(&self) -> Vec<(String, String)> {
        self.sent.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    fn take(&self, place: String, text: &str) -> Result<(), String> {
        if let Some(why) = &self.refuse {
            return Err(why.clone());
        }
        let mut sent = self.sent.lock().unwrap_or_else(|e| e.into_inner());
        sent.push((place, text.to_string()));
        Ok(())
    }
}

impl AgentOutlet for MemoryOutlet {
    fn send_to_terminal(&self, checkout: &str, text: &str) -> Result<(), String> {
        self.take(format!("terminal {checkout}"), text)
    }

    fn place_in_message_box(&self, thread: Option<&str>, text: &str) -> Result<(), String> {
        self.take(format!("box {}", thread.unwrap_or("new")), text)
    }

    fn origin_thread(&self, _: &str) -> Option<OriginThread> {
        self.thread.clone()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::backend::{read_diff, read_files};
    use crate::model::selection::Selection;

    #[test]
    fn the_newest_answer_that_fits_is_given_and_calls_are_kept() {
        let host = MemoryBackend::new();
        assert!(host
            .get_head_id("/r")
            .is_err_and(|why| why.contains("no answer")));
        host.answer("get_head_id", Value::Null, "abc");
        host.answer("get_head_id", json!({"repo_path": "/s"}), "def");
        assert_eq!(host.get_head_id("/r").as_deref(), Ok("abc"));
        assert_eq!(host.get_head_id("/s").as_deref(), Ok("def"));
        host.fail("get_head_id", Value::Null, "gone");
        assert_eq!(host.get_head_id("/r"), Err("gone".into()));
        assert_eq!(host.called("get_head_id").len(), 4);
    }

    #[test]
    fn each_selection_is_read_by_its_own_command() {
        let host = MemoryBackend::new();
        let text = |text: &str| DiffPayload {
            text: text.into(),
            ..DiffPayload::default()
        };
        for command in [
            "get_file_diff",
            "get_commit_diff",
            "get_commit_file_diff",
            "get_compare_diff",
            "get_range_diff",
            "stash_show",
            "stash_file_diff",
        ] {
            host.answer(command, Value::Null, text(command));
        }
        let commit = Selection::Commit {
            oid: "c".into(),
            path: None,
            parent: Some(2),
        };
        let stash = Selection::Stash {
            oid: "s".into(),
            name: "wip".into(),
            path: None,
        };
        let file = Some("a".to_string());
        for (selection, command) in [
            (commit.clone(), "get_commit_diff"),
            (commit.with_path(file.clone()), "get_commit_file_diff"),
            (stash.clone(), "stash_show"),
            (stash.with_path(file), "stash_file_diff"),
        ] {
            let read = read_diff(&host, "/r", &selection, true, "one").expect("read");
            assert_eq!(read.map(|payload| payload.text).as_deref(), Some(command));
            assert_eq!(host.called(command)[0]["ignore_whitespace"], true);
        }
        assert_eq!(host.called("get_commit_diff")[0]["parent_index"], 2);
        assert_eq!(
            read_diff(&host, "/r", &Selection::Nothing, false, ""),
            Ok(None)
        );
        assert!(read_files(&host, "/r", &stash).is_err());
    }
}
