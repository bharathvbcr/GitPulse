// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! A bounded summary of what the sender had changed, stored beside a message.
//!
//! A message that says "I changed the parser" tells its reader nothing it can
//! check. With `include_change_brief: true` the server that takes the send reads
//! the sender's checkout itself and stores what it found: the commit, the files,
//! what DevMap says they reach, and which other checkouts hold the same files.
//!
//! - Every part says whether it was read. A code graph that is missing or could
//!   not answer is `impact.ok: false` with the reason, never "no impact".
//! - Names that look like credentials are left out and counted.
//! - It is a claim. Inside one clone Waylode computed it in the sender's own
//!   server process; one that came in a packet is only what the other host
//!   wrote ([`BriefTrust`]), whatever the packet says about itself.

use super::{same_path, ChangeContext, CollisionRisk};
use crate::engine::agent_bus::identity::has_unseen_character;
use crate::engine::handoff;
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
use std::path::Path;

/// The shape of [`ChangeBrief`]. A reader shows a later one as it is.
pub const CHANGE_BRIEF_VERSION: u32 = 1;

/// Most a brief may take as stored. The mailbox shows a reader this much of a
/// body too, so a brief never outweighs the message it is beside.
pub const MAX_CHANGE_BRIEF_BYTES: usize = 6 * 1024;

/// Less than any brief takes, so a full body is refused before the checkout is
/// read.
const MIN_ROOM: usize = 512;
const MAX_FILES: usize = 40;
const MAX_SYMBOLS: usize = 20;
const MAX_TESTS: usize = 20;
const MAX_COLLISIONS: usize = 10;
/// Longest name kept in a row, and longest reason.
const MAX_NAME_BYTES: usize = 256;
const MAX_REASON_BYTES: usize = 240;

/// What a reader may take a brief for.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BriefTrust {
    /// Read from the sender's checkout by the Waylode server that took the
    /// send, in this clone. Any process that can write the bus could have
    /// written it, so it is still to be checked against the repository.
    ComputedInThisClone,
    /// Came from another host. Nothing here computed or checked it.
    #[default]
    UnverifiedClaim,
}

/// What a message's sender had changed when it sent it.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChangeBrief {
    pub v: u32,
    #[serde(default)]
    pub trust: BriefTrust,
    /// The commit `files` is measured against, or `None` with `head_note`.
    #[serde(default)]
    pub head_oid: Option<String>,
    #[serde(default)]
    pub branch: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub head_note: Option<String>,
    /// Whether a remote-tracking ref held `head_oid` when the sender's clone
    /// last fetched or pushed, so another clone can fetch it. `None` when this
    /// could not be told.
    #[serde(default)]
    pub base_on_remote: Option<bool>,
    #[serde(default)]
    pub captured_at_ms: u64,
    /// Why `files` is not the sender's changes: the working tree could not be
    /// read. Absent when it was.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub files_error: Option<String>,
    #[serde(default)]
    pub files: Vec<BriefFile>,
    /// Uncommitted files in the checkout, listed or not.
    #[serde(default)]
    pub files_total: u32,
    /// Names left out anywhere below because they look like credentials.
    #[serde(default)]
    pub withheld: u32,
    /// True when some list was cut to fit.
    #[serde(default)]
    pub truncated: bool,
    #[serde(default)]
    pub impact: BriefImpact,
    /// How current the index behind `impact` was. Absent when none answered.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub freshness: Option<BriefFreshness>,
    #[serde(default)]
    pub collisions: BriefCollisions,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct BriefFile {
    pub path: String,
    /// The two letters `git status --porcelain` gives it.
    #[serde(default)]
    pub status: String,
}

/// What DevMap said the change reaches. `ok: false` is "not looked at".
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct BriefImpact {
    #[serde(default)]
    pub ok: bool,
    #[serde(default)]
    pub error: String,
    /// False when some changed line was not placed in the graph or the walk
    /// stopped early: the counts are then a floor.
    #[serde(default)]
    pub complete: bool,
    #[serde(default)]
    pub symbols_total: u32,
    #[serde(default)]
    pub files_total: u32,
    #[serde(default)]
    pub unattributed: u32,
    #[serde(default)]
    pub symbols: Vec<BriefSymbol>,
    #[serde(default)]
    pub tests: Vec<String>,
    #[serde(default)]
    pub tests_total: u32,
    /// Why the walk stopped early.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub incomplete_because: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct BriefSymbol {
    pub name: String,
    #[serde(default)]
    pub file: String,
    #[serde(default)]
    pub distance: u32,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct BriefFreshness {
    /// `None` when the index could not say.
    #[serde(default)]
    pub is_fresh: Option<bool>,
    #[serde(default)]
    pub indexed_head: Option<String>,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub reason: String,
}

/// Files other checkouts of the sender's clone had changed too. `ok: false` is
/// a scan that did not reach every checkout.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct BriefCollisions {
    #[serde(default)]
    pub ok: bool,
    #[serde(default)]
    pub error: String,
    #[serde(default)]
    pub total: u32,
    #[serde(default)]
    pub files: Vec<BriefCollision>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct BriefCollision {
    pub path: String,
    /// The other checkouts, by branch, or `detached`.
    #[serde(default)]
    pub branches: Vec<String>,
}

/// `text` on one line, without hidden characters, at most `max` bytes. Secrets
/// and paths of this machine are masked where a packet is built, as for a body.
fn plain(text: &str, max: usize) -> String {
    let mut out = String::new();
    for c in text.trim().chars() {
        let c = if c.is_control() || has_unseen_character(c.encode_utf8(&mut [0; 4])) {
            ' '
        } else {
            c
        };
        if out.len() + c.len_utf8() > max {
            break;
        }
        out.push(c);
    }
    out
}

fn reason(text: &str) -> String {
    plain(&crate::ledger::redact::text(text), MAX_REASON_BYTES)
}

/// Lets a file name through, or counts it. One credential file named by three lists
/// is one name withheld.
#[derive(Default)]
struct Names(BTreeSet<String>);

impl Names {
    fn keep(&mut self, path: &str) -> Option<String> {
        // Read as it would be shown, so a hidden character cannot disguise the ending.
        let shown: String = path
            .chars()
            .filter(|c| !has_unseen_character(c.encode_utf8(&mut [0; 4])))
            .collect();
        if handoff::secret_like_reason(&shown).is_some() {
            self.0.insert(shown);
            return None;
        }
        Some(crate::ledger::redact::text(path))
    }
}

/// What the size of one message leaves for a brief beside `body`, which counts escaped, as the
/// bus stores it.
fn room_beside(body: &str) -> usize {
    let body = serde_json::to_string(body.trim()).map_or(usize::MAX, |json| json.len());
    crate::engine::agent_bus::MAX_MESSAGE_BODY_BYTES.saturating_sub(body)
}

impl ChangeBrief {
    /// Reads the checkout at `worktree` (or `repo_path`), and keeps what fits
    /// beside `body` in the size of one message. `Err` is that not even the empty
    /// lists fit.
    pub fn read(repo_path: &str, worktree: Option<&str>, body: &str) -> Result<Self, String> {
        let room = room_beside(body);
        if room < MIN_ROOM {
            return Err(too_large(room, MIN_ROOM));
        }
        let context = super::change_context(repo_path, worktree);
        let on_remote = context
            .changes
            .head_oid
            .as_deref()
            .and_then(|head| handoff::base_on_remote(Path::new(repo_path), head).0);
        Self::of(&context, on_remote).fitted(room)
    }

    fn of(context: &ChangeContext, base_on_remote: Option<bool>) -> Self {
        let mut names = Names::default();
        let changes = &context.changes;
        let mut files: Vec<BriefFile> = changes
            .files
            .iter()
            .filter_map(|f| {
                Some(BriefFile {
                    path: names.keep(&f.path)?,
                    status: f.status_code.clone(),
                })
            })
            .collect();
        let mut truncated = changes.truncated || files.len() > MAX_FILES;
        files.truncate(MAX_FILES);

        let (impact, freshness, cut) = impact_of(context, &mut names);
        truncated |= cut;
        let (collisions, cut) = collisions_of(&context.collisions, context, &mut names);
        truncated |= cut;
        Self {
            v: CHANGE_BRIEF_VERSION,
            trust: BriefTrust::ComputedInThisClone,
            head_oid: changes.head_oid.clone(),
            branch: changes.branch.clone(),
            head_note: changes.head_note.as_deref().map(reason),
            base_on_remote,
            captured_at_ms: changes.captured_at_ms,
            files_error: (!changes.ok).then(|| reason(&changes.error)),
            files,
            files_total: changes.total,
            withheld: u32::try_from(names.0.len()).unwrap_or(u32::MAX),
            truncated,
            impact,
            freshness,
            collisions,
        }
    }

    /// Bytes this takes in `messages.json`, which is written indented.
    pub(crate) fn stored_len(&self) -> usize {
        // Three levels deep there, so each line has six more spaces.
        serde_json::to_string_pretty(self)
            .map_or(usize::MAX, |json| json.len() + 6 * json.lines().count())
    }

    /// This brief with its lists cut, the largest first, until it takes at most
    /// `room` bytes and no more than [`MAX_CHANGE_BRIEF_BYTES`].
    fn fitted(mut self, room: usize) -> Result<Self, String> {
        let room = room.min(MAX_CHANGE_BRIEF_BYTES);
        while self.stored_len() > room {
            let sizes = [
                self.files.len() * 2,
                self.impact.symbols.len() * 4,
                self.impact.tests.len(),
                self.collisions.files.len() * 4,
            ];
            let largest = (0..sizes.len()).max_by_key(|&i| sizes[i]).unwrap_or(0);
            if sizes[largest] == 0 {
                return Err(too_large(room, self.stored_len()));
            }
            self.truncated = true;
            match largest {
                0 => halve(&mut self.files),
                1 => halve(&mut self.impact.symbols),
                2 => halve(&mut self.impact.tests),
                _ => halve(&mut self.collisions.files),
            }
        }
        Ok(self)
    }

    /// This brief with every text passed through `clean`, as a packet carries
    /// it: outside this clone it is a claim.
    pub(crate) fn mapped(&self, clean: &dyn Fn(&str) -> String) -> Self {
        let mut out = self.clone();
        out.trust = BriefTrust::UnverifiedClaim;
        let option = |v: &mut Option<String>| *v = v.as_deref().map(clean);
        option(&mut out.branch);
        option(&mut out.head_note);
        option(&mut out.files_error);
        option(&mut out.impact.incomplete_because);
        out.impact.error = clean(&out.impact.error);
        out.collisions.error = clean(&out.collisions.error);
        for file in &mut out.files {
            file.path = clean(&file.path);
        }
        for symbol in &mut out.impact.symbols {
            symbol.name = clean(&symbol.name);
            symbol.file = clean(&symbol.file);
        }
        for test in &mut out.impact.tests {
            *test = clean(test);
        }
        for row in &mut out.collisions.files {
            row.path = clean(&row.path);
            for branch in &mut row.branches {
                *branch = clean(branch);
            }
        }
        if let Some(freshness) = &mut out.freshness {
            freshness.reason = clean(&freshness.reason);
        }
        out
    }

    /// A brief another host sent with `body`, as this clone keeps it: bounded like
    /// one made here, by the room `body` leaves too, its credential-like names left
    /// out whatever the sender did, and marked as the claim it is. `None` when it
    /// says nothing or cannot fit.
    pub(crate) fn received(&self, now_ms: u64, body: &str) -> Option<Self> {
        if self.v == 0 {
            return None;
        }
        let mut whole = self.clone();
        let mut names = Names::default();
        // Names are judged whole: cut to length, one could lose the ending that
        // gives it away.
        whole.files.truncate(MAX_FILES);
        whole.files.retain(|f| names.keep(&f.path).is_some());
        let impact = &mut whole.impact;
        impact.symbols.truncate(MAX_SYMBOLS);
        impact.symbols.retain(|s| names.keep(&s.file).is_some());
        impact.tests.truncate(MAX_TESTS);
        impact.tests.retain(|t| names.keep(t).is_some());
        let rows = &mut whole.collisions.files;
        rows.truncate(MAX_COLLISIONS);
        rows.retain(|c| names.keep(&c.path).is_some());
        for row in rows {
            row.branches.truncate(MAX_COLLISIONS);
        }
        let mut out = whole.mapped(&|text| plain(text, MAX_NAME_BYTES));
        for file in &mut out.files {
            file.status.retain(|c| c == ' ' || c.is_ascii_graphic());
            file.status.truncate(2);
        }
        let oid = |v: &mut Option<String>| {
            *v = v
                .take()
                .filter(|o| crate::engine::git_writer::is_full_oid(o));
        };
        oid(&mut out.head_oid);
        if let Some(freshness) = &mut out.freshness {
            oid(&mut freshness.indexed_head);
        }
        out.captured_at_ms = out.captured_at_ms.min(now_ms);
        out.truncated |= whole.lengths() != self.lengths();
        out.withheld = out
            .withheld
            .saturating_add(u32::try_from(names.0.len()).unwrap_or(u32::MAX));
        out.fitted(room_beside(body)).ok()
    }

    fn lengths(&self) -> [usize; 5] {
        [
            self.files.len(),
            self.impact.symbols.len(),
            self.impact.tests.len(),
            self.collisions.files.len(),
            self.collisions.files.iter().map(|c| c.branches.len()).sum(),
        ]
    }

    /// One line for the hook text, which has no room for the brief itself.
    /// `waylode_agent_status` still shows it once the message has been read.
    #[must_use]
    pub fn headline(&self) -> String {
        let at = self
            .head_oid
            .as_deref()
            .map_or("no commit", |oid| &oid[..12.min(oid.len())]);
        let files = match &self.files_error {
            Some(_) => "changed files not read".to_string(),
            None => format!("{} uncommitted file(s)", self.files_total),
        };
        let impact = if !self.impact.ok {
            "impact not known".to_string()
        } else {
            format!(
                "{}{} symbol(s) reached",
                if self.impact.complete {
                    ""
                } else {
                    "at least "
                },
                self.impact.symbols_total
            )
        };
        format!("{files} at {at}, {impact}; waylode_agent_status with this msg_id has the brief")
    }
}

fn too_large(room: usize, needed: usize) -> String {
    format!(
        "change_brief_too_large: a message and its change brief share one size limit, and the body leaves {room} bytes where the brief needs {needed}; shorten the body or leave include_change_brief out"
    )
}

fn halve<T>(list: &mut Vec<T>) {
    list.truncate(list.len() / 2);
}

fn impact_of(
    context: &ChangeContext,
    names: &mut Names,
) -> (BriefImpact, Option<BriefFreshness>, bool) {
    let Some(summary) = context.impact.as_ref().filter(|_| context.impact_ok) else {
        let error = match context.impact_error.trim() {
            "" => "the code graph gave no answer",
            why => why,
        };
        let impact = BriefImpact {
            error: reason(error),
            ..BriefImpact::default()
        };
        return (impact, None, false);
    };
    // Nothing was walked, so no reach was found: to report it as none would call the commits the
    // sender made harmless.
    if summary.change == "clean" {
        let impact = BriefImpact {
            error: "there is no uncommitted change to measure; committed work is not covered"
                .into(),
            ..BriefImpact::default()
        };
        return (impact, None, false);
    }
    let symbols: Vec<BriefSymbol> = summary
        .impacted
        .iter()
        .filter_map(|s| {
            Some(BriefSymbol {
                file: names.keep(&s.file_path)?,
                name: crate::ledger::redact::text(&s.qualified_name),
                distance: s.distance,
            })
        })
        .collect();
    let tests: Vec<String> = summary
        .affected_tests
        .iter()
        .filter_map(|t| names.keep(&t.path))
        .collect();
    let cut = summary.truncated || symbols.len() > MAX_SYMBOLS || tests.len() > MAX_TESTS;
    let freshness = summary.freshness.as_ref().map(|f| BriefFreshness {
        is_fresh: f.is_fresh,
        indexed_head: summary.indexed_head.clone(),
        reason: reason(
            f.freshness_reason
                .as_deref()
                .or(f.reason.as_deref())
                .unwrap_or_default(),
        ),
    });
    let impact = BriefImpact {
        ok: true,
        error: String::new(),
        complete: summary.complete && !summary.truncated,
        symbols_total: summary.impacted_symbols_total,
        files_total: summary.impacted_files_count,
        unattributed: summary.unattributed_count,
        tests_total: u32::try_from(tests.len()).unwrap_or(u32::MAX),
        symbols: symbols.into_iter().take(MAX_SYMBOLS).collect(),
        tests: tests.into_iter().take(MAX_TESTS).collect(),
        incomplete_because: summary.walk_incomplete.as_deref().map(reason),
    };
    (impact, freshness, cut)
}

fn collisions_of(
    risk: &CollisionRisk,
    context: &ChangeContext,
    names: &mut Names,
) -> (BriefCollisions, bool) {
    let own = context.worktree.path.as_str();
    let mut cut = risk.truncated;
    let rows: Vec<BriefCollision> = risk
        .items
        .iter()
        .filter_map(|item| {
            let path = names.keep(&item.path)?;
            let mut branches: Vec<String> = item
                .worktrees
                .iter()
                .filter(|party| !same_path(&party.path, own))
                .map(|party| party.branch.clone().unwrap_or_else(|| "detached".into()))
                .collect();
            cut |= branches.len() > MAX_COLLISIONS;
            branches.truncate(MAX_COLLISIONS);
            Some(BriefCollision { path, branches })
        })
        .collect();
    cut |= rows.len() > MAX_COLLISIONS;
    let collisions = BriefCollisions {
        ok: risk.ok,
        error: reason(&risk.error),
        total: risk.overlapping_files,
        files: rows.into_iter().take(MAX_COLLISIONS).collect(),
    };
    (collisions, cut)
}

#[cfg(test)]
#[path = "change_brief_tests.rs"]
mod tests;
