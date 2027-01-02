// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! The inputs of a step, as digests, and which kind of record showed each.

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

    /// What it holds of `kind` alone.
    #[must_use]
    pub fn only(&self, kind: InputKind) -> Self {
        Self {
            seen: self
                .seen
                .get(&kind)
                .map(|value| (kind, value.clone()))
                .into_iter()
                .collect(),
            key_id: self.key_id.clone(),
        }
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

/// The kind of record that showed an input. Each makes its digest in its own way or of its own
/// part of the input, so two values compare only when the same kind of record showed both.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum ShownBy {
    /// A prompt's line in a transcript.
    Prompt,
    /// The instruction files (`CLAUDE.md` and the like) a transcript shows.
    Instructions,
    /// The saved memory a transcript shows.
    SavedMemory,
    /// The tools a host loaded on demand. It is incremental: another one can mean that other tools
    /// were loaded, and not that a schema changed.
    LoadedTools,
    PromptSnapshot,
    /// The model the host was asked for.
    Model,
    TurnContext,
    /// The model a response names.
    Response,
    /// The memory files at the top of a campaign step's worktree.
    CampaignFiles,
    /// What the agent of a campaign step said of itself. Another role or program differs by design.
    CampaignAgent {
        verifier: bool,
        codex: bool,
    },
    /// What each campaign step has of its own: its prompt and its commit.
    CampaignStep,
    /// A row that does not say, or says what this build does not know.
    Unknown,
}

impl ShownBy {
    /// The word a `session.context` row has in `shown_by`.
    #[must_use]
    pub fn parse(text: &str) -> Self {
        match text {
            "prompt" => Self::Prompt,
            "instructions" => Self::Instructions,
            "cowork_memory_context" => Self::SavedMemory,
            "deferred_tools_record" => Self::LoadedTools,
            "prompt_snapshot" => Self::PromptSnapshot,
            "model" => Self::Model,
            "turn_context" => Self::TurnContext,
            _ => Self::Unknown,
        }
    }

    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Prompt => "prompt",
            Self::Instructions => "instructions",
            Self::SavedMemory => "cowork_memory_context",
            Self::LoadedTools => "deferred_tools_record",
            Self::PromptSnapshot => "prompt_snapshot",
            Self::Model => "model",
            Self::TurnContext => "turn_context",
            Self::Response => "response",
            Self::CampaignFiles => "campaign_files",
            Self::CampaignAgent { .. } => "campaign_agent",
            Self::CampaignStep => "campaign_step",
            Self::Unknown => "unknown",
        }
    }

    /// Whether a difference between two of them says anything.
    fn compares(self) -> bool {
        !matches!(self, Self::CampaignStep | Self::Unknown)
    }
}

/// The inputs in force at a step, each kept apart by the kind of record that showed it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct InForce {
    seen: BTreeMap<(InputKind, ShownBy), String>,
    /// Which record showed each kind last.
    last: BTreeMap<InputKind, ShownBy>,
    key_id: Option<String>,
}

impl InForce {
    #[must_use]
    pub fn of(by: ShownBy, set: &InputSet) -> Self {
        let mut all = Self::default();
        all.show(by, set);
        all
    }

    /// Takes what a later record showed over what the same kind of record showed before. The model a
    /// response names is kept beside the one that was asked for and does not stand in for it: the two
    /// can be spelled apart.
    pub fn show(&mut self, by: ShownBy, later: &InputSet) {
        if later.seen.keys().any(|kind| !kind.is_plain()) && later.key_id != self.key_id {
            // Digests of two keys cannot be compared, so the older ones are no longer evidence.
            self.seen.retain(|(kind, _), _| kind.is_plain());
            self.last.retain(|kind, _| kind.is_plain());
            self.key_id.clone_from(&later.key_id);
        }
        for (kind, value) in &later.seen {
            self.seen.insert((*kind, by), value.clone());
            if by == ShownBy::Response {
                self.last.entry(*kind).or_insert(by);
            } else {
                self.last.insert(*kind, by);
            }
        }
    }

    /// Drops what `by` showed of `kind`: a later record of it could not be read, so the value may not
    /// be in force any more.
    pub fn forget(&mut self, kind: InputKind, by: ShownBy) {
        self.seen.remove(&(kind, by));
        if self.last.get(&kind) == Some(&by) {
            let other = self.sources().find(|(k, _)| *k == kind);
            match other {
                Some((_, other)) => self.last.insert(kind, other),
                None => self.last.remove(&kind),
            };
        }
    }

    /// The value of `kind` that was shown last.
    #[must_use]
    pub fn get(&self, kind: InputKind) -> Option<&str> {
        let by = *self.last.get(&kind)?;
        self.get_by(kind, by)
    }

    /// The value of `kind` that `by` showed last.
    #[must_use]
    pub fn get_by(&self, kind: InputKind, by: ShownBy) -> Option<&str> {
        self.seen.get(&(kind, by)).map(String::as_str)
    }

    /// Every input and the kind of record that showed it.
    pub fn sources(&self) -> impl Iterator<Item = (InputKind, ShownBy)> + '_ {
        self.seen.keys().copied()
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.seen.is_empty()
    }

    #[must_use]
    pub fn key_id(&self) -> Option<&str> {
        self.key_id.as_deref()
    }

    /// How `kind` compares between two steps as far as `by` shows it; `None` when that can't be
    /// said.
    #[must_use]
    pub fn same_by(&self, other: &Self, kind: InputKind, by: ShownBy) -> Option<bool> {
        let (a, b) = (self.seen.get(&(kind, by))?, other.seen.get(&(kind, by))?);
        (by.compares() && (kind.is_plain() || self.key_id == other.key_id)).then_some(a == b)
    }

    /// The same over all that showed it: changed when one kind of record shows a change, `None`
    /// when none showed it at both steps.
    #[must_use]
    pub fn same(&self, other: &Self, kind: InputKind) -> Option<bool> {
        self.seen
            .range((kind, ShownBy::Prompt)..=(kind, ShownBy::Unknown))
            .filter_map(|((_, by), _)| self.same_by(other, kind, *by))
            .reduce(|all, one| all && one)
    }

    /// [`InputSet::to_json`] of the values that were shown last, with `shown_by: {kind: record}`.
    #[must_use]
    pub fn to_json(&self) -> Value {
        let seen = InputKind::ALL
            .into_iter()
            .filter_map(|kind| Some((kind, self.get(kind)?.to_string())))
            .collect();
        let set = InputSet {
            seen,
            key_id: self.key_id.clone(),
        };
        let shown_by: BTreeMap<&str, &str> = self
            .last
            .iter()
            .map(|(kind, by)| (kind.as_str(), by.as_str()))
            .collect();
        let mut value = set.to_json();
        value["shown_by"] = json!(shown_by);
        value
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn values_compare_only_when_one_kind_of_record_showed_both() {
        let key = TraceKey::fixed(1);
        let memory = |text: &str| {
            let mut set = InputSet::default();
            set.digest(&key, InputKind::Memory, &[text.as_bytes()]);
            set
        };
        let kind = InputKind::Memory;
        let rules = InForce::of(ShownBy::Instructions, &memory("rules"));
        let saved = InForce::of(ShownBy::SavedMemory, &memory("saved"));
        assert_eq!(rules.same(&saved, kind), None);

        // Both are in force at once, and each is compared with its own kind.
        let mut both = rules.clone();
        both.show(ShownBy::SavedMemory, &memory("saved"));
        assert_eq!(rules.same(&both, kind), Some(true));
        let mut later = both.clone();
        later.show(ShownBy::Instructions, &memory("other rules"));
        assert_eq!(both.same(&later, kind), Some(false));
        assert_eq!(both.same_by(&later, kind, ShownBy::SavedMemory), Some(true));
        assert_eq!(later.to_json()["shown_by"]["memory"], "instructions");
        assert_eq!(
            later.to_json()["seen"]["memory"],
            memory("other rules").to_json()["seen"]["memory"]
        );

        // Equal or not, what nobody can place is no evidence.
        for by in [ShownBy::Unknown, ShownBy::CampaignStep] {
            let one = InForce::of(by, &memory("a"));
            assert_eq!(one.same(&one, kind), None);
        }
        let mut rekeyed = InputSet::default();
        rekeyed.digest(&TraceKey::fixed(2), InputKind::Prompt, &[b"x"]);
        later.show(ShownBy::Prompt, &rekeyed);
        assert_eq!(later.get(kind), None, "a digest of the old key");
    }

    #[test]
    fn what_could_not_be_read_again_is_no_longer_in_force() {
        let key = TraceKey::fixed(1);
        let memory = |text: &str| {
            let mut set = InputSet::default();
            set.digest(&key, InputKind::Memory, &[text.as_bytes()]);
            set
        };
        let (kind, rules, saved) = (
            InputKind::Memory,
            ShownBy::Instructions,
            ShownBy::SavedMemory,
        );
        let mut inputs = InForce::of(saved, &memory("saved"));
        inputs.show(rules, &memory("rules"));
        let before = inputs.clone();
        inputs.forget(kind, rules);
        assert_eq!(inputs.same_by(&before, kind, rules), None);
        assert_eq!(inputs.get(kind), before.get_by(kind, saved));
        inputs.forget(kind, saved);
        assert_eq!(inputs.get(kind), None);
        assert!(inputs.is_empty());
    }

    #[test]
    fn the_model_a_response_names_does_not_stand_in_for_the_one_asked_for() {
        let model = |name: &str| {
            let mut set = InputSet::default();
            set.plain(InputKind::Model, name);
            set
        };
        let kind = InputKind::Model;
        let mut inputs = InForce::of(ShownBy::Response, &model("one"));
        assert_eq!(inputs.get(kind), Some("one"));
        inputs.show(ShownBy::Model, &model("asked"));
        let before = inputs.clone();
        inputs.show(ShownBy::Response, &model("two"));
        assert_eq!(inputs.get(kind), Some("asked"));
        assert_eq!(before.same(&inputs, kind), Some(false));
    }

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
