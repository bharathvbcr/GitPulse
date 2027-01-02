// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! The inputs of a step, as digests.

use super::digest::{is_digest, TraceKey};
use serde_json::{json, Value};
use std::collections::BTreeMap;

/// One kind of thing an agent's step runs on. Written by its lowercase name.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum InputKind {
    /// What the agent was asked.
    Prompt,
    /// The tools it could call, with their schemas.
    ToolSchema,
    /// Memory and instruction files (`CLAUDE.md`, `AGENTS.md`, saved memory).
    Memory,
    /// The host's own system prompt.
    SystemPrompt,
    Model,
    PermissionMode,
    /// The commit the step started from.
    CodeState,
}

impl InputKind {
    pub const ALL: [Self; 7] = [
        Self::Prompt,
        Self::ToolSchema,
        Self::Memory,
        Self::SystemPrompt,
        Self::Model,
        Self::PermissionMode,
        Self::CodeState,
    ];

    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Prompt => "prompt",
            Self::ToolSchema => "tool_schema",
            Self::Memory => "memory",
            Self::SystemPrompt => "system_prompt",
            Self::Model => "model",
            Self::PermissionMode => "permission_mode",
            Self::CodeState => "code_state",
        }
    }

    #[must_use]
    pub fn parse(text: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|kind| kind.as_str() == text)
    }

    /// Kinds whose value is a short public word or commit id, recorded as it is. Every other kind is
    /// recorded as a digest and nothing else.
    #[must_use]
    pub fn is_plain(self) -> bool {
        matches!(self, Self::Model | Self::PermissionMode | Self::CodeState)
    }
}

/// Longest plain value.
const MAX_PLAIN_BYTES: usize = 128;

/// What is known about the inputs of one step. A kind that is not in `seen` was not observed.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct InputSet {
    seen: BTreeMap<InputKind, String>,
    /// The id of the key its digests were made with.
    key_id: Option<String>,
}

impl InputSet {
    /// Records the digest of `chunks` as the input `kind`. A plain kind is refused: it would hide a
    /// value that the reader expects to see.
    pub fn digest(&mut self, key: &TraceKey, kind: InputKind, chunks: &[&[u8]]) {
        if !kind.is_plain() {
            self.seen.insert(kind, key.digest(kind.as_str(), chunks));
            self.key_id = Some(key.id());
        }
    }

    /// Records a plain value (model, permission mode, commit). Anything empty, over-long or with a
    /// control character is not recorded, so the kind stays missing.
    pub fn plain(&mut self, kind: InputKind, value: &str) {
        let value = value.trim();
        if kind.is_plain()
            && !value.is_empty()
            && value.len() <= MAX_PLAIN_BYTES
            && !value.chars().any(char::is_control)
        {
            self.seen.insert(kind, value.to_string());
        }
    }

    #[must_use]
    pub fn get(&self, kind: InputKind) -> Option<&str> {
        self.seen.get(&kind).map(String::as_str)
    }

    #[must_use]
    pub fn key_id(&self) -> Option<&str> {
        self.key_id.as_deref()
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.seen.is_empty()
    }

    /// The kinds nobody observed.
    #[must_use]
    pub fn missing(&self) -> Vec<InputKind> {
        InputKind::ALL
            .into_iter()
            .filter(|kind| !self.seen.contains_key(kind))
            .collect()
    }

    /// Takes what `later` observed over what this set holds, and keeps the rest.
    pub fn update(&mut self, later: &Self) {
        if later.seen.keys().any(|kind| !kind.is_plain()) && later.key_id != self.key_id {
            // Digests of two keys cannot be compared, so the older ones are no longer evidence.
            self.seen.retain(|kind, _| kind.is_plain());
            self.key_id.clone_from(&later.key_id);
        }
        self.seen
            .extend(later.seen.iter().map(|(k, v)| (*k, v.clone())));
    }

    /// How `kind` compares between two steps: `Some(true)` same, `Some(false)` changed, `None` when
    /// either was not observed or the digests were made with different keys.
    #[must_use]
    pub fn same(&self, other: &Self, kind: InputKind) -> Option<bool> {
        let (a, b) = (self.get(kind)?, other.get(kind)?);
        (kind.is_plain() || self.key_id == other.key_id).then_some(a == b)
    }

    /// `{"seen": {kind: value}, "missing": [kind], "key_id": id}`.
    #[must_use]
    pub fn to_json(&self) -> Value {
        let seen: BTreeMap<&str, &str> = self
            .seen
            .iter()
            .map(|(kind, value)| (kind.as_str(), value.as_str()))
            .collect();
        let missing: Vec<&str> = self.missing().into_iter().map(InputKind::as_str).collect();
        json!({ "seen": seen, "missing": missing, "key_id": self.key_id })
    }

    /// Reads [`Self::to_json`] back. A kind it does not know and a value of the wrong form are left
    /// out, and so read as missing.
    #[must_use]
    pub fn from_json(value: &Value) -> Self {
        let mut set = Self {
            key_id: value
                .get("key_id")
                .and_then(Value::as_str)
                .map(str::to_string),
            ..Self::default()
        };
        let seen = value.get("seen").and_then(Value::as_object);
        for (name, text) in seen.into_iter().flatten() {
            let (Some(kind), Some(text)) = (InputKind::parse(name), text.as_str()) else {
                continue;
            };
            if kind.is_plain() {
                set.plain(kind, text);
            } else if is_digest(text) && set.key_id.is_some() {
                set.seen.insert(kind, text.to_string());
            }
        }
        set
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_set_survives_json_and_names_what_is_missing() {
        let key = TraceKey::fixed(1);
        let mut set = InputSet::default();
        set.digest(&key, InputKind::Prompt, &[b"do it"]);
        set.digest(&key, InputKind::Model, &[b"never hidden"]);
        set.plain(InputKind::Model, "opus");
        set.plain(InputKind::Prompt, "never in the clear");
        set.plain(InputKind::PermissionMode, "a\nb");
        let json = set.to_json();
        assert_eq!(json["seen"]["model"], "opus");
        assert!(!json.to_string().contains("clear"));
        assert!(json["missing"]
            .as_array()
            .unwrap()
            .contains(&json!("permission_mode")));
        assert_eq!(InputSet::from_json(&json), set);
        assert!(InputSet::from_json(&json!({"seen": {"prompt": "do it", "model": 3}})).is_empty());
    }

    #[test]
    fn what_was_not_observed_or_has_another_key_is_never_called_unchanged() {
        let mut a = InputSet::default();
        a.digest(&TraceKey::fixed(1), InputKind::Memory, &[b"x"]);
        a.plain(InputKind::Model, "m");
        let mut b = a.clone();
        assert_eq!(a.same(&b, InputKind::Memory), Some(true));
        assert_eq!(a.same(&b, InputKind::Prompt), None);
        let mut other = InputSet::default();
        other.digest(&TraceKey::fixed(2), InputKind::Prompt, &[b"x"]);
        b.update(&other);
        assert_eq!(b.get(InputKind::Memory), None, "a digest of the old key");
        assert_eq!(a.same(&b, InputKind::Model), Some(true));
        let mut c = a.clone();
        c.digest(&TraceKey::fixed(1), InputKind::Memory, &[b"y"]);
        assert_eq!(a.same(&c, InputKind::Memory), Some(false));
    }
}
