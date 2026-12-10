//! Worktree-scoped Design Studio mutation journal with undo/redo stacks,
//! local-only persistence, and strict DOM/CSS mutation safety guards.
//!
//! # Guardrails
//!
//! - Zero cloud storage: journal history is stored strictly in memory and
//!   appended to a local JSONL file inside the authorized worktree's `.git`
//!   directory (`<gitdir>/waylode/design-studio-journal.jsonl`).
//! - Blocks edits to password inputs and sensitive credential inputs.
//! - Disallows `javascript:`, `vbscript:`, `data:text/html` URL attributes,
//!   inline `on*` event handler attributes, and `<script>` injection.

use super::sourcemap::{build_source_diffs, SourceFileDiff};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};

/// Who initiated a Design Studio mutation.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MutationActor {
    User,
    Agent,
}

/// A live DOM or CSS mutation applied through CDP.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum DomMutation {
    SetText {
        selector: String,
        text: String,
    },
    SetAttribute {
        selector: String,
        name: String,
        /// `None` removes the attribute.
        value: Option<String>,
    },
    SetInlineStyle {
        selector: String,
        property: String,
        value: String,
    },
    SetCssRuleProperty {
        style_sheet_id: String,
        selector_text: String,
        property: String,
        value: String,
        #[serde(default)]
        source_file: Option<String>,
        #[serde(default)]
        source_line: Option<u32>,
    },
}

/// One recorded reversible mutation in a worktree-scoped journal.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct JournalEntry {
    pub id: u64,
    pub timestamp_ms: u64,
    pub session_id: String,
    pub actor: MutationActor,
    pub mutation: DomMutation,
    pub before_value: Option<String>,
    pub after_value: Option<String>,
    pub source_file: Option<String>,
    pub source_line: Option<u32>,
    pub undone: bool,
}

/// Snapshot of a session's mutation journal and live source diff preview.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct MutationJournalState {
    pub entries: Vec<JournalEntry>,
    pub active_count: usize,
    pub can_undo: bool,
    pub can_redo: bool,
    pub source_diffs: Vec<SourceFileDiff>,
}

/// Validates that a mutation obeys Design Studio safety guardrails:
/// - Blocks edits to password/sensitive inputs
/// - Blocks `javascript:` / `vbscript:` / `data:text/html` URLs
/// - Blocks `on*` inline event handlers and `<script>` injection
pub fn validate_mutation(
    target_tag: Option<&str>,
    target_attrs: &[(String, String)],
    mutation: &DomMutation,
) -> Result<(), String> {
    if let Some(tag) = target_tag {
        let tag_lower = tag.trim().to_ascii_lowercase();
        if tag_lower == "script" || tag_lower == "iframe" {
            return Err(format!("Editing <{tag_lower}> elements is blocked by Design Studio policy"));
        }
        if is_sensitive_input(&tag_lower, target_attrs) {
            return Err("Editing password or sensitive credential inputs is blocked by Design Studio policy".into());
        }
    }

    match mutation {
        DomMutation::SetText { text, .. } => {
            if text.len() > 16_384 {
                return Err("Text mutation exceeds 16 KiB limit".into());
            }
            let lower = text.to_ascii_lowercase();
            if lower.contains("<script") || lower.contains("javascript:") {
                return Err("Script injection in text content is blocked by Design Studio policy".into());
            }
        }
        DomMutation::SetAttribute { name, value, .. } => {
            let attr_lower = name.trim().to_ascii_lowercase();
            if attr_lower.is_empty()
                || attr_lower.len() > 64
                || !attr_lower
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_' || b == b':')
            {
                return Err(format!("Invalid attribute name: {name:?}"));
            }
            if attr_lower.starts_with("on") {
                return Err(format!(
                    "Inline event handler attribute {name:?} is blocked by Design Studio policy"
                ));
            }
            if attr_lower == "srcdoc" {
                return Err("Editing srcdoc is blocked by Design Studio policy".into());
            }
            if let Some(val) = value {
                if val.len() > 4096 {
                    return Err("Attribute value exceeds 4 KiB limit".into());
                }
                let compact: String = val
                    .chars()
                    .filter(|c| !c.is_whitespace() && !c.is_control())
                    .collect::<String>()
                    .to_ascii_lowercase();
                if compact.starts_with("javascript:")
                    || compact.starts_with("vbscript:")
                    || compact.starts_with("data:text/html")
                {
                    return Err(format!(
                        "Attribute {name:?} cannot use a javascript:, vbscript:, or data:text/html URL"
                    ));
                }
                if attr_lower == "type" && val.trim().eq_ignore_ascii_case("password") {
                    return Err("Changing an input type to password is blocked".into());
                }
            }
        }
        DomMutation::SetInlineStyle { property, value, .. }
        | DomMutation::SetCssRuleProperty {
            property, value, ..
        } => {
            let prop_trimmed = property.trim();
            if prop_trimmed.is_empty()
                || prop_trimmed.len() > 128
                || !prop_trimmed
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'-')
            {
                return Err(format!("Invalid CSS property name: {property:?}"));
            }
            if value.len() > 2048 {
                return Err("CSS property value exceeds 2 KiB limit".into());
            }
            let lower = value.to_ascii_lowercase();
            if lower.contains("javascript:")
                || lower.contains("expression(")
                || lower.contains("-moz-binding")
                || lower.contains("behavior:")
            {
                return Err("Unsafe CSS value is blocked by Design Studio policy".into());
            }
        }
    }

    Ok(())
}

fn is_sensitive_input(tag_lower: &str, attrs: &[(String, String)]) -> bool {
    if tag_lower != "input" && tag_lower != "textarea" {
        return false;
    }
    attrs.iter().any(|(k, v)| {
        let kl = k.trim().to_ascii_lowercase();
        let vl = v.trim().to_ascii_lowercase();
        (kl == "type" && vl == "password")
            || ((kl == "name" || kl == "autocomplete")
                && (vl.contains("password")
                    || vl.contains("secret")
                    || vl.contains("token")
                    || vl.contains("cc-")))
    })
}

fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// In-memory + local-JSONL worktree-scoped mutation journal for one session.
#[derive(Default)]
pub struct SessionJournal {
    next_id: u64,
    entries: Vec<JournalEntry>,
    repo_root: Option<PathBuf>,
}

impl SessionJournal {
    pub fn new(repo_root: Option<PathBuf>) -> Self {
        Self {
            next_id: 1,
            entries: Vec::new(),
            repo_root,
        }
    }

    pub fn set_repo_root(&mut self, repo_root: Option<PathBuf>) {
        if repo_root.is_some() {
            self.repo_root = repo_root;
        }
    }

    pub fn record(
        &mut self,
        session_id: &str,
        actor: MutationActor,
        mutation: DomMutation,
        before_value: Option<String>,
        after_value: Option<String>,
        source_file: Option<String>,
        source_line: Option<u32>,
    ) -> JournalEntry {
        // Recording a new mutation after undo drops the redo tail.
        self.entries.retain(|e| !e.undone);
        let entry = JournalEntry {
            id: self.next_id,
            timestamp_ms: now_ms(),
            session_id: session_id.to_owned(),
            actor,
            mutation,
            before_value,
            after_value,
            source_file,
            source_line,
            undone: false,
        };
        self.next_id += 1;
        self.entries.push(entry.clone());
        self.append_local_jsonl(&entry);
        entry
    }

    /// Marks the most recent active entry as undone and returns it so the
    /// caller can replay its inverse mutation over CDP.
    pub fn mark_undo(&mut self) -> Option<JournalEntry> {
        let entry = self.entries.iter_mut().rev().find(|e| !e.undone)?;
        entry.undone = true;
        Some(entry.clone())
    }

    /// Marks the earliest undone entry as active again and returns it so the
    /// caller can replay it over CDP.
    pub fn mark_redo(&mut self) -> Option<JournalEntry> {
        let entry = self.entries.iter_mut().find(|e| e.undone)?;
        entry.undone = false;
        Some(entry.clone())
    }

    pub fn entries(&self) -> &[JournalEntry] {
        &self.entries
    }

    pub fn state(&self, repo_root_override: Option<&Path>) -> MutationJournalState {
        let active_count = self.entries.iter().filter(|e| !e.undone).count();
        let can_undo = active_count > 0;
        let can_redo = self.entries.iter().any(|e| e.undone);
        let effective_root = repo_root_override.or(self.repo_root.as_deref());
        let source_diffs = effective_root
            .map(|root| build_source_diffs(root, &self.entries))
            .unwrap_or_default();
        MutationJournalState {
            entries: self.entries.clone(),
            active_count,
            can_undo,
            can_redo,
            source_diffs,
        }
    }

    fn append_local_jsonl(&self, entry: &JournalEntry) {
        let Some(root) = self.repo_root.as_deref() else {
            return;
        };
        let git_path = root.join(".git");
        let journal_dir = if git_path.is_dir() {
            git_path.join("waylode")
        } else {
            return;
        };
        if std::fs::create_dir_all(&journal_dir).is_err() {
            return;
        }
        let log_path = journal_dir.join("design-studio-journal.jsonl");
        if let Ok(mut file) = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(log_path)
        {
            if let Ok(line) = serde_json::to_string(entry) {
                let _ = writeln!(file, "{line}");
            }
        }
    }
}

/// Process-wide store of worktree-scoped session journals.
static JOURNALS: OnceLock<Mutex<HashMap<String, SessionJournal>>> = OnceLock::new();

fn journals() -> &'static Mutex<HashMap<String, SessionJournal>> {
    JOURNALS.get_or_init(|| Mutex::new(HashMap::new()))
}

pub fn with_journal<R>(
    session_id: &str,
    repo_root: Option<PathBuf>,
    f: impl FnOnce(&mut SessionJournal) -> R,
) -> R {
    let mut map = journals().lock().unwrap_or_else(|e| e.into_inner());
    let journal = map
        .entry(session_id.to_owned())
        .or_insert_with(|| SessionJournal::new(repo_root.clone()));
    journal.set_repo_root(repo_root);
    f(journal)
}

pub fn remove_journal(session_id: &str) {
    let mut map = journals().lock().unwrap_or_else(|e| e.into_inner());
    map.remove(session_id);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn blocks_password_inputs_javascript_urls_and_event_handlers() {
        let pw_attrs = vec![("type".into(), "password".into())];
        assert!(validate_mutation(
            Some("input"),
            &pw_attrs,
            &DomMutation::SetText {
                selector: "#pw".into(),
                text: "123".into(),
            }
        )
        .is_err());

        assert!(validate_mutation(
            Some("a"),
            &[],
            &DomMutation::SetAttribute {
                selector: "a".into(),
                name: "href".into(),
                value: Some("javascript:alert(1)".into()),
            }
        )
        .is_err());

        assert!(validate_mutation(
            Some("button"),
            &[],
            &DomMutation::SetAttribute {
                selector: "button".into(),
                name: "onclick".into(),
                value: Some("alert(1)".into()),
            }
        )
        .is_err());

        assert!(validate_mutation(
            Some("div"),
            &[],
            &DomMutation::SetInlineStyle {
                selector: "div".into(),
                property: "background".into(),
                value: "url(javascript:alert(1))".into(),
            }
        )
        .is_err());

        assert!(validate_mutation(
            Some("button"),
            &[],
            &DomMutation::SetInlineStyle {
                selector: "button".into(),
                property: "background-color".into(),
                value: "#2563eb".into(),
            }
        )
        .is_ok());
    }

    #[test]
    fn journal_supports_undo_redo_and_truncates_redo_on_new_edit() {
        let mut j = SessionJournal::new(None);
        j.record(
            "s1",
            MutationActor::User,
            DomMutation::SetText {
                selector: "h1".into(),
                text: "One".into(),
            },
            Some("Zero".into()),
            Some("One".into()),
            None,
            None,
        );
        j.record(
            "s1",
            MutationActor::User,
            DomMutation::SetText {
                selector: "h1".into(),
                text: "Two".into(),
            },
            Some("One".into()),
            Some("Two".into()),
            None,
            None,
        );
        assert_eq!(j.state(None).active_count, 2);
        assert!(j.state(None).can_undo);
        assert!(!j.state(None).can_redo);

        let undone = j.mark_undo().unwrap();
        assert_eq!(undone.after_value.as_deref(), Some("Two"));
        assert_eq!(j.state(None).active_count, 1);
        assert!(j.state(None).can_redo);

        let redone = j.mark_redo().unwrap();
        assert_eq!(redone.after_value.as_deref(), Some("Two"));
        assert_eq!(j.state(None).active_count, 2);

        let _ = j.mark_undo();
        j.record(
            "s1",
            MutationActor::Agent,
            DomMutation::SetText {
                selector: "h1".into(),
                text: "Three".into(),
            },
            Some("One".into()),
            Some("Three".into()),
            None,
            None,
        );
        let state = j.state(None);
        assert_eq!(state.active_count, 2);
        assert!(!state.can_redo);
    }
}
