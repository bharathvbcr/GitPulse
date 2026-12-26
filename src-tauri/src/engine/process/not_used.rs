// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! What is said about a program Waylode found and doesn't use.
//!
//! Everybody gets the same sentence, because a text can end up anywhere: in an answer over
//! MCP, in the reason of a hook, in a log line. The reason, with its folder or process, is
//! kept here and written to the log file. Where the app shows a text to the person at this
//! computer it puts the reason back in ([`for_a_person`]), and a command line says where it
//! is written ([`where_it_is_written`]).

use std::collections::BTreeMap;
use std::sync::{Mutex, MutexGuard, PoisonError};

/// The last reason for each program.
static REASONS: Mutex<BTreeMap<String, String>> = Mutex::new(BTreeMap::new());
const MAX_REASONS: usize = 64;

fn reasons() -> MutexGuard<'static, BTreeMap<String, String>> {
    REASONS.lock().unwrap_or_else(PoisonError::into_inner)
}

fn sentence(name: &str) -> String {
    format!("Waylode didn't use the {name} it found. The app shows why.")
}

/// Keeps `why` and answers with the sentence for everybody.
pub(crate) fn not_used(name: &str, why: String) -> String {
    let said = sentence(name);
    let mut reasons = reasons();
    if reasons.get(name) != Some(&why) {
        crate::logging::record_in_file(&format!("{said} {why}"));
        if reasons.len() >= MAX_REASONS {
            reasons.clear();
        }
        reasons.insert(name.to_string(), why);
    }
    said
}

/// `text` with the reason in place of the sentence, for the person who looks at the app.
/// Never for a text that goes to an agent.
pub(crate) fn for_a_person(mut text: String) -> String {
    for (name, why) in reasons().iter() {
        let said = sentence(name);
        if text.contains(&said) {
            text = text.replace(&said, why);
        }
    }
    text
}

/// What a command line adds for a person who only works in a terminal, if there was such a
/// program: where to read the reason. Not the reason itself, since an agent may have run it.
pub fn where_it_is_written() -> Option<String> {
    let kept: Vec<String> = reasons()
        .iter()
        .map(|(name, why)| format!("{} {why}", sentence(name)))
        .collect();
    if kept.is_empty() {
        return None;
    }
    if crate::logging::file_in_use().is_none() {
        // A command that has not opened its log yet, so nothing was written so far.
        crate::logging::init();
        for line in &kept {
            crate::logging::record_in_file(line);
        }
    }
    Some(match crate::logging::file_in_use() {
        Some(file) => format!(
            "Why a program was not used is written in {}",
            file.display()
        ),
        None => "There is no log file here that says why a program was not used.".into(),
    })
}
