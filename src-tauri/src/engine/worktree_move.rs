// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Moving a linked worktree's folder, and repairing the links between worktrees
//! and their repository.
//!
//! Much of what Waylode records names a worktree by its folder: agents' claims
//! and handoffs, races, the task it is bound to, terminal tabs, the code index.
//! So a move is two things: git's, and then the records'. The records follow
//! only what is on disk afterwards, and one that could not follow is named in
//! the result ([`Relocation::not_followed`]). It does not undo the move.
//!
//! Whether anybody works in the folder, and whether the gate allows the command,
//! is asked under the repository's lock, as the last thing before git starts.

use super::agent_bus::with_lanes_held;
use super::best_of_n::shared_coordinator;
use super::git_cli::{git_text, validate_repo};
use super::git_writer::{repo_mutation_lock, worktree_mutation_lock};
use super::process::{canonicalize_plain, plain_path_text};
use super::worktree::{
    lane_identity, move_worktree_argv, path_is_gone, read_worktree_entries,
    refuse_misplaced_worktree, repair_worktree_argv, validate_target_path, worktree_records,
};
use crate::campaigns::naming::{named_by, NamedBy};
use crate::harness::GateArgv;
use crate::ipc_error::CommandError;
use crate::isolation::effective::effective_isolation_policy;
use crate::isolation::policy::expand_tilde_path;
use crate::ledger::bindings::{before_move, BeforeMove};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::sync::PoisonError;

/// Longest `.git` file read, as for the pointers in a worktree's record.
const MAX_GIT_FILE: u64 = 4096;

/// A worktree's old place and its new one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Relocated {
    /// The old place in every spelling a record may have it in, the canonical
    /// one first.
    from: Vec<PathBuf>,
    to: PathBuf,
}

impl Relocated {
    /// `from` is where the worktree was and `to` where it is now.
    pub fn new(from: &str, to: &str) -> Self {
        let mut spellings: Vec<PathBuf> = Vec::new();
        for path in [lane_identity(Path::new(from)), PathBuf::from(from)] {
            let plain = path
                .to_str()
                .map(|text| PathBuf::from(plain_path_text(text)));
            for spelling in [path].into_iter().chain(plain) {
                if !spellings.contains(&spelling) {
                    spellings.push(spelling);
                }
            }
        }
        Self {
            from: spellings,
            to: canonicalize_plain(Path::new(to)).unwrap_or_else(|_| PathBuf::from(to)),
        }
    }

    /// Rewrites `path` if it is the worktree or something inside it, and says
    /// whether it was.
    pub(crate) fn carry(&self, path: &mut String) -> bool {
        let found = self
            .from
            .iter()
            .find_map(|old| Path::new(path.as_str()).strip_prefix(old).ok())
            .map(|rest| {
                if rest.as_os_str().is_empty() {
                    self.to.clone()
                } else {
                    self.to.join(rest)
                }
            });
        let Some(new) = found.as_deref().and_then(Path::to_str) else {
            return false;
        };
        *path = new.to_owned();
        true
    }

    fn old_spellings(&self) -> Vec<String> {
        self.from
            .iter()
            .filter_map(|path| path.to_str().map(str::to_owned))
            .collect()
    }

    fn old_text(&self) -> String {
        plain_path_text(&self.from[0].to_string_lossy())
    }

    fn new_text(&self) -> String {
        self.to.to_string_lossy().into_owned()
    }
}

/// Something recorded for a worktree that still names its old folder.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct NotFollowed {
    pub what: String,
    pub why: String,
}

/// What a move or a repair did to the places of worktrees.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct Relocation {
    /// Old and new folder of every worktree git now records somewhere else.
    pub moved: Vec<Place>,
    pub not_followed: Vec<NotFollowed>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Place {
    pub from: String,
    pub to: String,
}

/// A worktree whose folder somebody moved by hand.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct MovedByHand {
    /// Where git records it.
    pub recorded: String,
    /// Where its folder is now.
    pub now_at: String,
}

/// What the caller answers for a move or a repair.
pub struct Asked<'a, V> {
    /// Refuses while somebody works in the folder. Not asked for a repair,
    /// which moves nothing.
    pub in_use: &'a dyn Fn(&str) -> Result<(), String>,
    /// The command gate: the repository and the whole line.
    pub judge: &'a dyn Fn(&str, &GateArgv<'_>) -> Result<V, String>,
    /// Gives the terminal tabs their new place. The app owns that store.
    pub terminals: &'a dyn Fn(&Relocated) -> Result<(), String>,
}

/// What is recorded by a worktree's place, read before anything is touched.
struct Records {
    ledger: Result<Option<BeforeMove>, String>,
}

impl Records {
    fn read(repo: &str, places: &Relocated) -> Self {
        // A race that is read for the first time while its lane's folder is
        // away is recorded as failed.
        shared_coordinator().hydrate_repo_if_needed(repo);
        Self {
            ledger: before_move(repo, &places.old_spellings()).map_err(|e| e.to_string()),
        }
    }

    /// Everything but the lane claims, which follow while the bus is held.
    fn follow(
        self,
        repo: &str,
        moved: &Relocated,
        terminals: &dyn Fn(&Relocated) -> Result<(), String>,
        not_followed: &mut Vec<NotFollowed>,
    ) {
        note(
            not_followed,
            "what agents say they are editing",
            crate::insights::claims::follow_moved_worktree(
                Path::new(repo),
                moved,
                crate::ledger::ids::now_millis(),
            ),
        );
        note(
            not_followed,
            "its race",
            shared_coordinator()
                .follow_moved_worktree(moved)
                .map_err(CommandError::into_message),
        );
        note(
            not_followed,
            "its task and what the ledger keeps for it",
            self.ledger.and_then(|before| match before {
                Some(before) => before.follow(&moved.new_text()).map_err(|e| e.to_string()),
                None => Ok(()),
            }),
        );
        note(not_followed, "its terminal tabs", terminals(moved));
        note(not_followed, "its code index", follow_index(moved));
        match effective_isolation_policy() {
            Ok(policy) => not_followed.extend(writable_there(&policy.writable_roots, moved)),
            Err(why) => note(not_followed, "folders agents may write to", Err(why)),
        }
    }
}

fn note(not_followed: &mut Vec<NotFollowed>, what: &str, result: Result<(), String>) {
    if let Err(why) = result {
        log::warn!("a moved worktree's records did not all follow: {what}: {why}");
        not_followed.push(NotFollowed {
            what: what.to_owned(),
            why,
        });
    }
}

/// The isolation settings are the person's, and so is what they mean by a
/// folder. They do not follow, and the person is told.
fn writable_there(roots: &[String], moved: &Relocated) -> Vec<NotFollowed> {
    roots
        .iter()
        .filter(|root| {
            let path = expand_tilde_path(root).and_then(|path| path.to_str().map(str::to_owned));
            moved.carry(&mut path.unwrap_or_else(|| (*root).clone()))
        })
        .map(|root| NotFollowed {
            what: format!("the isolation setting that lets agents write to {root}"),
            why: "it holds for whatever is in that folder next. Change it in Settings".to_owned(),
        })
        .collect()
}

fn follow_index(moved: &Relocated) -> Result<(), String> {
    let config_dir = crate::path_layout::config_dir()
        .ok_or("Waylode's configuration folder could not be found")?;
    crate::workspace::migrate::rebind_moved_index(&crate::workspace::migrate::RebindOptions {
        old_root: moved.from[0].clone(),
        new_root: moved.to.clone(),
        config_dir,
    })
}

/// Moves the linked worktree at `source_path` to `destination_path`, where
/// nothing may be yet, and lets what is recorded for it follow.
///
/// An error means that nothing was moved, unless it says where the folder is.
pub fn move_worktree_with<V>(
    repo_path: &str,
    source_path: &str,
    destination_path: &str,
    asked: &Asked<'_, V>,
) -> Result<(V, Relocation), CommandError> {
    validate_target_path(source_path)?;
    validate_target_path(destination_path)?;
    let mut repo = validate_repo(repo_path)?;
    let source = validate_repo(source_path)?;
    let source_text = text_of(&source)?;
    let destination = plain_path_text(destination_path);
    let entries = read_worktree_entries(&repo)?;
    let Some(primary) = entries.first() else {
        return Err("Git lists no worktree of this repository".into());
    };
    if lane_identity(Path::new(&primary.path)) == lane_identity(Path::new(&source_text)) {
        return Err("Cannot move the repository's primary checkout".into());
    }
    // The folder that leaves is no place to run git in, nor to ask from after.
    if repo == source {
        repo = validate_repo(&primary.path)?;
    }
    let repo_text = text_of(&repo)?;

    // Held until the index has followed: no build writes into the folder.
    let _no_refresh = crate::devmap::live::quiesce_for_move(&source_text)?;
    let mut places = Relocated::new(&source_text, &destination);
    for spelling in Relocated::new(source_path, &destination).from {
        if !places.from.contains(&spelling) {
            places.from.push(spelling);
        }
    }
    let records = Records::read(&repo_text, &places);
    let mut done = Relocation::default();
    let verdict = {
        // Canonical lock order: per-worktree lock before common-directory lock.
        let worktree_lock = worktree_mutation_lock(&source);
        let _worktree_guard = worktree_lock.lock().unwrap_or_else(PoisonError::into_inner);
        let repo_lock = repo_mutation_lock(&repo);
        let _repo_guard = repo_lock.lock().unwrap_or_else(PoisonError::into_inner);

        refuse_misplaced_worktree(&destination)?;
        refuse_taken(&source_text, &destination)?;
        done.not_followed.extend(campaign_of(&repo, &places)?);
        super::gix_pool::evict_under_folder(&source);
        with_lanes_held(&repo_text, |lanes| {
            (asked.in_use)(&source_text)?;
            let argv = move_worktree_argv(&source_text, &destination);
            let verdict = (asked.judge)(&repo_text, &argv.line())?;
            git_text(&repo, &argv.args())
                .map_err(|e| e.wrap(|why| not_moved(&source_text, &destination, why)))?;
            places.to = canonicalize_plain(Path::new(&destination))
                .unwrap_or_else(|_| PathBuf::from(&destination));
            note(
                &mut done.not_followed,
                "agents' claims and handoffs",
                lanes.follow(&places).map_err(CommandError::into_message),
            );
            Ok(verdict)
        })?
    };
    records.follow(&repo_text, &places, asked.terminals, &mut done.not_followed);
    done.moved.push(Place {
        from: source_text,
        to: places.new_text(),
    });
    Ok((verdict, done))
}

/// A campaign finds its worktrees by their folders, and its runner has them in
/// memory. So one that is not finished keeps its folder, and a finished one goes
/// on naming the old one.
fn campaign_of(repo: &Path, places: &Relocated) -> Result<Option<NotFollowed>, CommandError> {
    let names = |text: &str| places.carry(&mut text.to_owned());
    match named_by(repo, &names) {
        Ok(NamedBy::Nothing) => Ok(None),
        Ok(NamedBy::Finished(title)) => Ok(Some(NotFollowed {
            what: format!("the campaign \"{title}\""),
            why: "it is over, and its record stays as it is".to_owned(),
        })),
        Ok(NamedBy::Unfinished(title)) => Err(format!(
            "This worktree belongs to the campaign \"{title}\", which is not finished and finds \
             it only in this folder, so it was not moved."
        )
        .into()),
        Err(why) => Err(format!(
            "Could not find out whether this worktree belongs to a campaign, so it was not moved: \
             {why}"
        )
        .into()),
    }
}

/// Repairs the links between the repository and its worktrees. Git writes the
/// `.git` file of every recorded worktree that is there and has none or a wrong
/// one; with `moved`, it also records that worktree at its new folder.
///
/// `gets_git_file` are the folders the person was told about: those that have no
/// `.git` file and get one ([`RepairPreview`]). Any other set refuses.
pub fn repair_worktrees_with<V>(
    repo_path: &str,
    moved: Option<&MovedByHand>,
    gets_git_file: &[String],
    asked: &Asked<'_, V>,
) -> Result<(V, Relocation), CommandError> {
    let repo = validate_repo(repo_path)?;
    let repo_text = text_of(&repo)?;
    if let Some(moved) = moved {
        validate_target_path(&moved.recorded)?;
        validate_target_path(&moved.now_at)?;
    }
    let records = moved
        .map(|moved| Records::read(&repo_text, &Relocated::new(&moved.recorded, &moved.now_at)));
    let mut done = Relocation::default();
    let (verdict, repaired, changed) = {
        let repo_lock = repo_mutation_lock(&repo);
        let _repo_guard = repo_lock.lock().unwrap_or_else(PoisonError::into_inner);

        let before = recorded_places(&repo)?;
        if let Some(moved) = moved {
            refuse_another_folder(&before, moved)?;
        }
        let mut told: Vec<String> = gets_git_file.iter().map(|p| plain_path_text(p)).collect();
        told.sort();
        let unlinked = folders_without_git_file(&before);
        if told != unlinked {
            return Err(format!(
                "Nothing was repaired, because the folders that would get a `.git` file are not the \
                 ones you were shown. They are now: {}",
                if unlinked.is_empty() {
                    "none".to_owned()
                } else {
                    unlinked.join(", ")
                }
            )
            .into());
        }
        let named = match moved {
            Some(moved) => Some(plain_path_text(&moved.now_at)),
            // Without a path git repairs the folder it runs in too. That is no
            // help to a main checkout with a `.git` file, whose link it rewrites.
            None if main_with_git_file(&repo)? => intact(&before),
            None => None,
        };
        let argv = repair_worktree_argv(named.as_slice());
        let verdict = (asked.judge)(&repo_text, &argv.line())
            .map_err(|why| with_advice(why, &before, moved))?;
        let repaired = git_text(&repo, &argv.args());
        let mut changed = Vec::new();
        for (record, now) in recorded_places(&repo)? {
            if let Some((_, was)) = before.iter().find(|(known, _)| *known == record) {
                if *was != now {
                    changed.push(Relocated::new(was, &now));
                }
            }
        }
        (verdict, repaired, changed)
    };
    for places in &changed {
        note(
            &mut done.not_followed,
            "agents' claims and handoffs",
            with_lanes_held(&repo_text, |lanes| lanes.follow(places))
                .map_err(CommandError::into_message),
        );
        done.moved.push(Place {
            from: places.old_text(),
            to: places.new_text(),
        });
    }
    if let (Some(places), Some(records)) = (changed.first(), records) {
        records.follow(&repo_text, places, asked.terminals, &mut done.not_followed);
    }
    repaired?;
    Ok((verdict, done))
}

/// What a repair without a moved folder would write besides the links that are
/// wrong, so that a person can be asked first.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct RepairPreview {
    /// The recorded worktrees that are there without a `.git` file. A repair
    /// writes one into each.
    pub gets_git_file: Vec<String>,
    /// This submodule's link to its git directory is relative, and becomes
    /// absolute.
    pub link_gets_absolute: bool,
}

pub fn preview_repair(repo_path: &str) -> Result<RepairPreview, CommandError> {
    let repo = validate_repo(repo_path)?;
    let places = recorded_places(&repo)?;
    let relative = || {
        std::fs::read_to_string(repo.join(".git"))
            .ok()
            .and_then(|text| Some(Path::new(text.strip_prefix("gitdir:")?.trim()).is_relative()))
            .unwrap_or(false)
    };
    Ok(RepairPreview {
        gets_git_file: folders_without_git_file(&places),
        link_gets_absolute: main_with_git_file(&repo)? && intact(&places).is_none() && relative(),
    })
}

/// Whether `repo` is a main checkout whose git directory is elsewhere, as in a
/// submodule.
fn main_with_git_file(repo: &Path) -> Result<bool, CommandError> {
    let Some(target) = git_file(repo) else {
        return Ok(false);
    };
    let common = super::git_cli::resolve_git_common_dir(repo)?;
    Ok(same_place(&target, &common))
}

/// A recorded worktree whose links are in order.
fn intact(places: &[(PathBuf, String)]) -> Option<String> {
    places
        .iter()
        .find(|(record, folder)| {
            git_file(Path::new(folder)).is_some_and(|target| same_place(&target, record))
        })
        .map(|(_, folder)| folder.clone())
}

fn same_place(a: &Path, b: &Path) -> bool {
    matches!((a.canonicalize(), b.canonicalize()), (Ok(a), Ok(b)) if a == b)
}

fn text_of(path: &Path) -> Result<String, CommandError> {
    path.to_str()
        .map(plain_path_text)
        .ok_or_else(|| "The worktree's path is not UTF-8".into())
}

/// The record of every linked worktree, with the folder it names.
fn recorded_places(repo: &Path) -> Result<Vec<(PathBuf, String)>, CommandError> {
    // Without a linked worktree there is no folder of records either.
    if read_worktree_entries(repo)?.len() < 2
        && path_is_gone(&super::git_cli::resolve_git_common_dir(repo)?.join("worktrees"))
    {
        return Ok(Vec::new());
    }
    Ok(worktree_records(repo)?
        .into_iter()
        .filter_map(|(record, git_file)| {
            let folder = lane_identity(git_file.parent()?);
            Some((record, plain_path_text(&folder.to_string_lossy())))
        })
        .collect())
}

fn folders_without_git_file(places: &[(PathBuf, String)]) -> Vec<String> {
    let mut found: Vec<String> = places
        .iter()
        .map(|(_, folder)| folder)
        .filter(|folder| {
            Path::new(folder).is_dir() && path_is_gone(&Path::new(folder).join(".git"))
        })
        .cloned()
        .collect();
    found.sort();
    found
}

/// Git moves a worktree into a folder that is already there, beside what is in
/// it, so the place has to be free.
fn refuse_taken(source: &str, destination: &str) -> Result<(), CommandError> {
    let target = Path::new(destination);
    if !path_is_gone(target) {
        return Err(format!(
            "There is already something at {destination}. Name a folder that does not exist yet"
        )
        .into());
    }
    if lane_identity(target).starts_with(lane_identity(Path::new(source))) {
        return Err("A worktree cannot be moved into itself".into());
    }
    match target.parent() {
        Some(parent) if parent.is_dir() => Ok(()),
        _ => Err(format!("The folder {destination} would be in does not exist").into()),
    }
}

/// What a person reads when git did not finish a move. Git renames the folder
/// first and then writes down where it is, so either nothing happened, or the
/// folder is at its new place and a repair writes the rest.
fn not_moved(source: &str, destination: &str, why: &str) -> String {
    if path_is_gone(Path::new(source)) && Path::new(destination).is_dir() {
        return format!(
            "The folder is now at {destination}, but Git could not write that down. Repair the \
             worktree and give that folder as its new place. Git says: {why}"
        );
    }
    let held = if cfg!(windows) {
        " A program may still have the folder or a file in it open. Close it and try again."
    } else {
        ""
    };
    format!("The worktree was left as it is, at {source}.{held} Git says: {why}")
}

/// Refuses unless `moved.now_at` is the worktree git records at `moved.recorded`
/// and that place is empty.
fn refuse_another_folder(
    places: &[(PathBuf, String)],
    moved: &MovedByHand,
) -> Result<(), CommandError> {
    let recorded = plain_path_text(&lane_identity(Path::new(&moved.recorded)).to_string_lossy());
    let Some((record, _)) = places.iter().find(|(_, folder)| *folder == recorded) else {
        return Err(format!("Git has no worktree recorded at {recorded}").into());
    };
    if !path_is_gone(&Path::new(&recorded).join(".git")) {
        return Err(format!(
            "The worktree is still at {recorded}, so there is no new place to record"
        )
        .into());
    }
    let named = git_file(Path::new(&moved.now_at));
    // Moving the folder leaves this record where it is.
    if named
        .as_deref()
        .is_some_and(|named| named.exists() && !same_place(named, record))
    {
        return Err(format!(
            "The folder {} is a worktree of another repository, or another one of this repository",
            moved.now_at
        )
        .into());
    }
    if named.as_deref().and_then(Path::file_name) != record.file_name() {
        return Err(format!(
            "The folder {} is not the worktree that was at {recorded}: its `.git` file {}",
            moved.now_at,
            match named {
                Some(named) => format!("names {}", named.display()),
                None => "is missing or could not be read".to_owned(),
            }
        )
        .into());
    }
    Ok(())
}

/// Where the `.git` file of the worktree at `folder` leads, there or not.
fn git_file(folder: &Path) -> Option<PathBuf> {
    let path = folder.join(".git");
    let meta = std::fs::symlink_metadata(&path).ok()?;
    if !meta.is_file() || meta.len() > MAX_GIT_FILE {
        return None;
    }
    let text = std::fs::read_to_string(&path).ok()?;
    let named = text.strip_prefix("gitdir:")?.trim();
    (!named.is_empty()).then(|| folder.join(named))
}

/// `why` the gate refused a repair, and what the person can do when that is
/// about a folder whose `.git` file leads nowhere: nothing on disk says whose
/// it is, but the person may know.
fn with_advice(why: String, places: &[(PathBuf, String)], moved: Option<&MovedByHand>) -> String {
    let named = moved.map(|moved| moved.now_at.as_str());
    let leads_nowhere =
        |folder: &&str| git_file(Path::new(folder)).is_some_and(|target| !target.exists());
    let Some(folder) = named
        .into_iter()
        .chain(places.iter().map(|(_, folder)| folder.as_str()))
        .find(leads_nowhere)
    else {
        return why;
    };
    format!(
        "{why} This is about {folder}, whose `.git` file leads to a repository that is not there. \
         If it is somebody else's, move it out of the way and repair again. If you know that it is \
         a worktree of this repository, you can run `git worktree repair \"{folder}\"` in a \
         terminal in this repository. That asks nothing, and it also rewrites the links in every \
         other folder that `git worktree list` shows, so make sure first that all of them are \
         this repository's."
    )
}

#[cfg(test)]
#[path = "worktree_move_tests.rs"]
mod tests;
