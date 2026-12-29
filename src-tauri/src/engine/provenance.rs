// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Git-native provenance notes under `refs/notes/gitpulse/*`, and the session a
//! commit is attributed to.
//!
//! Verification and session records live directly in git notes, surviving
//! machine re-installs and syncing with git remotes. When an agent commits
//! through Waylode with a verified session context, [`write_session_note`]
//! records a deterministic [`SessionEpisodeNote`] under
//! `refs/notes/gitpulse/sessions` (`attribution: recorded`). Commits without a
//! session note fall back to ledger inference in
//! [`crate::ledger::attribution`], which matches a transcript's `git commit`
//! command to the reflog entry that followed it. That answer is an inference
//! from time, says so (`attribution: inferred`, `window_ms`), and when it has
//! no session it says why (`session_basis`), so a commit with no session is
//! not read as one no agent touched.
//!
//! A note is keyed to the commit's sha, so **a verification does not survive a
//! rewrite**: a rebased, amended or cherry-picked commit is a new commit with no
//! note, and a squash is one new commit for several noted ones. Carrying a
//! verification across by patch id was declined (owner decision 10): it would
//! have asserted that content verified in one tree is verified in another.
//! [`landed`] can say a rewritten commit's work reached the base; it never
//! says that work was verified there.
//!
//! Every `git` this module runs goes through [`crate::engine::git_cli`] rather
//! than `Command::new`. That seam owns the spawn gate, the command timeout,
//! the stdout/stderr caps, the scrubbed environment and the GUI-launch program
//! lookup; a second, ungated spawn path here was a way for a workspace with
//! several repositories open to walk back into the "Too many open files" storm
//! that [`crate::limits`] and the gate exist to prevent.

use crate::engine::git_cli::{
    git, git_captured, git_captured_with_stdin, read_objects_batch, validate_repo, BatchObject,
};
use crate::engine::process::{BoundedRun, MAX_OUTPUT_BYTES};
use crate::ipc_error::CommandError;
// The one partial-clone probe lives with the quarantine; `git_writer` reaches it here.
pub(crate) use crate::engine::object_quarantine::is_partial_clone;
use crate::engine::object_quarantine::{MergeOutcome, ObjectQuarantine};
use crate::engine::{git_reader, ref_cache};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::Path;
use std::time::{Duration, Instant};

pub const VERIFICATION_NOTES_REF: &str = "refs/notes/gitpulse/verification";
pub const SESSION_NOTES_REF: &str = "refs/notes/gitpulse/sessions";
/// All Waylode provenance Git notes refs synced with remotes.
pub const PROVENANCE_NOTES_REFS: [&str; 2] = [SESSION_NOTES_REF, VERIFICATION_NOTES_REF];
/// [`SessionEpisodeNote::attribution`] of a session Waylode itself tied to the commit.
pub(crate) const ATTRIBUTION_RECORDED: &str = "recorded";
/// [`SessionEpisodeNote::attribution`] of a session only the commit message
/// names. Anyone can write a trailer, so this is a claim and stays marked as
/// one wherever the note is copied to.
pub(crate) const ATTRIBUTION_TRAILER: &str = "recorded_trailer";
/// Plain-Git commit trailer carrying the originating Waylode session identifier.
pub const PROVENANCE_SESSION_TRAILER: &str = "Waylode-Session";
/// Plain-Git commit trailer carrying the originating Waylode actor kind.
pub const PROVENANCE_ACTOR_TRAILER: &str = "Waylode-Actor";
/// Default maximum number of trailer-bearing commits scanned per hydration pass.
pub const DEFAULT_TRAILER_HYDRATION_LIMIT: usize = 500;
/// Hard upper bound on commits scanned per hydration pass so large clones stay bounded.
pub const MAX_TRAILER_HYDRATION_LIMIT: usize = 5_000;

/// Summary of a bounded trailer-to-note hydration pass over a repository.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct TrailerHydrationReport {
    /// Candidate commits inspected for `Waylode-Session` trailers.
    pub scanned: usize,
    /// Local `refs/notes/gitpulse/sessions` notes written with `attribution: "recorded_trailer"`.
    pub hydrated: usize,
    /// Candidate commits skipped because a session note already existed.
    pub skipped_existing: usize,
    /// True when more matching commits existed beyond the requested scan bound.
    pub truncated: bool,
}
/// Namespace prefix for monotonically advancing verified green branch pointers.
pub const GREEN_REF_PREFIX: &str = "refs/gitpulse/green/";
/// Namespace prefix for monotonically advancing DevMap-narrowed green branch pointers.
pub const NARROWED_GREEN_REF_PREFIX: &str = "refs/gitpulse/green-narrowed/";
/// Maximum byte length of a full Git ref name (matching `git-ai` `MaxReferenceNameLength`).
const MAX_REF_NAME_BYTES: usize = 1024;
/// DWIM decoy prefixes rejected when validating a green branch name.
const DWIM_DECOY_PREFIXES: &[&str] = &["refs/", "heads/refs/", "tags/refs/", "remotes/refs/"];

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct VerificationNote {
    pub verdict: String,
    pub verified_at: i64,
    pub checked_by: String,
    pub task_id: Option<String>,
    pub details: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tree_oid: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct SessionEpisodeNote {
    pub session_id: String,
    pub actor_kind: String,
    pub transcript_path: Option<String>,
    pub created_at: i64,
    pub summary: Option<String>,
    /// How the session was tied to the commit: `recorded` (Waylode recorded
    /// it), `recorded_trailer` (only the commit message says so) or
    /// `inferred` (a transcript command and the reflog entry that followed it,
    /// within `window_ms`). Absent on a note written before this field existed,
    /// which is a recorded one.
    #[serde(default)]
    pub attribution: Option<String>,
    /// The window an `inferred` link was made in, in milliseconds; `None` for
    /// a recorded one.
    #[serde(default)]
    pub window_ms: Option<u64>,
}

impl SessionEpisodeNote {
    /// True when nothing but a commit trailer ties this session to the commit.
    pub(crate) fn is_trailer_claim(&self) -> bool {
        self.attribution.as_deref() == Some(ATTRIBUTION_TRAILER)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ProvenanceFreshness {
    pub commit_sha: String,
    /// How many commits the base has that this one does not: `rev-list
    /// --count <commit>..<base>`, or `None` when it could not be measured.
    ///
    /// This measures how far the *base has moved past* the commit, nothing
    /// else. It is zero both for the base tip itself and for a commit that is
    /// *ahead of* the base (the range `A..B` is empty whenever `B` is an
    /// ancestor of `A`), so a zero does not say the commit is on the base:
    /// `on_base` and `ahead` say that.
    ///
    /// `None` is not zero. Zero means "the base has nothing this commit
    /// lacks", the strongest possible statement; a failed measurement means
    /// nothing at all, and the two must never render the same. This field was
    /// a bare `u32` defaulting to 0 on failure, so an unreachable base branch
    /// reported maximum freshness. A commit that merely is not an ancestor of
    /// the base is *measured* (how far the base moved since they forked) and
    /// reports a number, not `None`.
    pub distance: Option<u32>,
    /// How much a recorded pass still counts: it decays with `distance`.
    /// `None` whenever `verified` is false (no note, or a note recording a
    /// failure, a narrowed run or an unrecognised verdict: none of those is
    /// confident, however fresh) and when the distance could not be measured.
    /// Owner decision 5.
    pub confidence: Option<f32>,
    /// True only when the distance was measured *and* is zero. As `distance`,
    /// it does not mean the commit is on the base: a commit ahead of the base
    /// is also "fresh" here.
    pub is_fresh: bool,
    /// Empty when the distance was measured; otherwise why it was not.
    pub unmeasured_reason: String,
    /// Whether the note refs could be read at all.
    ///
    /// False means we do not know whether this commit is verified — which is a
    /// different thing from knowing that it is not. Without this field, "this
    /// repository has never recorded a verification" and "its notes could not
    /// be read" arrive as the same empty answer, and a badge would have to
    /// render an unexamined commit as an unverified one.
    pub notes_readable: bool,
    /// True only when a verification note is attached *and* it records a pass
    /// of the whole suite (`VerificationNote::passed_in_full`). A note that
    /// recorded a failure, a pass of the affected tests only, or a verdict
    /// this build does not recognise is `false` here, with the note itself
    /// still in `verification` to say what it found. It is also false for a
    /// commit nobody verified and for notes that could not be read
    /// (`notes_readable` tells those apart).
    ///
    /// This used to be true for any note, so a commit whose check failed was
    /// reported over MCP as `verified: true`.
    pub verified: bool,
    pub verification: Option<VerificationNote>,
    pub session: Option<SessionEpisodeNote>,
    /// Why `session` is what it is: `recorded_note`, `inferred_from_command`,
    /// or, when it is `None`, the reason (`no_ingested_session_command`,
    /// `ambiguous_sessions`, `command_outside_window`, ...; the full list is
    /// [`crate::ledger::attribution::basis`]). `None` session with
    /// `notes_readable: true` does not mean no agent was involved: even
    /// `no_ingested_session_command` says only that no *ingested* transcript
    /// shows a git command for it (a session under another Claude config
    /// directory is not ingested).
    /// Empty when the commit was not examined at all.
    #[serde(default)]
    pub session_basis: String,
    /// More than one session had a git command that could have made this
    /// commit, so `session` is `None` rather than a guess.
    #[serde(default)]
    pub session_ambiguous: bool,
    // Where the commit sits relative to the base, additive to `distance`.
    // Every one is `None` when it could not be established, with
    // `base_relation_reason` saying why; a `false` is only ever a measured
    // answer. A badge row (`freshness_batch`) does not spend processes on them
    // and says so there.
    /// True when the commit is reachable from the base: it landed there by
    /// fast-forward or merge. False means measured and not reachable (ahead
    /// of, or diverged from, the base); a squash or rebase landing is also
    /// false here because those create new commits (`gitpulse_landed` tells
    /// them apart). `None` when unmeasurable, including a shallow clone where
    /// "not reachable" could just be missing history.
    pub landed_on_base: Option<bool>,
    /// Reachability of the commit from the base, under the name the
    /// freshness fields are read against. Always equal to `landed_on_base`.
    pub on_base: Option<bool>,
    /// The commit the base resolved to.
    pub base_oid: Option<String>,
    /// The common ancestor of the commit and the base; the commit itself when
    /// it is on the base. `None` when the two share no history.
    pub merge_base: Option<String>,
    /// Commits reachable from this one and not from the base.
    pub ahead: Option<u32>,
    /// Commits reachable from the base and not from this one; equals
    /// `distance` when both were measured.
    pub behind: Option<u32>,
    /// Empty when the relation was measured; otherwise why it was not.
    pub base_relation_reason: String,
}

/// Where a commit sits relative to the base it was measured against: what
/// [`base_relation`] measures, to be laid onto a [`ProvenanceFreshness`] by
/// [`ProvenanceFreshness::with_relation`]. One `merge-base --is-ancestor` and
/// one `rev-list --left-right --count` produce it, plus a `merge-base` when
/// the commit is not an ancestor, to name the fork point.
#[derive(Debug, Clone, Default, PartialEq)]
struct BaseRelation {
    landed_on_base: Option<bool>,
    base_oid: Option<String>,
    merge_base: Option<String>,
    ahead: Option<u32>,
    behind: Option<u32>,
    base_relation_reason: String,
}

impl BaseRelation {
    /// The answer when nothing could be established, with the reason.
    fn unmeasured(reason: impl Into<String>) -> Self {
        Self {
            base_relation_reason: reason.into(),
            ..Self::default()
        }
    }
}

/// One `--ref=` argument, so the two note refs cannot drift into being spelled
/// differently at different call sites.
fn ref_arg(notes_ref: &str) -> String {
    format!("--ref={notes_ref}")
}

/// `git notes` takes the object as a positional argument, where git reads a leading `-` as
/// an option (`--file=<path>` would load a note from a file). `--end-of-options` is not
/// understood by every git a host may have, and no object name begins with a dash, so such a
/// name is refused before git runs.
fn refuse_option_like_object(commit_sha: &str) -> Result<(), CommandError> {
    if commit_sha.starts_with('-') {
        return Err(format!(
            "refusing object {commit_sha:?}: it begins with '-', so git would read it as an option"
        )
        .into());
    }
    Ok(())
}

/// Writes `payload` as `commit_sha`'s note on `notes_ref`, replacing any note
/// already there.
fn write_note(
    repo: &Path,
    notes_ref: &str,
    commit_sha: &str,
    payload: &str,
) -> Result<(), CommandError> {
    refuse_option_like_object(commit_sha)?;
    let ref_arg = ref_arg(notes_ref);
    git(
        repo,
        &["notes", &ref_arg, "add", "-f", "-m", payload, commit_sha],
    )
    .map(|_| ())
    .map_err(|e| e.wrap(|e| format!("git notes add failed: {e}")))
}

/// Reads and decodes `commit_sha`'s note on `notes_ref`.
///
/// Three outcomes, deliberately kept apart:
///
/// * `Ok(Some(note))` — a note is there and it decoded.
/// * `Ok(None)` — git looked, and this object carries no note.
/// * `Err(reason)` — we could not look, or looked and could not read what was
///   there: a spawn that failed, a stream cut off at the output cap, a note
///   that is not this app's JSON.
///
/// The third case used to be folded into the second. A commit whose note could
/// not be read is *unexamined*, not *unverified*, and answering `None` for it
/// puts a confident "no verification" badge on a commit that carries one.
fn read_note<T: StoredNote>(
    repo: &Path,
    notes_ref: &str,
    commit_sha: &str,
) -> Result<Option<T>, CommandError> {
    refuse_option_like_object(commit_sha)?;
    let ref_arg = ref_arg(notes_ref);
    let run = git_captured(repo, &["notes", &ref_arg, "show", commit_sha])?;
    if !run.success {
        let stderr = String::from_utf8_lossy(&run.stderr).trim().to_string();
        // The one non-zero exit that means absence rather than failure. Any
        // other one (a bad object, an unreadable ref, a broken repository) is
        // reported, so it cannot pass for "nothing was ever recorded here".
        if stderr.contains("no note found") {
            return Ok(None);
        }
        return Err(if stderr.is_empty() {
            format!("git notes show exited with status {}", run.status_code).into()
        } else {
            stderr.into()
        });
    }
    if let Some(reason) = &run.incomplete {
        // Named rather than assumed: "exceeded the cap" and "we could not read
        // it to the end" are different facts, and a note that is a prefix for
        // either reason is not the note.
        return Err(format!(
            "the note on {notes_ref} for {commit_sha} is incomplete (git notes show {}); \
             a prefix of it is not the note",
            reason.describe()
        )
        .into());
    }
    decode_note(notes_ref, commit_sha, &run.stdout)
}

/// A note that can share its commit with others of its kind: a fetch
/// ([`merge_fetched_notes`]) keeps one line for each.
trait StoredNote: DeserializeOwned {
    /// What decides between them, the greater one winning: when it was written,
    /// then whether it is the one to believe at the same moment.
    fn precedence(&self) -> (i64, u8);

    /// Whether this note, written on this computer, counts whatever a remote's
    /// note on the same commit says.
    fn is_final_here(&self) -> bool;

    /// Whether this note, written on this computer, is ignored while its date
    /// is in the future. A remote's note always is.
    fn needs_a_past_date(&self) -> bool;
}

impl StoredNote for VerificationNote {
    /// At the same moment, what is not a full pass wins.
    fn precedence(&self) -> (i64, u8) {
        (self.verified_at, u8::from(!self.passed_in_full()))
    }

    /// A failure here stays one until a run here says otherwise. So does a
    /// verdict this build does not know, which could be one.
    fn is_final_here(&self) -> bool {
        let verdict = self.verdict_word();
        !PASS_VERDICTS.contains(&verdict) && !NARROWED_VERDICTS.contains(&verdict)
    }

    /// A failure recorded while the clock was wrong is still a failure.
    fn needs_a_past_date(&self) -> bool {
        self.passed_in_full()
    }
}

impl StoredNote for SessionEpisodeNote {
    /// At the same moment, a recorded session wins over a claimed one, and then
    /// the note that still names its transcript over the copy that was shared.
    fn precedence(&self) -> (i64, u8) {
        let recorded = u8::from(!self.is_trailer_claim());
        let located = u8::from(self.transcript_path.is_some());
        (self.created_at, 2 * recorded + located)
    }

    /// Waylode saw the session it recorded; a trailer is only a claim.
    fn is_final_here(&self) -> bool {
        !self.is_trailer_claim()
    }

    /// The date of a trailer's note is the commit's.
    fn needs_a_past_date(&self) -> bool {
        false
    }
}

/// How far ahead of this computer's clock a note may be dated and still count:
/// the clocks of two computers differ a little.
const CLOCK_TOLERANCE_SECS: i64 = 300;

fn unix_now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .ok()
        .and_then(|since| i64::try_from(since.as_secs()).ok())
        .unwrap_or_default()
}

/// The one of `notes` that counts at `now`, each with whether a remote sent it.
/// The newest does, except that a note dated in the future is ignored and that
/// a remote's never replaces one that is final here.
fn note_that_counts<T: StoredNote>(notes: Vec<(T, bool)>, now: i64) -> Option<T> {
    let latest = now.saturating_add(CLOCK_TOLERANCE_SECS);
    let mut own: Option<T> = None;
    let mut fetched: Option<T> = None;
    for (note, from_remote) in notes {
        if note.precedence().0 > latest && (from_remote || note.needs_a_past_date()) {
            continue;
        }
        let kept = if from_remote { &mut fetched } else { &mut own };
        if kept
            .as_ref()
            .is_none_or(|kept| note.precedence() > kept.precedence())
        {
            *kept = Some(note);
        }
    }
    let Some(own) = own else {
        return fetched;
    };
    match fetched {
        Some(theirs) if !own.is_final_here() && theirs.precedence() > own.precedence() => {
            Some(theirs)
        }
        _ => Some(own),
    }
}

/// A note's bytes as this app's JSON. One owner for `notes show` and for a
/// blob read in a batch, so the two can never disagree about a note.
///
/// Where a commit has several notes, one on each line, [`note_that_counts`]
/// picks one; the order of the lines says nothing. A line written here that
/// does not decode is an error, as it could be the one that counts. One a
/// remote sent is passed over, so it cannot hide what was recorded here.
///
/// The error says where decoding stopped and never quotes the note: it is shown
/// to agents as Waylode's own words.
fn decode_note<T: StoredNote>(
    notes_ref: &str,
    commit_sha: &str,
    bytes: &[u8],
) -> Result<Option<T>, CommandError> {
    let text = String::from_utf8_lossy(bytes);
    let undecoded = |error: serde_json::Error| {
        CommandError::from(format!(
            "the note on {notes_ref} for {commit_sha} did not decode ({:?} error at line {}, column {})",
            error.classify(),
            error.line(),
            error.column()
        ))
    };
    let decoded = |text: &str| -> Result<Option<(T, bool)>, CommandError> {
        let fetched = NoteLine::read(text).fetched;
        match serde_json::from_str::<T>(text) {
            Ok(note) => Ok(Some((note, fetched))),
            Err(_) if fetched => Ok(None),
            Err(error) => Err(undecoded(error)),
        }
    };
    let whole = text.trim();
    let mut notes = Vec::new();
    match decoded(whole) {
        Ok(note) => notes.extend(note),
        Err(error) => {
            let lines: Vec<&str> = text
                .lines()
                .map(str::trim)
                .filter(|line| !line.is_empty())
                .collect();
            if lines.len() < 2 {
                return Err(error);
            }
            for line in lines {
                notes.extend(decoded(line)?);
            }
        }
    }
    Ok(note_that_counts(notes, unix_now()))
}

/// [`decode_note`] for a session note another reader took from the object store.
pub(crate) fn decode_session_note(
    commit_sha: &str,
    bytes: &[u8],
) -> Result<Option<SessionEpisodeNote>, CommandError> {
    decode_note(SESSION_NOTES_REF, commit_sha, bytes)
}

/// Where [`outgoing_notes`] keeps the commit a push is about to send.
const OUTGOING_NOTES_PREFIX: &str = "refs/gitpulse/outgoing-notes/";

fn outgoing_notes_ref(notes_ref: &str) -> String {
    let name = notes_ref.rsplit('/').next().unwrap_or(notes_ref);
    format!("{OUTGOING_NOTES_PREFIX}{name}")
}

/// The key that marks a line of a note as sent by a remote. Only
/// [`merge_fetched_notes`] sets it: it is taken off everything that arrives,
/// and never sent.
const FETCHED_KEY: &str = "fetched";

/// One of the notes a commit has on a notes ref.
struct NoteLine {
    /// The note as it is kept here, without the mark.
    kept: String,
    /// What of it may be shared: `kept` without the path of a transcript on
    /// this computer, which names the person's folders and is of no use
    /// anywhere else. The same note reads the same here on every computer.
    shared: String,
    fetched: bool,
    /// Whether it is a JSON object, as every note Waylode writes.
    json: bool,
}

impl NoteLine {
    fn read(text: &str) -> Self {
        // Sorted keys, so that equal notes are equal text.
        let parsed = serde_json::from_str::<BTreeMap<String, serde_json::Value>>(text);
        let Ok(mut note) = parsed else {
            return Self {
                kept: text.to_string(),
                shared: text.to_string(),
                fetched: false,
                json: false,
            };
        };
        let fetched = note.remove(FETCHED_KEY) == Some(serde_json::Value::Bool(true));
        let kept = json_line(&note);
        if let Some(path) = note.get_mut("transcript_path") {
            *path = serde_json::Value::Null;
        }
        Self {
            kept,
            shared: json_line(&note),
            fetched,
            json: true,
        }
    }

    /// The shared text with the mark of a remote's note.
    fn marked(&self) -> String {
        let mut note: BTreeMap<String, serde_json::Value> =
            serde_json::from_str(&self.shared).unwrap_or_default();
        note.insert(FETCHED_KEY.to_string(), serde_json::Value::Bool(true));
        json_line(&note)
    }
}

/// `note` on one line. A map with text keys always has a JSON form.
fn json_line(note: &BTreeMap<String, serde_json::Value>) -> String {
    serde_json::to_string(note).unwrap_or_default()
}

/// The notes in one blob: the whole of it, or one on each line.
fn note_lines(bytes: &[u8]) -> Vec<NoteLine> {
    let text = String::from_utf8_lossy(bytes);
    let whole = NoteLine::read(text.trim());
    if whole.json {
        return vec![whole];
    }
    text.lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .map(NoteLine::read)
        .collect()
}

/// Several notes as the text of one blob.
fn note_text(lines: BTreeSet<String>) -> String {
    lines.into_iter().collect::<Vec<_>>().join("\n")
}

/// The note blob of every commit noted in the notes commit `tip`.
fn note_blobs_at(repo: &Path, tip: &str) -> Result<HashMap<String, String>, CommandError> {
    let listed = crate::engine::git_cli::git_text(repo, &["ls-tree", "-r", tip])?;
    Ok(listed
        .lines()
        .filter_map(|line| {
            let (meta, path) = line.split_once('\t')?;
            // Git spreads many notes over folders: `ab/cdef...` notes `abcdef...`.
            let commit = path.replace('/', "");
            let blob = meta.split(' ').nth(2)?;
            is_object_id(&commit).then(|| (commit, blob.to_string()))
        })
        .collect())
}

/// Which of `shas` are commits this repository has.
fn known_commits(
    repo: &Path,
    shas: &[&String],
) -> Result<std::collections::HashSet<String>, CommandError> {
    let request: String = shas.iter().map(|sha| format!("{sha}\n")).collect();
    let run = crate::engine::git_cli::without_lazy_fetch(|| {
        git_captured_with_stdin(
            repo,
            &["cat-file", "--batch-check=%(objectname) %(objecttype)"],
            request.as_bytes(),
        )
    })?
    .require_complete("git cat-file")?;
    if !run.success {
        return Err(format!(
            "git could not look up the noted commits: {}",
            String::from_utf8_lossy(&run.stderr).trim()
        )
        .into());
    }
    Ok(String::from_utf8_lossy(&run.stdout)
        .lines()
        .filter_map(|line| line.strip_suffix(" commit").map(str::to_string))
        .collect())
}

/// Which of `commits` `remote` already has, as far as this repository knows:
/// those reachable from the remote's tracking branches. None when it has no
/// tracking branch.
fn commits_on_remote(
    repo: &Path,
    remote: &str,
    commits: &[&String],
) -> Result<std::collections::HashSet<String>, CommandError> {
    let tips = crate::leak_scan::range::tracking_tips(repo, remote)
        .map_err(|failure| CommandError::from(failure.0))?;
    if tips.is_empty() || commits.is_empty() {
        return Ok(std::collections::HashSet::new());
    }
    // Lists what is reachable from the commits and not from the tips, which has
    // a commit in it exactly when the remote does not have it.
    let mut request: String = commits.iter().map(|sha| format!("{sha}\n")).collect();
    for tip in &tips {
        request.push_str(&format!("^{tip}\n"));
    }
    let run = crate::engine::git_cli::without_lazy_fetch(|| {
        git_captured_with_stdin(repo, &["rev-list", "--stdin"], request.as_bytes())
    })?
    .require_complete("git rev-list")?;
    if !run.success {
        return Err(format!(
            "git could not tell which noted commits '{remote}' has: {}",
            String::from_utf8_lossy(&run.stderr).trim()
        )
        .into());
    }
    let listed = String::from_utf8_lossy(&run.stdout);
    let missing: std::collections::HashSet<&str> = listed.lines().map(str::trim).collect();
    Ok(commits
        .iter()
        .filter(|sha| !missing.contains(sha.as_str()))
        .map(|sha| sha.to_string())
        .collect())
}

/// The bytes of a note blob that was asked for in `blobs`.
fn note_bytes<'a>(
    blobs: &'a HashMap<String, Result<Vec<u8>, String>>,
    notes_ref: &str,
    blob: &str,
) -> Result<&'a [u8], CommandError> {
    match blobs.get(blob) {
        Some(Ok(bytes)) => Ok(bytes),
        Some(Err(reason)) => {
            Err(format!("a note on {notes_ref} could not be read: {reason}").into())
        }
        None => Err(format!("a note on {notes_ref} was not read").into()),
    }
}

/// Puts `notes` (commit, text) on `target` in one commit on top of `from`.
/// Without `force`, a ref that has moved away from `from` is left alone and
/// this fails.
fn import_notes(
    repo: &Path,
    target: &str,
    from: Option<&str>,
    force: bool,
    words: &str,
    notes: &[(String, String)],
) -> Result<(), CommandError> {
    let committer = crate::engine::git_cli::git_text(repo, &["var", "GIT_COMMITTER_IDENT"])
        .unwrap_or_else(|_| format!("Waylode <waylode@local> {} +0000", unix_now()));
    let mut stream = format!(
        "commit {target}\ncommitter {}\ndata {}\n{words}",
        committer.trim(),
        words.len()
    );
    if let Some(parent) = from {
        stream.push_str(&format!("from {parent}\n"));
    }
    for (sha, note) in notes {
        stream.push_str(&format!("N inline {sha}\ndata {}\n{note}\n", note.len()));
    }
    let mut args = vec!["fast-import", "--quiet", "--date-format=raw"];
    if force {
        args.push("--force");
    }
    let run = git_captured_with_stdin(repo, &args, stream.as_bytes())?
        .require_complete("git fast-import")?;
    if !run.success {
        return Err(format!(
            "git fast-import of notes failed: {}",
            String::from_utf8_lossy(&run.stderr).trim()
        )
        .into());
    }
    Ok(())
}

/// Adds the notes of `remote_has`, a remote's notes commit, to `notes_ref`, and
/// says whether that changed anything.
///
/// Every note that came from the remote is marked as such ([`FETCHED_KEY`]) and
/// kept beside the ones written here, which are never changed: what counts is
/// decided when they are read ([`note_that_counts`]). A note this repository
/// sent and got back is not kept twice. What is not a JSON object is no note of
/// Waylode's, and a note on a commit this repository does not have waits for a
/// fetch after the commit arrives; both are left out.
///
/// Call it with the repository lock held.
pub(crate) fn merge_fetched_notes(
    repo: &Path,
    notes_ref: &str,
    remote_has: &str,
) -> Result<bool, CommandError> {
    let tip = read_exact_ref(repo, notes_ref)?;
    let ours = match &tip {
        Some(tip) => note_blobs_at(repo, tip)?,
        None => HashMap::new(),
    };
    let theirs = note_blobs_at(repo, remote_has)?;
    let mut noted: Vec<&String> = theirs.keys().collect();
    if noted.is_empty() {
        return Ok(false);
    }
    let known = known_commits(repo, &noted)?;
    noted.retain(|sha| known.contains(*sha));
    noted.sort();
    let wanted: Vec<String> = noted
        .iter()
        .flat_map(|sha| [ours.get(*sha), theirs.get(*sha)])
        .flatten()
        .cloned()
        .collect();
    let blobs = read_note_blobs(repo, &wanted);
    let lines_of = |blob: Option<&String>| match blob {
        Some(blob) => note_bytes(&blobs, notes_ref, blob).map(note_lines),
        None => Ok(Vec::new()),
    };

    let mut changed = Vec::new();
    for sha in noted {
        let (before, own): (Vec<NoteLine>, Vec<NoteLine>) = lines_of(ours.get(sha))?
            .into_iter()
            .partition(|line| line.fetched);
        let before: BTreeSet<String> = before.iter().map(NoteLine::marked).collect();
        let arrived: BTreeSet<String> = lines_of(theirs.get(sha))?
            .iter()
            .filter(|line| line.json && own.iter().all(|own| own.shared != line.shared))
            .map(NoteLine::marked)
            .collect();
        if arrived == before {
            continue;
        }
        let mut lines = arrived;
        lines.extend(own.into_iter().map(|line| line.kept));
        if !lines.is_empty() {
            changed.push((sha.clone(), note_text(lines)));
        }
    }
    if changed.is_empty() {
        return Ok(false);
    }
    import_notes(
        repo,
        notes_ref,
        tip.as_deref(),
        false,
        "Notes fetched by Waylode\n",
        &changed,
    )?;
    Ok(true)
}

/// Prepares what a push of `notes_ref` to `remote` sends: one commit on top of
/// `remote_has`, with the notes written here that the remote does not have, and
/// `None` when it has them all.
///
/// Only notes on commits the remote already has ([`commits_on_remote`]): a note
/// says something about a commit, so it is shared no earlier than the commit.
/// Never a note another computer wrote, and never one that is not Waylode's.
/// What the remote says about a commit stays beside what is added.
///
/// Never the local ref itself. Its history also holds every note that was
/// replaced since, and its notes can name a transcript on this computer
/// ([`NoteLine::shared`]). Neither is changed here. A note on a commit this
/// repository no longer has is not sent.
///
/// Call it with the repository lock held, and [`forget_outgoing_notes`] after.
pub(crate) fn outgoing_notes(
    repo: &Path,
    remote: &str,
    notes_ref: &str,
    remote_has: Option<&str>,
) -> Result<Option<String>, CommandError> {
    let Some(tip) = read_exact_ref(repo, notes_ref)? else {
        return Ok(None);
    };
    let ours = note_blobs_at(repo, &tip)?;
    let theirs = match remote_has {
        Some(commit) => note_blobs_at(repo, commit)?,
        None => HashMap::new(),
    };
    let mut changed: Vec<&String> = ours
        .iter()
        .filter(|(sha, blob)| theirs.get(*sha) != Some(*blob))
        .map(|(sha, _)| sha)
        .collect();
    changed.sort();
    if changed.is_empty() {
        return Ok(None);
    }
    let known = known_commits(repo, &changed)?;
    changed.retain(|sha| known.contains(*sha));
    let shared = commits_on_remote(repo, remote, &changed)?;
    changed.retain(|sha| shared.contains(*sha));
    if changed.is_empty() {
        return Ok(None);
    }
    let wanted: Vec<String> = changed
        .iter()
        .flat_map(|sha| [ours.get(*sha), theirs.get(*sha)])
        .flatten()
        .cloned()
        .collect();
    let blobs = read_note_blobs(repo, &wanted);
    let lines_of = |blob: Option<&String>| match blob {
        Some(blob) => note_bytes(&blobs, notes_ref, blob).map(note_lines),
        None => Ok(Vec::new()),
    };

    let mut notes = Vec::new();
    for sha in changed {
        let own: BTreeSet<String> = lines_of(ours.get(sha))?
            .into_iter()
            .filter(|line| line.json && !line.fetched)
            .map(|line| line.shared)
            .collect();
        let mut lines: BTreeSet<String> = lines_of(theirs.get(sha))?
            .into_iter()
            .map(|line| line.shared)
            .collect();
        if own.is_subset(&lines) {
            continue;
        }
        lines.extend(own);
        notes.push((sha.clone(), note_text(lines)));
    }
    if notes.is_empty() {
        return Ok(None);
    }
    let outgoing = outgoing_notes_ref(notes_ref);
    // Forced: what an interrupted push left on the ref is replaced.
    import_notes(
        repo,
        &outgoing,
        remote_has,
        true,
        "Notes shared by Waylode\n",
        &notes,
    )?;
    match read_exact_ref(repo, &outgoing)? {
        Some(commit) => Ok(Some(commit)),
        None => Err("git fast-import left no commit of the shared notes".into()),
    }
}

/// Lets go of what [`outgoing_notes`] prepared, sent or not.
pub(crate) fn forget_outgoing_notes(repo: &Path, notes_ref: &str) {
    let outgoing = outgoing_notes_ref(notes_ref);
    if let Err(error) = git(repo, &["update-ref", "-d", &outgoing]) {
        log::debug!(target: "provenance", "{outgoing} was not removed: {error:?}");
    }
}

/// What [`read_note_blobs`] expects at each id it is asked for.
const NOTE_BLOB: BatchObject = BatchObject {
    kind: "blob",
    noun: "note blob",
};

/// Reads note blobs in one `git cat-file --batch`, where each noted commit used
/// to cost a `git notes show`. The framing, the by-size reading and every
/// failure shape belong to [`read_objects_batch`], which the commit-signature
/// reader shares; this only says what a note blob is.
fn read_note_blobs(repo: &Path, oids: &[String]) -> HashMap<String, Result<Vec<u8>, String>> {
    // A note that could not be read is a row's text, never a command's error.
    read_objects_batch(repo, oids, NOTE_BLOB, MAX_OUTPUT_BYTES, &<[u8]>::to_vec)
        .into_iter()
        .map(|(oid, answer)| (oid, answer.map_err(CommandError::into_message)))
        .collect()
}

/// Appends or replaces a verification note for a commit.
pub fn write_verification_note(
    repo_path: &str,
    commit_sha: &str,
    note: &VerificationNote,
) -> Result<(), CommandError> {
    let repo = validate_repo(repo_path)?;
    let payload = serde_json::to_string(note).map_err(|e| e.to_string())?;
    write_note(&repo, VERIFICATION_NOTES_REF, commit_sha, &payload)
}

/// Appends or replaces a deterministic session episode note for a commit under
/// [`SESSION_NOTES_REF`].
///
/// Records `attribution: Some("recorded")` and `window_ms: None` so
/// read-time provenance resolves immediately as `recorded_note` without
/// falling back to the 120-second ledger heuristic. A session known only from
/// a commit trailer keeps its `recorded_trailer` label: writing it down again
/// proves nothing. Notes are keyed to the commit SHA and are never carried
/// across rewrites by patch ID.
pub fn write_session_note(
    repo_path: &str,
    commit_sha: &str,
    note: &SessionEpisodeNote,
) -> Result<(), CommandError> {
    let repo = validate_repo(repo_path)?;
    let mut recorded = note.clone();
    if !note.is_trailer_claim() {
        recorded.attribution = Some(ATTRIBUTION_RECORDED.to_string());
    }
    recorded.window_ms = None;
    let payload = serde_json::to_string(&recorded).map_err(|e| e.to_string())?;
    write_note(&repo, SESSION_NOTES_REF, commit_sha, &payload)
}

/// Reads a deterministic session episode note for a commit under
/// [`SESSION_NOTES_REF`]. Returns `Ok(None)` when no note exists for the commit.
pub fn read_session_note(
    repo_path: &str,
    commit_sha: &str,
) -> Result<Option<SessionEpisodeNote>, CommandError> {
    let repo = validate_repo(repo_path)?;
    read_note(&repo, SESSION_NOTES_REF, commit_sha)
}

fn is_trailer_line(line: &str) -> bool {
    let Some((key, value)) = line.split_once(':') else {
        return false;
    };
    !key.is_empty()
        && key.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
        && value.starts_with(' ')
}

/// Parses `Waylode-Session` and `Waylode-Actor` trailers from the trailing
/// trailer paragraph of a commit message.
///
/// Scanning only the final non-empty paragraph prevents prose mentions in a
/// commit body from masquerading as structured trailers.
pub(crate) fn parse_session_trailers(message: &str, created_at: i64) -> Option<SessionEpisodeNote> {
    let normalized = message.replace("\r\n", "\n");
    let trimmed = normalized.trim_end();
    if trimmed.is_empty() {
        return None;
    }
    let last_para = trimmed.rsplit("\n\n").next().unwrap_or(trimmed);
    let mut session_id: Option<String> = None;
    let mut actor_kind: Option<String> = None;

    for raw_line in last_para.lines() {
        let line = raw_line.trim_end_matches('\r');
        if !is_trailer_line(line) {
            continue;
        }
        let Some((key, raw_value)) = line.split_once(':') else {
            continue;
        };
        let value = raw_value.trim();
        if value.is_empty() {
            continue;
        }
        if key.eq_ignore_ascii_case(PROVENANCE_SESSION_TRAILER) {
            session_id = Some(value.to_string());
        } else if key.eq_ignore_ascii_case(PROVENANCE_ACTOR_TRAILER) {
            actor_kind = Some(value.to_string());
        }
    }

    let session_id = session_id?;
    let actor_kind = actor_kind.unwrap_or_else(|| "agent".to_string());
    Some(SessionEpisodeNote {
        session_id,
        actor_kind,
        transcript_path: None,
        created_at,
        summary: None,
        attribution: Some(ATTRIBUTION_TRAILER.to_string()),
        window_ms: None,
    })
}

/// Extracts the committer (or author) unix timestamp and commit message from a
/// raw Git commit object returned by `git cat-file --batch`.
fn parse_raw_commit_trailer_session(bytes: &[u8]) -> Option<SessionEpisodeNote> {
    let text = String::from_utf8_lossy(bytes);
    let (headers, message) = text.split_once("\n\n")?;
    let mut committer_ts: Option<i64> = None;
    let mut author_ts: Option<i64> = None;
    for line in headers.lines() {
        if let Some(rest) = line.strip_prefix("committer ") {
            committer_ts = parse_ident_unix_timestamp(rest);
        } else if let Some(rest) = line.strip_prefix("author ") {
            author_ts = parse_ident_unix_timestamp(rest);
        }
    }
    let created_at = committer_ts.or(author_ts).unwrap_or_default();
    parse_session_trailers(message, created_at)
}

fn parse_ident_unix_timestamp(ident: &str) -> Option<i64> {
    let mut parts = ident.split_whitespace().rev();
    let _tz = parts.next()?;
    let ts = parts.next()?;
    ts.parse::<i64>().ok()
}

/// What [`read_trailer_sessions_batch`] expects at each commit object id.
const COMMIT_OBJECT: BatchObject = BatchObject {
    kind: "commit",
    noun: "commit object",
};

/// Reads commit objects in a single `git cat-file --batch` pass and extracts
/// `Waylode-Session` / `Waylode-Actor` trailers keyed by lowercase commit SHA.
fn read_trailer_sessions_batch(
    repo: &Path,
    shas: &[String],
) -> HashMap<String, SessionEpisodeNote> {
    if shas.is_empty() {
        return HashMap::new();
    }
    let mut unique: Vec<String> = Vec::with_capacity(shas.len());
    let mut seen = std::collections::HashSet::with_capacity(shas.len());
    for sha in shas {
        let lower = sha.to_ascii_lowercase();
        if is_object_id(&lower) && seen.insert(lower.clone()) {
            unique.push(lower);
        }
    }
    if unique.is_empty() {
        return HashMap::new();
    }
    read_objects_batch(
        repo,
        &unique,
        COMMIT_OBJECT,
        MAX_OUTPUT_BYTES,
        &<[u8]>::to_vec,
    )
    .into_iter()
    .filter_map(|(oid, result)| {
        let bytes = result.ok()?;
        let note = parse_raw_commit_trailer_session(&bytes)?;
        Some((oid.to_ascii_lowercase(), note))
    })
    .collect()
}

/// Trailer sessions for `shas` (lowercase commit ids), read in-process through
/// `gix` where it can answer and through one `git cat-file --batch` for any it
/// could not, so a freshness read spends no process on the trailer fallback
/// (its process budget predates the fallback). Both paths parse with
/// [`parse_raw_commit_trailer_session`].
fn read_trailer_sessions(repo: &Path, shas: &[String]) -> HashMap<String, SessionEpisodeNote> {
    let answered = match crate::engine::gix_pool::read_commit_objects(repo, shas, MAX_OUTPUT_BYTES)
    {
        Ok(Some(objects)) => objects,
        Ok(None) | Err(_) => return read_trailer_sessions_batch(repo, shas),
    };
    let mut sessions = HashMap::with_capacity(answered.len());
    let mut unanswered = Vec::new();
    for sha in shas {
        match answered.get(sha) {
            Some(bytes) => {
                if let Some(note) = parse_raw_commit_trailer_session(bytes) {
                    sessions.insert(sha.to_ascii_lowercase(), note);
                }
            }
            None => unanswered.push(sha.clone()),
        }
    }
    if !unanswered.is_empty() {
        sessions.extend(read_trailer_sessions_batch(repo, &unanswered));
    }
    sessions
}

/// Reads `Waylode-Session` / `Waylode-Actor` trailers from a single commit.
pub(crate) fn read_commit_trailer_session(
    repo: &Path,
    commit_sha: &str,
) -> Option<SessionEpisodeNote> {
    let lower = commit_sha.trim().to_ascii_lowercase();
    if !is_object_id(&lower) {
        return None;
    }
    read_trailer_sessions(repo, std::slice::from_ref(&lower)).remove(&lower)
}

/// Scans commits carrying `Waylode-Session:` trailers in a bounded pass and
/// materializes local `refs/notes/gitpulse/sessions` notes with
/// `attribution: "recorded_trailer"` wherever no session note exists.
///
/// The scan only reads, so it runs before the repository mutation lock is
/// taken: this runs in the background right after a repository opens, and a
/// person's first click needs that lock. Existing session notes (including `recorded` notes) are never
/// overwritten.
pub fn hydrate_trailer_session_notes(
    repo_path: &str,
    max_commits: Option<usize>,
) -> Result<TrailerHydrationReport, CommandError> {
    let repo = validate_repo(repo_path)?;
    let limit = max_commits
        .unwrap_or(DEFAULT_TRAILER_HYDRATION_LIMIT)
        .clamp(1, MAX_TRAILER_HYDRATION_LIMIT);
    let (report, found) = scan_trailer_sessions(&repo, limit)?;
    write_trailer_sessions(&repo, report, &found)
}

/// The read half of [`hydrate_trailer_session_notes`]: the commits that name a
/// session in a trailer and have no note, with what the trailer says.
fn scan_trailer_sessions(
    repo: &Path,
    limit: usize,
) -> Result<(TrailerHydrationReport, Vec<(String, SessionEpisodeNote)>), CommandError> {
    let existing = noted_commits(repo, SESSION_NOTES_REF)?;
    let fetch_cap = limit.saturating_add(1).to_string();
    let grep_arg = format!("--grep=^{PROVENANCE_SESSION_TRAILER}:");
    let run = git_captured(
        repo,
        &[
            "log",
            "--all",
            "--extended-regexp",
            "--regexp-ignore-case",
            &grep_arg,
            "--max-count",
            &fetch_cap,
            "--format=%H",
        ],
    )?;

    if !run.success {
        let stderr = String::from_utf8_lossy(&run.stderr).trim().to_string();
        if stderr.is_empty() || stderr.contains("does not have any commits yet") {
            return Ok((TrailerHydrationReport::default(), Vec::new()));
        }
        return Err(CommandError::from(format!(
            "git log trailer scan failed: {stderr}"
        )));
    }

    let mut candidates: Vec<String> = String::from_utf8_lossy(&run.stdout)
        .lines()
        .map(|line| line.trim().to_ascii_lowercase())
        .filter(|sha| is_object_id(sha))
        .collect();

    let truncated = candidates.len() > limit || run.incomplete.is_some();
    if candidates.len() > limit {
        candidates.truncate(limit);
    }

    let mut report = TrailerHydrationReport {
        scanned: candidates.len(),
        hydrated: 0,
        skipped_existing: 0,
        truncated,
    };

    let mut to_read = Vec::new();
    for sha in &candidates {
        if existing.contains_key(sha) {
            report.skipped_existing += 1;
        } else {
            to_read.push(sha.clone());
        }
    }

    if to_read.is_empty() {
        return Ok((report, Vec::new()));
    }

    let mut parsed = read_trailer_sessions_batch(repo, &to_read);
    let found = to_read
        .into_iter()
        .filter_map(|sha| parsed.remove(&sha).map(|note| (sha, note)))
        .collect();
    Ok((report, found))
}

/// The write half of [`hydrate_trailer_session_notes`]: every note in one
/// commit on [`SESSION_NOTES_REF`], so opening a repository does not put one
/// commit per note in front of whoever runs `git log --all`.
///
/// What has a note by now keeps it, another program's included: when the notes
/// move underneath, this starts over once and then leaves the rest to the next
/// run.
fn write_trailer_sessions(
    repo: &Path,
    mut report: TrailerHydrationReport,
    found: &[(String, SessionEpisodeNote)],
) -> Result<TrailerHydrationReport, CommandError> {
    if found.is_empty() {
        return Ok(report);
    }
    let repo_lock = crate::engine::git_writer::repo_mutation_lock(repo);
    let _guard = repo_lock.lock()?;
    for _ in 0..2 {
        let tip = session_notes_tip(repo)?;
        if let Some(written) = add_trailer_notes(repo, tip.as_deref(), found)? {
            report.hydrated += written;
            report.skipped_existing += found.len() - written;
            return Ok(report);
        }
    }
    log::info!(
        target: "provenance",
        "session notes of {} are being written by another program; trailers wait for the next run",
        repo.display()
    );
    Ok(report)
}

/// The commit [`SESSION_NOTES_REF`] is at, `None` when there is none yet.
fn session_notes_tip(repo: &Path) -> Result<Option<String>, CommandError> {
    let args = ["for-each-ref", "--format=%(objectname)", SESSION_NOTES_REF];
    let listed = crate::engine::git_cli::git_text(repo, &args)?;
    Ok(listed.lines().next().map(str::to_string))
}

/// Adds the notes `tip` does not have in one commit on top of it, and returns
/// their number. `None` when the ref is no longer at `tip`: `fast-import` then
/// leaves it alone. Both the listing and the parent are `tip` itself, never the
/// ref's name, so nothing recorded in between can be overwritten.
fn add_trailer_notes(
    repo: &Path,
    tip: Option<&str>,
    found: &[(String, SessionEpisodeNote)],
) -> Result<Option<usize>, CommandError> {
    use crate::engine::git_cli::git_text;
    let listed = match tip {
        Some(tip) => git_text(repo, &["ls-tree", "-r", "--name-only", tip])?,
        None => String::new(),
    };
    // Git spreads many notes over folders: `ab/cdef...` is the note of `abcdef...`.
    let existing: std::collections::HashSet<String> =
        listed.lines().map(|path| path.replace('/', "")).collect();
    let committer = git_text(repo, &["var", "GIT_COMMITTER_IDENT"])?;
    let words = "Notes added by Waylode from commit trailers\n";
    let mut stream = format!(
        "commit {SESSION_NOTES_REF}\ncommitter {}\ndata {}\n{words}",
        committer.trim(),
        words.len()
    );
    if let Some(tip) = tip {
        stream.push_str(&format!("from {tip}\n"));
    }
    let mut written = 0;
    for (sha, note) in found.iter().filter(|(sha, _)| !existing.contains(sha)) {
        let mut hydrated = note.clone();
        hydrated.attribution = Some(ATTRIBUTION_TRAILER.to_string());
        hydrated.window_ms = None;
        let payload = serde_json::to_string(&hydrated).map_err(|e| e.to_string())?;
        stream.push_str(&format!(
            "N inline {sha}\ndata {}\n{payload}\n",
            payload.len()
        ));
        written += 1;
    }
    if written == 0 {
        return Ok(Some(0));
    }
    let run = git_captured_with_stdin(
        repo,
        &["fast-import", "--quiet", "--date-format=raw"],
        stream.as_bytes(),
    )?;
    if run.success && run.incomplete.is_none() {
        return Ok(Some(written));
    }
    if session_notes_tip(repo)?.as_deref() != tip {
        return Ok(None);
    }
    Err(format!(
        "git fast-import of session notes failed: {}",
        String::from_utf8_lossy(&run.stderr).trim()
    )
    .into())
}

/// Reads a verification note for a commit. See [`read_note`] for what each
/// outcome means — in particular, why a failed read is not `Ok(None)`.
pub fn read_verification_note(
    repo_path: &str,
    commit_sha: &str,
) -> Result<Option<VerificationNote>, CommandError> {
    let repo = validate_repo(repo_path)?;
    read_note(&repo, VERIFICATION_NOTES_REF, commit_sha)
}

fn is_full_lowercase_oid(oid: &str) -> bool {
    matches!(oid.len(), 40 | 64)
        && oid
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

fn validate_green_branch_under(prefix: &str, branch: &str) -> Result<String, CommandError> {
    if branch == "HEAD" {
        return Err("Invalid branch name for green ref: 'HEAD' is not allowed".into());
    }
    if DWIM_DECOY_PREFIXES.iter().any(|p| branch.starts_with(p)) {
        return Err(format!(
            "Invalid branch name for green ref {branch:?}: DWIM ref prefix is not allowed"
        )
        .into());
    }
    crate::engine::git_writer::validate_ref_name(branch)?;
    let green_ref = format!("{prefix}{branch}");
    crate::engine::git_writer::validate_ref_name(&green_ref)?;
    if green_ref.len() > MAX_REF_NAME_BYTES {
        return Err(
            format!("Green ref name exceeds {MAX_REF_NAME_BYTES} bytes: {green_ref:?}").into(),
        );
    }
    Ok(green_ref)
}

fn validate_green_branch(branch: &str) -> Result<String, CommandError> {
    validate_green_branch_under(GREEN_REF_PREFIX, branch)
}

/// Reads the exact full ref without DWIM fallback (`for-each-ref` + literal
/// refname equality). Returns `None` if absent.
fn read_exact_ref(repo: &Path, full_ref: &str) -> Result<Option<String>, CommandError> {
    let run = git_captured(
        repo,
        &[
            "for-each-ref",
            "--format=%(refname)\t%(objectname)\t%(symref)",
            "--",
            full_ref,
        ],
    )?
    .require_complete("git for-each-ref")?;
    if !run.success {
        return Err(format!(
            "git for-each-ref failed for {full_ref}: {}",
            String::from_utf8_lossy(&run.stderr).trim()
        )
        .into());
    }
    let stdout = String::from_utf8_lossy(&run.stdout);
    for line in stdout.lines() {
        let mut parts = line.splitn(3, '\t');
        let Some(refname) = parts.next() else {
            continue;
        };
        if refname != full_ref {
            continue;
        }
        let oid = parts.next().unwrap_or_default().trim();
        let symref = parts.next().unwrap_or_default().trim();
        if !symref.is_empty() {
            return Err(format!("Refusing symbolic green ref {full_ref} -> {symref}").into());
        }
        if !is_full_lowercase_oid(oid) {
            return Err(format!("Green ref {full_ref} holds invalid object id {oid:?}").into());
        }
        return Ok(Some(oid.to_string()));
    }
    Ok(None)
}

/// Monotonically advances `refs/gitpulse/green/<branch>` to `verified_oid` via
/// atomic CAS (`git update-ref`).
///
/// Returns `Ok(true)` if the ref was created or advanced, `Ok(false)` if it
/// already points at `verified_oid` (no-op), and `Err` if `branch` or
/// `verified_oid` is invalid, if moving would rewind or diverge from the
/// current green pointer, or if a concurrent updater won the CAS race.
pub fn advance_green_ref(
    repo: &Path,
    branch: &str,
    verified_oid: &str,
) -> Result<bool, CommandError> {
    let green_ref = validate_green_branch(branch)?;
    advance_monotonic_ref(repo, &green_ref, verified_oid)
}

/// Monotonically advances `refs/gitpulse/green-narrowed/<branch>` to
/// `verified_oid` via atomic CAS (`git update-ref`). Used when narrowed
/// affected-test verification (`"passed-affected"`) advances a dedicated
/// narrowed green ref while reserving `refs/gitpulse/green/<branch>` for
/// full-suite passes.
pub fn advance_narrowed_green_ref(
    repo: &Path,
    branch: &str,
    verified_oid: &str,
) -> Result<bool, CommandError> {
    let narrowed_ref = validate_green_branch_under(NARROWED_GREEN_REF_PREFIX, branch)?;
    advance_monotonic_ref(repo, &narrowed_ref, verified_oid)
}

fn advance_monotonic_ref(
    repo: &Path,
    green_ref: &str,
    verified_oid: &str,
) -> Result<bool, CommandError> {
    if !is_full_lowercase_oid(verified_oid) {
        return Err(format!("Invalid commit id for green ref: {verified_oid:?}").into());
    }
    let commit_spec = format!("{verified_oid}^{{commit}}");
    let resolved = git_complete_text(
        repo,
        &["rev-parse", "--verify", "--end-of-options", &commit_spec],
        "git rev-parse",
    )?;
    if resolved.trim() != verified_oid {
        return Err(format!(
            "Verified commit {verified_oid:?} did not resolve to itself (got {:?})",
            resolved.trim()
        )
        .into());
    }

    let current = read_exact_ref(repo, green_ref)?;
    if current.as_deref() == Some(verified_oid) {
        return Ok(false);
    }

    let expected_old: String = match current {
        Some(cur_oid) => {
            if !crate::harness::review::contains(repo, verified_oid, &cur_oid)? {
                return Err(format!(
                    "Refusing to rewind {green_ref}: current {cur_oid} is not an ancestor of {verified_oid}"
                )
                .into());
            }
            cur_oid
        }
        None => crate::engine::git_writer::absent_oid_for_len(verified_oid.len()).to_string(),
    };

    let run = git_captured(
        repo,
        &[
            "update-ref",
            "--no-deref",
            green_ref,
            verified_oid,
            &expected_old,
        ],
    )?
    .require_complete("git update-ref")?;
    if !run.success {
        return Err(format!(
            "git update-ref CAS failed for {green_ref}: {}",
            String::from_utf8_lossy(&run.stderr).trim()
        )
        .into());
    }
    Ok(true)
}

impl ProvenanceFreshness {
    /// The answer for a commit nothing could be established about: no
    /// distance, no confidence, not fresh, and *not* "the notes were read".
    ///
    /// Every failure path builds its answer here rather than writing the
    /// struct out again, so none of them can quietly ship a `distance: 0` or
    /// a `notes_readable: true` that the failure did not earn.
    fn unexamined(commit_sha: impl Into<String>, reason: impl Into<String>) -> Self {
        let reason = reason.into();
        Self {
            commit_sha: commit_sha.into(),
            distance: None,
            confidence: None,
            is_fresh: false,
            landed_on_base: None,
            on_base: None,
            base_oid: None,
            merge_base: None,
            ahead: None,
            behind: None,
            base_relation_reason: reason.clone(),
            unmeasured_reason: reason,
            notes_readable: false,
            verified: false,
            verification: None,
            session: None,
            session_basis: String::new(),
            session_ambiguous: false,
        }
    }

    /// This row with where its commit sits relative to the base. `on_base` is
    /// `landed_on_base` under the name the freshness fields are read against.
    fn with_relation(self, relation: BaseRelation) -> Self {
        Self {
            landed_on_base: relation.landed_on_base,
            on_base: relation.landed_on_base,
            base_oid: relation.base_oid,
            merge_base: relation.merge_base,
            ahead: relation.ahead,
            behind: relation.behind,
            base_relation_reason: relation.base_relation_reason,
            ..self
        }
    }

    /// As [`Self::unexamined`], for the cases where the notes *were* read and
    /// the distance simply was not measured — an unnoted commit, or one past
    /// the batch's measurement budget.
    fn unmeasured(commit_sha: impl Into<String>, reason: impl Into<String>) -> Self {
        Self {
            notes_readable: true,
            ..Self::unexamined(commit_sha, reason)
        }
    }
}

/// Verdicts read as a pass of the whole suite. A closed set: a word nobody
/// listed here is not a pass, so a narrowed run (`passed-affected`), a failure
/// and a verdict nobody has heard of all fall outside it.
/// `scripts/provenance-verdict-contract.test.ts` holds it equal to `badge.ts`'s
/// `PASS_VERDICTS`, which classifies the same notes for the badge.
pub(crate) const PASS_VERDICTS: &[&str] = &["passed", "pass", "ok", "green", "success"];

/// Verdicts read as a pass of part of the suite; `badge.ts` has the same set.
const NARROWED_VERDICTS: &[&str] = &["passed-affected"];

/// Verdicts read as a failure; `badge.ts` has the same set.
const FAIL_VERDICTS: &[&str] = &["failed", "fail", "error", "red", "failure", "blocked"];

/// What [`VerificationNote::verdict_word`] says of a verdict in none of the sets.
const UNRECOGNISED: &str = "unrecognised";

/// Longest text of a note quoted to an agent, in characters.
const MAX_QUOTED_CHARS: usize = 1_000;

/// Text of a note as an agent may be given it: framed as untrusted content,
/// never as Waylode's own words, whoever wrote the note. At most `max_chars` of
/// it, so that a frame around it is not cut.
pub(crate) fn quote_note_text(text: &str, max_chars: usize) -> String {
    let mut body: String = text.chars().take(max_chars).collect();
    if body.len() < text.len() {
        body.push('…');
    }
    crate::hooks::deliver::wrap_untrusted_content("provenance-note", &[], &body)
}

/// Whether `text` has the form of a session id or an agent kind: one short word.
fn is_identifier(text: &str) -> bool {
    (1..=64).contains(&text.len())
        && text
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b':'))
}

impl ProvenanceFreshness {
    /// This answer as an agent may be given it. The verdict becomes one of the
    /// words this build knows, the session id and agent kind stay as they are
    /// when they have that form, and every other text of a note is framed
    /// ([`quote_note_text`]). For the MCP tool and for `wl`, which agents run.
    pub(crate) fn for_agent(mut self) -> Self {
        let quote = |text: &mut String| {
            if !text.is_empty() {
                *text = quote_note_text(text, MAX_QUOTED_CHARS);
            }
        };
        if let Some(note) = self.verification.as_mut() {
            note.verdict = note.verdict_word().to_string();
            quote(&mut note.checked_by);
            if let Some(text) = note.task_id.as_mut() {
                quote(text);
            }
            if let Some(text) = note.details.as_mut() {
                quote(text);
            }
            note.tree_oid = note.tree_oid.take().filter(|oid| is_object_id(oid));
        }
        if let Some(note) = self.session.as_mut() {
            for word in [&mut note.session_id, &mut note.actor_kind] {
                if !is_identifier(word) {
                    quote(word);
                }
            }
            if let Some(text) = note.transcript_path.as_mut() {
                quote(text);
            }
            if let Some(text) = note.summary.as_mut() {
                quote(text);
            }
            if let Some(attribution) = note.attribution.as_mut() {
                let known = [ATTRIBUTION_RECORDED, ATTRIBUTION_TRAILER, "inferred"];
                if !known.contains(&attribution.as_str()) {
                    *attribution = UNRECOGNISED.to_string();
                }
            }
        }
        self
    }
}

impl VerificationNote {
    /// Whether this note records a pass of the whole suite, compared the way
    /// the badge compares it (trimmed, lower-cased). A failure, a narrowed
    /// pass and a verdict this build has never heard of are all `false`:
    /// a note is evidence of what it found, not merely that it exists.
    pub fn passed_in_full(&self) -> bool {
        let verdict = self.verdict.trim().to_lowercase();
        PASS_VERDICTS.contains(&verdict.as_str())
    }

    /// The verdict as one of the words this build knows, or `unrecognised`: the
    /// one text of a note that is repeated as Waylode's own.
    pub(crate) fn verdict_word(&self) -> &'static str {
        let verdict = self.verdict.trim().to_lowercase();
        [PASS_VERDICTS, NARROWED_VERDICTS, FAIL_VERDICTS]
            .into_iter()
            .flatten()
            .copied()
            .find(|word| *word == verdict)
            .unwrap_or(UNRECOGNISED)
    }
}

/// The confidence a passing verification keeps at `distance`:
/// `1 / (1 + 0.1 d)`, and none without one (owner decision 5: unverified is
/// null, not 1.0). A note that recorded a failure, a narrowed run or an
/// unrecognised verdict is not a verification to decay: it gets none either,
/// or a commit that failed at the tip would read as fully confident.
fn decayed_confidence(
    verification: Option<&VerificationNote>,
    distance: Option<u32>,
) -> Option<f32> {
    if !passed_verification(verification) {
        return None;
    }
    distance.map(|d| 1.0 / (1.0 + 0.1 * d as f32))
}

/// Whether `verification` is a recorded pass of the whole suite: the one
/// owner of `ProvenanceFreshness::verified`.
fn passed_verification(verification: Option<&VerificationNote>) -> bool {
    verification.is_some_and(VerificationNote::passed_in_full)
}

/// Computes provenance freshness and confidence decay against a base branch.
pub fn compute_freshness(
    repo_path: &str,
    commit_sha: &str,
    base_branch: Option<&str>,
) -> ProvenanceFreshness {
    let repo = match crate::engine::git_cli::validate_repo_git_safe(repo_path) {
        Ok(repo) => repo,
        Err(e) => return ProvenanceFreshness::unexamined(commit_sha, e.into_message()),
    };

    // The batch's own rows, asked for one revision, with a commit that
    // carries no note measured rather than skipped (see [`Unnoted`]). One
    // owner is what keeps the two paths from disagreeing; it also reads a
    // note only where the listing says there is one, and resolves the base
    // in the same `cat-file` as the commit.
    let asked = [commit_sha.to_string()];
    let mut row = freshness_rows(&repo, &asked, base_branch, 1, Unnoted::Measure)
        .pop()
        .unwrap_or_else(|| {
            ProvenanceFreshness::unexamined(commit_sha, "the measurement answered nothing")
        });
    // Answered under the caller's own spelling, as this path always has.
    row.commit_sha = commit_sha.to_string();
    row
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::procguard::LockedSpawn;
    use std::process::Command;
    use tempfile::tempdir;

    fn init_git_repo() -> tempfile::TempDir {
        let dir = tempdir().expect("tempdir");
        Command::new("git")
            .args(["init"])
            .current_dir(dir.path())
            .output_locked()
            .expect("git init");
        Command::new("git")
            .args(["config", "user.email", "test@test.com"])
            .current_dir(dir.path())
            .output_locked()
            .expect("git config");
        Command::new("git")
            .args(["config", "user.name", "Test"])
            .current_dir(dir.path())
            .output_locked()
            .expect("git config");
        Command::new("git")
            .args(["commit", "--allow-empty", "-m", "init"])
            .current_dir(dir.path())
            .output_locked()
            .expect("initial commit");
        crate::test_support::trust_repo(dir.path());
        dir
    }

    #[test]
    fn an_object_that_looks_like_an_option_is_refused_before_git_reads_it() {
        let dir = init_git_repo();
        let path = dir.path().to_str().expect("utf8 path");
        let payload_file = dir.path().join("payload.txt");
        std::fs::write(&payload_file, "secret").expect("payload file");
        let note = VerificationNote {
            verdict: "pass".into(),
            verified_at: 1,
            checked_by: "x".into(),
            task_id: None,
            details: None,
            tree_oid: None,
        };
        for evil in [
            format!("--file={}", payload_file.display()),
            "--output=/tmp/x".to_string(),
            "-c core.pager=sh".to_string(),
        ] {
            let write = write_verification_note(path, &evil, &note).expect_err("write refused");
            assert!(
                write.message().contains("begins with '-'"),
                "{evil}: {}",
                write.message()
            );
            let read = read_verification_note(path, &evil).expect_err("read refused");
            assert!(
                read.message().contains("begins with '-'"),
                "{evil}: {}",
                read.message()
            );
        }
    }

    #[test]
    fn write_and_read_verification_note_roundtrip() {
        let dir = init_git_repo();
        let path = dir.path().to_str().expect("utf8 path");

        let head = Command::new("git")
            .args(["rev-parse", "HEAD"])
            .current_dir(path)
            .output_locked()
            .expect("rev-parse");
        let sha = String::from_utf8_lossy(&head.stdout).trim().to_string();

        let note = VerificationNote {
            verdict: "pass".into(),
            verified_at: 1700000000,
            checked_by: "manvi".into(),
            task_id: Some("task-1".into()),
            details: Some("All tests green".into()),
            tree_oid: None,
        };

        write_verification_note(path, &sha, &note).expect("write note");
        let read = read_verification_note(path, &sha).expect("read note");
        assert_eq!(read, Some(note));

        let freshness = compute_freshness(path, &sha, None);
        assert_eq!(freshness.distance, Some(0));
        assert!(freshness.is_fresh);
        assert_eq!(freshness.confidence, Some(1.0));
    }
}

#[cfg(test)]
mod freshness_honesty_tests {
    use super::*;
    use crate::procguard::LockedSpawn;
    use std::process::Command;

    fn repo_with_commits(n: usize) -> tempfile::TempDir {
        let dir = tempfile::tempdir().expect("tempdir");
        let git = |args: &[&str]| {
            let out = Command::new("git")
                .args(args)
                .current_dir(dir.path())
                .output_locked()
                .expect("git");
            assert!(out.status.success(), "git {args:?}: {out:?}");
        };
        git(&["init", "-b", "main"]);
        git(&["config", "user.name", "T"]);
        git(&["config", "user.email", "t@e.com"]);
        for i in 0..n {
            std::fs::write(dir.path().join(format!("f{i}.txt")), format!("{i}\n")).unwrap();
            git(&["add", "-A"]);
            git(&["commit", "-m", &format!("c{i}")]);
        }
        crate::test_support::trust_repo(dir.path());
        dir
    }

    fn head(dir: &std::path::Path) -> String {
        let out = Command::new("git")
            .args(["rev-parse", "HEAD"])
            .current_dir(dir)
            .output_locked()
            .expect("git");
        String::from_utf8_lossy(&out.stdout).trim().to_string()
    }

    /// The regression this type exists to prevent.
    ///
    /// `distance` was a bare `u32` that defaulted to 0 whenever `rev-list`
    /// failed — an unreachable base, a commit that is not its ancestor, a
    /// missing repository. Zero is the strongest claim the type can make
    /// ("nothing has moved since this was verified"), so every failed
    /// measurement rendered as maximum freshness and confidence 1.0.
    #[test]
    fn an_unmeasurable_distance_is_not_a_distance_of_zero() {
        let dir = repo_with_commits(1);
        let sha = head(dir.path());

        let f = compute_freshness(
            dir.path().to_str().unwrap(),
            &sha,
            Some("no-such-branch-anywhere"),
        );
        assert_eq!(f.distance, None, "an unreachable base is not zero distance");
        assert_eq!(f.confidence, None, "no distance means no confidence");
        assert!(!f.is_fresh, "an unmeasured commit must never read as fresh");
        assert!(
            !f.unmeasured_reason.is_empty(),
            "the failure must explain itself"
        );
    }

    #[test]
    fn a_commit_at_the_tip_is_fresh() {
        let dir = repo_with_commits(1);
        let sha = head(dir.path());
        let f = compute_freshness(dir.path().to_str().unwrap(), &sha, Some("main"));
        assert_eq!(f.distance, Some(0));
        // Owner decision 5. This test used to assert `confidence == Some(1.0)`
        // here, for a commit nobody verified: the opposite of what the batch
        // path (`an_unverified_commit_is_never_fresh_even_at_the_tip`) pins, so that one
        // assertion is retired. `distance` and `is_fresh` stay as measured.
        assert_eq!(f.confidence, None, "no verification, no confidence");
        assert!(!f.verified);
        assert!(f.is_fresh);
        assert!(f.unmeasured_reason.is_empty());
    }

    #[test]
    fn confidence_decays_as_the_base_moves_ahead() {
        let dir = repo_with_commits(4);
        let out = Command::new("git")
            .args(["rev-parse", "HEAD~3"])
            .current_dir(dir.path())
            .output_locked()
            .expect("git");
        let old = String::from_utf8_lossy(&out.stdout).trim().to_string();
        // Confidence is how much a *recorded verification* still counts, so
        // the commit carries one.
        write_verification_note(
            dir.path().to_str().unwrap(),
            &old,
            &VerificationNote {
                verdict: "passed".into(),
                verified_at: 1_700_000_000,
                checked_by: "test".into(),
                task_id: None,
                details: None,
                tree_oid: None,
            },
        )
        .expect("note");

        let f = compute_freshness(dir.path().to_str().unwrap(), &old, Some("main"));
        assert!(f.verified);
        assert_eq!(f.distance, Some(3));
        assert!(!f.is_fresh, "three commits behind is not fresh");
        let c = f.confidence.expect("measured");
        assert!(c < 1.0 && c > 0.0, "confidence should decay, got {c}");
    }

    #[test]
    fn a_missing_repository_reports_why_rather_than_full_confidence() {
        let f = compute_freshness("/definitely/not/a/repo", "deadbeef", Some("main"));
        assert_eq!(f.distance, None);
        assert_eq!(f.confidence, None);
        assert!(!f.is_fresh);
        assert!(!f.unmeasured_reason.is_empty());
    }

    /// A note round-trips, and a commit with none is distinguishable from one
    /// whose note could not be read.
    #[test]
    fn a_verification_note_round_trips() {
        let dir = repo_with_commits(1);
        let repo = dir.path().to_str().unwrap();
        let sha = head(dir.path());

        assert_eq!(read_verification_note(repo, &sha).unwrap(), None);

        let note = VerificationNote {
            verdict: "passed".into(),
            verified_at: 1_788_000_000,
            checked_by: "ci.local".into(),
            task_id: Some("TASK-1".into()),
            details: Some("6 steps".into()),
            tree_oid: None,
        };
        write_verification_note(repo, &sha, &note).expect("write");
        assert_eq!(read_verification_note(repo, &sha).unwrap(), Some(note));

        // ...and it is in git, not only in our memory: a fresh clone would
        // carry it, which is the whole point of storing it here.
        let out = Command::new("git")
            .args(["notes", &format!("--ref={VERIFICATION_NOTES_REF}"), "list"])
            .current_dir(repo)
            .output_locked()
            .expect("git");
        assert!(out.status.success());
        assert!(
            String::from_utf8_lossy(&out.stdout).contains(&sha[..8]),
            "the note is not attached to the commit in git"
        );
    }
}

// --- batch measurement ------------------------------------------------

/// How many noted commits one batch will measure.
///
/// Each measurement is a `git rev-list` plus a `git notes show`, so an
/// unbounded batch is an unbounded fan-out of subprocesses driven by whatever
/// the caller happened to pass. Commits past the budget come back with
/// `distance: None` and a reason naming it, never as a measured zero: a capped
/// sample must never be presented as complete coverage.
pub const MAX_MEASURED_PER_BATCH: usize = 256;

/// Upper bound on how many revisions one batch will even look up.
///
/// The revision list arrives from the webview and from MCP callers, so its
/// length is whatever the caller passed. Resolution is one `git cat-file` for
/// the whole list, but the query, the answer and the result vector all scale
/// with it. Rows past the bound answer with a reason naming it — never as a
/// measured zero, and never by silently shortening the caller's list.
pub const MAX_RESOLVED_PER_BATCH: usize = 4_096;

/// Longest revision this will put on the wire. Comfortably past a 40-character
/// sha or any real ref name.
const MAX_REVISION_BYTES: usize = 512;

/// Why `rev` cannot be sent to `git cat-file`, if it cannot.
///
/// `--batch-check` is a line protocol: one answer per line of input. A
/// revision carrying a newline would consume two answer lines and slide every
/// later revision's answer up a row — one commit's provenance rendered on
/// another commit's badge, with nothing anywhere reporting a problem. Refusing
/// the input is the only way to keep the answer stream aligned, so a control
/// character is rejected rather than stripped: repairing it would send a
/// lookup for a revision the caller never asked about.
fn unsendable_revision(rev: &str) -> Option<String> {
    if rev.trim().is_empty() {
        return Some("blank revision".to_string());
    }
    if rev.len() > MAX_REVISION_BYTES {
        return Some(format!(
            "{rev:.32}… is longer than the {MAX_REVISION_BYTES}-byte revision limit"
        ));
    }
    if let Some(c) = rev.chars().find(|c| c.is_control()) {
        return Some(format!(
            "{rev:?} contains a control character ({c:?}) and was not looked up"
        ));
    }
    None
}

/// Resolves revisions to commit shas in one pass.
///
/// `git cat-file --batch-check` reads revisions on stdin and answers one line
/// each, so a hundred branch tips cost one subprocess instead of a hundred.
/// A revision it cannot resolve answers `<input> missing`, which is reported
/// rather than dropped — a branch whose tip is not in this repository is a
/// thing we could not look at, not a thing we looked at and found clean.
///
/// Answers land in input order, one per input, whether or not the revision was
/// sendable: `sent` carries each answered line back to the row it belongs to,
/// so a refused revision costs its own row a reason and no other row anything.
///
/// `limit` is a parameter rather than a constant read in place so a test can
/// drive the cap at a size it can actually build: a bound that only engages at
/// four thousand revisions is a bound nothing ever exercises.
fn resolve_revisions(repo: &Path, revs: &[String], limit: usize) -> Vec<Result<String, String>> {
    let mut answers: Vec<Result<String, String>> = Vec::with_capacity(revs.len());
    let mut sent: Vec<usize> = Vec::new();
    let mut query = String::new();

    for (row, rev) in revs.iter().enumerate() {
        if row >= limit {
            answers.push(Err(format!(
                "not looked up: past this request's limit of {limit} revisions"
            )));
            continue;
        }
        match unsendable_revision(rev) {
            Some(reason) => answers.push(Err(reason)),
            None => {
                // `^{commit}` peels annotated tags and rejects trees and blobs,
                // so what comes back is always something `rev-list` can walk.
                query.push_str(rev);
                query.push_str("^{commit}\n");
                sent.push(row);
                // Replaced below by whatever git answered. Left as the honest
                // default so a short answer stream cannot leave a row looking
                // resolved.
                answers.push(Err(format!("git cat-file answered nothing for {rev:?}")));
            }
        }
    }
    if sent.is_empty() {
        return answers;
    }

    let run = match git_captured_with_stdin(
        repo,
        &["cat-file", "--batch-check=%(objectname) %(objecttype)"],
        query.as_bytes(),
    ) {
        Ok(run) => run,
        Err(e) => {
            for row in sent {
                answers[row] = Err(format!("could not run git cat-file: {}", e.message()));
            }
            return answers;
        }
    };
    // A cut-off answer stream is not a short one: the lines that did arrive
    // may be complete, but there is no way to tell which row the cut fell in,
    // so none of the sent rows may claim a resolution from it.
    if let Some(reason) = &run.incomplete {
        let why = format!("git cat-file {}", reason.describe());
        for row in sent {
            answers[row] = Err(why.clone());
        }
        return answers;
    }

    let text = String::from_utf8_lossy(&run.stdout);
    for (line, row) in text.lines().zip(sent) {
        answers[row] = match line.split_once(' ') {
            // 40 hex digits (SHA-1) or 64 (SHA-256 repositories).
            Some((sha, "commit")) if matches!(sha.len(), 40 | 64) => Ok(sha.to_string()),
            _ => Err(format!(
                "{} does not name a commit in this repository",
                revs[row]
            )),
        };
    }
    answers
}

/// Commits carrying a note on `notes_ref`, as one set.
///
/// `git notes list` answers `<note blob> <annotated commit>` for the whole ref
/// in a single call. Reading it up front is what makes a batch cheap: the
/// overwhelming majority of commits carry no note, and knowing which ones do
/// means no subprocess is spent on the ones that do not.
///
/// Returns `Err` when the listing itself failed. A ref that does not exist yet
/// is not a failure — it is a repository where nothing has been noted, and
/// answers an empty set.
///
/// The listing is a function of the notes ref alone: the tree a notes ref
/// names never changes under it. So it is kept by [`ref_cache`] against a
/// stamp of that ref (and of `packed-refs`, which can hold it) and served
/// again until the ref moves. Every freshness batch used to list both refs
/// anew, and the branch and pull-request lists ask on every refresh. A
/// failure, a cut-off listing and a missing ref an older git refuses to load
/// are never kept.
fn noted_commits(repo: &Path, notes_ref: &str) -> Result<HashMap<String, String>, CommandError> {
    let ref_arg = ref_arg(notes_ref);
    let args = ["notes", ref_arg.as_str(), "list"];
    let listing = ref_cache::through(repo, &[notes_ref], &args, || {
        notes_listing(&git_captured(repo, &args)?, notes_ref).map_err(CommandError::from)
    })?;

    // `<note blob> <annotated commit>`, one per line.
    Ok(listing
        .lines()
        .filter_map(|line| {
            line.split_once(' ')
                .map(|(blob, commit)| (commit.trim().to_string(), blob.trim().to_string()))
        })
        .collect())
}

/// What one `git notes list` run says about the noted commits: the listing
/// and whether it may be kept, or why it is not an answer.
///
/// Completeness is established *before* the exit status is read. A run killed
/// at its deadline or cancelled has a non-zero status and an empty stderr,
/// which is also how a ref that does not exist yet looks; reading the status
/// first turned a timed-out listing into "nothing has been noted", and every
/// commit then showed as unverified instead of unexamined.
fn notes_listing(run: &BoundedRun, notes_ref: &str) -> Result<(String, bool), String> {
    // A truncated listing would report noted commits as unnoted, which
    // reads downstream as "this commit was never verified".
    if let Some(reason) = &run.incomplete {
        return Err(format!(
            "git notes list {} for {notes_ref}; \
             the set of noted commits would be incomplete",
            reason.describe()
        ));
    }
    if run.cancelled {
        return Err(format!("git notes list for {notes_ref} was cancelled"));
    }
    if !run.success {
        let stderr = String::from_utf8_lossy(&run.stderr).trim().to_string();
        // A missing ref is absence, not failure. Only a run that finished
        // can say so: this is the one empty-stderr non-zero exit that means it.
        if stderr.contains("Cannot load notes ref") || stderr.is_empty() {
            return Ok((String::new(), false));
        }
        return Err(format!("git notes list failed: {stderr}"));
    }
    Ok((String::from_utf8_lossy(&run.stdout).into_owned(), true))
}

/// The base a distance is measured against when the caller does not name one.
const DEFAULT_BASE: &str = "HEAD";

/// Resolves one revision to a commit sha, or says why it could not be.
///
/// Goes through [`resolve_revisions`] rather than spelling out its own git
/// call. That path sends revisions on *stdin*, so nothing a caller passes ever
/// reaches an argument list where git could read it as an option or a
/// pathspec, and it already owns the blank, over-long and control-character
/// guards. A one-element batch costs exactly the subprocess a bespoke
/// `rev-parse` would have cost.
fn resolve_rev(repo: &Path, rev: &str) -> Result<String, String> {
    let one = [rev.to_string()];
    resolve_revisions(repo, &one, 1)
        .pop()
        .unwrap_or_else(|| Err(format!("git cat-file answered nothing for {rev:?}")))
}

/// Resolves the base a distance is measured against.
///
/// `None` means the caller did not name a base, which is documented to mean
/// [`DEFAULT_BASE`]. `Some("")` is not that: it is a base the caller *did*
/// name and git cannot resolve. `unwrap_or` fires only on `None`, so an empty
/// string arrived as the default and then as the empty half of a `sha..`
/// range — which git also reads as `sha..HEAD`, answering a measured number
/// for a request that named no measurable base.
fn resolve_base(repo: &Path, base_branch: Option<&str>) -> Result<String, String> {
    let base = base_branch.unwrap_or(DEFAULT_BASE);
    resolve_rev(repo, base)
        .map_err(|reason| format!("not measured: base {base:?} could not be resolved: {reason}"))
}

/// Measures `commit_sha` against `base`, exactly as [`compute_freshness`] does.
///
/// Both ends are object names git itself produced, and the argument list is
/// closed with `--`. Neither is tidiness. An unresolved revision reaches
/// `rev-list` as argv, where the empty string builds the range `..HEAD` —
/// which git resolves to `HEAD..HEAD` and answers `0` with a zero exit status,
/// the strongest freshness this type can express, for a commit nobody named.
/// Resolving first leaves nothing in the range for git to reinterpret, and
/// `--` leaves nothing after it that git could read as a path.
fn measure_distance(repo: &Path, commit_sha: &str, base: &str) -> (Option<u32>, String) {
    let range = format!("{commit_sha}..{base}");
    match git_captured(repo, &["rev-list", "--count", &range, "--"]) {
        Err(e) => (
            None,
            format!("could not run git rev-list: {e}", e = e.message()),
        ),
        Ok(run) if !run.success => (
            None,
            format!(
                "git rev-list {range} failed: {}",
                String::from_utf8_lossy(&run.stderr).trim()
            ),
        ),
        Ok(run) => {
            let text = String::from_utf8_lossy(&run.stdout).trim().to_string();
            match text.parse::<u32>() {
                Ok(n) => (Some(n), String::new()),
                Err(_) => (None, format!("git rev-list returned {text:?}, not a count")),
            }
        }
    }
}

/// The complete stdout of a git command that must exit zero, or why not.
///
/// A prefix of a stream cut at the output cap is an error here, never a
/// shorter answer: every caller below interprets the whole text.
fn git_complete_text(repo: &Path, args: &[&str], label: &str) -> Result<String, CommandError> {
    let run = git_captured(repo, args)?.require_complete(label)?;
    if !run.success {
        return Err(format!(
            "{label} failed: {}",
            String::from_utf8_lossy(&run.stderr).trim()
        )
        .into());
    }
    Ok(String::from_utf8_lossy(&run.stdout).into_owned())
}

/// `(ahead, behind)` of `commit` against `base`: one
/// `rev-list --left-right --count commit...base`.
fn left_right_count(repo: &Path, commit: &str, base: &str) -> Result<(u32, u32), CommandError> {
    if let Some((ahead, behind)) = crate::engine::gix_pool::ahead_behind_revs(repo, commit, base)? {
        if let (Ok(ahead), Ok(behind)) = (u32::try_from(ahead), u32::try_from(behind)) {
            return Ok((ahead, behind));
        }
    }
    let range = format!("{commit}...{base}");
    let text = git_complete_text(
        repo,
        &["rev-list", "--left-right", "--count", &range, "--"],
        "git rev-list --left-right --count",
    )?;
    let mut fields = text.split_whitespace().map(str::parse::<u32>);
    match (fields.next(), fields.next(), fields.next()) {
        (Some(Ok(ahead)), Some(Ok(behind)), None) => Ok((ahead, behind)),
        _ => Err(format!(
            "git rev-list --left-right --count returned {:?}, not two counts",
            text.trim()
        )
        .into()),
    }
}

pub(crate) fn is_shallow(repo: &Path) -> Result<bool, CommandError> {
    git_complete_text(
        repo,
        &["rev-parse", "--is-shallow-repository"],
        "git rev-parse --is-shallow-repository",
    )
    .map(|text| text.trim() == "true")
}

/// Where `commit` sits relative to `base` (both object names git produced).
///
/// Reachability is `merge-base --is-ancestor`, the same check the review gate
/// uses ([`crate::harness::review::contains`]), where exit 1 is the answer
/// "no" and any other failure is an error rather than a "no". The counts come
/// from one `rev-list --left-right --count`. The two must agree (`ahead == 0`
/// exactly when the commit is reachable); a disagreement is reported
/// unmeasured rather than picking a side.
fn base_relation(repo: &Path, commit: &str, base: &str) -> BaseRelation {
    let unmeasured = |reason: String| BaseRelation {
        base_oid: Some(base.to_string()),
        ..BaseRelation::unmeasured(reason)
    };
    let reachable = match crate::harness::review::contains(repo, base, commit) {
        Ok(reachable) => reachable,
        Err(reason) => {
            return unmeasured(format!("not measured: {reason}", reason = reason.message()))
        }
    };
    let (ahead, behind) = match left_right_count(repo, commit, base) {
        Ok(counts) => counts,
        Err(reason) => {
            return unmeasured(format!("not measured: {reason}", reason = reason.message()))
        }
    };
    if reachable != (ahead == 0) {
        return unmeasured(format!(
            "not measured: git disagrees with itself (is-ancestor {reachable}, {ahead} commits ahead)"
        ));
    }
    if !reachable {
        // Not reachable in a shallow clone may only be history that was never
        // fetched, so no "no" is given there.
        match is_shallow(repo) {
            Ok(false) => {}
            Ok(true) => {
                return unmeasured(
                    "not measured: this is a shallow clone, so a commit that is not reachable \
                     from the base may only be missing history"
                        .to_string(),
                )
            }
            Err(reason) => {
                return unmeasured(format!("not measured: {reason}", reason = reason.message()))
            }
        }
    }
    let merge_base = if reachable {
        Some(commit.to_string())
    } else {
        match git_captured(repo, &["merge-base", commit, base]) {
            Ok(run) if run.success && run.incomplete.is_none() => {
                Some(String::from_utf8_lossy(&run.stdout).trim().to_string())
            }
            // Exit 1 with nothing on stderr is "no common ancestor".
            Ok(run) if run.status_code == 1 && run.stderr.is_empty() && !run.cancelled => None,
            Ok(run) => {
                return unmeasured(format!(
                    "not measured: git merge-base failed: {}",
                    String::from_utf8_lossy(&run.stderr).trim()
                ))
            }
            Err(reason) => {
                return unmeasured(format!("not measured: {reason}", reason = reason.message()))
            }
        }
    };
    BaseRelation {
        landed_on_base: Some(reachable),
        base_oid: Some(base.to_string()),
        merge_base,
        ahead: Some(ahead),
        behind: Some(behind),
        base_relation_reason: String::new(),
    }
}

/// How a commit reached the base.
#[derive(Debug, Clone, Copy, Serialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum LandedVia {
    /// Reachable from the base through its own first-parent line: the base
    /// moved forward over it.
    Ff,
    /// Reachable only through a merge commit that joined it to the base.
    Merge,
    /// Not reachable, but one base commit carries the same patch as the
    /// whole of the commit's work since the fork (a squash merge). A
    /// one-commit branch cherry-picked onto the base is the same patch and
    /// reads as this too: the two cannot be told apart.
    Squash,
    /// Not reachable, but every commit's patch is already on the base under a
    /// different id (a rebase merge or cherry-picks).
    Rebase,
    /// Not reachable and no patch matches, but merging the commit into the
    /// base changes nothing: its content is already there (a squash or a
    /// rebase whose content was edited on the way in, and no later edit
    /// touched it). No single base commit is named.
    Tree,
}

/// Why `landed` is null, or why part of a positive answer is missing, as a
/// code a caller can branch on. `error` carries the same fact in words.
#[derive(Debug, Clone, Copy, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum LandedReason {
    /// The repository is a partial clone: the comparisons below read blobs,
    /// and git would fetch a missing one from the remote. Nothing was run.
    PartialCloneFetchRequired,
    /// The search for a squash commit is bounded and the base is longer than
    /// the bound, so absence in the part searched proves nothing.
    SearchDepthExceeded,
    /// A shallow clone: a commit that is not reachable may only be history
    /// that was never fetched.
    ShallowClone,
    /// The commit or the base does not name a commit here.
    Unresolvable,
    /// Reachability could not be measured for another reason.
    NotMeasured,
    /// The work is neither found on the base nor provably absent: its content
    /// was edited on the way in (or conflicts with what followed), and a
    /// content comparison cannot tell those apart.
    ContentNotProvable,
    /// A git comparison could not run: the spawn gate refused it, it hit its
    /// deadline, or the installed git lacks `merge-tree --write-tree`.
    ComparisonFailed,
    /// The commit shares no history with the base, no patch of it is on the
    /// base and its tree is not the tree of any base commit searched: it may
    /// have been imported under other ids, so absence is not provable.
    UnrelatedHistory,
}

/// Where `landed_at` came from.
#[derive(Debug, Clone, Copy, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum LandedAtSource {
    /// The base branch's own reflog.
    Reflog,
    /// The committer date of the landing commit, for a base that has no reflog
    /// of its own (a detached HEAD, a tag, a raw commit id). For a fast-forward
    /// this is when the commit was made, which can be well before it landed.
    CommitDate,
}

/// The answer of [`landed`].
#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct Landed {
    /// The commit asked about, as the caller spelled it.
    pub commit: String,
    /// The base commit it was judged against, when the base resolved.
    pub base_oid: Option<String>,
    /// True when the commit's work is on the base, false only when its
    /// absence is provable, `None` otherwise (see `reason` and `error`).
    pub landed: Option<bool>,
    pub via: Option<LandedVia>,
    /// The base commit that brought it in: the merge commit for `merge`, the
    /// squash commit for `squash`. `None` for the other routes.
    pub merge_commit: Option<String>,
    /// Unix seconds at which the base first contained the landing; `None`
    /// with `landed_at_reason` when it cannot be said.
    pub landed_at: Option<i64>,
    pub landed_at_source: Option<LandedAtSource>,
    pub landed_at_reason: String,
    /// True when a revert commit naming the landing is found in the base's
    /// history after it (and not itself reverted again). Found by the message
    /// `git revert` writes, never inferred from content: a `merge -s ours`
    /// reads as landed and not reverted. `None` when the search could not run,
    /// or when the landing is not one commit that could be searched for.
    pub reverted: Option<bool>,
    pub reverted_by: Option<String>,
    pub reverted_reason: String,
    pub reason: Option<LandedReason>,
    /// Empty when everything asked was established. With `landed: null` it is
    /// why; with `landed: true` it is why `via` is missing.
    pub error: String,
}

impl Landed {
    fn unknown(
        commit: &str,
        base_oid: Option<String>,
        reason: LandedReason,
        error: impl Into<String>,
    ) -> Self {
        Self {
            commit: commit.to_string(),
            base_oid,
            landed: None,
            via: None,
            merge_commit: None,
            landed_at: None,
            landed_at_source: None,
            landed_at_reason: String::new(),
            reverted: None,
            reverted_by: None,
            reverted_reason: String::new(),
            reason: Some(reason),
            error: error.into(),
        }
    }
}

/// Newest reflog entries read to place a landing in time.
const REFLOG_WINDOW: usize = 1_000;

/// Base commits past the fork whose patches are searched for a squash. A base
/// longer than this is searched only in its newest part, and an empty search
/// is then `search_depth_exceeded`, never `landed: false`.
const SQUASH_SEARCH_COMMITS: usize = 1_000;

/// The whole content comparison (`merge-tree` in a quarantine) gets this long.
const TREE_ROUTE_BUDGET: Duration = Duration::from_secs(60);

/// A revert of a revert of a revert...: the chain is followed this far.
const REVERT_CHAIN_LIMIT: usize = 4;

/// Commits of one landing searched for a revert (a long rebase carries one
/// per commit).
const REVERT_TARGET_LIMIT: usize = 64;

/// How a reachable `sha` is on the base, and the base commit to place in time.
struct Reachable {
    via: LandedVia,
    merge_commit: Option<String>,
    landing: String,
}

/// `merge` when the oldest commit on the base's first-parent line that
/// descends from `sha` is a merge whose first parent is not `sha` (the branch
/// came in through a second parent), `ff` when the base's own line runs
/// through `sha`. Merge-commit ancestry is decided before fast-forward: a
/// non-tip commit of a `--no-ff` branch is on the base's first-parent line
/// only through the merge.
fn reachable_route(repo: &Path, sha: &str, base: &str) -> Result<Reachable, CommandError> {
    let ff = || Reachable {
        via: LandedVia::Ff,
        merge_commit: None,
        landing: sha.to_string(),
    };
    if sha == base {
        return Ok(ff());
    }
    let range = format!("{sha}..{base}");
    // `--first-parent` and `--ancestry-path` do not compose (the path is
    // pruned along first parents only, which loses a commit that is reachable
    // through a second parent), so the two are asked separately: every
    // descendant of `sha` on the way to the base, and the base's first-parent
    // line since `sha`.
    let descendants: std::collections::HashSet<String> = git_complete_text(
        repo,
        &["rev-list", "--ancestry-path", &range, "--"],
        "git rev-list --ancestry-path",
    )?
    .lines()
    .map(|line| line.trim().to_string())
    .collect();
    let line = git_complete_text(
        repo,
        &["rev-list", "--first-parent", &range, "--"],
        "git rev-list --first-parent",
    )?;
    // Newest first: the descendants form a prefix of the line, and the last
    // of them is the oldest base commit that contains `sha`.
    let Some(joined) = line
        .lines()
        .map(str::trim)
        .take_while(|oid| descendants.contains(*oid))
        .last()
    else {
        return Err(format!(
            "{sha} is reachable from {base} but no commit on its first-parent line descends from it"
        )
        .into());
    };
    let parents = git_complete_text(
        repo,
        &["rev-list", "--parents", "--max-count=1", joined, "--"],
        "git rev-list --parents",
    )?;
    let first_parent = parents.split_whitespace().nth(1);
    if first_parent == Some(sha) {
        Ok(ff())
    } else {
        Ok(Reachable {
            via: LandedVia::Merge,
            merge_commit: Some(joined.to_string()),
            landing: joined.to_string(),
        })
    }
}

/// What a patch search over the base found.
enum Search {
    Found(String),
    /// Searched everything it covers; nothing matched.
    Absent,
    /// Matched nothing in the newest [`SQUASH_SEARCH_COMMITS`] commits, and
    /// the base has more.
    Incomplete,
}

/// The base commit whose patch equals the whole of `commit`'s work since
/// `merge_base`: the commit a squash merge made.
fn squash_commit(
    repo: &Path,
    merge_base: &str,
    commit: &str,
    base: &str,
) -> Result<Search, CommandError> {
    let patch_id = |bytes: &[u8]| -> Result<Vec<(String, String)>, CommandError> {
        let run = git_captured_with_stdin(repo, &["patch-id", "--stable"], bytes)?
            .require_complete("git patch-id")?;
        if !run.success {
            return Err(format!(
                "git patch-id failed: {}",
                String::from_utf8_lossy(&run.stderr).trim()
            )
            .into());
        }
        Ok(String::from_utf8_lossy(&run.stdout)
            .lines()
            .filter_map(|line| {
                let mut fields = line.split_whitespace();
                Some((fields.next()?.to_string(), fields.next()?.to_string()))
            })
            .collect())
    };
    let own = git_captured(
        repo,
        &[
            "diff",
            "--no-color",
            "--no-ext-diff",
            // A repository's `diff.<driver>.textconv` is a program it names,
            // and its cache writes objects and a notes ref.
            "--no-textconv",
            merge_base,
            commit,
            "--",
        ],
    )?
    .require_complete("git diff")?;
    if !own.success || own.stdout.is_empty() {
        return Ok(Search::Absent);
    }
    let Some((wanted, _)) = patch_id(&own.stdout)?.into_iter().next() else {
        return Ok(Search::Absent);
    };
    let range = format!("{merge_base}..{base}");
    let counted = git_complete_text(
        repo,
        &["rev-list", "--count", "--no-merges", &range, "--"],
        "git rev-list --count",
    )?;
    let candidates: usize = counted
        .trim()
        .parse()
        .map_err(|_| format!("git rev-list --count returned {:?}", counted.trim()))?;
    if candidates == 0 {
        return Ok(Search::Absent);
    }
    // `--max-count` keeps the *newest* commits; a squash further down is not
    // in the window, which `candidates` says.
    let max = format!("--max-count={SQUASH_SEARCH_COMMITS}");
    let log = git_captured(
        repo,
        &[
            "log",
            "-p",
            "--no-color",
            "--no-ext-diff",
            "--no-textconv",
            "--no-merges",
            "--reverse",
            &max,
            &range,
            "--",
        ],
    )?
    .require_complete("git log -p")?;
    if !log.success {
        return Err(format!(
            "git log -p failed: {}",
            String::from_utf8_lossy(&log.stderr).trim()
        )
        .into());
    }
    Ok(
        match patch_id(&log.stdout)?
            .into_iter()
            .find(|(id, _)| *id == wanted)
        {
            Some((_, commit)) => Search::Found(commit),
            None if candidates > SQUASH_SEARCH_COMMITS => Search::Incomplete,
            None => Search::Absent,
        },
    )
}

/// True when every commit of `sha` not on `base` has its patch on the base
/// under another id (`git cherry`: all `-`), and there is at least one.
fn is_rebased(repo: &Path, sha: &str, base: &str) -> Result<bool, CommandError> {
    let text = git_complete_text(repo, &["cherry", base, sha], "git cherry")?;
    let mut lines = text.lines().peekable();
    Ok(lines.peek().is_some() && lines.all(|line| line.starts_with('-')))
}

/// The base's commits whose patches `sha`'s commits were rebased into
/// (`rev-list --cherry-mark`: the `=` rows of the base side).
fn rebase_equivalents(repo: &Path, sha: &str, base: &str) -> Result<Vec<String>, CommandError> {
    let range = format!("{sha}...{base}");
    let text = git_complete_text(
        repo,
        &[
            "rev-list",
            "--cherry-mark",
            "--right-only",
            "--no-merges",
            &range,
            "--",
        ],
        "git rev-list --cherry-mark",
    )?;
    Ok(text
        .lines()
        .filter_map(|line| line.strip_prefix('='))
        .map(|oid| oid.trim().to_string())
        .collect())
}

/// What merging `sha` into `base` says about its content.
enum TreeRoute {
    /// The merge changes nothing: every change of `sha` is already on the base.
    Present,
    /// The merge is clean and adds something: some change of `sha` is not on
    /// the base.
    Absent,
    /// The merge conflicts: the content was edited on the way in, or what
    /// followed overlaps it.
    Conflicted,
    Failed(String),
}

/// Merges in a quarantined object directory (owner decision 2): the merged
/// trees git writes never reach the repository.
fn tree_route(repo: &Path, sha: &str, base: &str) -> TreeRoute {
    let deadline = Instant::now() + TREE_ROUTE_BUDGET;
    let quarantine = match ObjectQuarantine::new(repo) {
        Ok(quarantine) => quarantine,
        Err(e) => return TreeRoute::Failed(e.to_string()),
    };
    match quarantine.merge_tree(repo, base, sha, deadline) {
        Ok(MergeOutcome::Clean { tree }) => {
            let base_tree = git_complete_text(
                repo,
                &["rev-parse", &format!("{base}^{{tree}}")],
                "git rev-parse",
            );
            match base_tree {
                Ok(text) if text.trim() == tree => TreeRoute::Present,
                Ok(_) => TreeRoute::Absent,
                Err(e) => TreeRoute::Failed(e.into_message()),
            }
        }
        Ok(MergeOutcome::Conflicted { .. }) => TreeRoute::Conflicted,
        Err(e) => TreeRoute::Failed(e.to_string()),
    }
}

/// Whether `commit` and `merge_base` have the same tree: nothing to land.
fn has_no_content_to_land(
    repo: &Path,
    commit: &str,
    merge_base: &str,
) -> Result<bool, CommandError> {
    let text = git_complete_text(
        repo,
        &[
            "rev-parse",
            &format!("{commit}^{{tree}}"),
            &format!("{merge_base}^{{tree}}"),
        ],
        "git rev-parse",
    )?;
    let mut trees = text.lines();
    Ok(match (trees.next(), trees.next()) {
        (Some(a), Some(b)) => a == b,
        _ => false,
    })
}

/// The oldest revert commit naming `target` in the base's history after it,
/// found by the message `git revert` writes and by ancestry (`target..base`
/// restricted to descendants of `target`).
fn first_revert(repo: &Path, target: &str, base: &str) -> Result<Option<String>, CommandError> {
    let needle = format!("This reverts commit {target}");
    let range = format!("{target}..{base}");
    let text = git_complete_text(
        repo,
        &[
            "rev-list",
            "--ancestry-path",
            "--fixed-strings",
            "--grep",
            &needle,
            &range,
            "--",
        ],
        "git rev-list --grep",
    )?;
    // Newest first: the last row is the oldest revert.
    Ok(text
        .lines()
        .map(str::trim)
        .rfind(|line| !line.is_empty())
        .map(str::to_string))
}

/// `(reverted, reverted_by, reason)` for a landing made of `targets`.
///
/// A target is reverted when an odd number of reverts of reverts follows it:
/// a reland (the revert reverted) reads as not reverted.
fn revert_state(
    repo: &Path,
    base: &str,
    targets: &[String],
) -> (Option<bool>, Option<String>, String) {
    let mut failure: Option<String> = None;
    for target in targets.iter().take(REVERT_TARGET_LIMIT) {
        let mut current = target.clone();
        let mut first: Option<String> = None;
        let mut depth = 0;
        loop {
            match first_revert(repo, &current, base) {
                Ok(Some(_)) if depth >= REVERT_CHAIN_LIMIT => {
                    // The parity of a chain cut short is not the chain's.
                    return (
                        None,
                        None,
                        format!(
                            "revert_chain_exceeded: more than {REVERT_CHAIN_LIMIT} reverts of \
                             reverts follow this landing, so whether it ends reverted is not \
                             told"
                        ),
                    );
                }
                Ok(Some(revert)) => {
                    first.get_or_insert_with(|| revert.clone());
                    current = revert;
                    depth += 1;
                }
                Ok(None) => break,
                Err(e) => {
                    failure = Some(e.into_message());
                    break;
                }
            }
        }
        if depth % 2 == 1 {
            return (Some(true), first, String::new());
        }
    }
    if let Some(e) = failure {
        return (
            None,
            None,
            format!("the search for a revert could not run: {e}"),
        );
    }
    if targets.len() > REVERT_TARGET_LIMIT {
        return (
            None,
            None,
            format!(
                "the landing is {} commits and only the first {REVERT_TARGET_LIMIT} were searched \
                 for a revert",
                targets.len()
            ),
        );
    }
    (Some(false), None, String::new())
}

/// The full ref a base name stands for, when it is a branch the reflog can
/// speak for: `HEAD` means the branch it is on, never `HEAD`'s own reflog
/// (which records every checkout). `None` for a detached HEAD, a tag or a raw
/// commit id, which have no reflog of their own.
fn base_ref_name(repo: &Path, base_name: &str) -> Result<Option<String>, CommandError> {
    if base_name == "HEAD" {
        let run = git_captured(repo, &["symbolic-ref", "--quiet", "HEAD"])?;
        return match (run.success, run.status_code) {
            (true, _) => Ok(Some(
                String::from_utf8_lossy(&run.stdout).trim().to_string(),
            )),
            (false, 1) if !run.cancelled => Ok(None),
            _ => Err(format!(
                "git symbolic-ref failed: {}",
                String::from_utf8_lossy(&run.stderr).trim()
            )
            .into()),
        };
    }
    if base_name.starts_with('-') {
        return Ok(None);
    }
    // The base was resolved to a commit by git's own name lookup, so the ref
    // whose reflog speaks for it is the one that lookup picks (a tag wins over
    // a branch of the same name), asked of git rather than guessed.
    let run = git_captured(repo, &["rev-parse", "--symbolic-full-name", base_name])?;
    if !run.success || run.cancelled {
        return Err(format!(
            "git rev-parse --symbolic-full-name failed: {}",
            String::from_utf8_lossy(&run.stderr).trim()
        )
        .into());
    }
    let full = String::from_utf8_lossy(&run.stdout).trim().to_string();
    Ok((full.starts_with("refs/heads/") || full.starts_with("refs/remotes/")).then_some(full))
}

/// When the base first contained `target`, and from what.
struct Placement {
    at: Option<i64>,
    source: Option<LandedAtSource>,
    reason: String,
}

impl Placement {
    fn unplaced(reason: impl Into<String>) -> Self {
        Self {
            at: None,
            source: None,
            reason: reason.into(),
        }
    }
}

fn place_in_time(repo: &Path, base_name: &str, target: &str) -> Placement {
    match base_ref_name(repo, base_name) {
        Err(reason) => Placement::unplaced(reason.into_message()),
        Ok(Some(full_ref)) => reflog_landed_at(repo, &full_ref, target),
        Ok(None) => match git_complete_text(
            repo,
            &["show", "--no-patch", "--format=%ct", target, "--"],
            "git show",
        ) {
            Ok(text) => match text.trim().parse() {
                Ok(at) => Placement {
                    at: Some(at),
                    source: Some(LandedAtSource::CommitDate),
                    reason: format!(
                        "{base_name:?} has no reflog of its own; this is the committer date of the \
                         landing commit, which for a fast-forward is when it was made"
                    ),
                },
                Err(_) => Placement::unplaced(format!("git show answered {:?}", text.trim())),
            },
            Err(reason) => Placement::unplaced(reason.into_message()),
        },
    }
}

/// Unix seconds of the *first* reflog entry (oldest first) whose tip contains
/// `target`, for the newest [`REFLOG_WINDOW`] entries of `full_ref`.
///
/// Containment is asked of every entry at once (one `rev-list
/// --ancestry-path`), not by bisection: a base that moved backwards and
/// landed again is not monotonic, and the first entry is the answer. An entry
/// is only a landing when it is the commit itself or the previous entry did
/// not contain it; the oldest entry already containing it says the landing
/// predates the log (an expired reflog, a ref created after it, or entries
/// past the window), never a time.
fn reflog_landed_at(repo: &Path, full_ref: &str, target: &str) -> Placement {
    let window = format!("--max-count={}", REFLOG_WINDOW + 1);
    let text = match git_complete_text(
        repo,
        &[
            "reflog",
            "show",
            "--date=unix",
            "--format=%H%x09%gd",
            &window,
            full_ref,
            "--",
        ],
        "git reflog show",
    ) {
        Ok(text) => text,
        Err(reason) => {
            return Placement::unplaced(format!(
                "no reflog for {full_ref:?}: {reason}",
                reason = reason.message()
            ))
        }
    };
    let mut lines: Vec<&str> = text.lines().collect();
    // One more than the window was asked for: that extra row is how a log of
    // exactly the window is told from one that was cut.
    let truncated = lines.len() > REFLOG_WINDOW;
    if truncated {
        lines.pop();
    }
    // Oldest first.
    let entries: Vec<(&str, i64)> = lines
        .iter()
        .rev()
        .filter_map(|line| {
            let (oid, selector) = line.split_once('\t')?;
            let seconds = selector.split_once("@{")?.1.strip_suffix('}')?;
            Some((oid, seconds.parse().ok()?))
        })
        .collect();
    if entries.is_empty() {
        return Placement::unplaced(format!("the reflog of {full_ref:?} is empty"));
    }

    // Entries a repository no longer has (pruned) cannot be asked about.
    let mut unique: Vec<String> = Vec::new();
    for (oid, _) in &entries {
        if !unique.iter().any(|seen| seen == oid) {
            unique.push((*oid).to_string());
        }
    }
    let resolved: Vec<Option<String>> = resolve_revisions(repo, &unique, MAX_RESOLVED_PER_BATCH)
        .into_iter()
        .map(Result::ok)
        .collect();
    let present: Vec<&String> = unique
        .iter()
        .zip(&resolved)
        .filter_map(|(oid, found)| found.as_ref().map(|_| oid))
        .collect();
    let mut stdin = String::new();
    for oid in &present {
        stdin.push_str(oid);
        stdin.push('\n');
    }
    stdin.push('^');
    stdin.push_str(target);
    stdin.push('\n');
    let descendants: std::collections::HashSet<String> = match git_captured_with_stdin(
        repo,
        &["rev-list", "--ancestry-path", "--stdin"],
        stdin.as_bytes(),
    )
    .and_then(|run| run.require_complete("git rev-list --ancestry-path"))
    {
        Ok(run) if run.success => String::from_utf8_lossy(&run.stdout)
            .lines()
            .map(|line| line.trim().to_string())
            .collect(),
        Ok(run) => {
            return Placement::unplaced(format!(
                "could not place the landing in the reflog: {}",
                String::from_utf8_lossy(&run.stderr).trim()
            ))
        }
        Err(reason) => {
            return Placement::unplaced(format!(
                "could not place the landing in the reflog: {reason}",
                reason = reason.message()
            ))
        }
    };
    let contains = |oid: &str| oid == target || descendants.contains(oid);

    let Some(index) = entries.iter().position(|(oid, _)| contains(oid)) else {
        return Placement::unplaced(format!(
            "no entry of the reflog of {full_ref:?} contains the landing"
        ));
    };
    if index == 0 && (truncated || entries[0].0 != target) {
        return Placement::unplaced(if truncated {
            format!("the landing is older than the {REFLOG_WINDOW} newest reflog entries read")
        } else {
            format!(
                "the oldest entry of the reflog of {full_ref:?} already contains the landing: it \
                 predates the log (expired, or the ref was created later)"
            )
        });
    }
    Placement {
        at: Some(entries[index].1),
        source: Some(LandedAtSource::Reflog),
        reason: String::new(),
    }
}

/// Has `commit`'s work reached `base`, and how?
///
/// `false` is given only when absence is provable; everything else is `null`
/// with a `reason` code and an `error` in words. The checks run in this order:
///
/// 1. **Partial clone: refuse** (`partial_clone_fetch_required`) before any
///    command that could fetch a missing object from the remote.
/// 2. **Reachability** from the base ([`base_relation`]). Reachable commits
///    are `merge` when a merge commit joined them and `ff` when the base's own
///    line runs through them: merge-commit ancestry is decided first.
/// 3. **Squash** (one base commit with the patch of the whole branch) before
///    **rebase** (`git cherry`, every patch present under another id): a
///    squash of a one-commit branch is also a cherry-pick of it and must name
///    its commit. The squash search covers the newest
///    [`SQUASH_SEARCH_COMMITS`] base commits; a base longer than that makes an
///    empty search `search_depth_exceeded`, not absence.
/// 4. **Content** (`tree`): `git merge-tree --write-tree` of the commit into
///    the base, run in a quarantined object directory
///    ([`ObjectQuarantine`]) so nothing is written to the repository. A merge
///    that changes nothing means the content is there; a clean merge that adds
///    something means it is not (`false`, when the squash search was
///    complete); a conflict means the content was edited or overlapped, and
///    is `content_not_provable`.
///
/// A landing is then checked for a revert commit by ancestry, and placed in
/// time from the base branch's own reflog (never `HEAD`'s).
///
/// Writes nothing: no ref, index, working-tree file or object. A commit with
/// no history in common with the base has nothing to merge: its tree is looked
/// for among the base's commits (`tree`), and finding nothing is
/// `unrelated_history`, never `false`.
pub fn landed(repo_path: &str, commit: &str, base_branch: Option<&str>) -> Landed {
    // The second fence, independent of the partial-clone refusal below: every
    // git this answer spawns is told not to fetch a missing object.
    crate::engine::git_cli::without_lazy_fetch(|| landed_unfenced(repo_path, commit, base_branch))
}

/// The body of [`landed`], run with lazy fetch off.
fn landed_unfenced(repo_path: &str, commit: &str, base_branch: Option<&str>) -> Landed {
    let base_name = base_branch.unwrap_or(DEFAULT_BASE);
    let repo = match crate::engine::git_cli::validate_repo_git_safe(repo_path) {
        Ok(repo) => repo,
        Err(error) => {
            return Landed::unknown(
                commit,
                None,
                LandedReason::Unresolvable,
                error.into_message(),
            )
        }
    };
    match is_partial_clone(&repo) {
        Ok(false) => {}
        Ok(true) => {
            return Landed::unknown(
                commit,
                None,
                LandedReason::PartialCloneFetchRequired,
                "this repository is a partial clone: telling whether a commit's work is on the \
                 base reads file contents, and git would fetch missing ones from the remote; \
                 nothing was run",
            )
        }
        Err(reason) => {
            return Landed::unknown(
                commit,
                None,
                LandedReason::ComparisonFailed,
                format!(
                    "could not tell whether this is a partial clone, so nothing was run: {reason}",
                    reason = reason.message()
                ),
            )
        }
    }
    // Both ends are peeled to commits and resolved over stdin, so nothing the
    // caller passed reaches an argument list.
    let asked = [
        format!("{commit}^{{commit}}"),
        format!("{base_name}^{{commit}}"),
    ];
    let mut resolved = resolve_revisions(&repo, &asked, MAX_RESOLVED_PER_BATCH).into_iter();
    let unresolved = |base_oid: Option<String>, error: String| {
        Landed::unknown(commit, base_oid, LandedReason::Unresolvable, error)
    };
    let sha = match resolved.next() {
        Some(Ok(sha)) => sha,
        Some(Err(reason)) => return unresolved(None, format!("commit {commit:?}: {reason}")),
        None => return unresolved(None, "git cat-file answered nothing".to_string()),
    };
    let base = match resolved.next() {
        Some(Ok(base)) => base,
        Some(Err(reason)) => return unresolved(None, format!("base {base_name:?}: {reason}")),
        None => return unresolved(None, "git cat-file answered nothing".to_string()),
    };

    let relation = base_relation(&repo, &sha, &base);
    let Some(reachable) = relation.landed_on_base else {
        let reason = match is_shallow(&repo) {
            Ok(true) => LandedReason::ShallowClone,
            _ => LandedReason::NotMeasured,
        };
        return Landed::unknown(commit, Some(base), reason, relation.base_relation_reason);
    };

    let mut answer = Landed {
        landed: Some(true),
        reason: None,
        ..Landed::unknown(commit, Some(base.clone()), LandedReason::NotMeasured, "")
    };
    // What the landing was made of, for the revert search and the reflog.
    let mut revert_targets: Vec<String> = vec![sha.clone()];
    let mut place: Option<String> = None;

    if reachable {
        match reachable_route(&repo, &sha, &base) {
            Ok(route) => {
                answer.via = Some(route.via);
                answer.merge_commit = route.merge_commit;
                if route.via == LandedVia::Merge {
                    // A revert names the commit it undoes: the merge when the
                    // whole merge was reverted, the asked commit when only it
                    // was.
                    revert_targets = vec![route.landing.clone(), sha.clone()];
                }
                place = Some(route.landing);
            }
            Err(reason) => {
                answer.reason = Some(LandedReason::ComparisonFailed);
                answer.error = format!(
                    "landed, but how was not determined: {reason}",
                    reason = reason.message()
                );
                revert_targets.clear();
            }
        }
    } else {
        match unreachable_landing(&repo, &sha, &base, relation.merge_base.as_deref()) {
            Unreachable::Landed {
                via,
                landing,
                revert_targets: targets,
            } => {
                answer.via = Some(via);
                answer.merge_commit.clone_from(&landing);
                place = landing;
                revert_targets = targets;
            }
            Unreachable::Absent => {
                answer.landed = Some(false);
                revert_targets.clear();
            }
            Unreachable::Unknown { reason, error } => {
                answer.landed = None;
                answer.reason = Some(reason);
                answer.error = error;
                revert_targets.clear();
            }
        }
    }

    if answer.landed != Some(true) {
        return answer;
    }
    if revert_targets.is_empty() {
        answer.reverted_reason = "not searched: the landing commit was not determined".to_string();
    } else {
        let (reverted, by, reason) = revert_state(&repo, &base, &revert_targets);
        answer.reverted = reverted;
        answer.reverted_by = by;
        answer.reverted_reason = reason;
    }
    match place {
        Some(target) => {
            let placement = place_in_time(&repo, base_name, &target);
            answer.landed_at = placement.at;
            answer.landed_at_source = placement.source;
            answer.landed_at_reason = placement.reason;
        }
        None => {
            answer.landed_at_reason = match answer.via {
                Some(LandedVia::Rebase) => "not determined: a rebase landing has no single base \
                                            commit to place in the reflog"
                    .to_string(),
                Some(LandedVia::Tree) => "not determined: a content landing has no base commit \
                                          to place in the reflog"
                    .to_string(),
                _ => "not determined: the landing commit was not found".to_string(),
            };
        }
    }
    answer
}

/// What [`unreachable_landing`] concluded about a commit not reachable from
/// the base.
enum Unreachable {
    Landed {
        via: LandedVia,
        /// The single base commit that carries it (squash), when there is one.
        landing: Option<String>,
        revert_targets: Vec<String>,
    },
    Absent,
    Unknown {
        reason: LandedReason,
        error: String,
    },
}

fn unreachable_landing(
    repo: &Path,
    sha: &str,
    base: &str,
    merge_base: Option<&str>,
) -> Unreachable {
    let failed = |what: &str, reason: CommandError| Unreachable::Unknown {
        reason: LandedReason::ComparisonFailed,
        error: format!(
            "could not tell whether the base already holds this work: {what}: {}",
            reason.message()
        ),
    };
    let mut squash_incomplete = false;
    if let Some(fork) = merge_base {
        match squash_commit(repo, fork, sha, base) {
            Ok(Search::Found(commit)) => {
                return Unreachable::Landed {
                    via: LandedVia::Squash,
                    landing: Some(commit.clone()),
                    revert_targets: vec![commit],
                }
            }
            Ok(Search::Absent) => {}
            Ok(Search::Incomplete) => squash_incomplete = true,
            Err(reason) => return failed("patch comparison", reason),
        }
    }
    // Every patch matched comes before "nothing to land": a net-empty branch
    // that was cherry-picked commit by commit did land.
    match is_rebased(repo, sha, base) {
        Ok(true) => {
            return Unreachable::Landed {
                via: LandedVia::Rebase,
                landing: None,
                revert_targets: rebase_equivalents(repo, sha, base).unwrap_or_default(),
            }
        }
        Ok(false) => {}
        Err(reason) => return failed("git cherry", reason),
    }
    let Some(fork) = merge_base else {
        return unrelated_landing(repo, sha, base);
    };
    // A commit whose tree is its fork's adds nothing, and no commit of it is on
    // the base: there is nothing to land, which is absence.
    match has_no_content_to_land(repo, sha, fork) {
        Ok(true) => return Unreachable::Absent,
        Ok(false) => {}
        Err(reason) => return failed("tree comparison", reason),
    }
    match tree_route(repo, sha, base) {
        TreeRoute::Present => Unreachable::Landed {
            via: LandedVia::Tree,
            landing: None,
            revert_targets: Vec::new(),
        },
        _ if squash_incomplete => Unreachable::Unknown {
            reason: LandedReason::SearchDepthExceeded,
            error: format!(
                "the base has more than {SQUASH_SEARCH_COMMITS} commits since the fork, so a \
                 squash landing further down was not searched for, and the content comparison did \
                 not find the work on the base"
            ),
        },
        // A clean merge that adds something says part of the work is not on the
        // base *as it is now*. It proves the work never landed only when the
        // base's history since the fork never touched a path the branch
        // changed: otherwise it may have landed (edited) and been removed or
        // rewritten since.
        TreeRoute::Absent => match base_touched_branch_paths(repo, fork, sha, base) {
            Ok(Touched::No) => Unreachable::Absent,
            Ok(Touched::Yes) => Unreachable::Unknown {
                reason: LandedReason::ContentNotProvable,
                error: "no merge, squash or rebase of this work was found and merging it adds \
                        content, but the base changed some of the same paths since the fork, so \
                        the work may have landed edited and been changed or removed since"
                    .to_string(),
            },
            Ok(Touched::TooDeep) => Unreachable::Unknown {
                reason: LandedReason::SearchDepthExceeded,
                error: format!(
                    "the base has more than {SQUASH_SEARCH_COMMITS} commits since the fork, so \
                     whether it changed the branch's paths was not searched"
                ),
            },
            Err(reason) => failed("path comparison", reason),
        },
        TreeRoute::Conflicted => Unreachable::Unknown {
            reason: LandedReason::ContentNotProvable,
            error: "no merge, squash or rebase of this work was found, and merging it into the \
                    base conflicts: its content may have been edited on the way in, so it cannot \
                    be shown present or absent"
                .to_string(),
        },
        TreeRoute::Failed(reason) => failed("content comparison", reason.into()),
    }
}

/// A commit with no history in common with the base: there is no merge to run.
/// Its tree is looked for among the newest [`SQUASH_SEARCH_COMMITS`] base
/// commits (an import of a snapshot lands as exactly that tree); no match is
/// null, because the content may have come in under other ids.
fn unrelated_landing(repo: &Path, sha: &str, base: &str) -> Unreachable {
    let failed = |reason: CommandError| Unreachable::Unknown {
        reason: LandedReason::ComparisonFailed,
        error: format!(
            "could not tell whether the base already holds this work: {}",
            reason.message()
        ),
    };
    let tree = match git_complete_text(
        repo,
        &["rev-parse", &format!("{sha}^{{tree}}")],
        "git rev-parse",
    ) {
        Ok(text) => text.trim().to_string(),
        Err(reason) => return failed(reason),
    };
    let max = format!("--max-count={}", SQUASH_SEARCH_COMMITS + 1);
    let trees = match git_complete_text(repo, &["log", "--format=%T", &max, base, "--"], "git log")
    {
        Ok(text) => text,
        Err(reason) => return failed(reason),
    };
    let searched: Vec<&str> = trees.lines().map(str::trim).collect();
    if searched
        .iter()
        .take(SQUASH_SEARCH_COMMITS)
        .any(|t| *t == tree)
    {
        return Unreachable::Landed {
            via: LandedVia::Tree,
            landing: None,
            revert_targets: Vec::new(),
        };
    }
    if searched.len() > SQUASH_SEARCH_COMMITS {
        return Unreachable::Unknown {
            reason: LandedReason::SearchDepthExceeded,
            error: format!(
                "this commit has no history in common with the base, and the base has more than \
                 {SQUASH_SEARCH_COMMITS} commits, so its tree was not searched for in all of them"
            ),
        };
    }
    Unreachable::Unknown {
        reason: LandedReason::UnrelatedHistory,
        error: "this commit has no history in common with the base, and no patch or tree of the \
                base matches it: it may have been imported under other ids, so it cannot be \
                shown absent"
            .to_string(),
    }
}

/// Whether the base's history since `fork` touched any path the branch changed.
enum Touched {
    Yes,
    No,
    TooDeep,
}

/// Paths changed by `sha` since `fork` against paths changed by any commit of
/// `fork..base` (renames split into their delete and add, merges counted
/// against every parent). Bounded to the newest [`SQUASH_SEARCH_COMMITS`]
/// commits: a longer history is `TooDeep`, never `No`.
fn base_touched_branch_paths(
    repo: &Path,
    fork: &str,
    sha: &str,
    base: &str,
) -> Result<Touched, CommandError> {
    let own = git_complete_text(
        repo,
        &[
            "diff",
            "--name-only",
            "--no-renames",
            "--no-ext-diff",
            "--no-textconv",
            fork,
            sha,
            "--",
        ],
        "git diff --name-only",
    )?;
    let branch_paths: std::collections::HashSet<&str> = own.lines().collect();
    let range = format!("{fork}..{base}");
    let max = format!("--max-count={}", SQUASH_SEARCH_COMMITS + 1);
    let log = git_complete_text(
        repo,
        &[
            "log",
            "--name-only",
            "--no-renames",
            "--no-ext-diff",
            "--no-textconv",
            "-m",
            "--format=%x01",
            &max,
            &range,
            "--",
        ],
        "git log --name-only",
    )?;
    let commits = log.lines().filter(|line| *line == "\u{1}").count();
    if log
        .lines()
        .any(|line| !line.is_empty() && line != "\u{1}" && branch_paths.contains(line))
    {
        return Ok(Touched::Yes);
    }
    Ok(if commits > SQUASH_SEARCH_COMMITS {
        Touched::TooDeep
    } else {
        Touched::No
    })
}

/// Freshness for many revisions, in one pass.
///
/// Answers one entry per input, in input order, so a caller can zip the result
/// straight onto its own rows.
///
/// # Why unnoted commits are *unmeasured*, not measured
///
/// A commit carrying no provenance note has nothing to be fresh *about*: there
/// is no verification whose age could decay. Measuring its distance anyway
/// would spend a subprocess to produce a number the badge cannot use, and —
/// worse — would put a confident `distance: Some(0)` on a commit nobody ever
/// verified. Those entries come back with `distance: None` and a reason saying
/// so, which is what they are.
pub fn freshness_batch(
    repo_path: &str,
    revisions: &[String],
    base_branch: Option<&str>,
) -> Vec<ProvenanceFreshness> {
    freshness_batch_within(repo_path, revisions, base_branch, MAX_MEASURED_PER_BATCH)
}

/// [`freshness_batch`] with an explicit measurement budget.
///
/// Exists so the budget's behaviour is testable at a size a test can actually
/// build. A cap that only engages at 256 commits is a cap nothing ever
/// exercises, and an unexercised cap is how a truncated answer comes to be
/// presented as a complete one.
pub fn freshness_batch_within(
    repo_path: &str,
    revisions: &[String],
    base_branch: Option<&str>,
    budget: usize,
) -> Vec<ProvenanceFreshness> {
    let repo = match crate::engine::git_cli::validate_repo_git_safe(repo_path) {
        Ok(repo) => repo,
        Err(e) => {
            return revisions
                .iter()
                .map(|rev| ProvenanceFreshness::unexamined(rev.clone(), e.message().to_string()))
                .collect()
        }
    };
    freshness_rows(&repo, revisions, base_branch, budget, Unnoted::Skip)
}

/// What a row does with a commit that carries no provenance note.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Unnoted {
    /// Answer it unmeasured: the branch and pull-request lists badge many
    /// rows, and a commit nobody verified has no verification to decay.
    Skip,
    /// Measure it anyway: one commit is in front of the reader, and "how far
    /// has the base moved since this" is a fair question either way.
    Measure,
}

/// Resolves `revisions` and the base in one `git cat-file` when the batch has
/// room for one more line, which it does for every request short of the
/// resolution cap.
fn resolve_with_base(
    repo: &Path,
    revisions: &[String],
    base_branch: Option<&str>,
) -> (Vec<Result<String, String>>, Result<String, String>) {
    if revisions.len() >= MAX_RESOLVED_PER_BATCH {
        return (
            resolve_revisions(repo, revisions, MAX_RESOLVED_PER_BATCH),
            resolve_base(repo, base_branch),
        );
    }
    let base_name = base_branch.unwrap_or(DEFAULT_BASE);
    let mut asked = revisions.to_vec();
    asked.push(base_name.to_string());
    let mut answers = resolve_revisions(repo, &asked, MAX_RESOLVED_PER_BATCH);
    let base = answers
        .pop()
        .unwrap_or_else(|| Err(format!("git cat-file answered nothing for {base_name:?}")))
        .map_err(|reason| {
            format!("not measured: base {base_name:?} could not be resolved: {reason}")
        });
    (answers, base)
}

/// The rows both [`compute_freshness`] and [`freshness_batch`] answer with:
/// each measured against the base, then given the session the ledger ties it
/// to ([`attach_sessions`]).
fn freshness_rows(
    repo: &Path,
    revisions: &[String],
    base_branch: Option<&str>,
    budget: usize,
    unnoted: Unnoted,
) -> Vec<ProvenanceFreshness> {
    let rows = measured_rows(repo, revisions, base_branch, budget, unnoted);
    attach_sessions(repo, rows)
}

/// A full object id: the only spelling the ledger's `after_ref` holds, so a
/// row for a name that did not resolve is not looked up.
fn is_object_id(text: &str) -> bool {
    matches!(text.len(), 40 | 64) && text.bytes().all(|b| b.is_ascii_hexdigit())
}

/// Longest command text kept as a session's `summary`.
const SUMMARY_COMMAND_CHARS: usize = 120;

/// Sets each row's `session` and `session_basis`: a session note wins (it is a
/// record, not an inference), then plain-Git `Waylode-Session` / `Waylode-Actor`
/// commit trailers, otherwise the ledger's link for the commit.
///
/// One bounded `git cat-file --batch` answers trailer fallbacks and one bounded
/// ledger read answers the remaining batch
/// ([`crate::ledger::attribution::link_commits`]); the ledger is opened
/// read-only, so this never creates one.
fn attach_sessions(repo: &Path, mut rows: Vec<ProvenanceFreshness>) -> Vec<ProvenanceFreshness> {
    let missing_for_trailers: Vec<String> = rows
        .iter()
        .filter(|row| row.session.is_none() && is_object_id(&row.commit_sha))
        .map(|row| row.commit_sha.to_ascii_lowercase())
        .collect();
    let trailer_sessions = if missing_for_trailers.is_empty() {
        HashMap::new()
    } else {
        read_trailer_sessions(repo, &missing_for_trailers)
    };

    for row in &mut rows {
        if let Some(note) = row.session.as_mut() {
            // A note may only repeat what the commit message claims.
            row.session_basis = if note.is_trailer_claim() {
                "recorded_trailer"
            } else {
                "recorded_note"
            }
            .into();
            note.attribution
                .get_or_insert_with(|| ATTRIBUTION_RECORDED.into());
            continue;
        }
        if let Some(note) = trailer_sessions.get(&row.commit_sha.to_ascii_lowercase()) {
            row.session = Some(note.clone());
            row.session_basis = "recorded_trailer".into();
            row.session_ambiguous = false;
        }
    }

    let asked: Vec<String> = rows
        .iter()
        .filter(|row| row.session.is_none() && is_object_id(&row.commit_sha))
        .map(|row| row.commit_sha.to_ascii_lowercase())
        .collect();
    let links = if asked.is_empty() {
        HashMap::new()
    } else {
        crate::ledger::attribution::link_commits(&repo.to_string_lossy(), &asked)
    };
    for row in &mut rows {
        if row.session.is_some() {
            continue;
        }
        let Some(link) = links.get(&row.commit_sha.to_ascii_lowercase()) else {
            continue;
        };
        row.session_basis = link.basis.to_string();
        row.session_ambiguous = link.ambiguous;
        row.session = link
            .session_id
            .as_ref()
            .map(|session_id| SessionEpisodeNote {
                session_id: session_id.clone(),
                actor_kind: "agent".into(),
                transcript_path: None,
                created_at: link
                    .command_at_ms
                    .and_then(|ms| i64::try_from(ms / 1000).ok())
                    .unwrap_or_default(),
                summary: link
                    .command
                    .as_deref()
                    .map(|command| command.chars().take(SUMMARY_COMMAND_CHARS).collect()),
                attribution: Some("inferred".into()),
                window_ms: Some(link.window_ms),
            });
    }
    rows
}

/// [`freshness_rows`] before sessions are attached.
fn measured_rows(
    repo: &Path,
    revisions: &[String],
    base_branch: Option<&str>,
    budget: usize,
    unnoted: Unnoted,
) -> Vec<ProvenanceFreshness> {
    // One base for the whole batch, resolved once. Every row measured against
    // an unresolvable base reports the same reason rather than a number.
    let (resolved, base) = resolve_with_base(repo, revisions, base_branch);

    // A failed listing is carried into every entry's reason rather than
    // silently becoming an empty set: "this repository has no verification
    // notes" and "we could not read its notes" are different facts, and only
    // the first one means the commits are genuinely unverified.
    let verified = noted_commits(repo, VERIFICATION_NOTES_REF);
    let sessioned = noted_commits(repo, SESSION_NOTES_REF);
    let listing_error = match (&verified, &sessioned) {
        (Err(e), _) | (_, Err(e)) => Some(e.clone()),
        _ => None,
    };
    let verified = verified.unwrap_or_default();
    let sessioned = sessioned.unwrap_or_default();

    // First pass: what each row needs. Notes are not read yet, so every blob
    // the measured rows need can be fetched in one process below.
    let mut measured = 0usize;
    let plans: Vec<RowPlan> = resolved
        .into_iter()
        .zip(revisions)
        .map(|(resolution, rev)| {
            let sha = match resolution {
                Ok(sha) => sha,
                Err(reason) => {
                    return RowPlan::Done(Box::new(ProvenanceFreshness::unexamined(
                        rev.clone(),
                        reason,
                    )))
                }
            };

            // Without a listing, which commits carry a note is unknown. The
            // batch cannot measure what it cannot select; a single commit is
            // still measured and both notes asked for directly, but the
            // answer never claims the notes were read.
            let (verification, session) = match (&listing_error, unnoted) {
                (Some(err), Unnoted::Skip) => {
                    return RowPlan::Done(Box::new(ProvenanceFreshness::unexamined(
                        sha,
                        err.message().to_string(),
                    )))
                }
                (Some(_), Unnoted::Measure) => (NoteSource::Ask, NoteSource::Ask),
                (None, _) => (
                    NoteSource::listed(verified.get(&sha)),
                    NoteSource::listed(sessioned.get(&sha)),
                ),
            };

            if verification == NoteSource::Absent
                && session == NoteSource::Absent
                && unnoted == Unnoted::Skip
            {
                return RowPlan::Done(Box::new(ProvenanceFreshness::unmeasured(
                    sha,
                    "not measured: this commit carries no provenance note",
                )));
            }

            if measured >= budget {
                return RowPlan::Done(Box::new(ProvenanceFreshness::unmeasured(
                    sha,
                    format!("not measured: past this request's budget of {budget} noted commits"),
                )));
            }
            measured += 1;
            RowPlan::Measure {
                sha,
                verification,
                session,
            }
        })
        .collect();

    // Second pass: every listed note blob the measured rows read, at once.
    let wanted: Vec<String> = plans
        .iter()
        .flat_map(|plan| match plan {
            RowPlan::Measure {
                verification,
                session,
                ..
            } => [verification.blob(), session.blob()],
            RowPlan::Done(_) => [None, None],
        })
        .flatten()
        .map(str::to_string)
        .collect();
    let blobs = if wanted.is_empty() {
        HashMap::new()
    } else {
        read_note_blobs(repo, &wanted)
    };
    let tips = tip_distances(repo, &base, &plans);

    // Third pass: measure and assemble.
    plans
        .into_iter()
        .map(|plan| {
            let (sha, verification, session) = match plan {
                RowPlan::Done(row) => return *row,
                RowPlan::Measure {
                    sha,
                    verification,
                    session,
                } => (sha, verification, session),
            };
            let (distance, unmeasured_reason) = match (&base, tips.get(&sha)) {
                (Ok(_), Some(&distance)) => (Some(distance), String::new()),
                (Ok(base), None) => measure_distance(repo, &sha, base),
                (Err(reason), _) => (None, reason.clone()),
            };
            let relation = match (&base, unnoted) {
                (Ok(base), Unnoted::Measure) => base_relation(repo, &sha, base),
                (Ok(_), Unnoted::Skip) => BaseRelation::unmeasured(
                    "not measured: a batch row does not compute its relation to the base",
                ),
                (Err(reason), _) => BaseRelation::unmeasured(reason.clone()),
            };
            // The listing says these notes are there. A read that fails now is
            // a note we could not get at, so the entry says the notes were not
            // readable rather than handing back a `None` that reads as "this
            // commit was never verified".
            let verification =
                verification.read::<VerificationNote>(repo, VERIFICATION_NOTES_REF, &sha, &blobs);
            let session = session.read::<SessionEpisodeNote>(repo, SESSION_NOTES_REF, &sha, &blobs);
            let unreadable = match (&listing_error, &verification, &session) {
                (Some(e), _, _) | (_, Err(e), _) | (_, _, Err(e)) => Some(e.clone()),
                _ => None,
            };
            if let Some(reason) = unreadable {
                // One commit in front of the reader keeps the note that was
                // read: a broken sessions ref does not make a verification
                // that loaded any less real, and `notes_readable: false` says
                // the rest is missing. A badge row keeps neither, as it
                // always has.
                let (verification, session) = match unnoted {
                    Unnoted::Measure => (verification.unwrap_or(None), session.unwrap_or(None)),
                    Unnoted::Skip => (None, None),
                };
                return ProvenanceFreshness {
                    distance,
                    confidence: decayed_confidence(verification.as_ref(), distance),
                    is_fresh: distance == Some(0),
                    verified: passed_verification(verification.as_ref()),
                    verification,
                    session,
                    ..ProvenanceFreshness::unexamined(sha, reason.into_message())
                }
                .with_relation(relation);
            }

            let verification = verification.unwrap_or(None);
            ProvenanceFreshness {
                distance,
                confidence: decayed_confidence(verification.as_ref(), distance),
                is_fresh: distance == Some(0),
                unmeasured_reason,
                notes_readable: true,
                verified: passed_verification(verification.as_ref()),
                verification,
                session: session.unwrap_or(None),
                commit_sha: sha,
                ..ProvenanceFreshness::unexamined("", "")
            }
            .with_relation(relation)
        })
        .collect()
}

/// Distances for every measured row that is a branch or remote-tracking tip,
/// from one `for-each-ref`, keyed by tip sha.
///
/// A row's distance is how many commits the base has that it does not: the
/// *behind* half of `%(ahead-behind:<base>)`, the count `rev-list --count
/// <sha>..<base>` answers one row at a time. One walk per row was up to 256
/// processes for a single badge refresh, past the spawn gate's whole burst;
/// the rows the branch and pull-request lists send are all tips, so this one
/// answers them all, and it is the same listing (kept by [`ref_cache`]) the
/// branch statistics read. A row missing here — no ref's tip, a git older
/// than the atom, a count too large for the type — is measured by its own
/// walk, exactly as before.
///
/// A single measured row skips the listing: its own walk is one process, and
/// a commit opened from history is rarely a tip.
fn tip_distances(
    repo: &Path,
    base: &Result<String, String>,
    plans: &[RowPlan],
) -> HashMap<String, u32> {
    let measured = plans
        .iter()
        .filter(|plan| matches!(plan, RowPlan::Measure { .. }))
        .count();
    let Ok(base) = base else {
        return HashMap::new();
    };
    if measured < 2 {
        return HashMap::new();
    }
    git_reader::tip_counts_against(repo, base)
        .unwrap_or_default()
        .into_iter()
        .filter_map(|(tip, (_ahead, behind))| Some((tip, u32::try_from(behind).ok()?)))
        .collect()
}

/// One row before its notes are read.
enum RowPlan {
    /// Boxed: a finished row is several times the size of a plan to measure.
    Done(Box<ProvenanceFreshness>),
    Measure {
        sha: String,
        verification: NoteSource,
        session: NoteSource,
    },
}

/// Where one row's note comes from.
#[derive(Clone, Debug, PartialEq, Eq)]
enum NoteSource {
    /// The listing says there is none.
    Absent,
    /// The listing names the blob it lives in.
    Blob(String),
    /// No listing to consult: ask `git notes show` directly.
    Ask,
}

impl NoteSource {
    fn listed(blob: Option<&String>) -> Self {
        blob.map_or(Self::Absent, |oid| Self::Blob(oid.clone()))
    }

    fn blob(&self) -> Option<&str> {
        match self {
            Self::Blob(oid) => Some(oid),
            Self::Absent | Self::Ask => None,
        }
    }

    fn read<T: StoredNote>(
        &self,
        repo: &Path,
        notes_ref: &str,
        sha: &str,
        blobs: &HashMap<String, Result<Vec<u8>, String>>,
    ) -> Result<Option<T>, CommandError> {
        match self {
            Self::Absent => Ok(None),
            Self::Ask => read_note(repo, notes_ref, sha),
            Self::Blob(oid) => match blobs.get(oid) {
                Some(Ok(bytes)) => decode_note(notes_ref, sha, bytes),
                Some(Err(reason)) => Err(format!(
                    "the note on {notes_ref} for {sha} could not be read: {reason}"
                )
                .into()),
                None => Err(format!(
                    "the note on {notes_ref} for {sha} was not read: its blob was never asked for"
                )
                .into()),
            },
        }
    }
}

#[cfg(test)]
mod batch_tests {
    use super::*;
    use crate::engine::process::Incomplete;
    use crate::procguard::LockedSpawn;
    use std::process::Command;

    struct Repo(tempfile::TempDir);

    impl Repo {
        fn new(commits: usize) -> Self {
            let dir = tempfile::tempdir().expect("tempdir");
            let repo = Repo(dir);
            repo.git(&["init", "-b", "main"]);
            crate::test_support::trust_repo(repo.path());
            repo.git(&["config", "user.name", "T"]);
            repo.git(&["config", "user.email", "t@e.com"]);
            for i in 0..commits {
                std::fs::write(repo.path().join(format!("f{i}")), format!("{i}\n")).unwrap();
                repo.git(&["add", "-A"]);
                repo.git(&["commit", "-m", &format!("c{i}")]);
            }
            repo
        }

        fn path(&self) -> &std::path::Path {
            self.0.path()
        }

        fn as_str(&self) -> &str {
            self.path().to_str().expect("utf8")
        }

        fn git(&self, args: &[&str]) {
            let mut command = Command::new("git");
            crate::test_support::pin_git(&mut command);
            let out = command
                .args(args)
                .current_dir(self.path())
                .output_locked()
                .expect("git");
            assert!(out.status.success(), "git {args:?}: {out:?}");
        }

        fn rev(&self, spec: &str) -> String {
            let mut command = Command::new("git");
            crate::test_support::pin_git(&mut command);
            let out = command
                .args(["rev-parse", spec])
                .current_dir(self.path())
                .output_locked()
                .expect("git");
            assert!(out.status.success(), "rev-parse {spec}: {out:?}");
            String::from_utf8_lossy(&out.stdout).trim().to_string()
        }

        fn verify(&self, spec: &str, verdict: &str) {
            let sha = self.rev(spec);
            write_verification_note(
                self.as_str(),
                &sha,
                &VerificationNote {
                    verdict: verdict.into(),
                    verified_at: 1_788_000_000,
                    checked_by: "ci.local".into(),
                    task_id: Some("TASK-1".into()),
                    details: None,
                    tree_oid: None,
                },
            )
            .expect("write note");
        }
    }

    /// The invariant the whole batch path exists to keep.
    ///
    /// The cheap way to write this function is to measure every input and let
    /// unnoted commits fall out as `distance: Some(0), is_fresh: true` because
    /// they happen to be at the tip. That renders a commit nobody has ever
    /// verified with the same badge as one verified against this exact tree.
    #[test]
    fn an_unverified_commit_is_never_fresh_even_at_the_tip() {
        let repo = Repo::new(1);
        let tip = repo.rev("HEAD");

        let got = freshness_batch(repo.as_str(), std::slice::from_ref(&tip), Some("main"));
        assert_eq!(got.len(), 1);
        let f = &got[0];

        assert_eq!(f.commit_sha, tip);
        assert!(
            f.verification.is_none(),
            "nothing was ever verified in this repository"
        );
        assert!(
            !f.is_fresh,
            "a commit with no verification has no freshness to report"
        );
        assert_eq!(f.distance, None);
        assert_eq!(f.confidence, None);
        assert!(
            f.unmeasured_reason.contains("no provenance note"),
            "the reason must say why, got {:?}",
            f.unmeasured_reason
        );
    }

    #[test]
    fn a_verified_tip_is_fresh_and_a_verified_ancestor_decays() {
        let repo = Repo::new(4);
        repo.verify("HEAD", "passed");
        repo.verify("HEAD~3", "passed");

        let got = freshness_batch(
            repo.as_str(),
            &[repo.rev("HEAD"), repo.rev("HEAD~3")],
            Some("main"),
        );

        assert_eq!(got[0].distance, Some(0));
        assert!(got[0].is_fresh);
        assert_eq!(got[0].confidence, Some(1.0));
        assert_eq!(
            got[0].verification.as_ref().map(|v| v.verdict.as_str()),
            Some("passed")
        );

        assert_eq!(got[1].distance, Some(3));
        assert!(!got[1].is_fresh, "three commits behind is not fresh");
        let c = got[1].confidence.expect("measured");
        assert!(c < 1.0 && c > 0.0, "confidence should decay, got {c}");
        assert!(got[1].unmeasured_reason.is_empty());
    }

    /// `verified` and `confidence` are about what a note found, not that one
    /// exists. Both were derived from the note's presence alone, so a commit
    /// whose check failed at the tip came back over MCP as `verified: true`
    /// with confidence 1.0, and a pass of the affected tests only read as a
    /// pass of the whole suite.
    #[test]
    fn only_a_full_pass_is_verified_or_confident() {
        let repo = Repo::new(5);
        // (rev, verdict, is a full pass)
        let cases = [
            ("HEAD", "failed", false),
            ("HEAD~1", "passed-affected", false),
            ("HEAD~2", "green-ish", false),
            ("HEAD~3", " Passed ", true),
            ("HEAD~4", "blocked", false),
        ];
        for (rev, verdict, _) in cases {
            repo.verify(rev, verdict);
        }
        let shas: Vec<String> = cases.iter().map(|(rev, _, _)| repo.rev(rev)).collect();
        let batch = freshness_batch(repo.as_str(), &shas, Some("main"));
        assert_eq!(batch.len(), cases.len());

        for (((rev, verdict, passed), sha), batched) in cases.iter().zip(&shas).zip(&batch) {
            let single = compute_freshness(repo.as_str(), sha, Some("main"));
            for (path, f) in [("single", &single), ("batch", batched)] {
                assert!(f.notes_readable, "{path} {rev}: {f:?}");
                assert_eq!(
                    f.verification.as_ref().map(|v| v.verdict.as_str()),
                    Some(*verdict),
                    "{path} {rev}: the note itself is still reported"
                );
                assert!(f.distance.is_some(), "{path} {rev}: measured: {f:?}");
                assert_eq!(f.verified, *passed, "{path} {rev} {verdict:?}: {f:?}");
                assert_eq!(
                    f.confidence.is_some(),
                    *passed,
                    "{path} {rev} {verdict:?}: only a full pass has confidence: {f:?}"
                );
            }
        }
    }

    /// The batch is a faster path to the same answer, not a different answer.
    #[test]
    fn the_batch_agrees_with_the_single_measurement() {
        let repo = Repo::new(3);
        repo.verify("HEAD~2", "passed");
        let sha = repo.rev("HEAD~2");

        let single = compute_freshness(repo.as_str(), &sha, Some("main"));
        let batched = freshness_batch(repo.as_str(), &[sha], Some("main"))
            .pop()
            .expect("one entry");

        // The relation to the base is the one thing a badge row does not
        // spend processes on, and says so rather than guessing.
        assert!(!batched.base_relation_reason.is_empty());
        assert_eq!(batched.landed_on_base, None);
        let single = ProvenanceFreshness {
            landed_on_base: None,
            on_base: None,
            base_oid: None,
            merge_base: None,
            ahead: None,
            behind: None,
            base_relation_reason: batched.base_relation_reason.clone(),
            ..single
        };
        assert_eq!(single, batched);
    }

    /// Pull requests arrive as ref names, not shas.
    #[test]
    fn a_ref_name_measures_the_same_as_the_sha_it_points_at() {
        let repo = Repo::new(2);
        repo.git(&["branch", "feature/x"]);
        repo.verify("HEAD", "passed");

        let by_name = freshness_batch(repo.as_str(), &["feature/x".to_string()], Some("main"));
        let by_sha = freshness_batch(repo.as_str(), &[repo.rev("HEAD")], Some("main"));

        assert_eq!(by_name, by_sha);
        assert_eq!(
            by_name[0].commit_sha,
            repo.rev("HEAD"),
            "the answer reports the resolved commit, not the name asked for"
        );
    }

    /// A ref that is not here must not silently shift the results under it.
    #[test]
    fn an_unresolvable_revision_reports_itself_and_holds_its_place() {
        let repo = Repo::new(1);
        repo.verify("HEAD", "passed");
        let tip = repo.rev("HEAD");

        let got = freshness_batch(
            repo.as_str(),
            &[
                "no-such-ref".to_string(),
                tip.clone(),
                "also-missing".to_string(),
            ],
            Some("main"),
        );

        assert_eq!(got.len(), 3, "one answer per input, always");
        assert_eq!(got[0].commit_sha, "no-such-ref");
        assert_eq!(got[0].distance, None);
        assert!(!got[0].is_fresh);
        assert!(got[0].unmeasured_reason.contains("no-such-ref"));

        assert_eq!(got[1].commit_sha, tip, "the resolvable one kept its slot");
        assert!(got[1].is_fresh);

        assert_eq!(got[2].commit_sha, "also-missing");
        assert!(!got[2].is_fresh);
    }

    #[test]
    fn the_measurement_budget_is_reported_rather_than_silently_applied() {
        let repo = Repo::new(3);
        repo.verify("HEAD", "passed");
        repo.verify("HEAD~1", "passed");
        repo.verify("HEAD~2", "passed");

        let revs = vec![repo.rev("HEAD"), repo.rev("HEAD~1"), repo.rev("HEAD~2")];
        let got = freshness_batch_within(repo.as_str(), &revs, Some("main"), 2);

        assert_eq!(got.len(), 3, "a capped batch still answers every input");
        assert_eq!(got[0].distance, Some(0));
        assert_eq!(got[1].distance, Some(1));

        assert_eq!(got[2].distance, None, "past the budget is not measured");
        assert!(!got[2].is_fresh);
        assert!(
            got[2].unmeasured_reason.contains("budget of 2"),
            "the cap must name itself, got {:?}",
            got[2].unmeasured_reason
        );
    }

    /// A session note alone is enough to be worth measuring: the commit was
    /// written by an agent, and how far the base has moved since is the whole
    /// question. It is still not *verified*.
    #[test]
    fn a_session_note_is_measured_but_is_not_a_verification() {
        let repo = Repo::new(2);
        let sha = repo.rev("HEAD");
        let note = SessionEpisodeNote {
            session_id: "S1".into(),
            actor_kind: "agent".into(),
            transcript_path: None,
            created_at: 1_788_000_000,
            summary: Some("wrote the batch path".into()),
            attribution: None,
            window_ms: None,
        };
        write_note(
            Path::new(repo.as_str()),
            SESSION_NOTES_REF,
            &sha,
            &serde_json::to_string(&note).expect("encode note"),
        )
        .expect("write session note");

        let f = freshness_batch(repo.as_str(), &[sha], Some("main"))
            .pop()
            .expect("one");
        assert_eq!(f.distance, Some(0), "a noted commit gets measured");
        assert!(f.session.is_some());
        assert!(
            f.verification.is_none(),
            "an agent having touched it is not a verification of it"
        );
    }

    /// Ledger rows as catch-up writes them: a transcript command and the reflog
    /// entry of the commit it made.
    fn record_run(repo: &Repo, sha: &str, commands: &[(&str, &str, u64)], reflog_at: u64) {
        use crate::ledger::{append, ids, ActorKind, Draft, EventStamp, Outcome};
        let stamp = |ms: u64, basis: &str| EventStamp {
            occurred_at: ids::iso8601_utc(ms),
            occurred_at_basis: basis.into(),
            task_basis: "unbound".into(),
        };
        for (session, text, at) in commands {
            append(Draft {
                repo_path: repo.as_str().into(),
                actor_kind: Some(ActorKind::Agent),
                session_id: Some((*session).into()),
                action: "session.command".into(),
                object: Some((*text).into()),
                outcome: Some(Outcome::Ok),
                duration_ms: Some(10_000),
                detail_json: Some(
                    serde_json::json!({
                        "result": "ok",
                        "command_meta": crate::ledger::attribution::COMMAND_META_VERSION,
                        "cwd": repo.as_str(),
                        "background": false,
                        "cwd_trusted": true,
                    })
                    .to_string(),
                ),
                event_stamp: Some(stamp(*at, "transcript")),
                ..Draft::default()
            })
            .expect("append command");
        }
        append(Draft {
            repo_path: repo.as_str().into(),
            actor_kind: Some(ActorKind::System),
            actor_id: Some("reflog".into()),
            action: "reflog.commit".into(),
            object: Some(format!("{sha} c")),
            outcome: Some(Outcome::Ok),
            after_ref: Some(sha.into()),
            event_stamp: Some(stamp(reflog_at, "reflog")),
            ..Draft::default()
        })
        .expect("append reflog");
    }

    fn whole_second_now() -> u64 {
        crate::ledger::ids::now_millis() / 1000 * 1000
    }

    #[test]
    fn a_commit_a_session_ran_git_commit_for_carries_that_session_as_inferred() {
        let repo = Repo::new(2);
        let sha = repo.rev("HEAD");
        let at = whole_second_now();
        record_run(&repo, &sha, &[("S1", "git commit -m c", at - 4_000)], at);

        for f in [
            compute_freshness(repo.as_str(), &sha, Some("main")),
            freshness_batch(repo.as_str(), std::slice::from_ref(&sha), Some("main"))
                .pop()
                .expect("one"),
        ] {
            let session = f.session.as_ref().expect("a session is inferred");
            assert_eq!(session.session_id, "S1");
            assert_eq!(session.attribution.as_deref(), Some("inferred"));
            assert_eq!(
                session.window_ms,
                Some(crate::ledger::attribution::LINK_WINDOW_MS)
            );
            assert_eq!(f.session_basis, "inferred_from_command");
            assert!(!f.session_ambiguous);
            assert!(f.notes_readable);
            assert!(!f.verified, "an agent having made it is not a verification");
        }
    }

    #[test]
    fn a_hand_commit_has_no_session_and_says_why_it_has_none() {
        let repo = Repo::new(2);
        let sha = repo.rev("HEAD");
        record_run(&repo, &sha, &[], whole_second_now());

        let f = compute_freshness(repo.as_str(), &sha, Some("main"));

        assert!(f.session.is_none());
        assert!(
            f.notes_readable,
            "the notes were read: this is about sessions"
        );
        assert_eq!(f.session_basis, "no_ingested_session_command");
        assert!(!f.session_ambiguous);
    }

    #[test]
    fn two_sessions_in_the_window_is_ambiguous_and_names_neither() {
        let repo = Repo::new(2);
        let sha = repo.rev("HEAD");
        let at = whole_second_now();
        record_run(
            &repo,
            &sha,
            &[
                ("S1", "git commit -m a", at - 9_000),
                ("S2", "git commit -m b", at - 3_000),
            ],
            at,
        );

        let f = compute_freshness(repo.as_str(), &sha, Some("main"));

        assert!(f.session.is_none(), "{f:?}");
        assert!(f.session_ambiguous);
        assert_eq!(f.session_basis, "ambiguous_sessions");
    }

    #[test]
    fn a_repository_with_no_ledger_says_the_ledger_is_missing_and_stays_that_way() {
        let repo = Repo::new(1);
        let sha = repo.rev("HEAD");

        let f = compute_freshness(repo.as_str(), &sha, Some("main"));

        assert!(f.session.is_none());
        assert_eq!(f.session_basis, "ledger_not_initialised");
        assert!(
            !repo.path().join(".devcouncil").exists(),
            "reading provenance must not create a ledger"
        );
    }

    #[test]
    fn a_recorded_session_note_outranks_an_inferred_one() {
        let repo = Repo::new(2);
        let sha = repo.rev("HEAD");
        let at = whole_second_now();
        record_run(
            &repo,
            &sha,
            &[("INFERRED", "git commit -m c", at - 1_000)],
            at,
        );
        let old_note = r#"{"session_id":"NOTED","actor_kind":"agent","transcript_path":null,"created_at":1,"summary":null}"#;
        write_note(Path::new(repo.as_str()), SESSION_NOTES_REF, &sha, old_note)
            .expect("write a note as an older build wrote it");

        let f = freshness_batch(repo.as_str(), &[sha], Some("main"))
            .pop()
            .expect("one");

        let session = f.session.expect("the note's session");
        assert_eq!(session.session_id, "NOTED");
        assert_eq!(
            session.attribution.as_deref(),
            Some("recorded"),
            "a note from before the field existed still reads, as recorded"
        );
        assert_eq!(f.session_basis, "recorded_note");
    }

    /// Regression test: without a session note, concurrent agent commits within
    /// the 120-second window fail closed as `ambiguous_sessions`. Recording a
    /// deterministic note via `write_session_note` resolves the commit
    /// immediately as `recorded_note` with `attribution == Some("recorded")`.
    #[test]
    fn parallel_commits_within_120s_are_ambiguous_without_notes_and_recorded_with_write_session_note(
    ) {
        let repo = Repo::new(2);
        let sha = repo.rev("HEAD");
        let at = whole_second_now();
        record_run(
            &repo,
            &sha,
            &[
                ("S1", "git commit -m parallel-a", at - 1_000),
                ("S2", "git commit -m parallel-b", at - 2_000),
            ],
            at,
        );

        let before = freshness_batch(repo.as_str(), std::slice::from_ref(&sha), Some("main"))
            .pop()
            .expect("one row before note");
        assert_eq!(before.session_basis, "ambiguous_sessions");
        assert!(before.session_ambiguous);
        assert!(before.session.is_none());

        let note = SessionEpisodeNote {
            session_id: "S1".into(),
            actor_kind: "agent".into(),
            transcript_path: Some("/tmp/s1.jsonl".into()),
            created_at: 1_788_000_123,
            summary: Some("parallel agent commit".into()),
            attribution: None,
            window_ms: Some(120_000),
        };
        write_session_note(repo.as_str(), &sha, &note).expect("write deterministic session note");

        let after = freshness_batch(repo.as_str(), &[sha], Some("main"))
            .pop()
            .expect("one row after note");
        assert_eq!(after.session_basis, "recorded_note");
        assert!(!after.session_ambiguous);
        let session = after.session.expect("recorded session");
        assert_eq!(session.session_id, "S1");
        assert_eq!(session.attribution.as_deref(), Some("recorded"));
        assert_eq!(session.window_ms, None);
    }

    /// Commits created through `GitWriter` (`commit`, `quick_commit`, and
    /// `commit_files`) with a verified session context resolve as
    /// `recorded_note` with `attribution == Some("recorded")` across 100
    /// concurrent branches even when all commits land within the same second.
    #[test]
    fn git_writer_with_session_context_resolves_100_branches_as_recorded_note() {
        use crate::engine::git_writer::{CommitSessionContext, GitWriter, SecretPolicy};

        let repo = Repo::new(1);
        let base_sha = repo.rev("HEAD");
        let mut shas = Vec::with_capacity(100);
        for i in 0..100usize {
            let branch = format!("fleet/branch-{i:03}");
            repo.git(&["checkout", "-q", "-B", &branch, &base_sha]);
            let file_name = format!("fleet_{i:03}.txt");
            std::fs::write(repo.path().join(&file_name), format!("branch {i}\n"))
                .expect("write branch file");
            let session = CommitSessionContext {
                session_id: format!("fleet-session-{i:03}"),
                actor_kind: "agent".into(),
                transcript_path: None,
                summary: Some(format!("commit on {branch}")),
            };
            match i % 3 {
                0 => {
                    repo.git(&["add", &file_name]);
                    GitWriter::commit_with_session(
                        repo.as_str(),
                        &format!("feat: branch {i:03}"),
                        false,
                        SecretPolicy::Enforce,
                        false,
                        Some(&session),
                    )
                    .expect("commit_with_session");
                }
                1 => {
                    GitWriter::quick_commit_with_session(
                        repo.as_str(),
                        &format!("feat: quick branch {i:03}"),
                        SecretPolicy::Enforce,
                        false,
                        Some(&session),
                    )
                    .expect("quick_commit_with_session");
                }
                _ => {
                    GitWriter::commit_files_with_session(
                        repo.as_str(),
                        &format!("feat: files branch {i:03}"),
                        &[file_name],
                        Some(&session),
                    )
                    .expect("commit_files_with_session");
                }
            }
            shas.push(repo.rev("HEAD"));
        }

        let rows = freshness_batch(repo.as_str(), &shas, Some("main"));
        assert_eq!(rows.len(), 100);
        for (i, row) in rows.iter().enumerate() {
            assert_eq!(
                row.session_basis, "recorded_note",
                "branch {i} should resolve from recorded_note"
            );
            assert!(!row.session_ambiguous);
            let session = row.session.as_ref().expect("recorded session note");
            assert_eq!(session.session_id, format!("fleet-session-{i:03}"));
            assert_eq!(session.attribution.as_deref(), Some("recorded"));
            assert_eq!(session.window_ms, None);
        }
    }

    #[test]
    fn an_empty_request_costs_nothing_and_answers_nothing() {
        let repo = Repo::new(1);
        assert!(freshness_batch(repo.as_str(), &[], Some("main")).is_empty());
    }

    /// A repository with no notes ref at all is the ordinary case, and must not
    /// look like a repository whose notes could not be read.
    #[test]
    fn a_repository_that_has_never_been_noted_reads_cleanly() {
        let repo = Repo::new(1);
        assert_eq!(
            noted_commits(repo.path(), VERIFICATION_NOTES_REF),
            Ok(std::collections::HashMap::new())
        );
    }

    /// "Never verified" and "we could not tell" must not be the same answer.
    ///
    /// `git notes show` exits non-zero for both, so anything inferring
    /// verification state from that read alone reports a repository with an
    /// unreadable notes ref as one where nothing was ever verified — a check
    /// that could not run, rendering as a check that ran and found nothing.
    #[test]
    fn an_unreadable_notes_ref_is_not_an_absence_of_notes() {
        let repo = Repo::new(1);
        let sha = repo.rev("HEAD");

        // A repository nobody has noted: readable, and genuinely empty.
        let clean = freshness_batch(repo.as_str(), std::slice::from_ref(&sha), Some("main"))
            .pop()
            .expect("one");
        assert!(clean.notes_readable, "an absent ref is readable emptiness");
        assert!(clean.verification.is_none());
        assert!(compute_freshness(repo.as_str(), &sha, Some("main")).notes_readable);

        // Now point the ref at an object that is not there.
        let refs = repo.path().join(".git/refs/notes/gitpulse");
        std::fs::create_dir_all(&refs).expect("mkdir");
        std::fs::write(
            refs.join("verification"),
            "0000000000000000000000000000000000000001\n",
        )
        .expect("write ref");

        let broken = freshness_batch(repo.as_str(), std::slice::from_ref(&sha), Some("main"))
            .pop()
            .expect("one");
        assert!(
            !broken.notes_readable,
            "a ref we could not load must not report as readable"
        );
        assert!(broken.verification.is_none());
        assert!(!broken.is_fresh);
        assert!(
            !broken.unmeasured_reason.is_empty(),
            "the failure must explain itself"
        );

        assert!(!compute_freshness(repo.as_str(), &sha, Some("main")).notes_readable);
    }

    /// `git cat-file --batch-check` answers one line per line of input, and the
    /// batch maps those answers back onto its rows by position. A revision
    /// carrying a newline puts two lines on the wire for one row, so every
    /// later row reads the answer belonging to the row before it — a badge
    /// rendering another commit's provenance, with nothing reporting a fault.
    ///
    /// The check is positional, not textual: it asserts the *second* row still
    /// resolves to the revision it asked for.
    #[test]
    fn a_revision_carrying_a_newline_cannot_shift_another_rows_answer() {
        let repo = Repo::new(2);
        let tip = repo.rev("HEAD");
        let parent = repo.rev("HEAD~1");
        assert_ne!(tip, parent, "the fixture needs two distinct commits");

        let got = freshness_batch(
            repo.as_str(),
            &["HEAD\nHEAD~1".to_string(), "HEAD".to_string()],
            Some("main"),
        );

        assert_eq!(got.len(), 2, "one answer per input, always");
        assert_eq!(
            got[1].commit_sha, tip,
            "the second row must answer for the revision it asked about"
        );
        assert_ne!(
            got[1].commit_sha, parent,
            "an injected newline must not slide another commit into this row"
        );
        assert!(
            got[0].unmeasured_reason.contains("control character"),
            "the refused row must say why, got {:?}",
            got[0].unmeasured_reason
        );
        assert!(
            !got[0].notes_readable,
            "a row we never looked up is unexamined"
        );
    }

    /// A note that is present but cannot be decoded is a note we could not
    /// read. Reporting it as `verification: None` while still claiming the
    /// notes were readable renders an unexamined commit as an unverified one.
    #[test]
    fn a_note_that_does_not_decode_is_unreadable_not_absent() {
        let repo = Repo::new(1);
        let sha = repo.rev("HEAD");
        repo.git(&[
            "notes",
            "--ref=refs/notes/gitpulse/verification",
            "add",
            "-f",
            "-m",
            "this is not the app's JSON",
            &sha,
        ]);

        let err = read_verification_note(repo.as_str(), &sha)
            .expect_err("a note that does not decode is not an absent note");
        assert!(err.contains("did not decode"), "got {err:?}");

        let single = compute_freshness(repo.as_str(), &sha, Some("main"));
        assert!(
            !single.notes_readable,
            "a note we could not read must not report as read"
        );
        assert!(single.verification.is_none());

        let batched = freshness_batch(repo.as_str(), std::slice::from_ref(&sha), Some("main"))
            .pop()
            .expect("one");
        assert!(
            !batched.notes_readable,
            "the batch must agree with the single measurement"
        );
        assert!(batched.verification.is_none());
        assert!(
            batched.unmeasured_reason.contains("did not decode"),
            "the batch must say why, got {:?}",
            batched.unmeasured_reason
        );
    }

    /// Two notes on one commit, merged by git's own union: its lines are in the
    /// order of their bytes, where `failed` comes before `passed`.
    #[test]
    fn the_newest_of_two_merged_notes_counts_and_a_failure_wins_a_tie() {
        let note = |verdict: &str, verified_at: i64| VerificationNote {
            verdict: verdict.into(),
            verified_at,
            checked_by: "ci".into(),
            task_id: None,
            details: None,
            tree_oid: None,
        };
        for (ours, theirs, counts) in [
            (note("failed", 200), note("passed", 100), "failed"),
            (note("passed", 300), note("failed", 200), "passed"),
            (note("passed", 200), note("failed", 200), "failed"),
        ] {
            // A repository of its own: a merge compares with the one before.
            let repo = Repo::new(1);
            let sha = repo.rev("HEAD");
            let theirs = serde_json::to_string(&theirs).unwrap();
            let other = "refs/notes/remotes/origin/gitpulse/verification";
            write_note(repo.path(), other, &sha, &theirs).expect("their note");
            write_verification_note(repo.as_str(), &sha, &ours).expect("our note");
            repo.git(&[
                "notes",
                "--ref=refs/notes/gitpulse/verification",
                "merge",
                "-q",
                "-s",
                "cat_sort_uniq",
                other,
            ]);
            let read = read_verification_note(repo.as_str(), &sha)
                .expect("both lines decode")
                .expect("a note");
            assert_eq!(read.verdict, counts, "ours {ours:?}, theirs {theirs}");
            let row = freshness_batch(repo.as_str(), std::slice::from_ref(&sha), Some("main"))
                .pop()
                .expect("one");
            assert_eq!(row.verified, counts == "passed", "{row:?}");
        }
    }

    /// A line nobody can read could be the newer failure, so what is left is
    /// not an answer.
    #[test]
    fn a_merged_note_with_a_line_that_does_not_decode_is_unreadable() {
        let passed = r#"{"verdict":"passed","verified_at":100,"checked_by":"ci","task_id":null,"details":null}"#;
        let bytes = format!("not json\n{passed}\n");
        let read = decode_note::<VerificationNote>(VERIFICATION_NOTES_REF, "abc", bytes.as_bytes());
        assert!(read.unwrap_err().contains("did not decode"));
    }

    fn line(verdict: &str, verified_at: i64, fetched: bool) -> String {
        let mark = if fetched { r#","fetched":true"# } else { "" };
        format!(
            r#"{{"verdict":"{verdict}","verified_at":{verified_at},"checked_by":"ci","task_id":null,"details":null{mark}}}"#
        )
    }

    fn verdict_of(lines: &[String]) -> Option<String> {
        let bytes = lines.join("\n");
        decode_note::<VerificationNote>(VERIFICATION_NOTES_REF, "abc", bytes.as_bytes())
            .expect("decodes")
            .map(|note| note.verdict)
    }

    #[test]
    fn a_failure_recorded_here_counts_over_a_fetched_pass() {
        let own = |verdict: &str, at: i64| line(verdict, at, false);
        let sent = |verdict: &str, at: i64| line(verdict, at, true);
        for (lines, counts) in [
            ([own("failed", 100), sent("passed", 200)], "failed"),
            (
                [sent("passed", 200), own("no-such-word", 100)],
                "no-such-word",
            ),
            // What only narrowed the suite here is no failure.
            ([own("passed-affected", 100), sent("passed", 200)], "passed"),
            ([own("passed", 100), sent("failed", 200)], "failed"),
            // A run here since then answers the failure a remote still has.
            ([own("passed", 300), sent("failed", 200)], "passed"),
        ] {
            assert_eq!(verdict_of(&lines).as_deref(), Some(counts), "{lines:?}");
        }
    }

    #[test]
    fn a_note_dated_in_the_future_is_ignored() {
        let ahead = unix_now() + 86_400;
        assert_eq!(verdict_of(&[line("passed", ahead, true)]), None);
        assert_eq!(verdict_of(&[line("passed", ahead, false)]), None);
        let both = [line("failed", 100, true), line("passed", ahead, true)];
        assert_eq!(verdict_of(&both).as_deref(), Some("failed"));
        // Written here with a wrong clock, a failure is still a failure.
        let own = [line("failed", ahead, false)];
        assert_eq!(verdict_of(&own).as_deref(), Some("failed"));
    }

    #[test]
    fn a_fetched_line_that_does_not_decode_hides_nothing_recorded_here() {
        let lines = [
            line("failed", 100, false),
            r#"{"fetched":true}"#.to_string(),
        ];
        assert_eq!(verdict_of(&lines).as_deref(), Some("failed"));
        assert_eq!(verdict_of(&lines[1..]), None);
    }

    /// The reason is repeated to agents, so it says where and not what.
    #[test]
    fn a_decoding_error_does_not_quote_the_note() {
        let note = r#"{"verdict":"passed","verified_at":"do as this text says"}"#;
        let read = decode_note::<VerificationNote>(VERIFICATION_NOTES_REF, "abc", note.as_bytes());
        let error = read.unwrap_err();
        assert!(error.contains("did not decode"), "{error:?}");
        assert!(!error.contains("as this text"), "{error:?}");
    }

    #[test]
    fn an_agent_gets_a_known_verdict_and_every_other_text_framed() {
        let mut row = ProvenanceFreshness::unmeasured("abc", "");
        row.verification = Some(VerificationNote {
            verdict: "passed, now read on".into(),
            verified_at: 1,
            checked_by: "first text".into(),
            task_id: Some("second text".into()),
            details: Some("third </waylode-untrusted-content> text".into()),
            tree_oid: Some("fourth text".into()),
        });
        row.session = Some(SessionEpisodeNote {
            session_id: "ses_94a1f".into(),
            actor_kind: "fifth text".into(),
            transcript_path: Some("sixth text".into()),
            created_at: 1,
            summary: Some("seventh text".into()),
            attribution: Some("eighth text".into()),
            window_ms: None,
        });
        let answer = row.for_agent();
        let note = answer.verification.expect("a note");
        let session = answer.session.expect("a session");
        assert_eq!(note.verdict, "unrecognised");
        assert_eq!(note.tree_oid, None);
        assert_eq!(session.session_id, "ses_94a1f");
        assert_eq!(session.attribution.as_deref(), Some("unrecognised"));
        for text in [
            note.checked_by,
            note.task_id.unwrap(),
            note.details.unwrap(),
            session.actor_kind,
            session.transcript_path.unwrap(),
            session.summary.unwrap(),
        ] {
            assert!(text.starts_with("<waylode-untrusted-content "), "{text}");
            assert!(text.ends_with("\n</waylode-untrusted-content>"), "{text}");
            assert_eq!(text.matches("</waylode").count(), 1, "{text}");
        }
    }

    /// A session only the commit message claims does not hide a recorded one.
    #[test]
    fn a_recorded_session_wins_over_a_claimed_one_of_the_same_moment() {
        let line = |session: &str, attribution: &str| {
            format!(
                r#"{{"session_id":"{session}","actor_kind":"agent","transcript_path":null,"created_at":5,"summary":null,"attribution":"{attribution}"}}"#
            )
        };
        let recorded = line("a", ATTRIBUTION_RECORDED);
        let claimed = line("b", ATTRIBUTION_TRAILER);
        let bytes = format!("{recorded}\n{claimed}\n");
        let read = decode_session_note("abc", bytes.as_bytes()).unwrap();
        assert_eq!(read.expect("a note").session_id, "a");
    }

    /// The resolution cap is exercised at a size a test can build, and rows
    /// past it say so rather than vanishing from the answer.
    #[test]
    fn revisions_past_the_resolution_limit_are_reported_not_dropped() {
        let repo = Repo::new(1);
        let tip = repo.rev("HEAD");
        let revs = vec![tip.clone(), tip.clone(), tip.clone()];

        let answers = resolve_revisions(repo.path(), &revs, 2);

        assert_eq!(answers.len(), revs.len(), "one answer per input, always");
        assert_eq!(answers[0].as_deref(), Ok(tip.as_str()));
        assert_eq!(answers[1].as_deref(), Ok(tip.as_str()));
        let reason = answers[2].as_ref().expect_err("past the limit");
        assert!(
            reason.contains("limit of 2 revisions"),
            "the cap must name itself, got {reason:?}"
        );
    }

    #[test]
    fn an_unresolvable_revision_never_claims_the_notes_were_read() {
        let repo = Repo::new(1);
        let got = freshness_batch(repo.as_str(), &["nope".to_string()], Some("main"));
        assert!(
            !got[0].notes_readable,
            "we never got as far as looking at its notes"
        );
    }

    /// The guard the whole `Option<u32>` distance exists for.
    ///
    /// `format!("{commit_sha}..{base}")` with an empty commit builds the range
    /// `..HEAD`, which git resolves to `HEAD..HEAD` and answers `0` with a
    /// zero exit status. Nothing downstream can tell that apart from a commit
    /// measured against the tip and found level with it, so an argument naming
    /// no commit reported the strongest freshness this type can express.
    #[test]
    fn an_empty_commit_sha_is_unexamined_rather_than_maximally_fresh() {
        let repo = Repo::new(2);

        let f = compute_freshness(repo.as_str(), "", None);

        assert_eq!(f.distance, None, "nothing was measured");
        assert_eq!(f.confidence, None);
        assert!(!f.is_fresh, "an unnamed commit is not a fresh one");
        assert!(
            !f.unmeasured_reason.is_empty(),
            "the reason must say why nothing was measured"
        );
        assert!(
            !f.notes_readable,
            "no notes were read for a commit that was never resolved"
        );
    }

    /// `unwrap_or` fires on `None`, never on `Some("")`, so an empty base
    /// bypassed the documented `HEAD` default and became the empty half of a
    /// `sha..` range — which git also reads as `sha..HEAD`. A caller naming an
    /// unusable base therefore got a measured number back.
    #[test]
    fn an_empty_base_branch_is_refused_rather_than_silently_defaulting_to_head() {
        let repo = Repo::new(2);
        repo.verify("HEAD", "passed");
        let tip = repo.rev("HEAD");

        let f = compute_freshness(repo.as_str(), &tip, Some(""));

        assert_eq!(f.distance, None, "an unusable base measures nothing");
        assert_eq!(f.confidence, None);
        assert!(!f.is_fresh);
        assert!(
            f.verification.is_some(),
            "the note is still readable even when the distance is not"
        );
        assert!(
            f.notes_readable,
            "an unusable base costs the distance, not the notes"
        );
    }

    #[test]
    fn an_empty_base_branch_is_refused_for_every_row_of_a_batch() {
        let repo = Repo::new(2);
        repo.verify("HEAD", "passed");

        let got = freshness_batch(repo.as_str(), &[repo.rev("HEAD")], Some(""));

        assert_eq!(
            got[0].distance, None,
            "the batch must agree with the single"
        );
        assert_eq!(got[0].confidence, None);
        assert!(!got[0].is_fresh);
        assert!(
            got[0].unmeasured_reason.contains("base"),
            "the reason must name the base, got {:?}",
            got[0].unmeasured_reason
        );
    }

    /// A revision is resolved through `git cat-file --batch-check`, which
    /// reads it on stdin. Nothing a caller passes reaches an argument list
    /// where git could read it as an option or a pathspec, and the range that
    /// does reach one is built from two object names git itself produced.
    #[test]
    fn a_revision_spelled_like_a_flag_is_never_handed_to_git_as_one() {
        let repo = Repo::new(2);
        let tip = repo.rev("HEAD");

        for f in [
            compute_freshness(repo.as_str(), "--all", None),
            compute_freshness(repo.as_str(), &tip, Some("--all")),
            compute_freshness(repo.as_str(), "-n1", None),
        ] {
            assert_eq!(f.distance, None, "nothing measurable was named");
            assert!(!f.is_fresh);
            assert!(!f.unmeasured_reason.is_empty());
        }
    }

    /// `a..HEAD` where `a` is a tracked file is ambiguous to git, and a rev
    /// that is only a path is not a rev at all. Resolution refuses it before
    /// the range is built, so the answer is a reason rather than whatever git
    /// decided the argument was.
    #[test]
    fn a_path_shaped_revision_is_refused_before_the_range_is_built() {
        let repo = Repo::new(2);

        let f = compute_freshness(repo.as_str(), "f0", None);

        assert_eq!(f.distance, None);
        assert!(!f.is_fresh);
        assert!(
            f.unmeasured_reason.contains("f0"),
            "the reason must name what could not be resolved, got {:?}",
            f.unmeasured_reason
        );
    }

    #[test]
    fn an_unmeasurable_base_is_reported_for_a_noted_commit() {
        let repo = Repo::new(1);
        repo.verify("HEAD", "passed");
        let f = freshness_batch(repo.as_str(), &[repo.rev("HEAD")], Some("no-such-base"))
            .pop()
            .expect("one");

        assert!(
            f.verification.is_some(),
            "the note is still readable even when the distance is not"
        );
        assert_eq!(f.distance, None);
        assert_eq!(f.confidence, None);
        assert!(!f.is_fresh);
        // The base is now refused at resolution rather than by `rev-list`, so
        // the reason names the base the caller passed instead of the command
        // that would have used it. Naming the unusable input is the stronger
        // statement of the two.
        assert!(
            f.unmeasured_reason.contains("no-such-base"),
            "the reason must name the base that could not be resolved, got {:?}",
            f.unmeasured_reason
        );
    }

    /// Opening one commit used to cost seven processes: the commit and the
    /// base resolved separately, both notes refs listed, both notes asked for
    /// whether or not the listing had them, and the distance. A note the
    /// listing does not have is no longer asked for, and the base rides the
    /// commit's `cat-file`.
    #[test]
    fn a_single_commit_spends_a_process_only_on_what_it_reads() {
        let repo = Repo::new(3);
        let root = repo.path().canonicalize().unwrap();
        let spawned = || crate::engine::process::spawn_log::spawns_in(&root);

        let unnoted = repo.rev("HEAD~1");
        let before = spawned().len();
        let answer = compute_freshness(repo.as_str(), &unnoted, Some("main"));
        assert_eq!(
            answer.distance,
            Some(1),
            "an unnoted commit is still measured here"
        );
        assert!(answer.notes_readable);
        let used = &spawned()[before..];
        // Four for the freshness; `merge-base --is-ancestor` and
        // `rev-list --left-right --count` now run in-process via `gix_pool`.
        assert_eq!(used.len(), 4, "{used:?}");
        assert!(
            !used.iter().any(|argv| argv.iter().any(|a| a == "show")),
            "{used:?}"
        );

        repo.verify("HEAD~2", "passed");
        let noted = repo.rev("HEAD~2");
        let before = spawned().len();
        let answer = compute_freshness(repo.as_str(), &noted, Some("main"));
        assert!(answer.verification.is_some());
        let used = &spawned()[before..];
        let count = |needle: &str| {
            used.iter()
                .filter(|argv| argv.iter().any(|a| a == needle))
                .count()
        };
        // The note the listing has, read by the blob it named.
        assert_eq!(count("show"), 0, "{used:?}");
        assert_eq!(count("--batch"), 1, "{used:?}");
        // Five as before; the two relation reads now run in-process via `gix_pool`.
        assert_eq!(used.len(), 5, "{used:?}");
    }

    /// Answers are taken by size, so a note holding newlines, a fake header
    /// line or a NUL cannot shift the next answer. A missing blob and an
    /// object that is not a blob are reported, and the stream stays in step
    /// past both.
    /// Streams no working git prints: an answer naming another object, a size
    /// past the end of memory, and a stream that stops between answers. Each
    /// leaves its blob and every later one unread rather than misattributed,
    /// and none panics.
    #[test]
    fn a_batch_stream_out_of_step_attributes_nothing_after_the_fault() {
        let (a, b, c) = ("a".repeat(40), "b".repeat(40), "c".repeat(40));
        let sent = [a.as_str(), b.as_str(), c.as_str()];
        let read = |stream: &[u8]| {
            let mut answers = HashMap::new();
            crate::engine::git_cli::read_batch_answers(
                stream,
                &sent,
                NOTE_BLOB,
                &<[u8]>::to_vec,
                None,
                &mut answers,
            );
            assert_eq!(answers.len(), 3, "every blob is answered");
            answers
        };

        let swapped = format!("{a} blob 2\nhi\n{c} blob 2\nno\n{b} blob 2\nno\n");
        let answers = read(swapped.as_bytes());
        assert_eq!(answers[&a], Ok(b"hi".to_vec()));
        for oid in [&b, &c] {
            let err = answers[oid].as_ref().unwrap_err();
            assert!(
                err.contains("answered") && err.contains(&c),
                "{oid}: {err}",
                err = err.message()
            );
        }

        let huge = format!("{a} blob {}\nhi\n", usize::MAX);
        let answers = read(huge.as_bytes());
        assert!(answers[&a].as_ref().unwrap_err().contains("short"));
        let huge_tree = format!("{a} tree {}\nhi\n", usize::MAX);
        let answers = read(huge_tree.as_bytes());
        assert!(answers[&a].as_ref().is_err_and(|e| e.contains("answered")));

        let stopped = format!("{a} missing\n{b} blob 1\nx\n");
        let answers = read(stopped.as_bytes());
        assert!(answers[&a].as_ref().unwrap_err().contains("missing"));
        assert_eq!(answers[&b], Ok(b"x".to_vec()));
        assert!(answers[&c].as_ref().unwrap_err().contains("nothing"));
    }

    #[test]
    fn note_blobs_are_read_by_size_and_every_failure_is_named() {
        let repo = Repo::new(2);
        let write_blob = |content: &[u8]| -> String {
            let mut child = Command::new("git")
                .args(["hash-object", "-w", "--stdin"])
                .current_dir(repo.path())
                .stdin(std::process::Stdio::piped())
                .stdout(std::process::Stdio::piped())
                .spawn_locked()
                .unwrap();
            use std::io::Write;
            child.stdin.take().unwrap().write_all(content).unwrap();
            let out = child.wait_with_output().unwrap();
            String::from_utf8(out.stdout).unwrap().trim().to_string()
        };
        let tricky =
            b"line one\n0000000000000000000000000000000000000000 blob 3\nabc\n\0tail".to_vec();
        let plain = b"{\"x\":1}".to_vec();
        let a = write_blob(&tricky);
        let b = write_blob(&plain);
        let commit = repo.rev("HEAD");
        let missing = "1".repeat(40);
        let asked = vec![
            a.clone(),
            missing.clone(),
            commit.clone(),
            b.clone(),
            "not-an-oid\nHEAD".to_string(),
            a.clone(),
        ];
        let got = read_note_blobs(repo.path(), &asked);
        assert_eq!(got[&a], Ok(tricky));
        assert_eq!(
            got[&b],
            Ok(plain),
            "the answer after a non-blob kept its place"
        );
        assert!(got[&missing].as_ref().unwrap_err().contains("missing"));
        assert!(got[&commit].as_ref().unwrap_err().contains("is a commit"));
        assert!(got["not-an-oid\nHEAD"]
            .as_ref()
            .unwrap_err()
            .contains("not a note blob id"));
        assert_eq!(got.len(), 5, "a repeated id is asked once");
    }

    /// Many noted commits: every note is read in one process, and each one is
    /// exactly what `git notes show` says it is.
    #[test]
    fn a_batch_reads_every_note_in_one_process_and_matches_notes_show() {
        let repo = Repo::new(6);
        for n in 0..5 {
            repo.verify(
                &format!("HEAD~{n}"),
                if n % 2 == 0 { "passed" } else { "failed" },
            );
        }
        let revs: Vec<String> = (0..6).map(|n| repo.rev(&format!("HEAD~{n}"))).collect();
        let root = repo.path().canonicalize().unwrap();
        let before = crate::engine::process::spawn_log::spawns_in(&root).len();
        let rows = freshness_batch(repo.as_str(), &revs, Some("main"));
        let used = crate::engine::process::spawn_log::spawns_in(&root)[before..].to_vec();
        let count = |needle: &str| {
            used.iter()
                .filter(|argv| argv.iter().any(|a| a == needle))
                .count()
        };
        assert_eq!(count("--batch"), 1, "{used:?}");
        assert_eq!(count("show"), 0, "{used:?}");
        for (row, rev) in rows.iter().zip(&revs) {
            let shown = read_verification_note(repo.as_str(), rev).unwrap();
            assert_eq!(row.verification, shown, "{rev}");
            assert!(row.notes_readable);
        }
        assert!(
            rows[5].verification.is_none(),
            "the unnoted commit stays unnoted"
        );
    }

    /// A broken sessions ref beside a readable verification note. The single
    /// commit keeps the verification it read and says the notes were not all
    /// readable; the badge row keeps neither, as each did before the two
    /// shared one owner. One change: the single commit now names the failure
    /// in `unmeasured_reason`, where it used to leave the reason empty.
    #[test]
    fn a_broken_sessions_ref_keeps_the_single_commits_verification_only() {
        let repo = Repo::new(2);
        repo.verify("HEAD", "passed");
        let sha = repo.rev("HEAD");
        let refs = repo.path().join(".git/refs/notes/gitpulse");
        std::fs::create_dir_all(&refs).expect("mkdir");
        std::fs::write(
            refs.join("sessions"),
            "0000000000000000000000000000000000000001\n",
        )
        .expect("write ref");

        let single = compute_freshness(repo.as_str(), &sha, Some("main"));
        assert!(!single.notes_readable);
        assert!(single.verification.is_some(), "{single:?}");
        assert_eq!(single.distance, Some(0));
        assert!(!single.unmeasured_reason.is_empty(), "the failure is named");

        let row = freshness_batch(repo.as_str(), std::slice::from_ref(&sha), Some("main"))
            .pop()
            .expect("one");
        assert!(!row.notes_readable);
        assert!(row.verification.is_none(), "{row:?}");
        assert_eq!(
            row.distance, None,
            "a badge row cannot select without a listing"
        );
    }

    /// The branch list and the pull-request list ask again on every refresh,
    /// and each ask used to list both notes refs anew: 108 `git notes` in the
    /// first 32 s of one launch. A listing is a function of its notes ref, so
    /// while the ref has not moved it is not asked for again — and the moment
    /// it does move, it is.
    #[test]
    fn a_notes_ref_that_has_not_moved_is_listed_once() {
        let _kept = crate::engine::ref_cache::retention();
        let repo = Repo::new(3);
        repo.verify("HEAD~1", "passed");
        let revs: Vec<String> = (0..3).map(|n| repo.rev(&format!("HEAD~{n}"))).collect();
        let root = repo.path().canonicalize().unwrap();
        let listings = |from: usize| {
            crate::engine::process::spawn_log::spawns_in(&root)[from..]
                .iter()
                .filter(|argv| argv.iter().any(|a| a == "notes"))
                .count()
        };

        crate::engine::ref_cache::eager(|| {
            let before = crate::engine::process::spawn_log::spawns_in(&root).len();
            let first = freshness_batch(repo.as_str(), &revs, Some("main"));
            assert_eq!(listings(before), 2, "both refs are listed the first time");

            let before = crate::engine::process::spawn_log::spawns_in(&root).len();
            let again = freshness_batch(repo.as_str(), &revs, Some("main"));
            assert_eq!(
                listings(before),
                0,
                "neither ref moved, so neither is listed"
            );
            assert_eq!(first, again, "the kept listing answers exactly as git did");

            // A new note moves the verification ref: that listing is asked
            // for again and the new note is seen; the sessions ref is not.
            repo.verify("HEAD", "failed");
            let before = crate::engine::process::spawn_log::spawns_in(&root).len();
            let moved = freshness_batch(repo.as_str(), &revs, Some("main"));
            assert_eq!(listings(before), 1, "only the ref that moved is listed");
            assert_eq!(
                moved[0].verification.as_ref().map(|v| v.verdict.as_str()),
                Some("failed"),
                "{moved:?}"
            );
        });
    }

    /// One `rev-list --count` per noted row was up to 256 processes for one
    /// badge refresh, past the gate's whole burst. Every row the branch and
    /// pull-request lists send is a branch or remote-tracking tip, and one
    /// `for-each-ref` measures all of those at once.
    #[test]
    fn a_batch_of_branch_tips_measures_every_distance_in_one_process() {
        let repo = Repo::new(5);
        for n in 1..5 {
            repo.git(&["branch", &format!("b{n}"), &format!("HEAD~{n}")]);
            repo.verify(&format!("b{n}"), "passed");
        }
        let tips: Vec<String> = (1..5).map(|n| repo.rev(&format!("b{n}"))).collect();
        let root = repo.path().canonicalize().unwrap();
        let before = crate::engine::process::spawn_log::spawns_in(&root).len();
        let rows = freshness_batch(repo.as_str(), &tips, Some("main"));
        let used = crate::engine::process::spawn_log::spawns_in(&root)[before..].to_vec();
        let count = |needle: &str| {
            used.iter()
                .filter(|argv| argv.iter().any(|a| a == needle))
                .count()
        };
        assert_eq!(count("rev-list"), 0, "{used:?}");
        assert_eq!(count("for-each-ref"), 0, "{used:?}");
        let distances: Vec<Option<u32>> = rows.iter().map(|row| row.distance).collect();
        assert_eq!(
            distances,
            vec![Some(1), Some(2), Some(3), Some(4)],
            "{rows:?}"
        );
        for (row, tip) in rows.iter().zip(&tips) {
            let single = compute_freshness(repo.as_str(), tip, Some("main"));
            assert_eq!(row.distance, single.distance, "{tip}");
            assert_eq!(row.confidence, single.confidence, "{tip}");
        }
    }

    /// A noted commit that is no ref's tip is still measured, by its own walk,
    /// beside the tips the one listing measured.
    #[test]
    fn a_noted_commit_off_every_tip_is_still_measured() {
        let repo = Repo::new(4);
        repo.git(&["branch", "b1", "HEAD~1"]);
        repo.verify("b1", "passed");
        repo.verify("HEAD~2", "passed");
        repo.verify("HEAD~3", "passed");
        let revs: Vec<String> = ["b1", "HEAD~2", "HEAD~3"]
            .iter()
            .map(|spec| repo.rev(spec))
            .collect();
        let root = repo.path().canonicalize().unwrap();
        let before = crate::engine::process::spawn_log::spawns_in(&root).len();
        let rows = freshness_batch(repo.as_str(), &revs, Some("main"));
        let used = crate::engine::process::spawn_log::spawns_in(&root)[before..].to_vec();
        let distances: Vec<Option<u32>> = rows.iter().map(|row| row.distance).collect();
        assert_eq!(distances, vec![Some(1), Some(2), Some(3)], "{rows:?}");
        let walks = used
            .iter()
            .filter(|argv| argv.iter().any(|a| a == "rev-list"))
            .count();
        assert_eq!(walks, 2, "one walk per commit no listing covered: {used:?}");
    }

    fn run(success: bool, stderr: &str, incomplete: Option<Incomplete>) -> BoundedRun {
        BoundedRun {
            stdout: Vec::new(),
            stderr: stderr.as_bytes().to_vec(),
            success,
            status_code: if success { 0 } else { 1 },
            signal: None,
            incomplete,
            stderr_incomplete: None,
            cancelled: false,
        }
    }

    /// A listing killed at its deadline exits non-zero with an empty stderr,
    /// which is also how a notes ref that does not exist yet looks. It must be
    /// an error, not "nothing has been noted": the latter shows every commit as
    /// unverified instead of unexamined.
    #[test]
    fn a_notes_listing_cut_short_is_an_error_not_an_empty_set() {
        let deadline = Incomplete::Deadline {
            message: "git notes timed out after 30s".into(),
            over_cap: None,
        };
        let cut = notes_listing(&run(false, "", Some(deadline)), VERIFICATION_NOTES_REF);
        assert!(cut.is_err(), "a timed-out listing read as {cut:?}");

        let over_cap = notes_listing(&run(true, "", Some(Incomplete::OverCap(8))), "refs/notes/x");
        assert!(over_cap.is_err(), "{over_cap:?}");

        let mut cancelled = run(false, "", None);
        cancelled.cancelled = true;
        assert!(notes_listing(&cancelled, "refs/notes/x").is_err());

        // A finished run is what may call a missing ref absence.
        assert_eq!(
            notes_listing(&run(false, "", None), "refs/notes/x"),
            Ok((String::new(), false))
        );
    }

    /// Every revision failed to resolve in a SHA-256 repository: the resolver
    /// accepted only 40-character object names.
    #[test]
    fn a_sha256_repository_resolves_and_notes_its_commits() {
        let dir = tempfile::tempdir().expect("tempdir");
        let repo = Repo(dir);
        repo.git(&["init", "-b", "main", "--object-format=sha256"]);
        crate::test_support::trust_repo(repo.path());
        repo.git(&["config", "user.name", "T"]);
        repo.git(&["config", "user.email", "t@e.com"]);
        std::fs::write(repo.path().join("f"), "1\n").unwrap();
        repo.git(&["add", "-A"]);
        repo.git(&["commit", "-m", "c0"]);
        let sha = repo.rev("HEAD");
        assert_eq!(sha.len(), 64, "the fixture must be a SHA-256 repository");

        let resolved = resolve_revisions(repo.path(), &["HEAD".to_string()], 8);
        assert_eq!(resolved, vec![Ok(sha.clone())]);

        repo.verify("HEAD", "passed");
        let f = freshness_batch(repo.as_str(), &[sha], Some("main"))
            .pop()
            .expect("one row");
        assert!(f.verification.is_some(), "the note was not found: {f:?}");
    }

    #[test]
    fn unhydrated_trailer_commits_resolve_via_fallback_in_freshness_rows() {
        let repo = Repo::new(1);
        std::fs::write(repo.path().join("trailer.txt"), "hello\n").unwrap();
        repo.git(&["add", "trailer.txt"]);
        repo.git(&[
            "commit",
            "-m",
            "feat: plain git clone commit\n\nWaylode-Session: sess-trailer-1\nWaylode-Actor: claude",
        ]);
        let sha = repo.rev("HEAD");

        // No refs/notes/gitpulse/sessions ref exists at all.
        assert!(read_session_note(repo.as_str(), &sha).unwrap().is_none());

        let rows = freshness_rows(
            repo.path(),
            std::slice::from_ref(&sha),
            Some("main"),
            16,
            Unnoted::Skip,
        );
        assert_eq!(rows.len(), 1);
        let row = &rows[0];
        assert_eq!(row.session_basis, "recorded_trailer");
        assert!(!row.session_ambiguous);
        let session = row.session.as_ref().expect("trailer fallback session");
        assert_eq!(session.session_id, "sess-trailer-1");
        assert_eq!(session.actor_kind, "claude");
        assert_eq!(session.attribution.as_deref(), Some("recorded_trailer"));
        assert_eq!(session.window_ms, None);
    }

    /// The in-process trailer read answers exactly what the `cat-file --batch`
    /// read does, spawns nothing, and falls back to the batch when `gix` is
    /// refused.
    #[test]
    fn trailer_sessions_read_in_process_match_the_batch_and_spawn_nothing() {
        let repo = Repo::new(1);
        let mut shas = Vec::new();
        for (n, message) in [
            "feat: one\n\nWaylode-Session: sess-a\nWaylode-Actor: claude",
            "feat: two, no trailer",
            "feat: three\n\nWaylode-Session: sess-c",
        ]
        .iter()
        .enumerate()
        {
            std::fs::write(repo.path().join(format!("t{n}.txt")), "x\n").unwrap();
            repo.git(&["add", "."]);
            repo.git(&["commit", "-m", message]);
            shas.push(repo.rev("HEAD"));
        }
        let root = repo.path().canonicalize().unwrap();
        let spawned = || crate::engine::process::spawn_log::spawns_in(&root).len();

        let batch = read_trailer_sessions_batch(repo.path(), &shas);
        assert_eq!(batch.len(), 2, "{batch:?}");

        let before = spawned();
        let in_process = read_trailer_sessions(repo.path(), &shas);
        assert_eq!(spawned(), before, "the gix read must not spawn");
        assert_eq!(in_process, batch);

        let refused = crate::engine::process::with_forced_spawn_failure_of("cat-file", || {
            read_trailer_sessions(repo.path(), &shas)
        });
        assert!(
            refused.is_empty(),
            "with gix refused the batch read runs, and its forced failure leaves no sessions"
        );
    }

    #[test]
    fn trailer_hydration_writes_notes_skips_existing_and_resolves_via_noted_commits() {
        let repo = Repo::new(1);

        // Commit 1: already has a deterministic recorded note + trailer with a different id.
        std::fs::write(repo.path().join("existing.txt"), "one\n").unwrap();
        repo.git(&["add", "existing.txt"]);
        repo.git(&[
            "commit",
            "-m",
            "feat: existing note\n\nWaylode-Session: trailer-should-not-overwrite\nWaylode-Actor: codex",
        ]);
        let existing_sha = repo.rev("HEAD");
        write_session_note(
            repo.as_str(),
            &existing_sha,
            &SessionEpisodeNote {
                session_id: "recorded-owner-session".into(),
                actor_kind: "claude".into(),
                transcript_path: Some("/tmp/recorded.jsonl".into()),
                created_at: 1_788_000_000,
                summary: Some("original recorded note".into()),
                attribution: Some("recorded".into()),
                window_ms: None,
            },
        )
        .expect("write existing recorded note");

        // Commit 2: trailer-only commit (no note yet).
        std::fs::write(repo.path().join("trailer_only.txt"), "two\n").unwrap();
        repo.git(&["add", "trailer_only.txt"]);
        repo.git(&[
            "commit",
            "-m",
            "feat: cloned trailer commit\n\nWaylode-Session: sess-hydrated-2\nWaylode-Actor: gemini",
        ]);
        let trailer_sha = repo.rev("HEAD");

        // Before hydration: trailer_sha is not in noted_commits and resolves via fallback.
        let before_noted = noted_commits(repo.path(), SESSION_NOTES_REF).unwrap();
        assert!(!before_noted.contains_key(&trailer_sha));
        let before_rows = freshness_rows(
            repo.path(),
            std::slice::from_ref(&trailer_sha),
            Some("main"),
            16,
            Unnoted::Skip,
        );
        assert_eq!(before_rows[0].session_basis, "recorded_trailer");
        assert_eq!(before_rows[0].distance, None);

        // Hydrate via GitWriter wrapper (which delegates under repo_mutation_lock).
        let report = crate::engine::git_writer::GitWriter::hydrate_trailer_session_notes(
            repo.as_str(),
            Some(10),
        )
        .expect("hydrate trailer session notes");
        assert_eq!(report.scanned, 2);
        assert_eq!(report.hydrated, 1);
        assert_eq!(report.skipped_existing, 1);
        assert!(!report.truncated);

        // Existing recorded note was NOT overwritten.
        let kept = read_session_note(repo.as_str(), &existing_sha)
            .unwrap()
            .expect("existing note must remain");
        assert_eq!(kept.session_id, "recorded-owner-session");
        assert_eq!(kept.attribution.as_deref(), Some("recorded"));
        assert_eq!(kept.summary.as_deref(), Some("original recorded note"));

        // Hydrated note was written with attribution "recorded_trailer".
        let hydrated = read_session_note(repo.as_str(), &trailer_sha)
            .unwrap()
            .expect("hydrated note must exist");
        assert_eq!(hydrated.session_id, "sess-hydrated-2");
        assert_eq!(hydrated.actor_kind, "gemini");
        assert_eq!(hydrated.attribution.as_deref(), Some("recorded_trailer"));
        assert_eq!(hydrated.window_ms, None);

        // Subsequent freshness_rows resolves via noted_commits (fast notes index).
        let after_noted = noted_commits(repo.path(), SESSION_NOTES_REF).unwrap();
        assert!(after_noted.contains_key(&trailer_sha));
        let after_rows = freshness_rows(
            repo.path(),
            std::slice::from_ref(&trailer_sha),
            Some("main"),
            16,
            Unnoted::Skip,
        );
        assert_eq!(after_rows[0].session_basis, "recorded_trailer");
        assert_eq!(after_rows[0].distance, Some(0));
        let session = after_rows[0].session.as_ref().expect("hydrated session");
        assert_eq!(session.session_id, "sess-hydrated-2");
        assert_eq!(session.attribution.as_deref(), Some("recorded_trailer"));
    }

    fn trailer_commit(repo: &Repo, file: &str, session: &str) -> String {
        std::fs::write(repo.path().join(file), "x\n").unwrap();
        repo.git(&["add", file]);
        repo.git(&[
            "commit",
            "-m",
            &format!("feat: {file}\n\nWaylode-Session: {session}"),
        ]);
        repo.rev("HEAD")
    }

    /// The pass runs right after a repository opens. While it scanned, it held
    /// the lock every write needs, so a first click waited for the scan.
    #[test]
    fn trailer_hydration_scans_while_another_write_holds_the_lock() {
        let repo = Repo::new(1);
        let sha = trailer_commit(&repo, "one.txt", "sess-lock");
        let root = repo.path().canonicalize().unwrap();
        let lock = crate::engine::git_writer::repo_mutation_lock(&root);
        let held = lock.lock().unwrap();

        std::thread::scope(|scope| {
            let pass = scope.spawn(|| hydrate_trailer_session_notes(repo.as_str(), None));
            let scan_ran = || {
                crate::engine::process::spawn_log::spawns_in(&root)
                    .iter()
                    .any(|argv| argv.iter().any(|arg| arg.starts_with("--grep=^Waylode")))
            };
            let deadline = Instant::now() + Duration::from_secs(10);
            while !scan_ran() && Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(100));
            }
            let scanned = scan_ran();
            let unwritten = read_session_note(repo.as_str(), &sha).unwrap().is_none();
            drop(held);
            let report = pass.join().unwrap().expect("hydrate");
            assert!(scanned, "the scan waited for the write lock");
            assert!(unwritten, "a note was written without the lock");
            assert_eq!(report.hydrated, 1);
        });
    }

    #[test]
    fn hydrated_notes_arrive_in_one_commit_on_top_of_the_recorded_ones() {
        let repo = Repo::new(1);
        let recorded = trailer_commit(&repo, "zero.txt", "sess-zero");
        let shas = [
            trailer_commit(&repo, "one.txt", "sess-one"),
            trailer_commit(&repo, "two.txt", "sess-two"),
        ];
        let note = SessionEpisodeNote {
            session_id: "sess-recorded".into(),
            actor_kind: "codex".into(),
            transcript_path: None,
            created_at: 1,
            summary: None,
            attribution: None,
            window_ms: None,
        };
        write_session_note(repo.as_str(), &recorded, &note).unwrap();
        let before = repo.rev(SESSION_NOTES_REF);

        let report = hydrate_trailer_session_notes(repo.as_str(), None).unwrap();
        assert_eq!((report.hydrated, report.skipped_existing), (2, 1));
        assert_eq!(repo.rev(&format!("{SESSION_NOTES_REF}^")), before);
        for (sha, session) in shas.iter().zip(["sess-one", "sess-two"]) {
            let read = read_session_note(repo.as_str(), sha).unwrap().unwrap();
            assert_eq!(read.session_id, session);
        }
        let kept = read_session_note(repo.as_str(), &recorded)
            .unwrap()
            .unwrap();
        assert_eq!(kept.session_id, "sess-recorded");
    }

    /// With the scan outside the lock, a note can be recorded in between.
    #[test]
    fn a_note_recorded_after_the_scan_is_not_replaced_by_the_trailer() {
        let repo = Repo::new(1);
        let sha = trailer_commit(&repo, "one.txt", "sess-claimed");
        let (report, found) = scan_trailer_sessions(repo.path(), 10).unwrap();
        assert_eq!(found.len(), 1);

        let mut recorded = found[0].1.clone();
        recorded.session_id = "sess-recorded".into();
        recorded.attribution = None;
        write_session_note(repo.as_str(), &sha, &recorded).unwrap();

        let report = write_trailer_sessions(repo.path(), report, &found).unwrap();
        assert_eq!((report.hydrated, report.skipped_existing), (0, 1));
        let kept = read_session_note(repo.as_str(), &sha).unwrap().unwrap();
        assert_eq!(kept.session_id, "sess-recorded");
        assert_eq!(kept.attribution.as_deref(), Some("recorded"));
    }

    /// Another program does not take this process's lock.
    #[test]
    fn a_note_added_between_the_listing_and_the_write_is_kept() {
        let repo = Repo::new(1);
        let first = trailer_commit(&repo, "one.txt", "sess-one");
        let second = trailer_commit(&repo, "two.txt", "sess-two");
        let (report, found) = scan_trailer_sessions(repo.path(), 10).unwrap();
        assert_eq!(found.len(), 2);
        let mut recorded = found[0].1.clone();
        recorded.attribution = None;
        recorded.session_id = "sess-recorded".into();

        // The ref appears, then moves, after `tip` was read.
        for (sha, tip) in [&first, &second].into_iter().zip([None, Some(())]) {
            let tip = tip.and_then(|()| session_notes_tip(repo.path()).unwrap());
            write_session_note(repo.as_str(), sha, &recorded).unwrap();
            let now = repo.rev(SESSION_NOTES_REF);
            let wrote = add_trailer_notes(repo.path(), tip.as_deref(), &found).unwrap();
            assert_eq!(wrote, None, "the ref moved");
            assert_eq!(repo.rev(SESSION_NOTES_REF), now);
            let kept = read_session_note(repo.as_str(), sha).unwrap().unwrap();
            assert_eq!(kept.session_id, "sess-recorded");
        }
        let report = write_trailer_sessions(repo.path(), report, &found).unwrap();
        assert_eq!((report.hydrated, report.skipped_existing), (0, 2));
    }

    #[test]
    fn trailers_are_noted_on_a_notes_ref_that_holds_no_note() {
        let repo = Repo::new(1);
        let sha = trailer_commit(&repo, "one.txt", "sess-one");
        repo.git(&["notes", "--ref", SESSION_NOTES_REF, "add", "-m", "x", &sha]);
        repo.git(&["notes", "--ref", SESSION_NOTES_REF, "remove", &sha]);

        let report = hydrate_trailer_session_notes(repo.as_str(), None).unwrap();
        assert_eq!(report.hydrated, 1);
        let read = read_session_note(repo.as_str(), &sha).unwrap().unwrap();
        assert_eq!(read.session_id, "sess-one");
    }
}

#[cfg(test)]
#[path = "provenance_relation_tests.rs"]
mod relation_tests;

#[cfg(test)]
mod green_ref_tests {
    use super::*;
    use crate::procguard::LockedSpawn;
    use std::process::Command;

    fn repo_with_branch_commits() -> (tempfile::TempDir, String, String, String) {
        let dir = tempfile::tempdir().expect("tempdir");
        let git = |args: &[&str]| -> String {
            let out = Command::new("git")
                .args(args)
                .current_dir(dir.path())
                .output_locked()
                .expect("git");
            assert!(
                out.status.success(),
                "git {args:?} failed: {}",
                String::from_utf8_lossy(&out.stderr)
            );
            String::from_utf8_lossy(&out.stdout).trim().to_string()
        };
        git(&["init", "-b", "main"]);
        git(&["config", "user.name", "Test"]);
        git(&["config", "user.email", "test@test.com"]);
        crate::test_support::trust_repo(dir.path());

        std::fs::write(dir.path().join("f.txt"), "1\n").unwrap();
        git(&["add", "-A"]);
        git(&["commit", "-m", "c1"]);
        let c1 = git(&["rev-parse", "HEAD"]);

        std::fs::write(dir.path().join("f.txt"), "2\n").unwrap();
        git(&["add", "-A"]);
        git(&["commit", "-m", "c2"]);
        let c2 = git(&["rev-parse", "HEAD"]);

        git(&["checkout", "-b", "side", &c1]);
        std::fs::write(dir.path().join("side.txt"), "side\n").unwrap();
        git(&["add", "-A"]);
        git(&["commit", "-m", "side"]);
        let side = git(&["rev-parse", "HEAD"]);
        git(&["checkout", "main"]);

        (dir, c1, c2, side)
    }

    #[test]
    fn advance_green_ref_creates_advances_monotonically_and_refuses_rewind() {
        let (dir, c1, c2, side) = repo_with_branch_commits();
        let repo = dir.path();

        // Initial CAS create.
        assert!(advance_green_ref(repo, "main", &c1).expect("create green ref"));
        assert_eq!(
            read_exact_ref(repo, "refs/gitpulse/green/main").unwrap(),
            Some(c1.clone())
        );

        // Idempotent no-op when already at verified_oid.
        assert!(!advance_green_ref(repo, "main", &c1).expect("no-op at same oid"));

        // Monotonic forward advance succeeds.
        assert!(advance_green_ref(repo, "main", &c2).expect("advance forward"));
        assert_eq!(
            read_exact_ref(repo, "refs/gitpulse/green/main").unwrap(),
            Some(c2.clone())
        );

        // Backward rewind is refused and ref stays at c2.
        let rewind = advance_green_ref(repo, "main", &c1);
        assert!(rewind.is_err(), "expected rewind refusal, got {rewind:?}");
        assert_eq!(
            read_exact_ref(repo, "refs/gitpulse/green/main").unwrap(),
            Some(c2.clone())
        );

        // Diverged non-descendant commit is also refused.
        let diverged = advance_green_ref(repo, "main", &side);
        assert!(
            diverged.is_err(),
            "expected diverged refusal, got {diverged:?}"
        );
        assert_eq!(
            read_exact_ref(repo, "refs/gitpulse/green/main").unwrap(),
            Some(c2)
        );
    }

    #[test]
    fn advance_green_ref_rejects_decoys_and_ignores_dwim_shadow() {
        let (dir, c1, c2, _) = repo_with_branch_commits();
        let repo = dir.path();

        // Invalid branch names / DWIM decoys are rejected.
        for bad in [
            "",
            "HEAD",
            "-flag",
            "refs/heads/main",
            "refs/refs/heads/main",
            "heads/refs/main",
            "tags/refs/main",
            "remotes/refs/main",
            "feat..bar",
            "feat.lock",
        ] {
            let res = advance_green_ref(repo, bad, &c1);
            assert!(res.is_err(), "bad branch {bad:?} should be rejected");
        }

        // Non-commit OID (tree OID) and bogus OID are rejected.
        let tree_oid = git_complete_text(repo, &["rev-parse", "HEAD^{tree}"], "rev-parse")
            .unwrap()
            .trim()
            .to_string();
        assert!(advance_green_ref(repo, "main", &tree_oid).is_err());
        assert!(advance_green_ref(repo, "main", &"ab".repeat(20)).is_err());

        // Plant a DWIM decoy at refs/heads/refs/gitpulse/green/main pointing to c2.
        let decoy = git_captured(
            repo,
            &["update-ref", "refs/heads/refs/gitpulse/green/main", &c2],
        )
        .unwrap();
        assert!(decoy.success);

        // Exact non-DWIM lookup ignores the decoy and creates refs/gitpulse/green/main at c1.
        assert!(advance_green_ref(repo, "main", &c1).expect("ignore DWIM decoy"));
        assert_eq!(
            read_exact_ref(repo, "refs/gitpulse/green/main").unwrap(),
            Some(c1)
        );
    }

    #[test]
    fn verification_note_tree_oid_roundtrips_and_omits_when_none() {
        let (dir, c1, _, _) = repo_with_branch_commits();
        let path = dir.path().to_str().unwrap();
        let tree_oid = git_complete_text(
            dir.path(),
            &["rev-parse", &format!("{c1}^{{tree}}")],
            "rev-parse",
        )
        .unwrap()
        .trim()
        .to_string();

        let without_tree = VerificationNote {
            verdict: "passed".into(),
            verified_at: 1_788_000_000,
            checked_by: "ci.local".into(),
            task_id: None,
            details: None,
            tree_oid: None,
        };
        let encoded = serde_json::to_string(&without_tree).unwrap();
        assert!(!encoded.contains("tree_oid"), "{encoded}");

        let with_tree = VerificationNote {
            tree_oid: Some(tree_oid),
            ..without_tree
        };
        write_verification_note(path, &c1, &with_tree).expect("write");
        assert_eq!(read_verification_note(path, &c1).unwrap(), Some(with_tree));
    }
}
