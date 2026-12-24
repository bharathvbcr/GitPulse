// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Brings the task board of an earlier build to where this one keeps it.
//!
//! The board lived at `<profile>/workbench.sqlite` (and, before the rename, in
//! the `GitPulse` profile) and now lives at `<profile>/oss/workbench.sqlite`.
//! Nothing moved it, so an updated Waylode opened an empty board.
//!
//! The host that owns the profile, and so upgrades its schema, runs [`adopt`]
//! before it opens the board. Every other process asks [`pending`] and refuses
//! with the reason until that has happened: copying a large board does not
//! belong inside a tool call, and a server older or newer than the app does not
//! change its data.
//!
//! The rules:
//! - The earlier board is copied, never moved or changed.
//! - It is adopted when there is no board yet, or the one there holds nothing a
//!   person or an agent made. That empty board is kept as a backup.
//! - A board that holds anything is never replaced or merged into. Deleted tasks
//!   alone do not keep a new board from giving way to an older one with live tasks.
//! - It is decided once. The answer is written beside the board, so a board
//!   someone empties later stays empty.
//! - A board counts as adopted when the one in place is seen to be the copy.
//! - Tasks an earlier board has and this one lacks are named, also when an old
//!   server adds them after the copy was made.
//! - An earlier board that cannot be read is an error that names it, never an
//!   empty board.

use crate::workspace::migrate::{snapshot_sqlite, verify_sqlite_integrity};
use rusqlite::{Connection, OpenFlags};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

const RECORD: &str = "board-adoption.json";
/// Why the last try failed, for the processes that can only wait. Beside the
/// record, which stays open.
const FAILURE: &str = "board-adoption.failed.txt";
/// How long a second host waits for the first one. A large board can take
/// longer to copy; that host then says another process is bringing it over.
const LOCK_WAIT: Duration = Duration::from_secs(60);
const BUSY_WAIT: Duration = Duration::from_secs(5);

/// Tables whose rows the store writes by itself. A row in any other table is
/// something a person or an agent made, so a table added later counts as
/// content until someone decides otherwise.
///
/// A registered repository is here because using the board registers the
/// repository in front of it; the event, revision and request logs only
/// describe rows of other tables.
const BOOKKEEPING: &[&str] = &[
    "schema_version",
    "work_events",
    "work_meta",
    "work_repositories",
    "work_requests",
    "work_revisions",
];
/// One-row settings the schema seeds at revision 1; a later revision is a
/// person's choice.
const SEEDED_SETTINGS: &[&str] = &["work_automation", "work_notification_settings"];

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum State {
    /// The copy is ready and about to be put in place.
    Adopting,
    Adopted,
    /// The board already held something, so the earlier one was left alone.
    Kept,
}

/// An earlier board that was not adopted.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct OlderBoard {
    pub path: PathBuf,
    /// `None` when it could not be read.
    pub items: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Record {
    state: State,
    /// The earlier board this one is a copy of.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    source: Option<PathBuf>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    older: Vec<OlderBoard>,
    /// The id the store gave the copied board, by which it is known in place.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    board: Option<String>,
    /// What `source` held when it was copied.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    seen: Option<Tally>,
    /// A person chose to go on without the earlier board. Until the profile is
    /// settled, a later choice to bring it over takes that back.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    declined: bool,
}

/// Why no earlier board is adopted, whatever it holds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Leave {
    /// Labs keeps a board of its own.
    Edition,
    Declined,
}

/// The tasks of a board. Any write to one raises the sum of the revisions.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
struct Tally {
    items: u64,
    revisions: u64,
}

/// What a board holds, in the order in which it is worth keeping.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Held {
    Nothing,
    /// Deleted tasks and workspaces, and what belongs to them.
    OnlyDeleted,
    Live,
}

impl Held {
    /// Whether a board holding this makes room for one holding `other`.
    fn gives_way_to(self, other: Self) -> bool {
        self == Self::Nothing || (self == Self::OnlyDeleted && other == Self::Live)
    }
}

/// What an edition does with the boards both editions shared before December 19.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Edition {
    /// Adopts one of them.
    Primary,
    /// Has a board of its own and says where the shared tasks are.
    Labs,
}

impl Edition {
    pub(super) fn active() -> Self {
        if crate::path_layout::ACTIVE_CHANNEL == crate::path_layout::CHANNEL_OSS {
            Self::Primary
        } else {
            Self::Labs
        }
    }
}

/// Where an earlier build may have left a board, newest first.
pub(super) fn earlier_boards() -> Vec<PathBuf> {
    let mut dirs = vec![
        crate::path_layout::state_dir(),
        crate::path_layout::config_dir(),
    ];
    // An override names a profile of its own, not the one GitPulse left.
    if !crate::path_layout::any_override_active() {
        dirs.push(crate::tool_config::legacy_config_dir());
    }
    let mut boards: Vec<PathBuf> = Vec::new();
    for dir in dirs.into_iter().flatten() {
        let board = dir.join("workbench.sqlite");
        if !boards.contains(&board) {
            boards.push(board);
        }
    }
    boards
}

/// Where a profile kept in `profile` has its board.
pub(crate) fn board_in(profile: &Path) -> PathBuf {
    profile
        .join(crate::path_layout::ACTIVE_CHANNEL)
        .join("workbench.sqlite")
}

/// [`board_in`], refused while that profile's own earlier board still waits:
/// an archive or a rebind would otherwise leave the person's tasks out. The
/// profile may be a folder someone named, which the app never opens.
pub(crate) fn settled_board_in(profile: &Path) -> Result<PathBuf, String> {
    let board = board_in(profile);
    let earlier = profile.join("workbench.sqlite");
    pending(&board, std::slice::from_ref(&earlier), Edition::active()).map_err(|error| {
        if crate::path_layout::state_dir().as_deref() == Some(profile) {
            return error;
        }
        format!(
            "{} has the layout of an earlier version: its task board is {}, and this version looks \
             for it at {}. While nothing uses that folder, move the board there, with \
             workbench.sqlite-wal and workbench.sqlite-shm if they exist, then try again.",
            profile.display(),
            earlier.display(),
            board.display()
        )
    })?;
    Ok(board)
}

/// Adopts the first of `sources` that holds anything, by the rules above.
pub(super) fn adopt(target: &Path, sources: &[PathBuf], edition: Edition) -> Result<(), String> {
    let leave = (edition == Edition::Labs).then_some(Leave::Edition);
    adopt_with(target, sources, leave, &|_| Ok(()))
}

/// What the person chose for the old GitPulse profile, applied to its board. To
/// go on without it (`bring` false): the board is named, not adopted; a Waylode
/// board of an earlier build still is. Otherwise an earlier decline goes; the
/// caller holds the profile's migration lock.
pub(crate) fn settle_gitpulse_board(bring: bool) -> Result<(), String> {
    let target = super::intake::board_path().map_err(|error| error.message)?;
    if bring {
        return take_back_decline(&target);
    }
    let gitpulse = crate::tool_config::legacy_config_dir().map(|dir| dir.join("workbench.sqlite"));
    decline(&target, &earlier_boards(), gitpulse.as_deref())
}

/// Reopens the question a decline settled. Any other record stays: a finished
/// adoption, or a board that was kept for what it holds.
fn take_back_decline(target: &Path) -> Result<(), String> {
    let Some(dir) = target.parent() else {
        return Ok(());
    };
    if !read_record(dir)?.is_some_and(|record| record.declined) {
        return Ok(());
    }
    let path = dir.join(RECORD);
    fs::remove_file(&path)
        .and_then(|()| sync_dir(dir))
        .map_err(|error| format!("cannot remove {}: {error}", path.display()))
}

fn decline(target: &Path, sources: &[PathBuf], declined: Option<&Path>) -> Result<(), String> {
    // One with live tasks is adopted before the declined one is looked at, and
    // one that cannot be read stops the adoption with a message.
    let own = sources.iter().any(|board| {
        Some(board.as_path()) != declined
            && board.exists()
            && !matches!(inspect(board), Ok(Held::Nothing | Held::OnlyDeleted))
    });
    if own {
        return Ok(());
    }
    adopt_with(target, sources, Some(Leave::Declined), &|_| Ok(()))
}

/// The free space adopting `legacy`'s board into `profile` will take, or zero
/// when that board is not the one that will be adopted. Taken from the file
/// sizes, as if its schema were older: opening it would write beside it.
pub(crate) fn room_for(legacy: &Path, profile: &Path) -> u64 {
    let board = legacy.join("workbench.sqlite");
    let settled = board_in(profile)
        .parent()
        .is_none_or(|dir| decided(dir).unwrap_or(true));
    if settled || Edition::active() == Edition::Labs || profile.join("workbench.sqlite").exists() {
        0
    } else {
        let mut log = board.as_os_str().to_owned();
        log.push("-wal");
        [board, PathBuf::from(log)]
            .iter()
            .filter_map(|file| fs::metadata(file).ok())
            .map(|meta| meta.len().saturating_mul(2))
            .fold(0, u64::saturating_add)
    }
}

/// The points a crash is tested at.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Step {
    Copied,
    Recorded,
    Swapped,
}

fn adopt_with(
    target: &Path,
    sources: &[PathBuf],
    leave: Option<Leave>,
    reached: &dyn Fn(Step) -> Result<(), String>,
) -> Result<(), String> {
    let dir = target
        .parent()
        .ok_or_else(|| format!("{} has no folder", target.display()))?;
    if decided(dir)? {
        return Ok(());
    }
    let present = present(sources)?;
    if present.is_empty() {
        return Ok(());
    }
    // The lock of the migration that copies a whole GitPulse profile, so that
    // one cannot replace the folder this one works in.
    let profile = dir
        .parent()
        .ok_or_else(|| format!("{} has no folder", dir.display()))?;
    let _lock =
        crate::tool_config::MigrationLock::for_profile(profile, LOCK_WAIT).map_err(|error| {
            format!(
                "Another Waylode process is still bringing over the profile of an earlier version. \
                 Wait for it to finish, then restart Waylode. ({error})"
            )
        })?;
    crate::fs_entry::ensure_private_dir(dir)?;
    if decided(dir)? {
        return Ok(());
    }
    let _ = fs::remove_file(dir.join(FAILURE));

    let source = match choose(target, &present) {
        _ if leave.is_some() => None,
        Ok(Choice::Nothing) => return Ok(()),
        Ok(Choice::KeepTarget) => None,
        Ok(Choice::Adopt(source, theirs)) => Some((source, theirs)),
        Err(error) => return Err(note_failure(dir, error)),
    };
    let Some((source, theirs)) = source else {
        // An interrupted run had finished the swap if the board is its copy.
        let interrupted = read_record(dir)?.filter(|record| record.board.is_some());
        remove_leftovers(dir)?;
        let record = match interrupted {
            Some(record) if board_id(target) == record.board => Record {
                state: State::Adopted,
                ..record
            },
            _ => Record {
                state: State::Kept,
                source: None,
                older: older_boards(&present, target),
                board: None,
                seen: None,
                declined: leave == Some(Leave::Declined),
            },
        };
        return write_record(dir, &record);
    };
    let copy = dir.join(format!("workbench.sqlite.adopting.{}", std::process::id()));
    remove_leftovers(dir)?;
    let result = check_room(source, dir)
        .and_then(|()| prepare_copy(source, &copy))
        .map_err(|error| not_adopted(source, &error))
        .and_then(|seen| {
            reached(Step::Copied)?;
            let mut record = Record {
                state: State::Adopting,
                source: Some(source.to_path_buf()),
                older: older_boards(&present, source),
                board: board_id(&copy),
                seen: Some(seen),
                declined: false,
            };
            write_record(dir, &record)?;
            reached(Step::Recorded)?;
            swap_in(&copy, target, theirs)?;
            reached(Step::Swapped)?;
            if record.board.is_none() || board_id(target) != record.board {
                return Err(not_adopted(source, "another board is in its place"));
            }
            record.state = State::Adopted;
            write_record(dir, &record)?;
            Ok(seen.items)
        });
    match &result {
        Ok(items) => log::info!(
            target: "workbench",
            "adopted the task board {} ({items} tasks) into {}",
            source.display(),
            target.display()
        ),
        // What could not be removed now is removed by the next run.
        Err(_) => drop(remove_leftovers(dir)),
    }
    result.map(drop).map_err(|error| note_failure(dir, error))
}

/// Why this board must not be opened yet, for a process that does not own the
/// profile: an earlier board is waiting for the host that does. Changes nothing.
pub(super) fn pending(target: &Path, sources: &[PathBuf], edition: Edition) -> Result<(), String> {
    if edition == Edition::Labs {
        return Ok(());
    }
    let dir = target
        .parent()
        .ok_or_else(|| format!("{} has no folder", target.display()))?;
    if decided(dir)? {
        return Ok(());
    }
    let present = present(sources)?;
    if present.is_empty() {
        return Ok(());
    }
    let Choice::Adopt(source, _) = choose(target, &present)? else {
        return Ok(());
    };
    let source = source.display();
    if dir
        .parent()
        .is_some_and(crate::tool_config::MigrationLock::is_held)
    {
        return Err(format!(
            "Waylode is bringing over the task board of an earlier version now, from {source}. A \
             large one takes minutes. Do not repeat this call at once; try again in a few minutes."
        ));
    }
    Err(match fs::read_to_string(dir.join(FAILURE)) {
        Ok(why) => format!(
            "The task board is not available: the Waylode app could not bring it over. Trying again \
             here does not help. The person has to open Waylode, which says why and offers to try \
             again. What it said: {why}"
        ),
        Err(_) => format!(
            "The task board of an earlier version has not been brought over yet: {source}. Open the \
             Waylode app once to bring it over, then try again."
        ),
    })
}

fn note_failure(dir: &Path, error: String) -> String {
    let path = dir.join(FAILURE);
    let noted = fs::write(&path, &error).and_then(|()| restrict(&path));
    if let Err(error) = noted {
        log::warn!(target: "workbench", "cannot write {}: {error}", path.display());
    }
    error
}

fn present(sources: &[PathBuf]) -> Result<Vec<PathBuf>, String> {
    let mut present = Vec::new();
    for source in sources {
        match fs::symlink_metadata(source) {
            Ok(_) => present.push(source.clone()),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(not_adopted(source, &error.to_string())),
        }
    }
    Ok(present)
}

/// What the board at `target` holds; nothing when there is none.
fn held_by(target: &Path) -> Result<Held, String> {
    if !target.exists() {
        return Ok(Held::Nothing);
    }
    inspect(target)
        .map_err(|error| format!("cannot read the task board {}: {error}", target.display()))
}

/// The random id the store gives every board with its notification settings.
fn board_id(board: &Path) -> Option<String> {
    open_read_only(board)
        .and_then(|conn| {
            conn.query_row(
                "SELECT json_extract(body,'$.profile_id') FROM work_notification_settings",
                [],
                |row| row.get(0),
            )
        })
        .ok()
}

/// The disk space a copy of `source` takes, and, on an older schema, the backup
/// its upgrade makes first. SQLite writes the copy anew, so none of it is shared.
fn room(source: &Path) -> std::io::Result<u64> {
    let board = fs::metadata(source)?.len();
    let mut log = source.as_os_str().to_owned();
    log.push("-wal");
    let log = fs::metadata(PathBuf::from(log)).map_or(0, |meta| meta.len());
    let current = open_read_only(source)
        .and_then(|conn| conn.query_row("SELECT version FROM work_meta", [], |row| row.get(0)))
        .is_ok_and(|version: i64| version >= super::WORKBENCH_SCHEMA);
    Ok(board
        .saturating_add(log)
        .saturating_mul(if current { 1 } else { 2 }))
}

/// Refuses before filling the disk.
fn check_room(source: &Path, dir: &Path) -> Result<(), String> {
    let needed = room(source).map_err(|error| error.to_string())?;
    match crate::sysload::free_bytes(dir).value() {
        Some(free) if free < needed => Err(format!(
            "copying it needs {} MB of free disk space and {} MB are free",
            needed.div_ceil(1_000_000),
            free / 1_000_000
        )),
        _ => Ok(()),
    }
}

/// What to tell the person about earlier boards, each with its title. Read by
/// the app when it opens the board, so the answer does not depend on which
/// process made the decision.
pub(super) fn notices(target: &Path, edition: Edition) -> Vec<(&'static str, String)> {
    let Some((dir, record)) = target
        .parent()
        .and_then(|dir| Some((dir, read_record(dir).ok()??)))
    else {
        return Vec::new();
    };
    [
        ("Older task board", left_alone(dir, &record, edition)),
        ("Earlier task board changed", changed_since(dir, &record)),
    ]
    .into_iter()
    .filter_map(|(title, said)| Some((title, said?)))
    .collect()
}

/// The board this one was copied from has tasks this one never saw: an agent
/// server of the earlier build still writes there, or that build was used again.
fn changed_since(dir: &Path, record: &Record) -> Option<String> {
    let (source, seen) = (record.source.as_ref()?, record.seen?);
    let now = open_read_only(source).and_then(|conn| tally(&conn)).ok()?;
    let what = match now.items.saturating_sub(seen.items) {
        0 if now.revisions <= seen.revisions => return None,
        0 => "tasks were changed there".to_string(),
        1 => "1 task was added there".to_string(),
        more => format!("{more} tasks were added there"),
    };
    Some(format!(
        "After Waylode copied its tasks from {}, {what}. This board does not have that. An agent \
         started by the earlier version may still be writing to it: restart your agents. Boards \
         are never merged. To use that board instead of this one, quit Waylode and your agents, \
         move {} to another folder, and open Waylode again.",
        source.display(),
        dir.display()
    ))
}

/// The earlier boards that were not adopted and hold more than this one.
fn left_alone(dir: &Path, record: &Record, edition: Edition) -> Option<String> {
    let left: Vec<&OlderBoard> = record
        .older
        .iter()
        .filter(|board| board.path.exists())
        .collect();
    if left.is_empty() {
        return None;
    }
    let named: Vec<String> = left
        .iter()
        .map(|board| match board.items {
            Some(1) => format!("{} (1 task)", board.path.display()),
            Some(items) => format!("{} ({items} tasks)", board.path.display()),
            None => format!("{} (could not be read)", board.path.display()),
        })
        .collect();
    if edition == Edition::Labs {
        return Some(format!(
            "Waylode Labs now has a task board of its own. The tasks from before are not lost: they \
             are in {}. Open Waylode, not Labs, to work on them.",
            named.join("; ")
        ));
    }
    // Opened again without this board, Waylode takes the first earlier one it
    // finds, which can be the one this board was copied from.
    let mut aside = vec![dir.display().to_string()];
    aside.extend(
        record
            .source
            .iter()
            .filter(|path| path.exists())
            .map(|path| path.display().to_string()),
    );
    let which = if left.len() > 1 {
        " It takes the first one listed; move that one away too to get the next."
    } else {
        ""
    };
    Some(format!(
        "Older task boards were left as they are: {}. Boards are never merged. To use an older one \
         instead of this one, quit Waylode and your agents, move {} to another folder, and open \
         Waylode again.{which}",
        named.join("; "),
        aside.join(" and ")
    ))
}

fn not_adopted(source: &Path, error: &str) -> String {
    format!(
        "The task board of an earlier version, {}, could not be brought over: {error}. It was not \
         changed, and no empty board is shown in its place. Fix the cause, or move that file to \
         another folder to go on without it, then restart Waylode.",
        source.display()
    )
}

/// Whether the question was settled. A record that cannot be understood counts
/// as settled: adopting again could bring back a board someone emptied.
fn decided(dir: &Path) -> Result<bool, String> {
    Ok(read_record(dir)?.is_some_and(|record| record.state != State::Adopting))
}

fn read_record(dir: &Path) -> Result<Option<Record>, String> {
    let path = dir.join(RECORD);
    match fs::read(&path) {
        Ok(bytes) => Ok(Some(serde_json::from_slice(&bytes).unwrap_or(Record {
            state: State::Kept,
            source: None,
            older: Vec::new(),
            board: None,
            seen: None,
            declined: false,
        }))),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(format!("cannot read {}: {error}", path.display())),
    }
}

fn write_record(dir: &Path, record: &Record) -> Result<(), String> {
    let path = dir.join(RECORD);
    let partial = dir.join(format!("{RECORD}.{}.partial", std::process::id()));
    let bytes = serde_json::to_vec_pretty(record).map_err(|e| e.to_string())?;
    let written = fs::write(&partial, bytes)
        .and_then(|()| sync_file(&partial))
        .and_then(|()| fs::rename(&partial, &path))
        .and_then(|()| sync_dir(dir));
    if written.is_err() {
        let _ = fs::remove_file(&partial);
    }
    written.map_err(|error| format!("cannot write {}: {error}", path.display()))
}

fn open_read_only(path: &Path) -> rusqlite::Result<Connection> {
    let conn = Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )?;
    conn.busy_timeout(BUSY_WAIT)?;
    Ok(conn)
}

/// What `conn` holds, by the tables that say so.
fn holds(conn: &Connection) -> rusqlite::Result<Held> {
    let tables: Vec<String> = conn
        .prepare("SELECT name FROM sqlite_schema WHERE type='table'")?
        .query_map([], |row| row.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    let mut held = Held::Nothing;
    for table in tables {
        let name = table.as_str();
        if name.starts_with("sqlite_")
            || name.starts_with("work_items_fts")
            || BOOKKEEPING.contains(&name)
        {
            continue;
        }
        let quoted = name.replace('"', "\"\"");
        let any = |of: &str| -> rusqlite::Result<bool> {
            conn.query_row(
                &format!("SELECT EXISTS(SELECT 1 FROM \"{quoted}\" WHERE {of})"),
                [],
                |row| row.get(0),
            )
        };
        // Rows that belong to a deleted task or workspace are deleted with it.
        let live = match name {
            "work_items" | "work_workspaces" => "deleted=0",
            "work_item_repositories" | "work_item_links" => {
                "item_id IN (SELECT id FROM work_items WHERE deleted=0)"
            }
            "work_enhancement_queue" | "work_attention" => {
                "task_id IN (SELECT id FROM work_items WHERE deleted=0)"
            }
            "work_workspace_repositories" => {
                "workspace_id IN (SELECT id FROM work_workspaces WHERE deleted=0)"
            }
            _ if SEEDED_SETTINGS.contains(&name) => "revision>1",
            _ => "1",
        };
        if any(live)? {
            return Ok(Held::Live);
        }
        if !SEEDED_SETTINGS.contains(&name) && any("1")? {
            held = Held::OnlyDeleted;
        }
    }
    Ok(held)
}

fn tally(conn: &Connection) -> rusqlite::Result<Tally> {
    if count_items(conn)? == 0 {
        return Ok(Tally {
            items: 0,
            revisions: 0,
        });
    }
    conn.query_row("SELECT count(*),sum(revision) FROM work_items", [], |row| {
        Ok(Tally {
            items: row.get::<_, i64>(0)?.unsigned_abs(),
            revisions: row.get::<_, i64>(1)?.unsigned_abs(),
        })
    })
}

/// How many tasks a board holds; zero for one that never had the table.
fn count_items(conn: &Connection) -> rusqlite::Result<u64> {
    let known: bool = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE type='table' AND name='work_items')",
        [],
        |row| row.get(0),
    )?;
    if !known {
        return Ok(0);
    }
    conn.query_row("SELECT count(*) FROM work_items", [], |row| {
        row.get::<_, i64>(0)
    })
    .map(|count| count.unsigned_abs())
}

fn inspect(path: &Path) -> rusqlite::Result<Held> {
    holds(&open_read_only(path)?)
}

/// What to do about the boards of earlier builds.
enum Choice<'a> {
    /// None of them holds anything.
    Nothing,
    KeepTarget,
    Adopt(&'a Path, Held),
}

/// The first of `present`, newest first, that holds anything live, or else the
/// first that holds anything. A board that remembers deleting a live task of an
/// older one is the later state of it and comes before it, `target` included:
/// deleted tasks do not come back.
fn choose<'a>(target: &Path, present: &'a [PathBuf]) -> Result<Choice<'a>, String> {
    let held = held_by(target)?;
    if held == Held::Live {
        return Ok(Choice::KeepTarget);
    }
    let mut best: Option<(&Path, Held)> = None;
    for source in present {
        let unreadable = |error: rusqlite::Error| not_adopted(source, &error.to_string());
        let theirs = inspect(source).map_err(unreadable)?;
        if theirs <= best.map_or(Held::Nothing, |(_, best)| best) {
            continue;
        }
        let successor = best.map(|(newer, _)| newer);
        if let (Held::Live, Some(newer)) = (theirs, successor) {
            if deleted_a_task_of(newer, source).map_err(unreadable)? {
                break;
            }
        }
        best = Some((source, theirs));
        if theirs == Held::Live {
            break;
        }
    }
    Ok(match best {
        None => Choice::Nothing,
        Some((source, theirs))
            if held.gives_way_to(theirs)
                && !(held == Held::OnlyDeleted
                    && deleted_a_task_of(target, source)
                        .map_err(|error| not_adopted(source, &error.to_string()))?) =>
        {
            Choice::Adopt(source, theirs)
        }
        Some(_) => Choice::KeepTarget,
    })
}

/// Whether `newer` holds, as deleted, a task that is live in `older` at the
/// same or an earlier revision.
fn deleted_a_task_of(newer: &Path, older: &Path) -> rusqlite::Result<bool> {
    let deleted = revisions(newer, " WHERE deleted<>0")?;
    Ok(!deleted.is_empty()
        && revisions(older, " WHERE deleted=0")?
            .iter()
            .any(|(id, revision)| deleted.get(id).is_some_and(|gone| gone >= revision)))
}

/// The boards of `present` that hold a live task `board` does not, or a later version
/// of one. The copy the profile migration made leaves its GitPulse original
/// behind, which has nothing to offer.
fn older_boards(present: &[PathBuf], board: &Path) -> Vec<OlderBoard> {
    let known = revisions(board, "").unwrap_or_default();
    present
        .iter()
        .filter(|path| *path != board)
        .filter_map(|path| {
            let items = match revisions(path, " WHERE deleted=0") {
                Ok(found) => {
                    let offers = found
                        .iter()
                        .any(|(id, revision)| known.get(id).is_none_or(|have| have < revision));
                    if !offers {
                        return None;
                    }
                    Some(found.len() as u64)
                }
                Err(_) => None,
            };
            Some(OlderBoard {
                path: path.clone(),
                items,
            })
        })
        .collect()
}

/// The tasks of a board, or those of them that `which` picks, with their revisions.
fn revisions(board: &Path, which: &str) -> rusqlite::Result<HashMap<String, i64>> {
    let conn = open_read_only(board)?;
    if count_items(&conn)? == 0 {
        return Ok(HashMap::new());
    }
    let mut rows = conn.prepare(&format!("SELECT id,revision FROM work_items{which}"))?;
    let found = rows.query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?;
    found.collect()
}

/// A verified copy of `source` at `copy`, on this build's schema and in one
/// file, and what the source held then. SQLite takes the snapshot, so what the
/// source's write-ahead log holds is in it.
fn prepare_copy(source: &Path, copy: &Path) -> Result<Tally, String> {
    snapshot_sqlite(source, copy)?;
    restrict(copy).map_err(|error| error.to_string())?;
    verify_sqlite_integrity(copy)?;
    let seen = open_read_only(copy)
        .and_then(|conn| tally(&conn))
        .map_err(|error| error.to_string())?;
    {
        let store = dc_store::Store::open(copy).map_err(|error| error.to_string())?;
        store
            .upgrade_workbench_profile()
            .map_err(|error| format!("{}: {}", error.code, error.message))?;
    }
    // The upgrade backed the copy up first; the earlier board is that backup.
    let own = format!(
        "{}.pre-schema-",
        copy.file_name().unwrap_or_default().to_string_lossy()
    );
    for file in named_like(copy.parent().unwrap_or_else(|| Path::new(".")), &own)? {
        fs::remove_file(&file).map_err(|error| error.to_string())?;
    }
    let conn = Connection::open(copy).map_err(|error| error.to_string())?;
    fold_into_one_file(&conn).map_err(|error| error.to_string())?;
    let copied = count_items(&conn).map_err(|error| error.to_string())?;
    drop(conn);
    if copied != seen.items {
        return Err(format!(
            "the copy holds {copied} of its {} tasks",
            seen.items
        ));
    }
    verify_sqlite_integrity(copy)?;
    sync_file(copy).map_err(|error| error.to_string())?;
    Ok(seen)
}

/// Puts `copy`, which holds `theirs`, at `target` in one rename. A board already
/// there holds nothing, or only deleted tasks;
/// it is backed up first, and no other process may have it open: one writing to
/// the old file while the new one takes its name would corrupt the new one.
fn swap_in(copy: &Path, target: &Path, theirs: Held) -> Result<(), String> {
    let dir = target.parent().unwrap_or_else(|| Path::new("."));
    let failed = |error: std::io::Error| {
        format!(
            "cannot put the task board in place at {}: {error}",
            target.display()
        )
    };
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |since| since.as_millis());
    let held = if target.exists() {
        Some(take_empty_board(target, theirs, stamp).map_err(|error| {
            format!(
                "the empty task board {} could not be replaced by the one from an earlier version: \
                 {error}. If another Waylode process or agent has it open, quit it and restart Waylode",
                target.display()
            )
        })?)
    } else {
        None
    };
    // An older build restores the newest of these over the board it finds.
    for file in named_like(dir, "workbench.sqlite.pre-schema-")? {
        let name = file.file_name().unwrap_or_default().to_string_lossy();
        let aside = name.replacen(
            "workbench.sqlite.",
            &format!("workbench.sqlite.before-adoption-{stamp}."),
            1,
        );
        fs::rename(&file, dir.join(aside)).map_err(failed)?;
    }
    // What the old board's log leaves belongs to nothing now: that board is
    // folded into one file and held, or is not there.
    for file in beside(target).map_err(failed)? {
        fs::remove_file(file).map_err(failed)?;
    }
    // Windows does not rename over an open file, so there the hold ends first.
    #[cfg(windows)]
    drop(held);
    fs::rename(copy, target).map_err(failed)?;
    #[cfg(not(windows))]
    drop(held);
    sync_dir(dir).map_err(failed)
}

/// The write-ahead log and its index, when they are beside `board`.
fn beside(board: &Path) -> std::io::Result<Vec<PathBuf>> {
    let mut found = Vec::new();
    for suffix in ["-wal", "-shm"] {
        let mut name = board.as_os_str().to_owned();
        name.push(suffix);
        let path = PathBuf::from(name);
        match fs::symlink_metadata(&path) {
            Ok(_) => found.push(path),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(error),
        }
    }
    Ok(found)
}

/// Opens the board so that nothing else can, checks again that it gives way to
/// one holding `theirs`, and writes the backup of it.
fn take_empty_board(target: &Path, theirs: Held, stamp: u128) -> Result<Connection, String> {
    let sql = |error: rusqlite::Error| error.to_string();
    let conn = Connection::open_with_flags(
        target,
        OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .map_err(sql)?;
    conn.busy_timeout(BUSY_WAIT).map_err(sql)?;
    // Leaving write-ahead logging needs the file to itself; with the locking
    // mode, the lock is then kept until this connection closes.
    conn.execute_batch("PRAGMA locking_mode=EXCLUSIVE;")
        .map_err(sql)?;
    fold_into_one_file(&conn).map_err(sql)?;
    conn.execute_batch("BEGIN EXCLUSIVE; COMMIT;")
        .map_err(sql)?;
    if !holds(&conn).map_err(sql)?.gives_way_to(theirs) {
        return Err("something was added to it meanwhile".into());
    }
    let backup = target.with_file_name(format!("workbench.sqlite.before-adoption-{stamp}.bak"));
    let name = backup
        .to_str()
        .ok_or("the profile folder's name is not text")?;
    crate::fs_entry::precreate_private_file(&backup)?;
    conn.execute("VACUUM INTO ?1", [name]).map_err(sql)?;
    restrict(&backup)
        .and_then(|()| sync_file(&backup))
        .map_err(|error| error.to_string())?;
    Ok(conn)
}

/// Writes the log into the database and leaves no file beside it.
fn fold_into_one_file(conn: &Connection) -> rusqlite::Result<()> {
    let mode: String = conn.query_row("PRAGMA journal_mode=DELETE", [], |row| row.get(0))?;
    if mode.eq_ignore_ascii_case("delete") {
        Ok(())
    } else {
        Err(rusqlite::Error::SqliteFailure(
            rusqlite::ffi::Error::new(rusqlite::ffi::SQLITE_BUSY),
            Some("the database is in use".into()),
        ))
    }
}

/// Copies an interrupted run left, and what SQLite and the upgrade wrote beside
/// them. Read under the lock, so none belongs to a run still going.
fn leftovers(dir: &Path) -> Result<Vec<PathBuf>, String> {
    let mut found = named_like(dir, "workbench.sqlite.adopting.")?;
    found.extend(
        named_like(dir, RECORD)?
            .into_iter()
            .filter(|path| path.extension().is_some_and(|e| e == "partial")),
    );
    Ok(found)
}

fn named_like(dir: &Path, start: &str) -> Result<Vec<PathBuf>, String> {
    let failed = |error: std::io::Error| format!("cannot read {}: {error}", dir.display());
    let mut found = Vec::new();
    for entry in fs::read_dir(dir).map_err(failed)? {
        let entry = entry.map_err(failed)?;
        if entry.file_name().to_string_lossy().starts_with(start) {
            found.push(entry.path());
        }
    }
    Ok(found)
}

fn remove_leftovers(dir: &Path) -> Result<(), String> {
    for path in leftovers(dir)? {
        fs::remove_file(&path)
            .map_err(|error| format!("cannot remove {}: {error}", path.display()))?;
    }
    Ok(())
}

fn restrict(path: &Path) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(path, fs::Permissions::from_mode(0o600))
    }
    #[cfg(not(unix))]
    {
        let _ = path;
        Ok(())
    }
}

fn sync_file(path: &Path) -> std::io::Result<()> {
    fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(path)?
        .sync_all()
}

fn sync_dir(dir: &Path) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        fs::File::open(dir)?.sync_all()
    }
    #[cfg(not(unix))]
    {
        let _ = dir;
        Ok(())
    }
}

#[cfg(test)]
#[path = "board_adoption_tests.rs"]
mod tests;
