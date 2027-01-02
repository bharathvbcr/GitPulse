// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! A backend that answers what it was told to and remembers what it was asked.

use std::any::Any;
use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

type Answer = Arc<dyn Fn(&[String]) -> Box<dyn Any> + Send + Sync>;

/// For tests and examples. A command nobody scripted fails, as one does on a
/// host that lacks it: nothing is ever made up.
#[derive(Default)]
pub struct MemoryBackend {
    answers: Mutex<HashMap<&'static str, Answer>>,
    calls: Mutex<Vec<String>>,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

impl MemoryBackend {
    /// Scripts one method, by its name. The closure gets its arguments as
    /// `{:?}` writes them.
    pub fn on<T, E>(
        &self,
        method: &'static str,
        answer: impl Fn(&[String]) -> Result<T, E> + Send + Sync + 'static,
    ) -> &Self
    where
        T: 'static,
        E: 'static,
    {
        let answer: Answer = Arc::new(move |arguments| Box::new(answer(arguments)));
        lock(&self.answers).insert(method, answer);
        self
    }

    /// Scripts one method to answer the same every time.
    pub fn say<T: Clone + Send + Sync + 'static>(&self, method: &'static str, value: T) -> &Self {
        self.on::<T, String>(method, move |_| Ok(value.clone()))
    }

    pub fn fail<T: 'static>(&self, method: &'static str, error: &str) -> &Self {
        let error = error.to_string();
        self.on::<T, String>(method, move |_| Err(error.clone()))
    }

    /// Every call as `method(argument, …)`, in order.
    pub fn calls(&self) -> Vec<String> {
        lock(&self.calls).clone()
    }

    /// The calls of one method.
    pub fn calls_of(&self, method: &str) -> Vec<String> {
        let prefix = format!("{method}(");
        let mut calls = self.calls();
        calls.retain(|call| call.starts_with(&prefix));
        calls
    }

    pub fn forget_calls(&self) {
        lock(&self.calls).clear();
    }

    pub(crate) fn answer<T, E>(&self, method: &'static str, arguments: Vec<String>) -> Result<T, E>
    where
        T: 'static,
        E: From<String> + 'static,
    {
        lock(&self.calls).push(format!("{method}({})", arguments.join(", ")));
        let Some(answer) = lock(&self.answers).get(method).cloned() else {
            return Err(E::from(format!("{method} is not available here")));
        };
        let value = match answer(&arguments).downcast::<Result<T, E>>() {
            Ok(value) => return *value,
            Err(value) => value,
        };
        // A plain message is an error of every command.
        match value.downcast::<Result<T, String>>() {
            Ok(value) => value.map_err(E::from),
            Err(_) => panic!("{method} was scripted with an answer of another type"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::backend::{GitHubBackend, WriteError};
    use crate::wire::{Guarded, PrAction, PullRequestDetail};

    #[test]
    fn a_scripted_answer_is_given_and_the_call_kept() {
        let memory = MemoryBackend::default();
        memory.on::<PullRequestDetail, String>("pr_view", |arguments| {
            Ok(PullRequestDetail {
                number: arguments[1].parse().unwrap(),
                ..Default::default()
            })
        });
        assert_eq!(memory.pr_view("/repo", 7).unwrap().number, 7);
        assert_eq!(memory.calls(), ["pr_view(\"/repo\", 7)"]);
        assert!(memory.pr_threads("/repo", 7).is_err());
        assert_eq!(memory.calls_of("pr_view").len(), 1);
    }

    #[test]
    fn a_change_can_be_refused_by_manvi_or_by_github() {
        let memory = MemoryBackend::default();
        let close = PrAction::Close { number: 7 };
        memory.fail::<Guarded<String>>("pr_action", "not permitted");
        let error = memory.pr_action("/repo", &close, "o/r").unwrap_err();
        assert_eq!(error.manvi_rule, None);
        memory.on::<Guarded<String>, WriteError>("pr_action", |_| {
            Err(WriteError {
                message: "refused".into(),
                manvi_rule: Some("no-close".into()),
            })
        });
        let error = memory.pr_action("/repo", &close, "o/r").unwrap_err();
        assert_eq!(error.manvi_rule.as_deref(), Some("no-close"));
    }
}
