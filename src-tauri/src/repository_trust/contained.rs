// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Nested repositories after a contained session.
//!
//! Git enters a repository inside a checkout when the index lists it and it has a `.git`,
//! and then uses that repository's own settings, outside any sandbox. A contained session
//! can write both. So the nested repositories that are there before the first contained
//! session are saved in the trust store, which a sandbox that limits writes keeps from it, and every admission
//! ([`super::resolve`]) compares. One that is new or different makes the repository ask, and
//! the only thing that replaces the list is a person trusting it again.
//!
//! The index is not the only way in: `git switch` and `git checkout` enter what the branch
//! they go to lists, in the same command. So [`before_git`] looks at that branch first.
//!
//! There are two records per repository: the list, and a mark that there has to be one. A
//! repository that never had a contained session has neither and costs one file lookup.

use super::{
    display_reason, fnv1a64, identity, located, persistent_root, publish_locked, stored,
    with_store_lock, CommandError, DirectoryIdentity, Identity,
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

const MARK: &str = ".contained";
const LIST: &str = ".contained-list";
const KIND: &str = "contained_nested";
const SCHEMA: u32 = 1;
/// Bounds on what one repository may nest. Past them it is refused, not sampled.
const MAX_NESTED: usize = 2048;
/// How many a notice names itself.
const SHOWN: usize = 10;
/// How many files and folders are looked at for repositories that no list has.
const MAX_WALK: usize = 2_000_000;
const MAX_DEPTH: usize = 8;
const MAX_FILE: u64 = 1024 * 1024;

/// A nested repository's path in the checkout, and what identified it.
type Nested = BTreeMap<String, String>;

#[derive(Clone, Debug, Serialize, Deserialize)]
struct Record {
    kind: String,
    schema: u32,
    /// The repository's common Git directory.
    repository: DirectoryIdentity,
    /// By checkout. One that is not here had none.
    nested: BTreeMap<String, Nested>,
    /// By checkout, those a branch lists that Waylode was asked to go to. They are looked at
    /// as if the index had them, so that a person can decide.
    #[serde(default)]
    pending: BTreeMap<String, Vec<String>>,
}

/// Why a repository has to be looked at by a person, and what they are shown.
#[derive(Clone, Debug)]
pub(super) struct Review {
    /// One line, the paths first.
    pub reason: String,
    /// The whole notice.
    pub notice: String,
    /// Every path that is new or changed.
    names: Vec<String>,
    /// What is there now, when it could be read: approving accepts this and nothing else.
    now: Option<Nested>,
}

fn record_path(root: &Path, repository: &Path, suffix: &str) -> PathBuf {
    let hash = fnv1a64(repository.as_os_str().as_encoded_bytes());
    root.join(format!("{hash:016x}{suffix}"))
}

pub(super) fn is_record(name: &str) -> bool {
    [MARK, LIST, ".contained-names"]
        .iter()
        .any(|end| name.ends_with(end))
}

fn key(path: &Path) -> String {
    path.to_string_lossy().into_owned()
}

/// The repository's list, or `None` when there is none for this repository: the store names
/// records by path, and another repository may have been there before.
fn list(root: &Path, current: &Identity) -> Result<Option<Record>, CommandError> {
    let record: Option<Record> = stored(&record_path(root, &current.common_dir.path, LIST))?;
    match record {
        Some(record) if record.kind != KIND || record.schema != SCHEMA => {
            Err("the list is of a kind this version does not know".into())
        }
        record => Ok(record.filter(|r| r.repository.same_persisted_object(&current.common_dir))),
    }
}

/// What a person has to look at before Git runs in `current`, if anything.
pub(super) fn review(root: &Path, current: &Identity) -> Option<Review> {
    let mark = record_path(root, &current.common_dir.path, MARK);
    if matches!(fs::symlink_metadata(&mark), Err(error) if error.kind() == std::io::ErrorKind::NotFound)
    {
        return None;
    }
    // Another repository at this path had the session and this one took its place. It asks
    // too, and approving gives it records of its own.
    let replaced = matches!(stored::<DirectoryIdentity>(&mark),
        Ok(Some(there)) if !there.same_persisted_object(&current.common_dir));
    let before = list(root, current);
    let here = key(&current.checkout.path);
    let pending = match &before {
        Ok(Some(record)) => record.pending.get(&here).cloned().unwrap_or_default(),
        _ => Vec::new(),
    };
    let now = nested_in(current, &pending);
    let mut names = Vec::new();
    let why = match (&before, &now) {
        _ if replaced => "another repository took its place since".to_string(),
        (Err(error), _) => format!(
            "the list of nested repositories cannot be read ({})",
            error.message()
        ),
        (Ok(None), _) => "the list of nested repositories is missing".to_string(),
        (Ok(_), Err(error)) => format!("nested repositories cannot be checked: {error}"),
        (Ok(Some(before)), Ok(now)) => {
            names = new_in(before.nested.get(&here), now);
            if names.is_empty() {
                return None;
            }
            summary(&names)
        }
    };
    let shown: Vec<String> = names
        .iter()
        .take(SHOWN)
        .map(|p| display_reason(p))
        .collect();
    let listed = match names.len() - shown.len() {
        0 if names.is_empty() => why.clone(),
        0 => format!("{why} ({})", shown.join(", ")),
        more => format!("{why} ({} and {more} more)", shown.join(", ")),
    };
    let notice = format!(
        "A contained session ran in this repository, and {listed}. Git uses a nested repository's \
         own settings, which can start programs, so Waylode does not run Git here until a person \
         trusts the repository again. Trusting it accepts every nested repository that is there now. Nothing was deleted. \
         This does not stop your own terminal: look before you run Git there."
    );
    Some(Review {
        reason: why,
        notice,
        names,
        now: now.ok(),
    })
}

impl Review {
    /// Stands for exactly what this review shows, for the approval that answers it.
    pub(super) fn token(&self) -> String {
        let mut hash = Sha256::new();
        hash.update(&self.reason);
        hash.update(serde_json::to_vec(&self.now).unwrap_or_default());
        hex(&hash.finalize())
    }

    /// The notice for a person who is about to decide. When it cannot name everything, it
    /// says where everything is named.
    pub(super) fn full_notice(&self, root: &Path) -> Result<String, CommandError> {
        if self.names.len() <= SHOWN {
            return Ok(self.notice.clone());
        }
        let path = root.join(format!("{}.contained-names", self.token()));
        let names: Vec<String> = self.names.iter().map(|p| display_reason(p)).collect();
        fs::create_dir_all(root)
            .and_then(|()| fs::write(&path, names.join("\n") + "\n"))
            .map_err(|e| format!("cannot write the list of nested repositories: {e}"))?;
        Ok(format!(
            "{}\n\nAll {} are listed in {}.",
            self.notice,
            self.names.len(),
            path.display()
        ))
    }
}

fn new_in(known: Option<&Nested>, now: &Nested) -> Vec<String> {
    now.iter()
        .filter(|(path, print)| known.and_then(|k| k.get(*path)) != Some(*print))
        .map(|(path, _)| path.clone())
        .collect()
}

/// How many are new and the first of them, short enough for one line in the app.
fn summary(names: &[String]) -> String {
    let mut line = match names.len() {
        1 => "1 new or changed nested repository: ".to_string(),
        count => format!("{count} new or changed nested repositories: "),
    };
    for (at, name) in names.iter().enumerate() {
        let name = display_reason(name);
        if at > 0 && line.chars().count() + name.chars().count() > 95 {
            line.push_str(&format!(" and {} more", names.len() - at));
            break;
        }
        if at > 0 {
            line.push_str(", ");
        }
        line.push_str(&name);
    }
    line
}

/// Called before a contained session starts in `checkout`. The first time, saves what is
/// there. Later it only compares: a list taken after a session could hold what that session
/// left.
pub(crate) fn begin(checkout: &Path) -> Result<(), String> {
    let Some(checkout) = crate::isolation::policy::resolve_git_toplevel(checkout) else {
        return Ok(());
    };
    if fs::symlink_metadata(checkout.join(".git")).is_err() {
        return Ok(());
    }
    let refuse = |why: String| format!("A contained session cannot start here: {why}");
    let start = || -> Result<Option<Review>, CommandError> {
        let current = identity(checkout.to_str().ok_or("Repository path is not UTF-8")?)?;
        let root = persistent_root()?;
        fs::create_dir_all(&root).map_err(|e| format!("cannot open the trust store: {e}"))?;
        with_store_lock(&root, || {
            let repository = &current.common_dir;
            let mark = record_path(&root, &repository.path, MARK);
            let marked = fs::symlink_metadata(&mark).is_ok();
            // A list without a mark is a start that was interrupted. It still counts.
            if !marked && list(&root, &current)?.is_none() {
                let own = nested_in(&current, &[])?;
                let mut nested = BTreeMap::new();
                for (path, git_dir) in checkouts(&current) {
                    // Another checkout that cannot be read is left out, so it asks.
                    let found = nested_at(&path, &git_dir, &repository.path, &[]);
                    nested.extend(found.ok().map(|found| (key(&path), found)));
                }
                nested.insert(key(&current.checkout.path), own);
                nested.retain(|_, found| !found.is_empty());
                let record = Record {
                    kind: KIND.into(),
                    schema: SCHEMA,
                    repository: repository.clone(),
                    nested,
                    pending: BTreeMap::new(),
                };
                publish_locked(&root, &record_path(&root, &repository.path, LIST), &record)?;
            }
            if !marked {
                publish_locked(&root, &mark, repository)?;
            }
            Ok(review(&root, &current))
        })
    };
    match start() {
        Ok(None) => Ok(()),
        Ok(Some(review)) => Err(refuse(review.notice)),
        Err(error) => Err(refuse(error.into_message())),
    }
}

/// A person trusted the repository after they were shown `review`: accepts that and nothing
/// that came later.
pub(super) fn accept(
    root: &Path,
    current: &Identity,
    shown: Option<&Review>,
) -> Result<(), CommandError> {
    with_store_lock(root, || {
        let Some(review) = review(root, current) else {
            return Ok(());
        };
        if shown.map(Review::token) != Some(review.token()) {
            return Err(
                "The nested repositories here changed while trust was being requested. Look at them and approve again."
                    .into(),
            );
        }
        let now = review.now.ok_or_else(|| {
            CommandError::from(format!(
                "Trust was recorded, but Git stays off here: {}",
                review.reason
            ))
        })?;
        // Without a readable list the other checkouts have none, so each asks for itself.
        let mut record = list(root, current).ok().flatten().unwrap_or(Record {
            kind: KIND.into(),
            schema: SCHEMA,
            repository: current.common_dir.clone(),
            nested: BTreeMap::new(),
            pending: BTreeMap::new(),
        });
        let here = key(&current.checkout.path);
        record.pending.remove(&here);
        // One that only another branch lists stays known.
        record.nested.entry(here).or_default().extend(now);
        publish_locked(
            root,
            &record_path(root, &current.common_dir.path, LIST),
            &record,
        )?;
        publish_locked(
            root,
            &record_path(root, &current.common_dir.path, MARK),
            &current.common_dir,
        )
    })
}

/// The repository's list, when it had a contained session. `None` costs one file lookup.
fn list_after_session(root: &Path, current: &Identity) -> Result<Option<Record>, CommandError> {
    if fs::symlink_metadata(record_path(root, &current.common_dir.path, MARK)).is_err() {
        return Ok(None);
    }
    list(root, current)?
        .map(Some)
        .ok_or_else(|| "the list of nested repositories is missing".into())
}

/// The one check before Git moves a working tree to another tree. `git switch` and `git
/// checkout` enter the nested repositories of the branch they go to in the same command, so
/// the index says nothing about them yet. Called by the runner that every Git command of
/// Waylode passes, after its admission.
pub(crate) fn before_git(repo: &Path, args: &[&str]) -> Result<(), CommandError> {
    let step = targets(args);
    if step == Step::Stays {
        return Ok(());
    }
    let current = identity(repo.to_str().ok_or("Repository path is not UTF-8")?)?;
    let root = persistent_root()?;
    if list_after_session(&root, &current)?.is_none() {
        return Ok(());
    }
    let unknown = |what: &str| refuse_unknown(&root, &current, what, "");
    if matches!(step, Step::Aborts(_) | Step::Goes { .. }) && goes_into_submodules(repo, args)? {
        unknown("which nested repositories a submodule's other commit lists")?;
    }
    if let Step::Aborts(command) = step {
        return match leads_back_to(repo, command)? {
            Some(trees) => goes_to(repo, &root, &current, true, &trees),
            None => unknown("where giving this up leads"),
        };
    }
    if matches!(step, Step::Commits | Step::Goes { .. })
        && !trees_of(repo, "MERGE_AUTOSTASH")?.is_empty()
    {
        // The commit that ends a merge brings back the changes this names.
        unknown("what the changes saved in MERGE_AUTOSTASH bring back")?;
    }
    let (enters, targets) = match step {
        Step::Stays | Step::Commits | Step::Aborts(_) => return Ok(()),
        Step::BySetting(command) => {
            return match setting_that_enters(repo, command, args)? {
                Some(setting) => unknown(&format!(
                    "which nested repositories this uses, because of {setting}"
                )),
                None => Ok(()),
            }
        }
        Step::Unknown => return unknown("what this command brings into the checkout"),
        Step::Goes { enters, trees } => (enters, trees),
    };
    goes_to(repo, &root, &current, enters, &targets)
}

/// Whether a command that moves the working tree moves the submodules in use as well. Then
/// it also enters what their other commits list, which only the submodules know.
fn goes_into_submodules(repo: &Path, args: &[&str]) -> Result<bool, CommandError> {
    let flag = args
        .iter()
        .rev()
        .find(|arg| arg.contains("recurse-submodules"));
    let moves = match flag {
        Some(flag) => !flag.starts_with("--no-"),
        None => {
            let all = setting(repo, &["--type=bool", "--get", "submodule.recurse"])?;
            all.as_deref() == Some("true")
        }
    };
    Ok(moves && submodules_in_use(repo)?)
}

/// Whether Git counts any submodule as active, which is what makes it go into one.
fn submodules_in_use(repo: &Path) -> Result<bool, CommandError> {
    let names = r"^submodule\.(.*\.(url|active)|active)$";
    Ok(setting(repo, &["--name-only", "--get-regexp", names])?.is_some())
}

/// What `git config <how>` prints, in lower case; `None` when nothing is set.
fn setting(repo: &Path, how: &[&str]) -> Result<Option<String>, CommandError> {
    let args = [&["config"], how].concat();
    let run = crate::engine::git_cli::git_captured(repo, &args)?;
    match (run.success, run.status_code) {
        (true, _) => Ok(Some(
            String::from_utf8_lossy(&run.stdout).trim().to_lowercase(),
        )),
        (false, 1) => Ok(None),
        _ => Err(format!(
            "Cannot read a setting: {}",
            String::from_utf8_lossy(&run.stderr)
        )
        .into()),
    }
}

/// Refuses a move of the working tree to `targets` when one of them lists a nested
/// repository that nobody has seen, and puts that up for review.
fn goes_to(
    repo: &Path,
    root: &Path,
    current: &Identity,
    enters: bool,
    targets: &[String],
) -> Result<(), CommandError> {
    let mut links = Vec::new();
    for target in targets {
        let trees = trees_of(repo, target)?;
        // The others only write files and the index, and the next command looks there.
        if trees.is_empty() && enters {
            return refuse_unknown(root, current, &format!("where `{target}` leads"), "");
        }
        for tree in trees {
            links.extend(links_in(repo, &tree)?);
        }
    }
    links.sort();
    links.dedup();
    let mut found = Nested::new();
    collect(&current.checkout.path, links, "", 0, &mut found)?;
    let here = key(&current.checkout.path);
    let review = with_store_lock(root, || {
        let Some(mut record) = list(root, current)? else {
            return Err("the list of nested repositories is missing".into());
        };
        let new = new_in(record.nested.get(&here), &found);
        if new.is_empty() {
            return Ok(None);
        }
        let pending = record.pending.entry(here.clone()).or_default();
        pending.extend(new);
        pending.sort();
        pending.dedup();
        publish_locked(
            root,
            &record_path(root, &current.common_dir.path, LIST),
            &record,
        )?;
        Ok(review(root, current))
    })?;
    match review {
        None => Ok(()),
        Some(review) => Err(format!("Git did not leave this branch. {}", review.notice).into()),
    }
}

/// Every commit that giving up `command` can put into the working tree: the one the operation
/// began at, and the changes Git saved then and brings back. `None` when that cannot be told
/// for certain: nothing is written down where something has to be, a file holds something
/// that is no commit's name, or two operations are under way and Git picks one.
fn leads_back_to(repo: &Path, command: &str) -> Result<Option<Vec<String>>, CommandError> {
    let folder = crate::engine::git_cli::git_text(repo, &["rev-parse", "--absolute-git-dir"])?;
    let folder = PathBuf::from(folder.trim_end_matches(['\r', '\n']));
    // Anything but "not there" counts as there, so that what cannot be read is refused.
    let there = |name: &str| {
        !matches!(fs::symlink_metadata(folder.join(name)),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound)
    };
    let mut trees = vec!["HEAD".to_string()];
    match command {
        "rebase" => {
            let state = match (there("rebase-merge"), there("rebase-apply")) {
                (true, false) => "rebase-merge",
                (false, true) => "rebase-apply",
                _ => return Ok(None),
            };
            // Git reads `head`, the older name, when the first is missing.
            let began = [format!("{state}/orig-head"), format!("{state}/head")];
            let began: Vec<&String> = began.iter().filter(|file| there(file)).collect();
            if began.is_empty() {
                return Ok(None);
            }
            for file in began {
                match commit_named_in(&folder.join(file)) {
                    Some(commit) => trees.push(commit),
                    None => return Ok(None),
                }
            }
            let saved = format!("{state}/autostash");
            if there(&saved) {
                match commit_named_in(&folder.join(&saved)) {
                    // What it holds, and the index it was made from.
                    Some(stash) => trees.extend([format!("{stash}^2"), stash]),
                    None => return Ok(None),
                }
            }
            return Ok(Some(trees));
        }
        "am" => trees.push("ORIG_HEAD".to_string()),
        // One commit alone leaves no file: Git goes back to HEAD.
        "cherry-pick" | "revert" if there("sequencer/head") => {
            match commit_named_in(&folder.join("sequencer/head")) {
                Some(commit) => trees.push(commit),
                None => return Ok(None),
            }
        }
        _ => {}
    }
    // A mailbox keeps its saved changes where a rebase by patches does.
    if command == "am" && there("rebase-apply/autostash") {
        match commit_named_in(&folder.join("rebase-apply/autostash")) {
            Some(stash) => trees.extend([format!("{stash}^2"), stash]),
            None => return Ok(None),
        }
    }
    // This one is a ref, which need not be a file of its own.
    let saved = "MERGE_AUTOSTASH";
    if !trees_of(repo, saved)?.is_empty() {
        trees.extend([format!("{saved}^2"), saved.to_string()]);
    } else if there(saved) {
        return Ok(None);
    }
    Ok(Some(trees))
}

/// The commit whose full name is all that `file` holds, but for one line ending. Git reads
/// the whole file and understands more ways to name a commit, so anything else is refused.
fn commit_named_in(file: &Path) -> Option<String> {
    use std::io::Read;
    const LONGEST: usize = 64 + 2;
    let mut bytes = Vec::new();
    fs::File::open(file)
        .ok()?
        .take(LONGEST as u64 + 1)
        .read_to_end(&mut bytes)
        .ok()?;
    let line = bytes.strip_suffix(b"\n").unwrap_or(&bytes);
    let name = line.strip_suffix(b"\r").unwrap_or(line);
    (matches!(name.len(), 40 | 64) && name.iter().all(u8::is_ascii_hexdigit))
        .then(|| String::from_utf8_lossy(name).into_owned())
}

/// [`before_git`] for a program that runs its own `git checkout`: `gh pr checkout`, and `gh
/// pr merge` when it deletes the branch. It fetches first, so nobody knows the tree yet. Git
/// itself has a runner of its own; started here, it is held to the same check.
pub(crate) fn before_program(
    program: &str,
    args: &[&str],
    dir: Option<&Path>,
) -> Result<(), CommandError> {
    if let Some(dir) = dir.filter(|_| program == "git") {
        return before_git(dir, args);
    }
    let moves = program == "gh"
        && (args.starts_with(&["pr", "checkout"])
            || (args.starts_with(&["pr", "merge"])
                && args.iter().any(|a| matches!(*a, "--delete-branch" | "-d"))));
    let Some(dir) = dir.filter(|_| moves) else {
        return Ok(());
    };
    let current = identity(dir.to_str().ok_or("Repository path is not UTF-8")?)?;
    let root = persistent_root()?;
    if list_after_session(&root, &current)?.is_none() {
        return Ok(());
    }
    let merges = args.starts_with(&["pr", "merge"]);
    refuse_unknown(
        &root,
        &current,
        "which branch `gh` checks out",
        if merges {
            " Merging without deleting the branch works here."
        } else {
            ""
        },
    )
}

/// Without a tree to look at, what is on the disk decides: any repository in the checkout
/// that the list does not have could be in that tree.
fn refuse_unknown(
    root: &Path,
    current: &Identity,
    what: &str,
    way_out: &str,
) -> Result<(), CommandError> {
    let record = list_after_session(root, current)?;
    let known = record.and_then(|mut r| r.nested.remove(&key(&current.checkout.path)));
    let loose = loose_in(current, &known.unwrap_or_default())?;
    if loose.is_empty() {
        return Ok(());
    }
    Err(format!(
        "A contained session ran in this repository. Waylode cannot tell beforehand {what}, and \
         Git could enter these on the way: {}. Move them out of the checkout, or use a separate \
         worktree. Trusting the repository again does not change this.{way_out}",
        summary(&loose)
    )
    .into())
}

/// What a Git command can do about nested repositories that the index does not list.
#[derive(Debug, PartialEq, Eq)]
enum Step {
    /// It reads, or writes without going into one.
    Stays,
    /// It goes into them only when a setting says so.
    BySetting(&'static str),
    /// Like [`Step::Stays`], but a merge that is under way may have left changes to bring back.
    Commits,
    /// It brings these trees into the working tree. `enters` when it goes into what they
    /// list itself; the others leave that to the next command, which is checked.
    Goes { enters: bool, trees: Vec<String> },
    /// It gives an operation up and goes back to the commit that Git wrote down for it.
    /// [`leads_back_to`] reads which, because a session may have written it.
    Aborts(&'static str),
    /// Everything else, and what goes on with an operation: that does what files say which a
    /// session may have written.
    Unknown,
}

/// Tells the commands apart. One that is not named here is [`Step::Unknown`], so a new one is
/// refused next to an unknown repository until somebody has looked at it.
fn targets(args: &[&str]) -> Step {
    let Some(at) = crate::engine::git_cli::subcommand_index(args) else {
        return Step::Stays;
    };
    let (command, mut rest) = (args[at], &args[at + 1..]);
    let ends = |word: &&str| matches!(*word, "--abort" | "--continue" | "--skip" | "--quit");
    let mut ending = rest
        .iter()
        .take_while(|word| **word != "--")
        .filter(|w| ends(w));
    if let Some(end) = ending.next() {
        let aborted = ["rebase", "merge", "cherry-pick", "revert", "am"]
            .into_iter()
            .find(|name| *name == command);
        return match aborted {
            Some(name) if *end == "--abort" && ending.next().is_none() => Step::Aborts(name),
            _ => Step::Unknown,
        };
    }
    let first = rest.first().copied().unwrap_or_default();
    let enters = match command {
        "diff" => return Step::BySetting("diff"),
        "log" => return Step::BySetting("log"),
        "show" => return Step::BySetting("show"),
        "fetch" => return Step::BySetting("fetch"),
        "push" => return Step::BySetting("push"),
        "commit" => return Step::Commits,
        "switch" | "checkout" | "merge" | "rebase" => true,
        "cherry-pick" | "revert" | "reset" | "restore" => false,
        "read-tree" if rest.contains(&"-u") => false,
        "stash" => match first {
            "apply" | "pop" => {
                rest = &rest[1..];
                true
            }
            "show" => return Step::BySetting("show"),
            "list" | "create" | "store" | "drop" => return Step::Stays,
            // It puts the last commit back.
            "" | "push" => {
                return Step::Goes {
                    enters: false,
                    trees: vec!["HEAD".into()],
                }
            }
            _ => return Step::Unknown,
        },
        "remote" if first == "update" => return Step::Unknown,
        // They read, write objects, refs or settings, or write what the index has, which was
        // looked at already.
        "add" | "archive" | "blame" | "branch" | "cat-file" | "check-attr" | "check-ignore"
        | "check-ref-format" | "checkout-index" | "cherry" | "clean" | "commit-graph"
        | "commit-tree" | "config" | "count-objects" | "describe" | "diff-files" | "diff-index"
        | "diff-tree" | "for-each-ref" | "format-patch" | "fsck" | "gc" | "grep"
        | "hash-object" | "hook" | "index-pack" | "init" | "ls-files" | "ls-remote" | "ls-tree"
        | "maintenance" | "merge-base" | "merge-file" | "merge-tree" | "mktree"
        | "multi-pack-index" | "name-rev" | "notes" | "pack-objects" | "pack-refs" | "patch-id"
        | "prune" | "read-tree" | "reflog" | "refs" | "remote" | "repack" | "replay"
        | "rev-list" | "rev-parse" | "rm" | "shortlog" | "show-ref" | "sparse-checkout"
        | "status" | "submodule" | "symbolic-ref" | "tag" | "unpack-objects" | "update-index"
        | "update-ref" | "var" | "verify-commit" | "verify-tag" | "version" | "worktree"
        | "write-tree" => return Step::Stays,
        _ => return Step::Unknown,
    };
    let mut trees = Vec::new();
    let mut words = rest.iter().take_while(|word| **word != "--");
    while let Some(word) = words.next() {
        match *word {
            "-" => trees.push("@{-1}".to_string()),
            "-m" if command == "read-tree" => {}
            // The name of a new branch, a message, a parent or a strategy.
            "-m" | "-b" | "-B" | "-c" | "-C" | "--orphan" | "--create" | "--force-create"
            | "-F" | "-s" | "-X" | "--message" | "--strategy" | "--strategy-option"
            | "--mainline" => {
                words.next();
            }
            flag if flag.starts_with('-') => {
                if let Some((_, value)) = flag
                    .split_once('=')
                    .filter(|(name, _)| matches!(*name, "--source" | "--onto"))
                {
                    trees.push(value.to_string());
                }
            }
            range => trees.extend(
                range
                    .split("..")
                    .map(|end| end.trim_start_matches('.'))
                    .filter(|end| !end.is_empty())
                    .map(str::to_string),
            ),
        }
    }
    match (command, trees.is_empty()) {
        ("rebase" | "merge", true) => return Step::Unknown,
        ("stash", _) => {
            let stash = trees.pop().unwrap_or_else(|| "stash@{0}".to_string());
            // What it holds, and the index it was made from.
            trees = vec![format!("{stash}^2"), stash];
        }
        (_, true) => trees.push("HEAD".to_string()),
        _ => {}
    }
    Step::Goes { enters, trees }
}

/// The setting, if there is one, that makes a command which otherwise stays out go into
/// nested repositories that other commits list.
fn setting_that_enters(
    repo: &Path,
    command: &str,
    args: &[&str],
) -> Result<Option<String>, CommandError> {
    let read = |how: &[&str]| setting(repo, how);
    let off =
        |value: &Option<String>| matches!(value.as_deref(), Some("no" | "false" | "off" | "0"));
    let named = |name: &str| Ok(Some(name.to_string()));
    if command != "fetch" && command != "push" {
        let flag = args
            .iter()
            .rev()
            .find_map(|arg| arg.strip_prefix("--submodule"));
        let format = match flag {
            Some(value) => Some(value.trim_start_matches('=').to_string()),
            None => read(&["--get", "diff.submodule"])?,
        };
        return match format.as_deref() {
            Some("diff") => named("diff.submodule"),
            _ => Ok(None),
        };
    }
    if args.contains(&"--no-recurse-submodules") {
        return Ok(None);
    }
    if command == "push" {
        let own = read(&["--get", "push.recurseSubmodules"])?;
        if own.is_some() {
            return if off(&own) {
                Ok(None)
            } else {
                named("push.recurseSubmodules")
            };
        }
        let all = read(&["--type=bool", "--get", "submodule.recurse"])?;
        return if all.as_deref() == Some("true") {
            named("submodule.recurse")
        } else {
            Ok(None)
        };
    }
    // Fetching goes into the ones that new commits list, for each submodule in use.
    if !submodules_in_use(repo)? || off(&read(&["--get", "fetch.recurseSubmodules"])?) {
        return Ok(None);
    }
    named("the submodules in use")
}

/// Every tree `name` could mean. Git asks for a branch where the general rule prefers a tag,
/// and makes a branch from a remote's, so all of them count.
fn trees_of(repo: &Path, name: &str) -> Result<Vec<String>, CommandError> {
    use crate::engine::git_cli::git_captured;
    let mut found = Vec::new();
    let tree = format!("{name}^{{tree}}");
    let run = git_captured(
        repo,
        &[
            "rev-parse",
            "--verify",
            "--quiet",
            "--end-of-options",
            &tree,
        ],
    )?;
    if run.success {
        let text = String::from_utf8_lossy(&run.stdout).into_owned();
        found.extend(text.lines().map(str::to_string));
    }
    if !name.contains(['*', '?', '[', ':', '^', '~', '@', ' ', '\\']) {
        let refs = [
            format!("refs/heads/{name}"),
            format!("refs/tags/{name}"),
            format!("refs/remotes/{name}"),
            format!("refs/remotes/*/{name}"),
        ];
        let mut args = vec!["for-each-ref", "--format=%(refname)"];
        args.extend(refs.iter().map(String::as_str));
        let run = git_captured(repo, &args)?;
        if !run.success {
            return Err(format!("Cannot tell where `{name}` leads").into());
        }
        found.extend(
            String::from_utf8_lossy(&run.stdout)
                .lines()
                .map(str::to_string),
        );
    }
    Ok(found)
}

/// The nested repositories a tree lists.
fn links_in(repo: &Path, tree: &str) -> Result<Vec<String>, CommandError> {
    let run =
        crate::engine::git_cli::git_captured(repo, &["ls-tree", "-r", "-z", "--full-tree", tree])?;
    if !run.success || run.incomplete.is_some() {
        return Err(format!("Cannot read which nested repositories {tree} lists").into());
    }
    run.stdout
        .split(|byte| *byte == 0)
        .filter(|entry| entry.starts_with(b"160000 "))
        .map(|entry| {
            let path = entry
                .splitn(2, |byte| *byte == b'\t')
                .nth(1)
                .unwrap_or_default();
            std::str::from_utf8(path)
                .map(str::to_string)
                .map_err(|_| "a nested repository's path is not UTF-8".into())
        })
        .collect()
}

/// The repositories on the disk below the checkout that `known` does not have. The
/// repository's own worktrees have its settings and are left out.
fn loose_in(current: &Identity, known: &Nested) -> Result<Vec<String>, String> {
    let top = &current.checkout.path;
    let (mut loose, mut looked) = (Vec::new(), 0usize);
    let mut folders = vec![top.clone()];
    while let Some(folder) = folders.pop() {
        let entries = match fs::read_dir(&folder) {
            Ok(entries) => entries,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
            Err(error) => return Err(format!("{}: {error}", folder.display())),
        };
        for entry in entries {
            let entry = entry.map_err(|e| format!("{}: {e}", folder.display()))?;
            looked += 1;
            if looked > MAX_WALK {
                return Err("there are too many files to look for repositories".into());
            }
            let kind = entry.file_type().map_err(|e| e.to_string())?;
            let path = entry.path();
            if entry.file_name().eq_ignore_ascii_case(".git") {
                let name = folder.strip_prefix(top).unwrap_or(&folder);
                if name.as_os_str().is_empty() || is_own_worktree(current, &path) {
                    continue;
                }
                let meta = fs::symlink_metadata(&path).map_err(|e| e.to_string())?;
                let name = key(name);
                if known.get(&name) != Some(&fingerprint(&folder, &path, &meta)?.0) {
                    loose.push(name);
                }
            } else if kind.is_dir() {
                folders.push(path);
            }
        }
    }
    loose.sort();
    Ok(loose)
}

fn is_own_worktree(current: &Identity, dot_git: &Path) -> bool {
    let common = &current.common_dir.path;
    let Ok(Some(pointer)) = read(dot_git) else {
        return false;
    };
    let text = String::from_utf8_lossy(&pointer).into_owned();
    let Some(Ok(git_dir)) = text
        .trim()
        .strip_prefix("gitdir:")
        .map(|to| Path::new(to.trim()).canonicalize())
    else {
        return false;
    };
    let shared = read(&git_dir.join("commondir")).ok().flatten();
    let shared = shared.map(|to| {
        git_dir
            .join(String::from_utf8_lossy(&to).trim())
            .canonicalize()
    });
    git_dir.parent() == Some(common.join("worktrees").as_path())
        && matches!(shared, Some(Ok(shared)) if shared == *common)
        && has_no_settings_of_its_own(&git_dir)
}

/// Whether the worktree with this Git directory adds nothing to the settings it shares.
fn has_no_settings_of_its_own(git_dir: &Path) -> bool {
    read(&git_dir.join("config.worktree")).is_ok_and(|own| own.unwrap_or_default().is_empty())
}

/// Why trusting a folder does not reach the repository `current`: it lies in a checkout that
/// had a contained session, and that checkout's list does not have it, or not like this. Both
/// places count: that of the checkout, and that of the shared Git directory, which is the one
/// a trusted folder is matched with and lies elsewhere for a linked worktree. A
/// checkout above whose Git files cannot be followed is a reason too: nobody can tell then
/// whether a session ran there. Only a `.git` that is not there says that a folder is no
/// checkout. Every other error is a reason, also that the folder is not a directory: it was
/// one when `current` was read, so it changed since.
pub(super) fn not_covered_by_folder(root: &Path, current: &Identity) -> Option<String> {
    let checkout = &current.checkout.path;
    let common = &current.common_dir.path;
    // The second walk begins with the shared Git directory itself, which can be the top of a
    // checkout too, and ends where the folders are the first one's. A bare repository has no
    // second walk.
    let of_checkout = checkout.ancestors().skip(1).map(|above| (above, true));
    let of_common = common
        .ancestors()
        .take_while(|above| !checkout.starts_with(above))
        .map(|above| (above, false));
    for (above, holds_checkout) in of_checkout.chain(of_common) {
        let what = if holds_checkout {
            "it"
        } else {
            "its repository"
        };
        let unread = |detail: &str| {
            Some(format!(
                "{what} lies in {}, whose .git cannot be read: {detail}",
                above.display()
            ))
        };
        match fs::symlink_metadata(above.join(".git")) {
            Ok(_) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
            Err(error) => return unread(&error.to_string()),
        }
        let outer = match above.to_str().map(located) {
            Some(Ok(outer)) => outer,
            Some(Err(error)) => return unread(error.message()),
            None => return unread("its path is not UTF-8"),
        };
        if outer.common_dir.path == *common {
            continue;
        }
        let why = |detail: &str| {
            Some(format!(
                "{what} lies in {}, where a contained session ran, and {detail}",
                above.display()
            ))
        };
        let record = match list_after_session(root, &outer) {
            Ok(None) => continue,
            Ok(Some(record)) => record,
            Err(error) => return why(error.message()),
        };
        let listed = if holds_checkout {
            let name = checkout.strip_prefix(above).map(key).unwrap_or_default();
            record
                .nested
                .get(&key(&outer.checkout.path))
                .and_then(|nested| nested.get(&name))
                .is_some_and(|known| is_unchanged(checkout, known))
        } else {
            // Waylode's sandbox holds the folder of the submodules' Git directories read-only.
            // The list says what a repository shares and not what one of its worktrees adds.
            let git_dir = &current.git_dir.path;
            common.starts_with(outer.common_dir.path.join("modules"))
                || (has_common(&record, common)
                    && (git_dir == common || has_no_settings_of_its_own(git_dir)))
        };
        if !listed {
            return why("it is new or changed since");
        }
    }
    None
}

/// Whether the repository at `nested` is still what `known` was taken of.
fn is_unchanged(nested: &Path, known: &str) -> bool {
    let dot_git = nested.join(".git");
    fs::symlink_metadata(&dot_git)
        .map_err(|e| e.to_string())
        .and_then(|meta| fingerprint(nested, &dot_git, &meta))
        .is_ok_and(|(print, _)| print == known)
}

/// Whether one of the repositories on the list has `common` as its shared Git directory and
/// is unchanged. The list says where each was, and what is there now says what it shares.
fn has_common(record: &Record, common: &Path) -> bool {
    record.nested.iter().any(|(checkout, nested)| {
        nested.iter().any(|(name, known)| {
            let path = Path::new(checkout).join(name);
            let shared = path.to_str().map(located);
            matches!(shared, Some(Ok(there)) if there.common_dir.path == common)
                && is_unchanged(&path, known)
        })
    })
}

/// The `.git` entries a sandbox has to hold: those of nested repositories, and the ones that
/// make each worktree of this repository what it is.
pub(crate) fn git_entries(checkout: &Path) -> Result<Vec<PathBuf>, String> {
    if fs::symlink_metadata(checkout.join(".git")).is_err() {
        return Ok(Vec::new());
    }
    let current = identity(checkout.to_str().ok_or("the path is not UTF-8")?)
        .map_err(CommandError::into_message)?;
    let own = nested_in(&current, &[])?;
    let mut entries: Vec<PathBuf> = own
        .keys()
        .map(|path| current.checkout.path.join(path).join(".git"))
        .collect();
    for (path, git_dir) in checkouts(&current) {
        if git_dir != current.common_dir.path {
            entries.push(path.join(".git"));
        }
        for nested in nested_at(&path, &git_dir, &current.common_dir.path, &[]).unwrap_or_default()
        {
            entries.push(path.join(nested.0).join(".git"));
        }
    }
    entries.retain(|entry| fs::symlink_metadata(entry).is_ok());
    entries.sort();
    entries.dedup();
    Ok(entries)
}

/// Every checkout the repository has, with its own Git directory.
fn checkouts(current: &Identity) -> Vec<(PathBuf, PathBuf)> {
    let common = &current.common_dir.path;
    let mut found = Vec::new();
    if common.file_name().is_some_and(|name| name == ".git") {
        found.extend(
            common
                .parent()
                .map(|dir| (dir.to_path_buf(), common.clone())),
        );
    }
    for entry in fs::read_dir(common.join("worktrees"))
        .into_iter()
        .flatten()
        .flatten()
    {
        let git_dir = entry.path();
        let pointer = read(&git_dir.join("gitdir"))
            .ok()
            .flatten()
            .unwrap_or_default();
        let dot_git = git_dir.join(String::from_utf8_lossy(&pointer).trim());
        if let Some(Ok(checkout)) = dot_git.parent().map(Path::canonicalize) {
            found.push((checkout, git_dir));
        }
    }
    found
}

fn nested_in(current: &Identity, also: &[String]) -> Result<Nested, String> {
    nested_at(
        &current.checkout.path,
        &current.git_dir.path,
        &current.common_dir.path,
        also,
    )
}

/// The nested repositories Git would enter from `checkout`, those inside them included, and
/// `also` those at the paths given.
fn nested_at(
    checkout: &Path,
    git_dir: &Path,
    common: &Path,
    also: &[String],
) -> Result<Nested, String> {
    let mut links = crate::storage::repo_tuning::index_file::gitlinks(git_dir, common)?;
    links.extend(also.iter().cloned());
    let mut found = Nested::new();
    collect(checkout, links, "", 0, &mut found)?;
    Ok(found)
}

fn collect(
    folder: &Path,
    links: Vec<String>,
    prefix: &str,
    depth: usize,
    found: &mut Nested,
) -> Result<(), String> {
    for path in links {
        let nested = folder.join(&path);
        let dot_git = nested.join(".git");
        // The file system says what `.git` is, so another spelling of it counts where it
        // would for Git.
        let meta = match fs::symlink_metadata(&dot_git) {
            Ok(meta) => meta,
            Err(error)
                if matches!(
                    error.kind(),
                    std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory
                ) =>
            {
                continue
            }
            Err(error) => return Err(format!("{}: {error}", dot_git.display())),
        };
        if depth >= MAX_DEPTH || found.len() >= MAX_NESTED {
            return Err("there are too many nested repositories to check".into());
        }
        let name = format!("{prefix}{path}");
        let (print, inner) = fingerprint(&nested, &dot_git, &meta)?;
        found.insert(name.clone(), print);
        if let Some((git_dir, common)) = inner {
            let links = crate::storage::repo_tuning::index_file::gitlinks(&git_dir, &common)?;
            collect(&nested, links, &format!("{name}/"), depth + 1, found)?;
        }
    }
    Ok(())
}

/// What tells one nested repository from another put in its place: the folder, its `.git`,
/// where that leads, and what there can start a program or send Git elsewhere: settings, the
/// files they include, and hooks. Other settings may change, as a push does. With it, the Git directory and the
/// shared one, when they are there.
fn fingerprint(
    nested: &Path,
    dot_git: &Path,
    meta: &fs::Metadata,
) -> Result<(String, Option<(PathBuf, PathBuf)>), String> {
    let mut hash = Sha256::new();
    let mut add = |what: &str, bytes: &[u8]| {
        hash.update((what.len() as u64).to_le_bytes());
        hash.update(what);
        hash.update((bytes.len() as u64).to_le_bytes());
        hash.update(bytes);
    };
    let real = nested
        .canonicalize()
        .map_err(|e| format!("{}: {e}", nested.display()))?;
    add("folder", real.as_os_str().as_encoded_bytes());
    add("folder is", object(&real)?.as_bytes());
    add("entry is", object(dot_git)?.as_bytes());
    let git_dir = if meta.is_file() {
        let pointer = read(dot_git)?.unwrap_or_default();
        add("pointer", &pointer);
        let text = String::from_utf8_lossy(&pointer).into_owned();
        nested.join(
            text.trim()
                .strip_prefix("gitdir:")
                .unwrap_or_default()
                .trim(),
        )
    } else {
        dot_git.to_path_buf()
    };
    let mut inner = None;
    if let Ok(git_dir) = git_dir.canonicalize() {
        add("leads to", git_dir.as_os_str().as_encoded_bytes());
        let shared = read(&git_dir.join("commondir"))?;
        let common = match &shared {
            Some(text) => git_dir.join(String::from_utf8_lossy(text).trim()),
            None => git_dir.clone(),
        };
        for dir in [&git_dir, &common] {
            if dir.exists() {
                add("directory is", object(dir)?.as_bytes());
            }
            if let Some(bytes) = read(&dir.join("commondir"))? {
                add("commondir", &bytes);
            }
        }
        let own: Vec<PathBuf> = [&git_dir, &common]
            .iter()
            .flat_map(|dir| [dir.join("config"), dir.join("config.worktree")])
            .collect();
        let (included, mut hooks) =
            crate::isolation::git_guard::follow_settings(nested, own.clone())?;
        for file in own.iter().chain(&included) {
            add("settings in", file.as_os_str().as_encoded_bytes());
            add(
                "settings",
                &settings_that_matter(&read(file)?.unwrap_or_default()),
            );
        }
        hooks.extend([git_dir.join("hooks"), common.join("hooks")]);
        for folder in &hooks {
            add("hooks in", folder.as_os_str().as_encoded_bytes());
            for (name, print) in hooks_in(folder)? {
                add(&name, print.as_bytes());
            }
        }
        if git_dir.is_dir() {
            inner = Some((git_dir, common));
        }
    }
    Ok((hex(&hash.finalize()), inner))
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// The settings that can start a program or send Git to another place, one after the other.
/// The rest are the ones an untrusted repository may have as well ([`super::inert`]). A file
/// that is not understood counts as a whole.
fn settings_that_matter(bytes: &[u8]) -> Vec<u8> {
    #[cfg(unix)]
    if let Some(settings) = std::str::from_utf8(bytes)
        .ok()
        .and_then(|text| super::inert::settings_of(text, true).ok())
    {
        let mut kept = Vec::new();
        for set in settings {
            let (sub, value) = (set.subsection.as_deref(), set.value.as_deref());
            let harmless = super::inert::allowed(&set.section, sub, &set.key, value).is_ok();
            if !harmless || matches!(set.key.as_str(), "url" | "pushurl") {
                kept.extend(format!("{:?}\n", (&set.section, sub, &set.key, value)).bytes());
            }
        }
        return kept;
    }
    bytes.to_vec()
}

/// The hooks in a folder, by name, with what each one is. Git's samples do not run.
fn hooks_in(folder: &Path) -> Result<BTreeMap<String, String>, String> {
    let fail = |error: std::io::Error| format!("{}: {error}", folder.display());
    let entries = match fs::read_dir(folder) {
        Ok(entries) => entries,
        Err(error)
            if matches!(
                error.kind(),
                std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory
            ) =>
        {
            return Ok(BTreeMap::new())
        }
        Err(error) => return Err(fail(error)),
    };
    let mut found = BTreeMap::new();
    for entry in entries {
        let path = entry.map_err(fail)?.path();
        let name = key(Path::new(path.file_name().unwrap_or_default()));
        if name.ends_with(".sample") {
            continue;
        }
        if found.len() >= MAX_NESTED {
            return Err(format!("{} has too many files", folder.display()));
        }
        let print = match fs::metadata(&path) {
            Ok(meta) if meta.is_file() => {
                let mut hash = Sha256::new();
                let mut file = fs::File::open(&path).map_err(fail)?;
                let mut buffer = [0u8; 8192];
                loop {
                    match std::io::Read::read(&mut file, &mut buffer) {
                        Ok(0) => break,
                        Ok(read) => hash.update(&buffer[..read]),
                        Err(error) if error.kind() == std::io::ErrorKind::Interrupted => {}
                        Err(error) => return Err(fail(error)),
                    }
                }
                #[cfg(unix)]
                hash.update(
                    std::os::unix::fs::PermissionsExt::mode(&meta.permissions()).to_le_bytes(),
                );
                hex(&hash.finalize())
            }
            _ => object(&path)?,
        };
        found.insert(name, print);
    }
    Ok(found)
}

/// What the file system calls this object, itself and not what a link leads to.
fn object(path: &Path) -> Result<String, String> {
    let meta = fs::symlink_metadata(path).map_err(|e| format!("{}: {e}", path.display()))?;
    #[cfg(unix)]
    let number = std::os::unix::fs::MetadataExt::ino(&meta);
    #[cfg(not(unix))]
    let number = 0u64;
    let link = fs::read_link(path).map(|to| key(&to)).unwrap_or_default();
    Ok(format!(
        "{:?} {number} {:?} {link}",
        meta.file_type(),
        meta.created().ok()
    ))
}

/// A small file's bytes, `None` when it is not there.
fn read(path: &Path) -> Result<Option<Vec<u8>>, String> {
    use std::io::Read as _;
    let fail = |error: std::io::Error| format!("{}: {error}", path.display());
    let meta = match fs::metadata(path) {
        Ok(meta) => meta,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(fail(error)),
    };
    if !meta.is_file() || meta.len() > MAX_FILE {
        return Err(format!("{} is not a small file", path.display()));
    }
    let mut bytes = Vec::new();
    fs::File::open(path)
        .and_then(|file| file.take(MAX_FILE).read_to_end(&mut bytes))
        .map_err(fail)?;
    Ok(Some(bytes))
}

#[cfg(all(test, unix))]
mod tests {
    use super::super::{grant, inspect, TrustScope};
    use super::*;
    use crate::test_support::{git_in, trust_repo};
    use std::time::Duration;

    /// `repo` with a nested repository `old` that its index lists, and a linked worktree.
    fn fixture() -> (tempfile::TempDir, PathBuf, PathBuf) {
        let tmp = tempfile::tempdir().unwrap();
        let (repo, linked) = (tmp.path().join("repo"), tmp.path().join("linked"));
        fs::create_dir(&repo).unwrap();
        git_in(&repo, &["init", "-q", "-b", "main"]);
        fs::write(repo.join("f"), "1\n").unwrap();
        nest(&repo, "old");
        git_in(&repo, &["add", "."]);
        git_in(&repo, &["commit", "-q", "-m", "one"]);
        git_in(
            &repo,
            &[
                "worktree",
                "add",
                "-q",
                "-b",
                "side",
                linked.to_str().unwrap(),
            ],
        );
        let (repo, linked) = (repo.canonicalize().unwrap(), linked.canonicalize().unwrap());
        trust_repo(&repo);
        (tmp, repo, linked)
    }

    fn nest(repo: &Path, name: &str) {
        let nested = repo.join(name);
        fs::create_dir_all(&nested).unwrap();
        git_in(&nested, &["init", "-q", "-b", "main"]);
        git_in(&nested, &["commit", "-q", "--allow-empty", "-m", "x"]);
    }

    fn git_runs(dir: &Path) -> Result<(), String> {
        let by_git = crate::engine::git_cli::git_text(dir, &["status", "--porcelain"]);
        let in_process = crate::engine::gix_pool::open_repo(dir, "test");
        assert_eq!(by_git.is_ok(), in_process.is_ok(), "{by_git:?}");
        by_git.map(|_| ()).map_err(CommandError::into_message)
    }

    fn approve(dir: &Path) -> Result<(), String> {
        let path = dir.to_str().unwrap();
        let preview = inspect(path).unwrap();
        grant(path, &preview.identity, true).map_err(CommandError::into_message)
    }

    #[test]
    fn what_a_session_adds_waits_for_a_person_and_nothing_else_does() {
        let (_tmp, repo, linked) = fixture();
        git_runs(&repo).unwrap();
        begin(&repo).expect("the first session finds a clean state");
        begin(&linked).expect("and so does one in a worktree");
        git_runs(&repo).expect("what was there before stays usable");
        nest(&repo, "loose");
        git_runs(&repo).expect("git does not enter one the index does not list");

        for checkout in [&repo, &linked] {
            nest(checkout, "added");
            git_in(checkout, &["add", "added"]);
            let error = git_runs(checkout).expect_err("a person has to look");
            for part in ["added", "Nothing was deleted", "your own terminal"] {
                assert!(error.contains(part), "{part}: {error}");
            }
            let preview = inspect(checkout.to_str().unwrap()).unwrap();
            assert_eq!(preview.scope, TrustScope::None);
            assert!(preview.not_inert.unwrap().contains("added"));
            // A second session does not make it part of the list.
            let refused = begin(checkout).unwrap_err();
            assert!(refused.contains("added"), "{refused}");
            assert!(git_runs(checkout).is_err());
            assert!(checkout.join("added/.git").exists());
        }
        approve(&repo).unwrap();
        git_runs(&repo).expect("approved");
        assert!(git_runs(&linked).is_err(), "each checkout is looked at");
        approve(&linked).unwrap();
        git_runs(&linked).unwrap();
        begin(&repo).unwrap();
    }

    #[test]
    fn approving_accepts_only_what_was_shown() {
        let (_tmp, repo, _) = fixture();
        begin(&repo).unwrap();
        nest(&repo, "shown");
        git_in(&repo, &["add", "shown"]);
        let path = repo.to_str().unwrap();
        let preview = inspect(path).unwrap();
        nest(&repo, "later");
        git_in(&repo, &["add", "later"]);
        let error = grant(path, &preview.identity, true).unwrap_err();
        assert!(error.message().contains("changed while"), "{error:?}");
        assert!(git_runs(&repo).unwrap_err().contains("later"));
        let preview = inspect(path).unwrap();
        let asked = std::cell::RefCell::new(String::new());
        super::super::grant_confirmed(path, &preview.identity, &|_, text| {
            *asked.borrow_mut() = text.to_owned();
            true
        })
        .unwrap();
        for part in [
            "shown",
            "later",
            "accepts every nested repository",
            "your own terminal",
        ] {
            assert!(asked.borrow().contains(part), "{part}: {}", asked.borrow());
        }
        git_runs(&repo).unwrap();
    }

    #[test]
    fn another_repository_in_the_place_of_a_known_one_is_new() {
        type Change = (&'static str, fn(&Path));
        let changes: [Change; 6] = [
            ("made again", |old| {
                fs::rename(old.join(".git"), old.parent().unwrap().join("kept")).unwrap();
                git_in(old, &["init", "-q", "-b", "main"]);
            }),
            ("a file", |old| {
                let kept = old.parent().unwrap().join("kept");
                fs::rename(old.join(".git"), &kept).unwrap();
                fs::write(old.join(".git"), format!("gitdir: {}\n", kept.display())).unwrap();
            }),
            ("a link", |old| {
                let kept = old.parent().unwrap().join("kept");
                fs::rename(old.join(".git"), &kept).unwrap();
                std::os::unix::fs::symlink(&kept, old.join(".git")).unwrap();
            }),
            ("the folder above", |old| {
                let kept = old.parent().unwrap().join("kept");
                fs::rename(old, &kept).unwrap();
                fs::create_dir(old).unwrap();
                fs::rename(kept.join(".git"), old.join(".git")).unwrap();
            }),
            ("its settings", |old| {
                git_in(old, &["config", "user.nickname", "n"]);
            }),
            ("one inside it", |old| {
                nest(old, "deeper");
                git_in(old, &["add", "deeper"]);
            }),
        ];
        for (what, change) in changes {
            let (_tmp, repo, _) = fixture();
            begin(&repo).unwrap();
            change(&repo.join("old"));
            let error = git_runs(&repo).expect_err(what);
            assert!(error.contains("old"), "{what}: {error}");
        }
        // One that is gone, or that comes back as it was, is not.
        let (_tmp, repo, _) = fixture();
        begin(&repo).unwrap();
        fs::rename(repo.join("old/.git"), repo.join("kept")).unwrap();
        git_runs(&repo).unwrap();
        fs::rename(repo.join("kept"), repo.join("old/.git")).unwrap();
        git_runs(&repo).unwrap();
    }

    /// A worktree has the folder and no `.git` until someone makes one, and macOS takes any
    /// spelling of it.
    #[test]
    fn an_empty_listed_folder_that_gets_a_git_entry_is_new() {
        for name in [".git", ".GIT"] {
            let (tmp, _repo, linked) = fixture();
            begin(&linked).unwrap();
            git_runs(&linked).unwrap();
            let elsewhere = tmp.path().join("elsewhere");
            fs::create_dir(&elsewhere).unwrap();
            fs::write(
                linked.join("old").join(name),
                format!("gitdir: {}", elsewhere.display()),
            )
            .unwrap();
            let same_to_the_file_system = linked.join("old/.git").exists();
            assert_eq!(
                git_runs(&linked).is_err(),
                same_to_the_file_system,
                "{name}"
            );
        }
    }

    #[test]
    fn what_cannot_be_checked_is_refused() {
        let store = persistent_root().unwrap();
        let list_of = |repo: &Path| record_path(&store, &repo.join(".git"), LIST);
        // An index that does not hold every entry, or is not one.
        for (what, hint) in [("split", "--no-split-index"), ("junk", "index")] {
            let (_tmp, repo, _) = fixture();
            begin(&repo).unwrap();
            match what {
                "split" => git_in(&repo, &["update-index", "--split-index"]),
                _ => fs::write(repo.join(".git/index"), "junk").unwrap(),
            }
            let error = git_runs(&repo).expect_err(what);
            assert!(error.contains(hint), "{what}: {error}");
            assert!(begin(&repo).is_err());
            assert!(approve(&repo).is_err(), "nothing to approve: {what}");
            assert!(git_runs(&repo).is_err());
        }
        // Paths outside a sparse checkout are in the index and are read.
        let (_tmp, repo, _) = fixture();
        git_in(&repo, &["update-index", "--skip-worktree", "f"]);
        begin(&repo).unwrap();
        git_runs(&repo).unwrap();
        // The list, after a session.
        for damage in ["", "{}", "gone"] {
            let (_tmp, repo, _) = fixture();
            begin(&repo).unwrap();
            match damage {
                "gone" => fs::remove_file(list_of(&repo)).unwrap(),
                text => fs::write(list_of(&repo), text).unwrap(),
            }
            let error = git_runs(&repo).expect_err(damage);
            assert!(error.contains("list of nested repositories"), "{error}");
            assert!(begin(&repo).is_err(), "a session does not write a new one");
            approve(&repo).unwrap();
            git_runs(&repo).unwrap();
        }
        // A session that cannot see the index does not start at all.
        let (_tmp, repo, _) = fixture();
        git_in(&repo, &["update-index", "--split-index"]);
        assert!(begin(&repo).is_err());
        git_runs(&repo).expect("a repository that had no session is left alone");
    }

    #[test]
    fn committing_everything_does_not_take_in_a_nested_repository() {
        let (_tmp, repo, _) = fixture();
        begin(&repo).unwrap();
        nest(&repo, "added");
        fs::write(repo.join("f"), "2\n").unwrap();
        let head = fs::read(repo.join(".git/refs/heads/main")).unwrap();
        let error = crate::engine::GitWriter::quick_commit_with_session(
            repo.to_str().unwrap(),
            "all",
            crate::engine::git_writer::SecretPolicy::Enforce,
            false,
            None,
        )
        .expect_err("it would add the nested repository");
        assert_eq!(
            fs::read(repo.join(".git/refs/heads/main")).unwrap(),
            head,
            "nothing is committed: {error:?}"
        );
        assert!(git_runs(&repo).unwrap_err().contains("added"));
    }

    /// Leaves a repository at `name` that git knows nothing about on this branch, and a
    /// branch `other` that lists it. Its filter writes `ran` when git goes in.
    fn plant(repo: &Path, name: &str) -> PathBuf {
        let ran = repo.parent().unwrap().join("ran");
        nest(repo, name);
        let nested = repo.join(name);
        fs::write(nested.join(".gitattributes"), "* filter=c\n").unwrap();
        fs::write(nested.join("x"), "1\n").unwrap();
        git_in(&nested, &["add", "."]);
        git_in(&nested, &["commit", "-q", "-m", "x"]);
        let head = String::from_utf8(
            crate::engine::git_cli::git_global(&[
                "-C",
                nested.to_str().unwrap(),
                "rev-parse",
                "HEAD",
            ])
            .unwrap(),
        )
        .unwrap();
        let entry = format!("160000,{},{name}", head.trim());
        git_in(repo, &["update-index", "--add", "--cacheinfo", &entry]);
        git_in(repo, &["remote", "add", "o", "."]);
        git_in(repo, &["checkout", "-q", "-b", "other"]);
        git_in(repo, &["commit", "-q", "-m", "lists it"]);
        git_in(repo, &["checkout", "-q", "main"]);
        git_in(repo, &["update-index", "--force-remove", name]);
        let clean = format!("touch '{}'; cat", ran.display());
        git_in(&nested, &["config", "filter.c.clean", &clean]);
        fs::write(nested.join("x"), "2\n").unwrap();
        ran
    }

    #[test]
    fn a_branch_is_looked_at_before_git_goes_to_it() {
        use crate::engine::git_cli::git_text;
        let ways: [(&str, &[&str], &[&str]); 14] = [
            ("switch", &[], &["switch", "other"]),
            ("detach", &[], &["switch", "--detach", "other"]),
            ("new branch", &[], &["switch", "-c", "mine", "other"]),
            ("checkout", &[], &["checkout", "other"]),
            ("checkout detach", &[], &["checkout", "--detach", "other"]),
            ("checkout new", &[], &["checkout", "-b", "mine", "other"]),
            (
                "by parent",
                &[],
                &["-c", "advice.detachedHead=false", "checkout", "other~0"],
            ),
            (
                "remote",
                &["update-ref", "refs/remotes/o/far", "other"],
                &["switch", "--guess", "far"],
            ),
            (
                "tag hides it",
                &["tag", "other", "main"],
                &["switch", "other"],
            ),
            (
                "earlier branch",
                &[
                    "symbolic-ref",
                    "-m",
                    "checkout: moving from other to main",
                    "HEAD",
                    "refs/heads/main",
                ],
                &["switch", "-"],
            ),
            ("merge", &[], &["merge", "--no-edit", "other"]),
            ("reset", &[], &["reset", "--hard", "other"]),
            ("pick", &[], &["cherry-pick", "main..other"]),
            ("tree", &[], &["read-tree", "--reset", "-u", "other"]),
        ];
        for (what, before, command) in ways {
            let (_tmp, repo, _) = fixture();
            begin(&repo).unwrap();
            let ran = plant(&repo, "loose");
            if !before.is_empty() {
                git_in(&repo, before);
            }
            let _ = fs::remove_file(&ran);
            git_runs(&repo).expect("this branch does not list it");
            let error = git_text(&repo, command).expect_err(what);
            assert!(error.message().contains("loose"), "{what}: {error:?}");
            assert!(!ran.exists(), "{what}: git went in");
            let head = fs::read_to_string(repo.join(".git/HEAD")).unwrap();
            assert_eq!(head.trim(), "ref: refs/heads/main", "{what}");
            // It waits for a person now, and once they decide the same command runs.
            assert!(git_runs(&repo).unwrap_err().contains("loose"), "{what}");
            approve(&repo).unwrap();
            git_text(&repo, command).unwrap_or_else(|e| panic!("{what}: {e:?}"));
        }
        // Without a contained session nothing is looked at, and a branch that lists only
        // what is known is free to go to.
        let (_tmp, repo, _) = fixture();
        git_in(&repo, &["branch", "plain"]);
        begin(&repo).unwrap();
        git_text(&repo, &["switch", "plain"]).unwrap();
        git_text(&repo, &["switch", "-c", "new"]).unwrap();
        git_text(&repo, &["checkout", "--", "f"]).unwrap();
        // Taking the repository away is a way out too.
        plant(&repo, "loose");
        git_text(&repo, &["switch", "other"]).unwrap_err();
        fs::remove_dir_all(repo.join("loose")).unwrap();
        git_text(&repo, &["switch", "other"]).unwrap();
    }

    /// There is one admission, and each way to run git in a repository passes it.
    #[test]
    fn every_way_to_run_git_looks_at_the_branch() {
        use crate::engine::git_cli as cli;
        let (_tmp, repo, _) = fixture();
        begin(&repo).unwrap();
        let ran = plant(&repo, "loose");
        let args = ["switch", "other"];
        let wait = Duration::from_secs(20);
        let objects = repo.join(".git/objects");
        let refused: Vec<(&str, bool)> = vec![
            ("text", cli::git_text(&repo, &args).is_err()),
            ("partial", cli::git_text_partial(&repo, &args).is_err()),
            ("captured", cli::git_captured(&repo, &args).is_err()),
            ("stdin", cli::git_with_stdin(&repo, &args, b"").is_err()),
            (
                "stdin timeout",
                cli::git_captured_with_stdin_timeout(&repo, &args, b"", wait).is_err(),
            ),
            (
                "observed",
                cli::git_observed(&repo, &args, wait, 1000, &mut ()).is_err(),
            ),
            (
                "env",
                cli::git_captured_with_env(&repo, &args, wait, &[]).is_err(),
            ),
            (
                "index",
                cli::git_with_index(&repo, &repo.join(".git/index"), &args, b"").is_err(),
            ),
            (
                "alternates",
                cli::git_captured_with_alternate_objects(&repo, &args, Some(objects.as_os_str()))
                    .is_err(),
            ),
            (
                "quarantined",
                cli::git_captured_quarantined(
                    &repo,
                    &args,
                    &objects,
                    "".as_ref(),
                    None,
                    None,
                    wait,
                )
                .is_err(),
            ),
            (
                "streaming",
                cli::git_spawn_quarantined_streaming(&repo, &args, &objects, "".as_ref(), wait)
                    .is_err(),
            ),
            ("network", cli::git_text_network(&repo, &args).is_err()),
            ("shared", cli::git_text_shared(&repo, &args).is_err()),
            ("detached", cli::git_spawn_detached(&repo, &args).is_err()),
        ];
        assert!(refused.iter().all(|(_, refused)| *refused), "{refused:?}");
        assert!(!ran.exists());
        let source = include_str!("../engine/git_cli.rs");
        assert_eq!(
            source
                .matches("repository_trust::require_git_safe_scope(")
                .count(),
            1,
            "a new way to run git goes through `admit`"
        );
    }

    #[test]
    fn a_program_that_checks_out_by_itself_is_stopped_at_what_is_on_the_disk() {
        let (_tmp, repo, _) = fixture();
        let checkout: &[&str] = &["pr", "checkout", "7"];
        let merge: &[&str] = &["pr", "merge", "7", "--merge", "--delete-branch"];
        nest(&repo, "deep/loose");
        before_program("gh", checkout, Some(&repo)).expect("no contained session yet");
        fs::rename(repo.join("deep"), repo.parent().unwrap().join("deep")).unwrap();
        begin(&repo).unwrap();
        // Known ones and the repository's own worktrees are fine.
        let own = repo.join("trees/one");
        git_in(&repo, &["worktree", "add", "-q", own.to_str().unwrap()]);
        before_program("gh", checkout, Some(&repo)).unwrap();
        fs::rename(repo.parent().unwrap().join("deep"), repo.join("deep")).unwrap();
        for args in [checkout, merge] {
            let error = before_program("gh", args, Some(&repo)).unwrap_err();
            assert!(error.message().contains("deep/loose"), "{error:?}");
        }
        before_program("gh", &["pr", "merge", "7", "--merge"], Some(&repo)).unwrap();
        // The runner asks before it starts the program.
        let error = crate::engine::process::run_command_in(
            "gh",
            checkout,
            Duration::from_secs(5),
            Some(&repo),
        )
        .unwrap_err();
        assert!(error.message().contains("deep/loose"), "{error:?}");
    }

    #[test]
    fn another_repository_at_the_same_path_asks_and_is_checked_from_then_on() {
        let (_tmp, repo, _) = fixture();
        begin(&repo).unwrap();
        fs::remove_dir_all(repo.join(".git")).unwrap();
        fs::remove_dir_all(repo.join("old")).unwrap();
        git_in(&repo, &["init", "-q", "-b", "main"]);
        git_in(&repo, &["add", "."]);
        git_in(&repo, &["commit", "-q", "-m", "again"]);
        trust_grant_only(&repo);
        assert!(begin(&repo).is_err(), "nobody has looked at this one");
        assert!(git_runs(&repo).unwrap_err().contains("took its place"));
        approve(&repo).unwrap();
        begin(&repo).unwrap();
        git_runs(&repo).unwrap();
        nest(&repo, "added");
        git_in(&repo, &["add", "added"]);
        assert!(git_runs(&repo).unwrap_err().contains("added"));
    }

    /// The approval a person gave before, without its answer to a review.
    fn trust_grant_only(repo: &Path) {
        let _ = approve(repo);
        let current = identity(repo.to_str().unwrap()).unwrap();
        let store = persistent_root().unwrap();
        let mark = record_path(&store, &current.common_dir.path, MARK);
        let other = identity(repo.parent().unwrap().join("linked").to_str().unwrap());
        assert!(other.is_err(), "its worktree belonged to the one before");
        let _ = fs::remove_file(record_path(&store, &current.common_dir.path, LIST));
        let mut before = current.common_dir.clone();
        before.created_ns += 1;
        fs::write(&mark, serde_json::to_vec(&before).unwrap()).unwrap();
    }

    /// A folder without a `.git` says nothing. One whose `.git` leads nowhere is a reason,
    /// because whether a session ran there cannot be told.
    #[test]
    fn a_trusted_folder_does_not_reach_below_a_checkout_that_cannot_be_read() {
        let tmp = tempfile::tempdir().unwrap();
        let store = tmp.path().join("store");
        let above = tmp.path().canonicalize().unwrap().join("above");
        fs::create_dir(&above).unwrap();
        nest(&above, "inner");
        let inner = identity(above.join("inner").to_str().unwrap()).unwrap();
        let why = || not_covered_by_folder(&store, &inner);
        assert_eq!(why(), None, "no .git above");

        let dot_git = above.join(".git");
        fs::create_dir(&dot_git).unwrap();
        assert_eq!(why(), None, "readable, and no session ran");
        fs::write(dot_git.join("commondir"), "missing\n").unwrap();
        let reason = why().expect("its shared directory is not there");
        assert!(reason.contains(above.to_str().unwrap()), "{reason}");
        fs::remove_dir_all(&dot_git).unwrap();
        fs::write(&dot_git, "gitdir: missing\n").unwrap();
        assert!(why().is_some(), "its Git directory is not there");
        fs::remove_file(&dot_git).unwrap();
        std::os::unix::fs::symlink("missing", &dot_git).unwrap();
        assert!(why().is_some(), "a link to nothing");
        fs::remove_file(&dot_git).unwrap();
        let name = std::ffi::CString::new(dot_git.to_str().unwrap()).unwrap();
        // SAFETY: the path is a live NUL-terminated string.
        assert_eq!(unsafe { libc::mkfifo(name.as_ptr(), 0o600) }, 0);
        assert!(why().is_some(), "neither a file nor a directory");
    }

    /// Gives a folder its mode back when it goes, also when a test fails before that.
    struct Mode<'a>(&'a Path, fs::Permissions);

    impl Drop for Mode<'_> {
        fn drop(&mut self) {
            let _ = fs::set_permissions(self.0, self.1.clone());
        }
    }

    #[test]
    fn a_trusted_folder_does_not_reach_below_a_folder_that_cannot_be_searched() {
        use std::os::unix::fs::PermissionsExt as _;
        // SAFETY: `geteuid` takes no arguments and cannot fail.
        if unsafe { libc::geteuid() } == 0 {
            eprintln!("skipped: root can search every folder");
            return;
        }
        let tmp = tempfile::tempdir().unwrap();
        let store = tmp.path().join("store");
        let above = tmp.path().canonicalize().unwrap().join("above");
        fs::create_dir(&above).unwrap();
        nest(&above, "inner");
        let inner = identity(above.join("inner").to_str().unwrap()).unwrap();
        assert_eq!(not_covered_by_folder(&store, &inner), None, "no .git above");

        let restore = Mode(&above, fs::metadata(&above).unwrap().permissions());
        fs::set_permissions(&above, fs::Permissions::from_mode(0o000)).unwrap();
        let reason = not_covered_by_folder(&store, &inner).expect("a .git may be there");
        assert!(reason.contains(above.to_str().unwrap()), "{reason}");
        assert!(reason.contains("Permission denied"), "{reason}");
        drop(restore);
        assert_eq!(not_covered_by_folder(&store, &inner), None, "as before");
    }

    #[test]
    fn a_trusted_folder_does_not_reach_what_a_session_left_in_a_checkout() {
        let (_tmp, repo, _) = fixture();
        let store = persistent_root().unwrap();
        let reached = |name: &str| {
            let nested = identity(repo.join(name).to_str().unwrap()).unwrap();
            not_covered_by_folder(&store, &nested).is_none()
        };
        nest(&repo, "loose");
        assert!(reached("old") && reached("loose"), "no session ran");
        begin(&repo).unwrap();
        assert!(reached("old"));
        assert!(!reached("loose"));
        let head = repo.join(".git/HEAD");
        let kept = fs::read(&head).unwrap();
        fs::write(&head, "damaged\n").unwrap();
        assert!(!reached("loose"), "whatever became of the checkout above");
        fs::remove_file(&head).unwrap();
        assert!(!reached("loose"), "without a HEAD");
        assert!(reached("old"), "the list still counts");
        std::os::unix::fs::symlink("refs/heads/none", &head).unwrap();
        assert!(!reached("loose"), "a HEAD that leads to no branch");
        fs::remove_file(&head).unwrap();
        fs::write(&head, kept).unwrap();
        let (objects, away) = (repo.join(".git/objects"), repo.join(".git/away"));
        fs::rename(&objects, &away).unwrap();
        assert!(!reached("loose"), "without objects");
        fs::rename(&away, &objects).unwrap();
        let linked = identity(repo.parent().unwrap().join("linked").to_str().unwrap()).unwrap();
        assert!(not_covered_by_folder(&store, &linked).is_none());
        git_in(&repo.join("old"), &["config", "core.sshCommand", "x"]);
        assert!(!reached("old"), "it is not the one on the list any more");

        // And so says the answer that everything asks for.
        use super::super::{folder, resolve_in, GrantSource};
        let above = repo.parent().unwrap().to_str().unwrap();
        let places = folder::Places::default();
        let preview = folder::inspect_in(&store, above, &places).unwrap();
        let yes = |_: &str, _: &str| true;
        folder::grant_confirmed_in(
            &store,
            above,
            &preview.identity,
            GrantSource::Cli,
            &places,
            &yes,
        )
        .unwrap();
        let scope = |path: &Path| {
            let found = resolve_in(&store, &identity(path.to_str().unwrap()).unwrap()).unwrap();
            (found.scope, found.not_inert)
        };
        git_in(&repo.join("loose"), &["config", "core.sshCommand", "x"]);
        assert_eq!(scope(&repo).0, TrustScope::Folder);
        let (planted, why) = scope(&repo.join("loose"));
        assert_eq!(planted, TrustScope::None);
        assert!(why.unwrap().contains("a contained session ran"));
    }

    /// A linked worktree of `repo` at `at`, on a new branch named like its folder.
    fn worktree(repo: &Path, at: &Path) -> Identity {
        let branch = at.file_name().unwrap().to_str().unwrap();
        let path = at.to_str().unwrap();
        git_in(repo, &["worktree", "add", "-q", "-b", branch, path]);
        identity(path).unwrap()
    }

    #[test]
    fn a_trusted_folder_goes_by_where_the_repository_of_a_worktree_lies_too() {
        use super::super::{folder, resolve_in, GrantSource};
        let (_tmp, repo, _) = fixture();
        let store = persistent_root().unwrap();
        let elsewhere = tempfile::tempdir().unwrap();
        let away = elsewhere.path().canonicalize().unwrap();
        let why = |current: &Identity| not_covered_by_folder(&store, current);

        git_in(&repo, &["clone", "-q", "--bare", ".", "bare"]);
        let of_bare = worktree(&repo.join("bare"), &away.join("of-bare"));
        let bare = identity(repo.join("bare").to_str().unwrap()).unwrap();
        let in_git = repo.join(".git/bare");
        git_in(&repo, &["clone", "-q", "--bare", ".", ".git/bare"]);
        let of_in_git = worktree(&in_git, &away.join("of-in-git"));
        let of_old = worktree(&repo.join("old"), &away.join("of-old"));
        let own = worktree(&repo, &away.join("own"));
        let all = [&of_bare, &bare, &of_in_git, &of_old, &own];
        assert!(all.iter().all(|one| why(one).is_none()), "no session ran");

        begin(&repo).unwrap();
        assert_eq!(why(&own), None, "a worktree of the repository itself");
        assert_eq!(why(&of_old), None, "its repository is on the list");
        for (current, place) in [(&of_bare, "in the checkout"), (&of_in_git, "in .git")] {
            let reason = why(current).expect(place);
            let start = format!("its repository lies in {}, where", repo.display());
            assert!(reason.starts_with(&start), "{reason}");
        }
        let reason = why(&bare).unwrap();
        let start = format!("it lies in {}, where", repo.display());
        assert!(reason.starts_with(&start), "{reason}");
        git_in(&repo.join("old"), &["config", "core.sshCommand", "x"]);
        assert!(why(&of_old).is_some(), "it is not the one on the list now");

        // And so says the answer that everything asks for.
        let above = repo.parent().unwrap().to_str().unwrap();
        let places = folder::Places::default();
        let preview = folder::inspect_in(&store, above, &places).unwrap();
        let yes = |_: &str, _: &str| true;
        folder::grant_confirmed_in(
            &store,
            above,
            &preview.identity,
            GrantSource::Cli,
            &places,
            &yes,
        )
        .unwrap();
        git_in(&repo.join("bare"), &["config", "core.sshCommand", "x"]);
        assert_eq!(resolve_in(&store, &own).unwrap().scope, TrustScope::Folder);
        assert_eq!(
            resolve_in(&store, &of_bare).unwrap().scope,
            TrustScope::None
        );
    }

    /// The files of a bare repository can lie right beside the `.git` of a checkout.
    #[test]
    fn a_trusted_folder_goes_by_a_shared_directory_that_is_a_checkout_too() {
        let tmp = tempfile::tempdir().unwrap();
        let top = tmp.path().canonicalize().unwrap();
        let store = persistent_root().unwrap();
        let why = |current: &Identity| not_covered_by_folder(&store, current);
        // A worktree whose shared Git directory is the top folder of the checkout `name`.
        let beside = |name: &str| {
            let checkout = top.join(name);
            git_in(&checkout, &["clone", "-q", "--bare", ".", "bare"]);
            let at = top.join(format!("of-{name}"));
            worktree(&checkout.join("bare"), &at);
            for entry in fs::read_dir(checkout.join("bare")).unwrap() {
                let entry = entry.unwrap();
                fs::rename(entry.path(), checkout.join(entry.file_name())).unwrap();
            }
            fs::remove_dir(checkout.join("bare")).unwrap();
            let git_dir = checkout.join("worktrees").join(at.file_name().unwrap());
            fs::write(at.join(".git"), format!("gitdir: {}\n", git_dir.display())).unwrap();
            let current = identity(at.to_str().unwrap()).unwrap();
            assert_eq!(current.common_dir.path, checkout);
            current
        };
        nest(&top, "quiet");
        nest(&top, "repo");
        assert_eq!(why(&beside("quiet")), None, "no session ran there");
        let repo = top.join("repo");
        trust_repo(&repo);
        begin(&repo).unwrap();
        let reason = why(&beside("repo")).expect("it was made after the list was");
        let start = format!("its repository lies in {}, where", repo.display());
        assert!(reason.starts_with(&start), "{reason}");

        // Ordinary layouts have no `.git` in their Git directory and stay covered: a worktree
        // of the checkout, and worktrees beside a bare repository after a session in one.
        assert_eq!(why(&worktree(&top.join("quiet"), &top.join("own"))), None);
        git_in(&top, &["clone", "-q", "--bare", "quiet", "hub"]);
        let one = worktree(&top.join("hub"), &top.join("one"));
        let two = worktree(&top.join("hub"), &top.join("two"));
        trust_repo(&one.checkout.path);
        begin(&one.checkout.path).unwrap();
        let hub = identity(top.join("hub").to_str().unwrap()).unwrap();
        for (current, which) in [(&one, "one"), (&two, "two"), (&hub, "the repository")] {
            assert_eq!(why(current), None, "{which}");
        }
    }

    /// Git keeps a submodule's directory in `.git/modules`, and that of one in a linked
    /// worktree in `.git/worktrees/<name>/modules`.
    #[test]
    fn a_trusted_folder_reaches_submodules_and_their_worktrees_after_a_session() {
        let tmp = tempfile::tempdir().unwrap();
        let elsewhere = tempfile::tempdir().unwrap();
        let top = tmp.path().canonicalize().unwrap();
        let away = elsewhere.path().canonicalize().unwrap();
        nest(&top, "source");
        nest(&top, "repo");
        let (source, repo) = (top.join("source"), top.join("repo"));
        let local = ["-c", "protocol.file.allow=always", "submodule"];
        let from = source.to_str().unwrap();
        git_in(&repo, &[&local[..], &["add", "-q", from, "sub"]].concat());
        git_in(&repo, &["commit", "-q", "-m", "sub"]);
        let linked = worktree(&repo, &away.join("linked")).checkout.path;
        git_in(&linked, &[&local[..], &["update", "-q", "--init"]].concat());
        trust_repo(&repo);

        let store = persistent_root().unwrap();
        let sub = identity(repo.join("sub").to_str().unwrap()).unwrap();
        let of_sub = worktree(&repo.join("sub"), &away.join("of-sub"));
        let linked_sub = identity(linked.join("sub").to_str().unwrap()).unwrap();
        let of_linked_sub = worktree(&linked.join("sub"), &away.join("of-linked-sub"));
        let git = repo.join(".git");
        assert_eq!(of_sub.common_dir.path, git.join("modules/sub"));
        let inside = linked_sub.common_dir.path.starts_with(&git);
        assert!(inside && !linked_sub.common_dir.path.starts_with(git.join("modules")));
        begin(&repo).unwrap();
        for (current, which) in [
            (&sub, "a submodule"),
            (&of_sub, "its worktree"),
            (&linked_sub, "a submodule in a linked worktree"),
            (&of_linked_sub, "the worktree of that one"),
        ] {
            assert_eq!(not_covered_by_folder(&store, current), None, "{which}");
        }
        // A worktree with settings of its own is not what the list says of its repository.
        let sub_of_linked = linked.join("sub");
        git_in(
            &sub_of_linked,
            &["config", "extensions.worktreeConfig", "true"],
        );
        assert_eq!(not_covered_by_folder(&store, &of_linked_sub), None);
        let own = of_linked_sub.git_dir.path.join("config.worktree");
        fs::write(&own, "[core]\n\tsshCommand = x\n").unwrap();
        let reason = not_covered_by_folder(&store, &of_linked_sub).expect("settings of its own");
        assert!(reason.contains("new or changed since"), "{reason}");
        assert_eq!(not_covered_by_folder(&store, &linked_sub), None);
        // The submodule's checkout may be gone, as on a branch without it.
        fs::remove_dir_all(repo.join("sub")).unwrap();
        assert_eq!(not_covered_by_folder(&store, &of_sub), None);
    }

    #[test]
    fn what_matters_in_a_nested_repository_asks_and_what_does_not_is_left_alone() {
        type Change = (&'static str, bool, fn(&Path));
        let changes: [Change; 9] = [
            ("a push that sets its branch", false, |old| {
                git_in(old, &["config", "branch.main.remote", "origin"]);
                git_in(old, &["config", "branch.main.merge", "refs/heads/main"]);
            }),
            ("a name", false, |old| {
                git_in(old, &["config", "user.name", "Some One"])
            }),
            ("a commit", false, |old| {
                git_in(old, &["commit", "-q", "--allow-empty", "-m", "y"])
            }),
            ("a sample hook", false, |old| {
                fs::create_dir_all(old.join(".git/hooks")).unwrap();
                fs::write(old.join(".git/hooks/new.sample"), "x").unwrap();
            }),
            ("a program", true, |old| {
                git_in(old, &["config", "filter.c.clean", "x"])
            }),
            ("an address", true, |old| {
                git_in(
                    old,
                    &["config", "remote.origin.url", "https://example.invalid/x"],
                )
            }),
            ("a file it includes", true, |old| {
                fs::write(old.join("team.cfg"), "[alias]\n\tx = y\n").unwrap()
            }),
            ("a file that one includes", true, |old| {
                fs::write(old.join("more.cfg"), "[core]\n\tpager = x\n").unwrap()
            }),
            ("a hook", true, |old| {
                fs::create_dir_all(old.join(".git/hooks")).unwrap();
                fs::write(old.join(".git/hooks/post-index-change"), "x").unwrap();
            }),
        ];
        for (what, asks, change) in changes {
            let (_tmp, repo, _) = fixture();
            let old = repo.join("old");
            git_in(&old, &["config", "include.path", "../team.cfg"]);
            fs::write(
                old.join("team.cfg"),
                "[includeIf \"gitdir:/nowhere\"]\n\tpath = more.cfg\n",
            )
            .unwrap();
            begin(&repo).unwrap();
            git_runs(&repo).unwrap();
            change(&old);
            assert_eq!(git_runs(&repo).is_err(), asks, "{what}");
        }
    }

    /// The app asks for the state again while a prompt is open.
    #[test]
    fn looking_again_while_a_prompt_is_open_approves_nothing_new() {
        let (_tmp, repo, _) = fixture();
        begin(&repo).unwrap();
        nest(&repo, "shown");
        git_in(&repo, &["add", "shown"]);
        let path = repo.to_str().unwrap();
        let first = inspect(path).unwrap();
        let answer = super::super::grant_confirmed(path, &first.identity, &|_, text| {
            assert!(text.contains("shown") && !text.contains("later"));
            nest(&repo, "later");
            git_in(&repo, &["add", "later"]);
            inspect(path).unwrap();
            true
        });
        assert!(answer.unwrap_err().message().contains("changed while"));
        assert!(git_runs(&repo).is_err());
        // And a prompt is not opened for something other than what the app showed.
        let error = super::super::grant_confirmed(path, &first.identity, &|_, _| {
            panic!("asked about something else")
        });
        assert!(error.is_err());
    }

    #[test]
    fn a_prompt_says_how_many_there_are_and_where_all_of_them_are() {
        let (_tmp, repo, _) = fixture();
        begin(&repo).unwrap();
        for n in 10..35 {
            nest(&repo, &format!("nested-repository-{n}"));
        }
        git_in(&repo, &["add", "."]);
        let path = repo.to_str().unwrap();
        let preview = inspect(path).unwrap();
        let reason = preview.not_inert.clone().unwrap();
        assert!(reason.starts_with("25 new"), "{reason}");
        assert!(
            reason.ends_with(" more") && reason.chars().count() <= 120,
            "{reason}"
        );
        super::super::grant_confirmed(path, &preview.identity, &|_, text| {
            assert!(text.contains("and 15 more"), "{text}");
            let list = text.split("All 25 are listed in ").nth(1).unwrap();
            let all = fs::read_to_string(list.trim_end_matches('.')).unwrap();
            assert_eq!(all.lines().count(), 25);
            true
        })
        .unwrap();
        git_runs(&repo).unwrap();
    }

    fn out(repo: &Path, args: &[&str]) -> String {
        let id = ["-c", "user.name=t", "-c", "user.email=t@t.invalid"];
        let text = crate::engine::git_cli::git_text(repo, &[&id, args].concat()).unwrap();
        text.trim().to_string()
    }

    /// The other ways into a repository that only another commit lists: ending an operation
    /// whose files a session wrote, changes that git saved, and settings.
    #[test]
    fn a_command_that_can_lead_anywhere_is_held_to_what_is_on_the_disk() {
        use crate::engine::git_cli::git_text;
        type Before = fn(&Path);
        let none: Before = |_| {};
        let ways: [(&str, Before, &[&str]); 19] = [
            (
                "bisect",
                |repo| {
                    let git = repo.join(".git");
                    fs::write(git.join("BISECT_LOG"), "x\n").unwrap();
                    fs::write(git.join("BISECT_START"), "other\n").unwrap();
                    fs::write(git.join("BISECT_NAMES"), "\n").unwrap();
                    fs::write(git.join("BISECT_TERMS"), "bad\ngood\n").unwrap();
                },
                &["bisect", "reset"],
            ),
            ("rebase abort", none, &["rebase", "--abort"]),
            ("rebase continue", none, &["rebase", "--continue"]),
            ("rebase skip", none, &["-c", "a.b=c", "rebase", "--skip"]),
            ("rebase quit", none, &["rebase", "--quit"]),
            ("merge continue", none, &["merge", "--continue"]),
            (
                "pick continue",
                none,
                &["cherry-pick", "--continue", "--no-edit"],
            ),
            ("revert skip", none, &["revert", "--skip"]),
            ("mailbox", none, &["am", "--abort"]),
            (
                "pull",
                |repo| {
                    git_in(repo, &["config", "merge.autostash", "true"]);
                    git_in(repo, &["config", "branch.main.remote", "."]);
                    git_in(repo, &["config", "branch.main.merge", "refs/heads/other"]);
                    fs::write(repo.join("f"), "changed\n").unwrap();
                },
                &["pull", "--no-rebase", "--no-edit"],
            ),
            (
                "saved by a merge",
                |repo| {
                    let saved = saved_changes(repo, "other");
                    fs::write(repo.join(".git/MERGE_AUTOSTASH"), saved + "\n").unwrap();
                },
                &[
                    "-c",
                    "user.name=t",
                    "-c",
                    "user.email=t@t.invalid",
                    "commit",
                    "--allow-empty",
                    "-m",
                    "x",
                ],
            ),
            (
                "diff",
                |repo| git_in(repo, &["config", "diff.submodule", "diff"]),
                &["diff", "main", "other"],
            ),
            (
                "log",
                |repo| git_in(repo, &["config", "diff.submodule", "diff"]),
                &["log", "-p", "other"],
            ),
            ("show", none, &["show", "--submodule=diff", "other"]),
            (
                "push",
                |repo| git_in(repo, &["config", "push.recurseSubmodules", "on-demand"]),
                &["push", "o", "other:new"],
            ),
            (
                "push by the general one",
                |repo| git_in(repo, &["config", "submodule.recurse", "yes"]),
                &["push", "o", "other:new"],
            ),
            (
                "fetch",
                |repo| git_in(repo, &["config", "submodule.loose.url", "x"]),
                &["fetch", "o"],
            ),
            ("all remotes", none, &["remote", "update"]),
            ("nobody looked at it", none, &["quiltimport"]),
        ];
        for (what, before, command) in ways {
            let (_tmp, repo, _) = fixture();
            begin(&repo).unwrap();
            let ran = plant(&repo, "loose");
            before(&repo);
            let _ = fs::remove_file(&ran);
            let error = git_text(&repo, command).expect_err(what);
            for part in [
                "loose",
                "Trusting the repository again does not change this",
            ] {
                assert!(error.message().contains(part), "{what}: {part}: {error:?}");
            }
            assert!(!ran.exists(), "{what}: git went in");
            // Nothing else is held up, and taking the repository away is the way out.
            git_runs(&repo).unwrap_or_else(|e| panic!("{what}: {e}"));
            fs::remove_dir_all(repo.join("loose")).unwrap();
            if let Err(error) = git_text(&repo, command) {
                assert!(
                    !error.message().contains("contained session"),
                    "{what}: {error:?}"
                );
            }
        }
    }

    /// A conflict must never leave a person in the middle of an operation: giving it up goes
    /// back to where it began, which lists nothing new.
    #[test]
    fn an_operation_that_stopped_can_be_given_up_beside_an_unknown_repository() {
        use crate::engine::git_cli::git_text;
        let id = ["-c", "user.name=t", "-c", "user.email=t@t.invalid"];
        let ways: [(&str, &[&str], &[&str]); 7] = [
            ("rebase", &["rebase", "theirs"], &["rebase", "--abort"]),
            (
                "rebase by patches",
                &["rebase", "--apply", "theirs"],
                &["rebase", "--abort"],
            ),
            (
                "saved changes",
                &["rebase", "--autostash", "theirs"],
                &["rebase", "--abort"],
            ),
            ("merge", &["merge", "theirs"], &["merge", "--abort"]),
            (
                "merge saving",
                &["merge", "--autostash", "theirs"],
                &["merge", "--abort"],
            ),
            (
                "pick",
                &["cherry-pick", "theirs"],
                &["cherry-pick", "--abort"],
            ),
            (
                "picks",
                &["cherry-pick", "theirs", "theirs~1"],
                &["cherry-pick", "--abort"],
            ),
        ];
        for (what, start, abort) in ways {
            let (_tmp, repo, _) = fixture();
            fs::write(repo.join("g"), "1\n").unwrap();
            git_in(&repo, &["add", "g"]);
            git_in(&repo, &["commit", "-q", "-m", "g"]);
            git_in(&repo, &["checkout", "-q", "-b", "theirs"]);
            for text in ["2\n", "3\n"] {
                fs::write(repo.join("f"), text).unwrap();
                git_in(&repo, &["commit", "-q", "-m", "theirs", "f"]);
            }
            git_in(&repo, &["checkout", "-q", "main"]);
            fs::write(repo.join("f"), "4\n").unwrap();
            git_in(&repo, &["commit", "-q", "-m", "ours", "f"]);
            begin(&repo).unwrap();
            let ran = plant(&repo, "loose");
            let _ = fs::remove_file(&ran);
            let saves = start.contains(&"--autostash");
            if saves {
                fs::write(repo.join("g"), "mine\n").unwrap();
            }
            let before = out(&repo, &["rev-parse", "HEAD"]);
            let error = git_text(&repo, &[&id, start].concat()).expect_err(what);
            assert!(!error.message().contains("loose"), "{what}: {error:?}");
            let f = fs::read_to_string(repo.join("f")).unwrap();
            assert!(f.contains("<<<<"), "{what}");

            git_text(&repo, &[&id, abort].concat()).unwrap_or_else(|e| panic!("{what}: {e:?}"));

            assert_eq!(out(&repo, &["rev-parse", "HEAD"]), before, "{what}");
            assert_eq!(fs::read_to_string(repo.join("f")).unwrap(), "4\n", "{what}");
            let kept = if saves { "mine\n" } else { "1\n" };
            assert_eq!(fs::read_to_string(repo.join("g")).unwrap(), kept, "{what}");
            assert!(!ran.exists(), "{what}: git went in");
        }
    }

    /// Where giving up leads is in files that a session can write, so it is held to the same
    /// rule as going there by name.
    #[test]
    fn giving_up_does_not_lead_to_what_nobody_has_seen() {
        use crate::engine::git_cli::git_text;
        let ways: [(&str, &str, bool, &[&str]); 8] = [
            (
                "rebase",
                "rebase-merge/orig-head",
                false,
                &["rebase", "--abort"],
            ),
            (
                "patches",
                "rebase-apply/orig-head",
                false,
                &["rebase", "--abort"],
            ),
            (
                "picks",
                "sequencer/head",
                false,
                &["cherry-pick", "--abort"],
            ),
            ("reverts", "sequencer/head", false, &["revert", "--abort"]),
            ("mailbox", "ORIG_HEAD", false, &["am", "--abort"]),
            (
                "saved by a merge",
                "MERGE_AUTOSTASH",
                true,
                &["merge", "--abort"],
            ),
            (
                "saved by a rebase",
                "rebase-merge/autostash",
                true,
                &["rebase", "--abort"],
            ),
            (
                "saved by a pick",
                "MERGE_AUTOSTASH",
                true,
                &["cherry-pick", "--abort"],
            ),
        ];
        for (what, file, saved, command) in ways {
            for content in ["the commit", "ref: refs/heads/other", ""] {
                let (_tmp, repo, _) = fixture();
                begin(&repo).unwrap();
                let ran = plant(&repo, "loose");
                let target = match (content, saved) {
                    ("the commit", true) => saved_changes(&repo, "other"),
                    ("the commit", false) => out(&repo, &["rev-parse", "other"]),
                    _ => content.to_string(),
                };
                let git = repo.join(".git");
                let head = out(&repo, &["rev-parse", "HEAD"]);
                if file == "rebase-merge/autostash" {
                    fs::create_dir_all(git.join("rebase-merge")).unwrap();
                    fs::write(git.join("rebase-merge/orig-head"), &head).unwrap();
                }
                fs::create_dir_all(git.join(file).parent().unwrap()).unwrap();
                fs::write(git.join(file), target + "\n").unwrap();
                let _ = fs::remove_file(&ran);
                let error = git_text(&repo, command).expect_err(what);
                assert!(
                    error.message().contains("loose"),
                    "{what}, {content:?}: {error:?}"
                );
                assert!(!ran.exists(), "{what}: git went in");
                // Git is refused here until a person has looked, so this reads the file.
                let now = fs::read_to_string(git.join("refs/heads/main")).unwrap();
                assert_eq!(now.trim(), head, "{what}");
            }
        }
    }

    /// Git has more than one place for where an operation began and for what it saved, so
    /// looking at one of them is not enough.
    #[test]
    fn giving_up_is_refused_when_git_could_read_another_place() {
        use crate::engine::git_cli::git_text;
        type Before = fn(&Path, &str, &str);
        let ways: [(&str, Before, &[&str]); 7] = [
            (
                "two rebases",
                |git, head, other| {
                    for (file, commit) in [
                        ("rebase-merge/orig-head", head),
                        ("rebase-apply/orig-head", head),
                        ("rebase-apply/head", other),
                    ] {
                        fs::create_dir_all(git.join(file).parent().unwrap()).unwrap();
                        fs::write(git.join(file), commit).unwrap();
                    }
                },
                &["rebase", "--abort"],
            ),
            (
                "the older name",
                |git, _, other| {
                    fs::create_dir_all(git.join("rebase-apply")).unwrap();
                    fs::write(git.join("rebase-apply/head"), other).unwrap();
                },
                &["rebase", "--abort"],
            ),
            (
                "both names",
                |git, head, other| {
                    fs::create_dir_all(git.join("rebase-merge")).unwrap();
                    fs::write(git.join("rebase-merge/orig-head"), head).unwrap();
                    fs::write(git.join("rebase-merge/head"), other).unwrap();
                },
                &["rebase", "--abort"],
            ),
            (
                "more after the name",
                |git, head, other| more_after_the_name(git, "rebase-merge", head, other),
                &["rebase", "--abort"],
            ),
            (
                "more after the name, patches",
                |git, head, other| more_after_the_name(git, "rebase-apply", head, other),
                &["rebase", "--abort"],
            ),
            ("a packed ref", pack_saved, &["merge", "--abort"]),
            (
                "a packed ref, pick",
                pack_saved,
                &["cherry-pick", "--abort"],
            ),
        ];
        fn more_after_the_name(git: &Path, state: &str, head: &str, _: &str) {
            let repo = git.parent().unwrap();
            let (plain, far) = (saved_changes(repo, "main"), saved_changes(repo, "other"));
            let space = "\u{a0}".repeat(44);
            fs::create_dir_all(git.join(state)).unwrap();
            fs::write(git.join(state).join("orig-head"), head).unwrap();
            let text = format!("{plain}{space}-1-g{far}\n");
            fs::write(git.join(state).join("autostash"), text).unwrap();
        }
        fn pack_saved(git: &Path, _: &str, _: &str) {
            let saved = saved_changes(git.parent().unwrap(), "other");
            let packed = git.join("packed-refs");
            let mut refs = fs::read_to_string(&packed).unwrap_or_default();
            refs.push_str(&format!("{saved} MERGE_AUTOSTASH\n"));
            fs::write(packed, refs).unwrap();
        }
        for (what, before, command) in ways {
            let (_tmp, repo, _) = fixture();
            begin(&repo).unwrap();
            let ran = plant(&repo, "loose");
            let head = out(&repo, &["rev-parse", "HEAD"]);
            let other = out(&repo, &["rev-parse", "other"]);
            before(&repo.join(".git"), &head, &other);
            let _ = fs::remove_file(&ran);
            let error = git_text(&repo, command).expect_err(what);
            assert!(error.message().contains("loose"), "{what}: {error:?}");
            assert!(!ran.exists(), "{what}: git went in");
            let now = fs::read_to_string(repo.join(".git/refs/heads/main")).unwrap();
            assert_eq!(now.trim(), head, "{what}");
        }
    }

    /// When Git moves submodules too, their other commits decide what it enters, and the
    /// repository's own trees say nothing about those.
    #[test]
    fn moving_submodules_too_is_held_to_what_is_on_the_disk() {
        use crate::engine::git_cli::git_text;
        let recurse: &[(&[&str], &[&str])] = &[
            (
                &["config", "submodule.recurse", "true"],
                &["switch", "side"],
            ),
            (
                &["config", "submodule.recurse", "true"],
                &["reset", "--hard", "side"],
            ),
            (
                &["config", "x.y", "z"],
                &["switch", "--recurse-submodules", "side"],
            ),
        ];
        for (setting, command) in recurse {
            let (_tmp, repo, linked) = fixture();
            fs::remove_dir_all(&linked).unwrap();
            git_in(&repo, &["worktree", "prune"]);
            begin(&repo).unwrap();
            nest(&repo.join("old"), "deep");
            // Without that, only what the two branches list counts.
            for branch in ["side", "main"] {
                git_text(&repo, &["switch", branch]).unwrap();
            }
            git_in(&repo, setting);
            // Nor does the setting, while no submodule is in use.
            git_text(&repo, command).unwrap();
            git_text(&repo, &["switch", "main"]).unwrap();
            git_in(&repo, &["config", "submodule.old.url", "x"]);
            let error = git_text(&repo, command).expect_err("the submodule could enter it");
            assert!(error.message().contains("deep"), "{command:?}: {error:?}");
        }
    }

    /// Giving a merge up goes back to a commit as well, so the same holds for it.
    #[test]
    fn giving_a_merge_up_is_held_back_when_submodules_move_too() {
        use crate::engine::git_cli::git_text;
        for in_use in [false, true] {
            let (_tmp, repo, _) = fixture();
            for (branch, text) in [("theirs", "2\n"), ("main", "3\n")] {
                if branch != "main" {
                    git_in(&repo, &["switch", "-q", "-c", branch]);
                } else {
                    git_in(&repo, &["switch", "-q", branch]);
                }
                fs::write(repo.join("f"), text).unwrap();
                git_in(&repo, &["commit", "-q", "-am", branch]);
            }
            begin(&repo).unwrap();
            git_text(&repo, &["merge", "theirs"]).expect_err("both changed the file");
            git_in(&repo, &["config", "submodule.recurse", "true"]);
            if in_use {
                git_in(&repo, &["config", "submodule.old.url", "x"]);
            }
            nest(&repo.join("old"), "deep");
            let gave_up = git_text(&repo, &["merge", "--abort"]);
            assert_eq!(gave_up.is_err(), in_use, "{gave_up:?}");
            if let Err(error) = gave_up {
                assert!(error.message().contains("deep"), "{error:?}");
            }
        }
    }

    /// A commit in the form of a stash whose index lists what `branch` does.
    fn saved_changes(repo: &Path, branch: &str) -> String {
        let head = out(repo, &["rev-parse", "HEAD"]);
        let listing = format!("{branch}^{{tree}}");
        let index = out(repo, &["commit-tree", "-p", &head, "-m", "i", &listing]);
        out(
            repo,
            &[
                "commit-tree",
                "-p",
                &head,
                "-p",
                &index,
                "-m",
                "w",
                "HEAD^{tree}",
            ],
        )
    }

    #[test]
    fn the_index_that_a_stash_holds_is_looked_at_too() {
        let (_tmp, repo, _) = fixture();
        begin(&repo).unwrap();
        let ran = plant(&repo, "loose");
        let stash = saved_changes(&repo, "other");
        let _ = fs::remove_file(&ran);
        let error = crate::engine::git_cli::git_text(&repo, &["stash", "apply", "--index", &stash])
            .unwrap_err();
        assert!(
            error.message().contains("loose") && !ran.exists(),
            "{error:?}"
        );
    }

    /// What people do all day, next to a repository that nobody listed, and with settings
    /// that say to stay out.
    #[test]
    fn ordinary_work_after_a_session_notices_nothing() {
        let (tmp, repo, _) = fixture();
        begin(&repo).unwrap();
        plant(&repo, "loose");
        git_in(&repo, &["config", "diff.submodule", "log"]);
        git_in(&repo, &["config", "push.recurseSubmodules", "no"]);
        git_in(&repo, &["config", "submodule.recurse", "true"]);
        let tree = tmp.path().join("another");
        let tree = tree.to_str().unwrap();
        let day: [&[&str]; 20] = [
            &["status", "--porcelain"],
            &["add", "f"],
            &["diff", "--cached"],
            &[
                "-c",
                "user.name=t",
                "-c",
                "user.email=t@t.invalid",
                "commit",
                "-q",
                "--allow-empty",
                "-m",
                "x",
            ],
            &["log", "-1"],
            &["show", "HEAD"],
            &["diff", "main", "other"],
            &["branch", "mine"],
            &["switch", "mine"],
            &["switch", "main"],
            &["fetch", "o"],
            &["push", "o", "mine:pushed"],
            &["worktree", "add", "-q", tree, "mine"],
            &["worktree", "remove", tree],
            &["merge", "--no-edit", "mine"],
            &["rebase", "mine"],
            &["stash", "list"],
            &["reset", "--hard"],
            &["restore", "--", "f"],
            &["tag", "t"],
        ];
        for command in day {
            crate::engine::git_cli::git_text(&repo, command)
                .unwrap_or_else(|e| panic!("{command:?}: {e:?}"));
        }
        let program = |args: &[&str]| before_program("gh", args, Some(&repo));
        assert!(before_program("git", &["rev-parse", "HEAD"], Some(&repo)).is_ok());
        assert!(before_program("git", &["switch", "other"], Some(&repo)).is_err());
        approve(&repo).unwrap();
        nest(&repo, "loose-too");
        let error = program(&["pr", "merge", "7", "--delete-branch"]).unwrap_err();
        assert!(
            error.message().contains("without deleting the branch"),
            "{error:?}"
        );
    }

    /// Mavi has a runner of its own.
    #[test]
    fn a_diff_for_mavi_passes_the_same_admission() {
        let (_tmp, repo, _) = fixture();
        begin(&repo).unwrap();
        let ran = plant(&repo, "loose");
        fs::write(repo.join("f"), "changed\n").unwrap();
        let _ = fs::remove_file(&ran);
        assert!(crate::mavi::worktree::file_diff(&repo, "f")
            .unwrap()
            .0
            .contains("+changed"));
        git_in(&repo, &["config", "diff.submodule", "diff"]);
        let error = crate::mavi::worktree::file_diff(&repo, "f").unwrap_err();
        assert!(error.contains("loose"), "{error}");
        git_in(
            &repo,
            &[
                "update-index",
                "--add",
                "--cacheinfo",
                &format!("160000,{},loose", out(&repo, &["rev-parse", "HEAD"])),
            ],
        );
        assert!(crate::mavi::worktree::file_diff(&repo, "f")
            .unwrap_err()
            .contains("loose"));
        assert!(!ran.exists());
    }
}
