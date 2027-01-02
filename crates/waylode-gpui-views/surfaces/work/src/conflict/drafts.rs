// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Choices made for conflicted files that are not saved yet, kept between views
//! and runs. Ported from `conflictSession.ts`, with the same key and shape.
//!
//! There is one of these for the whole app: two over the same settings would
//! write over each other.

use std::collections::{BTreeMap, HashMap};
use std::ops::Deref;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use waylode_gpui_views::kit::Prefs;

use super::model::{chunks, with_choices, Choice};
use super::proposal::{FileEdit, Workspace};
use crate::wire::{ConflictDocument, ConflictFileChoice, ConflictSnapshot, FileSegment};

const KEY: &str = "gitpulse.conflict-drafts.v1";
const MIB: usize = 1024 * 1024;
const MAX_STORED: usize = 2 * MIB;
const MAX_HISTORY: usize = MIB;
const MAX_MEMORY: usize = 32 * MIB;
const MAX_STATE: usize = 4 * MIB;
/// The most text one conflict can be replaced with.
pub const MAX_CUSTOM: usize = MIB;
const MAX_RECORDS: usize = 64;
const MAX_UNDO: usize = 50;
const MAX_RECOVERY: usize = 8;
const COALESCE_MS: u64 = 750;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Whole {
    Ours,
    Theirs,
    WorkingTree,
}

impl Whole {
    pub fn choice(self) -> ConflictFileChoice {
        match self {
            Self::Ours => ConflictFileChoice::Ours,
            Self::Theirs => ConflictFileChoice::Theirs,
            Self::WorkingTree => ConflictFileChoice::WorkingTree,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct State {
    pub choices: Vec<Choice>,
    /// The custom text of a conflict, kept while another choice is used.
    pub custom: BTreeMap<usize, String>,
    pub whole: Option<Whole>,
}

impl State {
    pub fn of(snapshot: &ConflictSnapshot) -> Self {
        let document = snapshot.document.as_ref();
        let choices = document
            .into_iter()
            .flat_map(chunks)
            .map(|c| c.resolution.clone());
        Self {
            choices: choices.collect(),
            custom: BTreeMap::new(),
            whole: None,
        }
    }

    pub fn is_resolution(&self) -> bool {
        let chosen = self
            .choices
            .iter()
            .any(|choice| *choice != Choice::Unresolved);
        self.whole.is_some() || chosen || !self.custom.is_empty()
    }

    fn is_sound(&self) -> bool {
        let short = |text: &String| text.len() <= MAX_CUSTOM;
        let choice = |choice: &Choice| !matches!(choice, Choice::Custom(text) if !short(text));
        self.choices.len() <= 2000
            && self.choices.iter().all(choice)
            && self
                .custom
                .iter()
                .all(|(at, text)| *at < self.choices.len() && short(text))
    }

    fn size(&self) -> usize {
        let choice = |choice: &Choice| match choice {
            Choice::Custom(text) => text.len(),
            _ => 32,
        };
        self.choices.iter().map(choice).sum::<usize>()
            + self
                .custom
                .values()
                .map(|text| text.len() + 32)
                .sum::<usize>()
    }
}

/// A value that never changes, with what it weighs in memory and as text.
#[derive(Debug)]
pub struct Kept<T> {
    value: T,
    size: usize,
    /// Only for states: the history is limited by its text.
    written: usize,
}

impl<T> Deref for Kept<T> {
    type Target = T;
    fn deref(&self) -> &T {
        &self.value
    }
}

impl<T: PartialEq> PartialEq for Kept<T> {
    fn eq(&self, other: &Self) -> bool {
        self.value == other.value
    }
}

type KeptState = Arc<Kept<State>>;
type KeptSnapshot = Arc<Kept<ConflictSnapshot>>;

fn keep_state(value: State) -> KeptState {
    let written = serde_json::to_string(&value).map_or(0, |text| text.len());
    Arc::new(Kept {
        size: value.size(),
        written,
        value,
    })
}

fn keep_snapshot(value: ConflictSnapshot) -> KeptSnapshot {
    Arc::new(Kept {
        size: snapshot_size(&value),
        written: 0,
        value,
    })
}

fn snapshot_size(snapshot: &ConflictSnapshot) -> usize {
    let text = |text: &Option<String>| text.as_ref().map_or(0, String::len);
    let segment = |segment: &FileSegment| match segment {
        FileSegment::Normal(text) => text.len() + 32,
        FileSegment::Conflict(chunk) => {
            chunk.ours_content.len()
                + chunk.theirs_content.len()
                + text(&chunk.base_content)
                + text(&chunk.stage_base)
                + chunk.ours_label.len()
                + chunk.theirs_label.len()
                + chunk.ours_crlf.len()
                + chunk.theirs_crlf.len()
                + 256
        }
    };
    let document = snapshot.document.as_ref().map_or(0, |document| {
        document.segments.iter().map(segment).sum::<usize>()
            + document
                .normal_crlf_flags
                .iter()
                .map(|flags| flags.len() + 16)
                .sum::<usize>()
    });
    let stages = snapshot.stages.iter().map(|stage| text(&stage.text) + 128);
    document + stages.sum::<usize>() + snapshot.file_path.len() + text(&snapshot.reason)
}

/// Choices for a source that is no longer the current one.
#[derive(Clone, Debug, PartialEq)]
pub struct Recovered {
    pub snapshot: KeptSnapshot,
    pub state: KeptState,
}

impl Recovered {
    pub fn document(&self) -> Option<ConflictDocument> {
        Some(with_choices(
            self.snapshot.document.as_ref()?,
            &self.state.choices,
        ))
    }

    /// Everything of it, to read or copy.
    pub fn text(&self) -> String {
        let all = serde_json::json!({ "snapshot": self.snapshot.value, "state": self.state.value });
        serde_json::to_string_pretty(&all).unwrap_or_default()
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Draft {
    pub repo: String,
    pub snapshot: KeptSnapshot,
    pub state: KeptState,
    pub undo: Vec<KeptState>,
    pub redo: Vec<KeptState>,
    /// Older sources with their choices. They are never applied by themselves.
    pub recovery: Vec<Recovered>,
    /// The file as it was written, when staging it failed after that.
    pub pending: Option<KeptSnapshot>,
    group: Option<String>,
    edited_at: u64,
}

impl Draft {
    pub fn current(&self) -> Recovered {
        Recovered {
            snapshot: self.snapshot.clone(),
            state: self.state.clone(),
        }
    }

    /// The revision a save must name.
    pub fn revision(&self) -> &str {
        &self.pending.as_ref().unwrap_or(&self.snapshot).revision
    }

    fn is_dirty(&self) -> bool {
        self.state.is_resolution() || !self.recovery.is_empty() || self.pending.is_some()
    }

    fn size(&self) -> usize {
        let states = self.undo.iter().chain(&self.redo).map(|state| state.size);
        let old = self
            .recovery
            .iter()
            .map(|old| old.snapshot.size + old.state.size);
        self.snapshot.size
            + self.state.size
            + self.pending.as_ref().map_or(0, |pending| pending.size)
            + states.sum::<usize>()
            + old.sum::<usize>()
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Summary {
    pub file: String,
    pub total: usize,
    pub resolved: usize,
    pub whole: Option<Whole>,
    pub pending: bool,
    pub recovery: usize,
}

#[derive(Serialize, Deserialize)]
struct StoredVersion {
    snapshot: ConflictSnapshot,
    state: State,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct StoredDraft {
    snapshot: ConflictSnapshot,
    state: State,
    repo: String,
    undo: Vec<State>,
    redo: Vec<State>,
    recovery: Vec<StoredVersion>,
    pending: Option<ConflictSnapshot>,
    group: Option<String>,
    edited_at: u64,
}

#[derive(Serialize, Deserialize)]
struct Stored {
    version: u32,
    drafts: Vec<StoredDraft>,
}

fn is_sound_document(document: &ConflictDocument) -> bool {
    (1..=256).contains(&document.marker_size)
        && document.total_conflicts <= 2000
        && chunks(document)
            .enumerate()
            .all(|(at, chunk)| chunk.chunk_index == at)
        && chunks(document).count() == document.total_conflicts
}

fn is_sound(snapshot: &ConflictSnapshot, state: &State) -> bool {
    let document = snapshot.document.as_ref();
    let total = document.map_or(0, |document| document.total_conflicts);
    document.is_none_or(|d| is_sound_document(d) && d.file_path == snapshot.file_path)
        && snapshot.stages.len() <= 3
        && state.is_sound()
        && state.choices.len() == total
}

impl StoredDraft {
    fn write(draft: &Draft) -> Self {
        let states = |all: &[KeptState]| all.iter().map(|s| s.value.clone()).collect();
        let old = draft.recovery.iter().map(|old| StoredVersion {
            snapshot: old.snapshot.value.clone(),
            state: old.state.value.clone(),
        });
        Self {
            snapshot: draft.snapshot.value.clone(),
            state: draft.state.value.clone(),
            repo: draft.repo.clone(),
            undo: states(&draft.undo),
            redo: states(&draft.redo),
            recovery: old.collect(),
            pending: draft.pending.as_ref().map(|pending| pending.value.clone()),
            group: draft.group.clone(),
            edited_at: draft.edited_at,
        }
    }

    fn read(self) -> Option<Draft> {
        let count = self.state.choices.len();
        let states = |all: &[State]| {
            all.len() <= MAX_UNDO && all.iter().all(|s| s.is_sound() && s.choices.len() == count)
        };
        let file = &self.snapshot.file_path;
        let sound = is_sound(&self.snapshot, &self.state)
            && !file.is_empty()
            && !self.repo.is_empty()
            && states(&self.undo)
            && states(&self.redo)
            && self.recovery.len() <= MAX_RECOVERY
            && self
                .recovery
                .iter()
                .all(|old| is_sound(&old.snapshot, &old.state))
            && self
                .pending
                .as_ref()
                .is_none_or(|pending| pending.file_path == *file);
        sound.then(|| Draft {
            snapshot: keep_snapshot(self.snapshot),
            state: keep_state(self.state),
            repo: self.repo,
            undo: self.undo.into_iter().map(keep_state).collect(),
            redo: self.redo.into_iter().map(keep_state).collect(),
            recovery: self
                .recovery
                .into_iter()
                .map(|old| Recovered {
                    snapshot: keep_snapshot(old.snapshot),
                    state: keep_state(old.state),
                })
                .collect(),
            pending: self.pending.map(keep_snapshot),
            group: self.group,
            edited_at: self.edited_at,
        })
    }
}

type Key = (String, String);

#[derive(Default)]
struct Records {
    drafts: HashMap<Key, Draft>,
    proposals: HashMap<String, Workspace>,
    /// The edited files of each proposal, also while a view has it open.
    proposal_edits: HashMap<String, Vec<String>>,
    warning: Option<String>,
    /// What was stored could not be understood, so it is not written over.
    hands_off: bool,
}

pub struct Drafts {
    prefs: Arc<dyn Prefs>,
    records: Mutex<Records>,
    /// Held while storing, so that an older state never overwrites a newer one.
    disk: Mutex<()>,
    /// Held while a resolution is being written.
    saving: Mutex<()>,
}

fn now_ms() -> u64 {
    let since = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default();
    since.as_millis() as u64
}

const UNAVAILABLE: &str = "Recovery storage is unavailable. Drafts remain in memory; copy them before closing this window.";

impl Drafts {
    pub fn open(prefs: Arc<dyn Prefs>) -> Arc<Self> {
        let mut records = Records::default();
        if let Some(value) = prefs.read(KEY) {
            match read_stored(value) {
                Some(drafts) => records.drafts = drafts,
                None => {
                    records.hands_off = true;
                    records.warning = Some("Stored conflict recovery couldn't be read. It was left untouched; new drafts are kept in memory.".into());
                }
            }
        }
        Arc::new(Self {
            prefs,
            records: Mutex::new(records),
            disk: Mutex::new(()),
            saving: Mutex::new(()),
        })
    }

    fn lock(&self) -> MutexGuard<'_, Records> {
        self.records.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub fn warning(&self) -> Option<String> {
        self.lock().warning.clone()
    }

    /// One save at a time in the whole app. A view that opens while an older one
    /// is still saving waits for it before it reads the file.
    pub fn while_saving<T>(&self, work: impl FnOnce() -> T) -> T {
        let _saving = self.saving.lock().unwrap_or_else(PoisonError::into_inner);
        work()
    }

    /// Writes the drafts to the settings. It touches the disk, so a view calls
    /// it in the background.
    pub fn flush(&self) {
        let _disk = self.disk.lock().unwrap_or_else(PoisonError::into_inner);
        let drafts = {
            let records = self.lock();
            if records.hands_off {
                return;
            }
            let dirty = records.drafts.values().filter(|draft| draft.is_dirty());
            dirty.cloned().collect::<Vec<_>>()
        };
        let drafts = drafts.iter().map(StoredDraft::write).collect();
        let value = serde_json::to_value(Stored { version: 1, drafts });
        let warning = match value {
            Ok(value) if value.to_string().len() > MAX_STORED => Some("Recovery storage limit reached. Drafts remain in memory; copy them before closing this window."),
            Ok(value) => self.prefs.write(KEY, Some(value)).is_err().then_some(UNAVAILABLE),
            Err(_) => Some(UNAVAILABLE),
        };
        self.lock().warning = warning.map(str::to_string);
    }

    pub fn get(&self, repo: &str, file: &str) -> Option<Draft> {
        self.lock().drafts.get(&key(repo, file)).cloned()
    }

    pub fn summaries(&self, repo: &str) -> Vec<Summary> {
        let records = self.lock();
        let mine = records.drafts.values().filter(|draft| draft.repo == repo);
        let summary = |draft: &Draft| Summary {
            file: draft.snapshot.file_path.clone(),
            total: draft.state.choices.len(),
            resolved: draft.state.choices.len() - super::model::unresolved(&draft.state.choices),
            whole: draft.state.whole,
            pending: draft.pending.is_some(),
            recovery: draft.recovery.len(),
        };
        let mut all: Vec<_> = mine.map(summary).collect();
        all.sort_by(|a, b| a.file.cmp(&b.file));
        all
    }

    /// The files with work that closing the app would lose, or would leave only
    /// in the recovery: for the question the app asks before it closes.
    pub fn unsaved(&self, repo: &str) -> Vec<String> {
        let records = self.lock();
        let dirty = records
            .drafts
            .values()
            .filter(|d| d.repo == repo && d.is_dirty());
        let mut files: Vec<_> = dirty
            .map(|draft| draft.snapshot.file_path.clone())
            .collect();
        files.extend(
            records
                .proposal_edits
                .get(repo)
                .into_iter()
                .flatten()
                .cloned(),
        );
        files.sort();
        files.dedup();
        files
    }

    /// The draft of this source. With another source the old choices go to the
    /// recovery and the new one starts empty.
    pub fn show(&self, repo: &str, snapshot: ConflictSnapshot) -> Result<Draft, String> {
        let mut records = self.lock();
        let key = key(repo, &snapshot.file_path);
        let mut recovery = Vec::new();
        if let Some(old) = records.drafts.get(&key) {
            let pending = old.pending.as_ref().map(|pending| &pending.revision);
            if old.snapshot.revision == snapshot.revision || pending == Some(&snapshot.revision) {
                return Ok(old.clone());
            }
            recovery.clone_from(&old.recovery);
            if old.state.is_resolution() {
                if recovery.len() >= MAX_RECOVERY {
                    return Err("This file has 8 retained source versions. Copy or discard the older recovery before loading another version.".into());
                }
                recovery.push(old.current());
            }
        } else if records.drafts.len() >= MAX_RECORDS {
            records.drafts.retain(|_, draft| draft.is_dirty());
            if records.drafts.len() >= MAX_RECORDS {
                return Err("64 conflict files have retained drafts. Save or discard a retained draft before opening another file.".into());
            }
        }
        let draft = Draft {
            repo: repo.into(),
            state: keep_state(State::of(&snapshot)),
            snapshot: keep_snapshot(snapshot),
            undo: Vec::new(),
            redo: Vec::new(),
            recovery,
            pending: None,
            group: None,
            edited_at: 0,
        };
        records.store(key, draft)
    }

    /// Edits with the same `group` shortly after each other undo as one.
    pub fn edit(
        &self,
        repo: &str,
        file: &str,
        state: State,
        group: Option<&str>,
    ) -> Result<Draft, String> {
        let mut records = self.lock();
        let key = key(repo, file);
        let draft = records
            .drafts
            .get(&key)
            .ok_or("Load this conflict before editing")?;
        if !state.is_sound()
            || state.choices.len() != draft.state.choices.len()
            || state.size() > MAX_STATE
        {
            return Err(
                "Replacement state exceeds the conflict editor limit or does not match this source"
                    .into(),
            );
        }
        if draft.state.value == state {
            return Ok(draft.clone());
        }
        let now = now_ms();
        let mut next = draft.clone();
        let goes_on = group.is_some() && draft.group.as_deref() == group;
        if !goes_on || now.saturating_sub(draft.edited_at) >= COALESCE_MS {
            next.undo.push(draft.state.clone());
        }
        trim(&mut next.undo);
        next.state = keep_state(state);
        next.redo.clear();
        next.group = group.map(str::to_string);
        next.edited_at = now;
        next.pending = None;
        records.store(key, next)
    }

    pub fn undo(&self, repo: &str, file: &str) -> Option<Draft> {
        self.travel(repo, file, |draft| (&mut draft.undo, &mut draft.redo))
    }

    pub fn redo(&self, repo: &str, file: &str) -> Option<Draft> {
        self.travel(repo, file, |draft| (&mut draft.redo, &mut draft.undo))
    }

    fn travel(
        &self,
        repo: &str,
        file: &str,
        stacks: impl FnOnce(&mut Draft) -> (&mut Vec<KeptState>, &mut Vec<KeptState>),
    ) -> Option<Draft> {
        let mut records = self.lock();
        let draft = records.drafts.get_mut(&key(repo, file))?;
        let now = draft.state.clone();
        let (from, to) = stacks(draft);
        if let Some(next) = from.pop() {
            to.push(now);
            draft.state = next;
            draft.group = None;
            draft.pending = None;
        }
        Some(draft.clone())
    }

    /// The file was written and not staged: a later save only stages it. Newer
    /// choices do not get the receipt of an older save.
    pub fn pending(&self, saved: &Saved, snapshot: ConflictSnapshot) -> Result<(), String> {
        let mut records = self.lock();
        let Some(draft) = records.saved(saved) else {
            return Ok(());
        };
        if snapshot.file_path != saved.file {
            return Err("Staging receipt belongs to a different file".into());
        }
        let next = Draft {
            pending: Some(keep_snapshot(snapshot)),
            ..draft.clone()
        };
        records
            .store(key(&saved.repo, &saved.file), next)
            .map(|_| ())
    }

    /// The file was staged. What was chosen since then stays.
    pub fn complete(&self, saved: &Saved) {
        let mut records = self.lock();
        if records.saved(saved).is_none() {
            return;
        }
        let key = key(&saved.repo, &saved.file);
        match records.drafts.get_mut(&key) {
            Some(draft) if !draft.recovery.is_empty() => {
                draft.state = keep_state(State::of(&draft.snapshot));
                draft.pending = None;
                draft.undo.clear();
                draft.redo.clear();
            }
            _ => {
                records.drafts.remove(&key);
            }
        }
    }

    pub fn discard(&self, repo: &str, file: &str) {
        self.lock().drafts.remove(&key(repo, file));
    }

    pub fn discard_recovery(&self, repo: &str, file: &str) {
        if let Some(draft) = self.lock().drafts.get_mut(&key(repo, file)) {
            draft.recovery.clear();
        }
    }

    /// Holds a proposal with edits while its view is closed. Without edits, or
    /// with `None`, there is nothing to hold.
    pub fn keep_proposal(&self, repo: &str, space: Option<Workspace>) {
        let space = space.filter(|space| !space.edited().is_empty());
        self.proposal_edited(repo, space.as_ref().map_or(Vec::new(), Workspace::edited));
        let mut records = self.lock();
        match space {
            Some(space) => records.proposals.insert(repo.into(), space),
            None => records.proposals.remove(repo),
        };
    }

    /// An open view says which files have edits.
    pub fn proposal_edited(&self, repo: &str, files: Vec<String>) {
        self.lock().proposal_edits.insert(repo.into(), files);
    }

    pub fn kept_proposal(&self, repo: &str) -> Option<Workspace> {
        self.lock().proposals.get(repo).cloned()
    }

    /// These edits have landed. Ones made since are not in it and stay.
    pub fn proposal_landed(&self, repo: &str, edits: &HashMap<String, FileEdit>) {
        let mut records = self.lock();
        if records
            .proposals
            .get(repo)
            .is_some_and(|space| space.edits == *edits)
        {
            records.proposals.remove(repo);
            records.proposal_edits.remove(repo);
        }
    }
}

/// What a save was asked to write.
#[derive(Clone, Debug)]
pub struct Saved {
    pub repo: String,
    pub file: String,
    pub revision: String,
    pub state: KeptState,
}

impl Records {
    fn store(&mut self, key: Key, draft: Draft) -> Result<Draft, String> {
        let others = self.drafts.iter().filter(|(other, _)| **other != key);
        if others.map(|(_, other)| other.size()).sum::<usize>() + draft.size() > MAX_MEMORY {
            return Err("Conflict recovery memory limit reached. Copy and discard older drafts before adding more content.".into());
        }
        self.drafts.insert(key, draft.clone());
        Ok(draft)
    }

    fn saved(&self, saved: &Saved) -> Option<&Draft> {
        let draft = self.drafts.get(&key(&saved.repo, &saved.file))?;
        let pending = draft.pending.as_ref().map(|pending| &pending.revision);
        let same = draft.snapshot.revision == saved.revision || pending == Some(&saved.revision);
        (same && draft.state == saved.state).then_some(draft)
    }
}

fn key(repo: &str, file: &str) -> Key {
    (repo.into(), file.into())
}

/// Drops the oldest until the rest fits, counted as the JSON array it becomes.
fn trim(undo: &mut Vec<KeptState>) {
    let mut total: usize = undo.iter().map(|state| state.written + 1).sum::<usize>() + 1;
    let mut drop = 0;
    while drop < undo.len() && (undo.len() - drop > MAX_UNDO || total > MAX_HISTORY) {
        total -= undo[drop].written + 1;
        drop += 1;
    }
    undo.drain(..drop);
}

fn read_stored(value: serde_json::Value) -> Option<HashMap<Key, Draft>> {
    let stored: Stored = serde_json::from_value(value).ok()?;
    if stored.version != 1 || stored.drafts.len() > MAX_RECORDS {
        return None;
    }
    let count = stored.drafts.len();
    let mut out = HashMap::new();
    for draft in stored.drafts {
        let draft = draft.read()?;
        out.insert(key(&draft.repo, &draft.snapshot.file_path), draft);
    }
    (out.len() == count).then_some(out)
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicBool, Ordering};

    use serde_json::{json, Value};
    use waylode_gpui_views::kit::MemoryPrefs;

    use super::super::model::tests::document;
    use super::super::proposal::tests::{file as proposed, snapshot as proposal};
    use super::*;
    use crate::wire::ConflictStage;

    pub fn snapshot(revision: &str, file: &str) -> ConflictSnapshot {
        ConflictSnapshot {
            file_path: file.into(),
            revision: revision.into(),
            operation: "merge-a".into(),
            document: Some(document(file, &[("ours", "theirs")])),
            worktree_mode: "100644".into(),
            ..Default::default()
        }
    }

    fn custom(text: &str) -> State {
        State {
            choices: vec![Choice::Custom(text.into())],
            custom: [(0, text.to_string())].into(),
            whole: None,
        }
    }

    fn drafts() -> Arc<Drafts> {
        Drafts::open(MemoryPrefs::shared())
    }

    fn with_draft(prefs: &Arc<dyn Prefs>, text: &str) -> Arc<Drafts> {
        let drafts = Drafts::open(prefs.clone());
        drafts.show("/r", snapshot("a", "file")).unwrap();
        drafts.edit("/r", "file", custom(text), None).unwrap();
        drafts
    }

    fn choices(drafts: &Drafts) -> Vec<Choice> {
        drafts.get("/r", "file").unwrap().state.choices.clone()
    }

    #[test]
    fn even_an_empty_custom_text_survives_a_restart() {
        let prefs = MemoryPrefs::shared();
        with_draft(&prefs, "").flush();
        let again = Drafts::open(prefs);
        assert_eq!(again.warning(), None);
        let draft = again.show("/r", snapshot("a", "file")).unwrap();
        assert_eq!(draft.state.choices, [Choice::Custom(String::new())]);
        assert_eq!(again.unsaved("/r"), ["file"]);
    }

    #[test]
    fn choices_for_an_older_source_are_kept_apart() {
        let drafts = with_draft(&MemoryPrefs::shared(), "draft");
        let next = drafts.show("/r", snapshot("new", "file")).unwrap();
        assert_eq!(next.state.choices, [Choice::Unresolved]);
        assert_eq!(
            next.recovery[0].state.choices,
            [Choice::Custom("draft".into())]
        );
        let document = next.recovery[0].document().unwrap();
        assert_eq!(
            chunks(&document).next().unwrap().resolution,
            Choice::Custom("draft".into())
        );
        drafts.edit("/r", "file", custom("current"), None).unwrap();
        assert_eq!(
            drafts.summaries("/r"),
            [Summary {
                file: "file".into(),
                total: 1,
                resolved: 1,
                whole: None,
                pending: false,
                recovery: 1,
            }]
        );
        drafts.discard_recovery("/r", "file");
        assert!(drafts.get("/r", "file").unwrap().recovery.is_empty());
        assert_eq!(choices(&drafts), [Choice::Custom("current".into())]);
    }

    #[test]
    fn strange_names_do_not_mix() {
        let drafts = drafts();
        for (repo, file) in [("/a", "b:c"), ("/a:b", "c"), ("/a", "x\ny")] {
            drafts.show(repo, snapshot("a", file)).unwrap();
            drafts
                .edit(repo, file, custom(&format!("{repo}{file}")), None)
                .unwrap();
        }
        let got = drafts.get("/a", "b:c").unwrap();
        assert_eq!(got.state.choices, [Choice::Custom("/ab:c".into())]);
        assert_eq!(drafts.summaries("/a").len(), 2);
        drafts.discard("/a", "b:c");
        assert!(drafts.get("/a", "b:c").is_none() && drafts.get("/a:b", "c").is_some());
    }

    #[test]
    fn typing_undoes_as_one() {
        let drafts = drafts();
        drafts.show("/r", snapshot("a", "file")).unwrap();
        for n in 0..200 {
            drafts
                .edit("/r", "file", custom(&format!("edit {n}")), Some("typing:0"))
                .unwrap();
        }
        assert_eq!(drafts.get("/r", "file").unwrap().undo.len(), 1);
        assert_eq!(
            drafts.undo("/r", "file").unwrap().state.choices,
            [Choice::Unresolved]
        );
        assert_eq!(
            drafts.redo("/r", "file").unwrap().state.choices,
            [Choice::Custom("edit 199".into())]
        );
        drafts.undo("/r", "file");
        drafts.edit("/r", "file", custom("branch"), None).unwrap();
        assert!(drafts.get("/r", "file").unwrap().redo.is_empty());
        // The same state again is no edit.
        let before = drafts.get("/r", "file");
        drafts.edit("/r", "file", custom("branch"), None).unwrap();
        assert_eq!(drafts.get("/r", "file"), before);
    }

    #[test]
    fn history_and_files_are_limited_and_work_is_not_dropped() {
        let drafts = drafts();
        drafts.show("/r", snapshot("a", "file")).unwrap();
        for n in 0..100 {
            drafts
                .edit("/r", "file", custom(&n.to_string()), None)
                .unwrap();
        }
        assert_eq!(drafts.get("/r", "file").unwrap().undo.len(), 50);
        for n in 1..64 {
            let name = format!("f{n}");
            drafts.show("/r", snapshot("a", &name)).unwrap();
            drafts.edit("/r", &name, custom("x"), None).unwrap();
        }
        let error = drafts.show("/r", snapshot("a", "over")).unwrap_err();
        assert!(error.contains("64 conflict files"));
        assert_eq!(choices(&drafts), [Choice::Custom("99".into())]);
    }

    #[test]
    fn history_keeps_what_fits_its_text_limit() {
        for width in [1, 90_000, 170_000, 400_000, 600_000] {
            let drafts = drafts();
            drafts.show("/r", snapshot("a", "file")).unwrap();
            let states: Vec<_> = (0..20)
                .map(|i| custom(&format!("{i}:{}", "x".repeat(width + i % 5 * 997))))
                .collect();
            let mut want = vec![State::of(&snapshot("a", "file"))];
            for state in &states {
                drafts.edit("/r", "file", state.clone(), None).unwrap();
            }
            for state in &states[..19] {
                want.push(state.clone());
                while serde_json::to_string(&want).unwrap().len() > MAX_HISTORY {
                    want.remove(0);
                }
            }
            let got = drafts.get("/r", "file").unwrap().undo;
            let got: Vec<_> = got.iter().map(|state| state.value.clone()).collect();
            assert!(
                got == want,
                "width {width}: {} and {}",
                got.len(),
                want.len()
            );
        }
    }

    /// Settings that can be made to fail.
    #[derive(Default)]
    struct Failing(AtomicBool);

    impl Prefs for Failing {
        fn read(&self, _: &str) -> Option<Value> {
            None
        }
        fn write(&self, _: &str, _: Option<Value>) -> Result<(), String> {
            if self.0.load(Ordering::Relaxed) {
                Err("full".into())
            } else {
                Ok(())
            }
        }
    }

    #[test]
    fn a_failed_write_is_said_and_the_draft_stays() {
        let failing = Arc::new(Failing::default());
        let prefs: Arc<dyn Prefs> = failing.clone();
        let drafts = with_draft(&prefs, "draft");
        failing.0.store(true, Ordering::Relaxed);
        drafts.flush();
        assert!(drafts.warning().unwrap().contains("unavailable"));
        assert_eq!(choices(&drafts), [Choice::Custom("draft".into())]);
        failing.0.store(false, Ordering::Relaxed);
        drafts.flush();
        assert_eq!(drafts.warning(), None);
    }

    #[test]
    fn stored_text_that_makes_no_sense_is_left_alone() {
        let prefs = MemoryPrefs::shared();
        with_draft(&prefs, "draft").flush();
        let good: Value = prefs.read(KEY).unwrap();
        let change = |path: &str, value: Value| {
            let mut bad = good.clone();
            *bad.pointer_mut(path).unwrap() = value;
            bad
        };
        let twice = {
            let mut bad = good.clone();
            let one = bad["drafts"][0].clone();
            bad["drafts"].as_array_mut().unwrap().push(one);
            bad
        };
        for bad in [
            json!("{broken"),
            json!({ "version": 2, "drafts": [] }),
            json!({ "version": 1, "drafts": [{}] }),
            change("/drafts/0/snapshot/document/marker_size", json!(0)),
            change("/drafts/0/state/choices", json!([])),
            change("/drafts/0/snapshot/document/file_path", json!("other")),
            twice,
        ] {
            prefs.write(KEY, Some(bad.clone())).unwrap();
            let drafts = with_draft(&prefs, "new");
            assert!(
                drafts.warning().unwrap().contains("couldn't be read"),
                "{bad}"
            );
            drafts.flush();
            assert_eq!(prefs.read(KEY), Some(bad));
        }
    }

    fn saved(drafts: &Drafts, revision: &str) -> Saved {
        Saved {
            repo: "/r".into(),
            file: "file".into(),
            revision: revision.into(),
            state: drafts.get("/r", "file").unwrap().state,
        }
    }

    #[test]
    fn a_file_that_was_written_but_not_staged_is_remembered() {
        let drafts = with_draft(&MemoryPrefs::shared(), "draft");
        let first = saved(&drafts, "a");
        drafts.pending(&first, snapshot("saved", "file")).unwrap();
        assert!(drafts
            .pending(&first, snapshot("a", "other"))
            .unwrap_err()
            .contains("different file"));
        let draft = drafts.show("/r", snapshot("saved", "file")).unwrap();
        assert_eq!(draft.revision(), "saved");
        drafts.complete(&saved(&drafts, "obsolete"));
        assert!(drafts.get("/r", "file").is_some());
        drafts.complete(&saved(&drafts, "saved"));
        assert!(drafts.get("/r", "file").is_none() && drafts.unsaved("/r").is_empty());
    }

    #[test]
    fn a_save_does_not_touch_newer_choices() {
        let drafts = with_draft(&MemoryPrefs::shared(), "draft");
        let old = saved(&drafts, "a");
        drafts.edit("/r", "file", custom("newer"), None).unwrap();
        drafts.pending(&old, snapshot("saved", "file")).unwrap();
        assert!(drafts.get("/r", "file").unwrap().pending.is_none());
        drafts.complete(&old);
        assert_eq!(choices(&drafts), [Choice::Custom("newer".into())]);
    }

    #[test]
    fn states_that_are_too_large_are_refused() {
        let prefs = MemoryPrefs::shared();
        let drafts = with_draft(&prefs, "draft");
        let big = custom(&"x".repeat(MAX_CUSTOM + 1));
        assert!(drafts
            .edit("/r", "file", big, None)
            .unwrap_err()
            .contains("limit"));
        assert_eq!(choices(&drafts), [Choice::Custom("draft".into())]);
        for n in 0..15 {
            let name = format!("f{n}");
            drafts.show("/r", snapshot("a", &name)).unwrap();
            drafts
                .edit("/r", &name, custom(&"x".repeat(MAX_CUSTOM)), None)
                .unwrap();
        }
        drafts.flush();
        assert!(drafts.warning().unwrap().contains("storage limit"));
        drafts.show("/r", snapshot("a", "over")).unwrap();
        let over = drafts.edit("/r", "over", custom(&"x".repeat(MAX_CUSTOM)), None);
        assert!(over.unwrap_err().contains("memory limit"));
        assert_eq!(
            drafts.get("/r", "over").unwrap().state.choices,
            [Choice::Unresolved]
        );
    }

    #[test]
    fn line_endings_and_stages_survive_a_restart() {
        let prefs = MemoryPrefs::shared();
        let mut source = snapshot("a", "file");
        let stage = ConflictStage {
            stage: 2,
            mode: "100644".into(),
            text: Some(String::new()),
            ..Default::default()
        };
        source.stages = vec![stage];
        let document = source.document.as_mut().unwrap();
        document
            .segments
            .insert(0, FileSegment::Normal("context".into()));
        document.normal_crlf_flags = vec![vec![true]];
        let drafts = Drafts::open(prefs.clone());
        drafts.show("/r", source.clone()).unwrap();
        drafts.edit("/r", "file", custom("x"), None).unwrap();
        drafts.flush();
        let again = Drafts::open(prefs).get("/r", "file").unwrap();
        assert_eq!(again.snapshot.value, source);
    }

    #[test]
    fn an_edited_proposal_is_held_per_repository() {
        let drafts = drafts();
        let plain = Workspace::open(proposal(vec![proposed("a"), proposed("b")]));
        let mut edited = plain.clone();
        edited
            .edits
            .get_mut("a")
            .unwrap()
            .change(|edit| edit.text = "x".into());
        drafts.keep_proposal("/one", Some(edited.clone()));
        edited.edits.get_mut("a").unwrap().undo();
        drafts.keep_proposal("/two", Some(edited));
        assert_eq!(drafts.unsaved("/one"), ["a"]);
        assert_eq!(
            drafts.unsaved("/two"),
            ["a"],
            "what can be redone is not nothing"
        );
        drafts.keep_proposal("/one", Some(plain));
        drafts.keep_proposal("/two", None);
        assert!(drafts.kept_proposal("/one").is_none() && drafts.kept_proposal("/two").is_none());
    }
}
