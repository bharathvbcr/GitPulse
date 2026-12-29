// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Which programs and `PATH` folders are outside the repositories a question is
//! about. The one owner of that rule: Git, Manvi, DevMap, the trusted Python and
//! every other program Waylode looks up by name ask here.
//!
//! The rule is the one of DevCouncil's `proc.SearchOutside`, and the case table in
//! `outside_tests.rs` is the same as there, so that a difference shows.
//!
//! - Inside are the top of the repository a root is in, the Git directory it shares
//!   with its other checkouts, every checkout that directory has on record, and every
//!   folder with a `.git` above it that says it belongs to the same repository.
//! - Every step of a path has to be outside: each folder it goes through, each folder
//!   that holds a link, and where it ends.
//! - What the files do not tell counts against a folder. A checkout nobody can place is
//!   inside; where that is a root's own, every checkout is.
//! - A checkout of another repository is an installation like any other.
//!
//! One thing is Waylode's own: a folder in no repository stands for itself, unless it is
//! the root of the disk or holds the home folder.
//!
//! All of it is read from files. Git is never started to find out, because Git is one of
//! the programs being looked for. This file needs the standard library, and on Windows
//! the number and the plain spelling of a folder, which it does not offer.

use std::collections::{BTreeSet, HashMap, HashSet, VecDeque};
use std::ffi::{OsStr, OsString};
use std::io;
use std::path::{Component, Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant, SystemTime};

/// How many links one path may go through, as in DevCouncil's rule.
const MAX_LINK_HOPS: usize = 40;

/// The largest of the small files in which Git names a folder.
const MAX_POINTER_BYTES: u64 = 64 << 10;

/// How long what was read about a repository is used again, the same as DevCouncil's
/// `foundGitsAge`. Only that is remembered: every path is walked anew each time, so a
/// path that changed is never let through because it once was.
const BOUNDARY_AGE: Duration = Duration::from_secs(10);

/// How many sets of roots are remembered before all are forgotten.
const MAX_BOUNDARIES: usize = 64;

/// Every file access of the rule, in one place so that a test can count them.
pub(super) mod disk {
    use std::fs::Metadata;
    use std::io;
    use std::path::{Path, PathBuf};

    #[cfg(test)]
    thread_local! {
        /// Written down only while a test counts.
        static ACCESSES: std::cell::RefCell<Option<Vec<PathBuf>>> =
            const { std::cell::RefCell::new(None) };
    }

    /// The accesses to `below` and what is in it that `body` made on this thread. Of the
    /// folders above it a test cannot say how often: every program that uses the temporary
    /// folder changes one of them, and a folder that changed is judged again.
    #[cfg(test)]
    pub(in crate::engine::process) fn counted<T>(
        below: &Path,
        body: impl FnOnce() -> T,
    ) -> (usize, T) {
        ACCESSES.set(Some(Vec::new()));
        let answer = body();
        let made = ACCESSES.take().unwrap_or_default();
        let counted = made.iter().filter(|path| path.starts_with(below));
        (counted.count(), answer)
    }

    #[cfg_attr(not(test), allow(unused_variables))]
    pub(super) fn count(path: &Path) {
        #[cfg(test)]
        ACCESSES.with_borrow_mut(|made| {
            if let Some(made) = made {
                made.push(path.to_path_buf());
            }
        });
    }

    pub(super) fn metadata(path: &Path) -> io::Result<Metadata> {
        count(path);
        std::fs::metadata(path)
    }

    pub(super) fn symlink_metadata(path: &Path) -> io::Result<Metadata> {
        count(path);
        std::fs::symlink_metadata(path)
    }

    pub(super) fn read_link(path: &Path) -> io::Result<PathBuf> {
        count(path);
        std::fs::read_link(path)
    }

    pub(super) fn canonicalize(path: &Path) -> io::Result<PathBuf> {
        count(path);
        std::fs::canonicalize(path)
    }

    pub(super) fn read(path: &Path) -> io::Result<Vec<u8>> {
        count(path);
        std::fs::read(path)
    }

    pub(super) fn read_dir(path: &Path) -> io::Result<std::fs::ReadDir> {
        count(path);
        std::fs::read_dir(path)
    }

    /// Opens what is at `path`, a link itself and not where it leads, only to ask about it.
    #[cfg(windows)]
    fn open(path: &Path) -> io::Result<std::fs::File> {
        use std::os::windows::fs::OpenOptionsExt;
        count(path);
        std::fs::OpenOptions::new()
            .access_mode(0x80) // FILE_READ_ATTRIBUTES
            .share_mode(1 | 2 | 4) // nobody is kept from renaming or removing it
            .custom_flags(0x0200_0000 | 0x0020_0000) // BACKUP_SEMANTICS | OPEN_REPARSE_POINT
            .open(path)
    }

    #[cfg(windows)]
    fn number_of(file: &std::fs::File) -> Option<super::Number> {
        let (volume, id) = crate::fs_entry::windows_file_identity(file).ok()?;
        (id != [0; 16] && id != [0xff; 16]).then_some((volume, id))
    }

    /// The number the file system gives what is at `path`, a link itself and not where it
    /// leads. `None` where it cannot be asked or the file system has none to give.
    #[cfg(windows)]
    pub(super) fn number(path: &Path) -> Option<super::Number> {
        number_of(&open(path).ok()?)
    }

    /// [`symlink_metadata`] and [`number`] of the same thing, from opening it once. The
    /// standard library opens it the same way; for what cannot be opened it has another.
    #[cfg(windows)]
    pub(super) fn numbered(path: &Path) -> io::Result<(Metadata, Option<super::Number>)> {
        match open(path) {
            Ok(file) => Ok((file.metadata()?, number_of(&file))),
            Err(error) if super::missing(&error) => Err(error),
            Err(_) => Ok((symlink_metadata(path)?, None)),
        }
    }
}

/// What the file system calls a file on Windows: its volume and its number there.
#[cfg(windows)]
type Number = (u64, [u8; 16]);

/// What makes two paths the same folder: device and inode, or on Windows the number the
/// file system gives it, which it keeps when it is renamed. A file system there can have no
/// number to give, so the one name the system has for the folder counts as well.
#[cfg(unix)]
#[derive(Clone, Debug, PartialEq, Eq)]
struct FileId(u64, u64);
#[cfg(windows)]
#[derive(Clone, Debug)]
struct FileId {
    name: PathBuf,
    number: Option<Number>,
}

/// Either is enough: a doubt counts against a folder.
#[cfg(windows)]
impl PartialEq for FileId {
    fn eq(&self, other: &Self) -> bool {
        self.name == other.name || (self.number.is_some() && self.number == other.number)
    }
}

#[cfg(unix)]
fn id_of(meta: &std::fs::Metadata) -> FileId {
    use std::os::unix::fs::MetadataExt;
    FileId(meta.dev(), meta.ino())
}

#[cfg(unix)]
fn file_id(path: &Path) -> io::Result<FileId> {
    disk::metadata(path).map(|meta| id_of(&meta))
}

#[cfg(windows)]
fn file_id(path: &Path) -> io::Result<FileId> {
    let name = disk::canonicalize(path)?;
    let number = disk::number(&name);
    Ok(FileId { name, number })
}

fn missing(error: &io::Error) -> bool {
    error.kind() == io::ErrorKind::NotFound
}

/// Whether something is at `path`, a link that leads nowhere included. An error is not
/// an answer of "no".
fn exists(path: &Path) -> io::Result<bool> {
    match disk::symlink_metadata(path) {
        Ok(_) => Ok(true),
        Err(error) if missing(&error) => Ok(false),
        Err(error) => Err(error),
    }
}

fn is_dir(path: &Path) -> io::Result<bool> {
    match disk::metadata(path) {
        Ok(meta) => Ok(meta.is_dir()),
        Err(error) if missing(&error) => Ok(false),
        Err(error) => Err(error),
    }
}

/// The text of one of the small files in which Git names a folder.
fn read_pointer(path: &Path) -> io::Result<Vec<u8>> {
    let meta = disk::metadata(path)?;
    if !meta.is_file() || meta.len() > MAX_POINTER_BYTES {
        return Err(io::Error::from(io::ErrorKind::InvalidData));
    }
    let mut bytes = disk::read(path)?;
    while bytes.last().is_some_and(|b| matches!(b, b'\n' | b'\r')) {
        bytes.pop();
    }
    if bytes.is_empty() {
        return Err(io::Error::from(io::ErrorKind::InvalidData));
    }
    Ok(bytes)
}

/// The folder such a file names, seen from `from`. `join` takes an absolute name as it is.
fn pointed_at(from: &Path, named: &[u8]) -> io::Result<PathBuf> {
    if !crate::repository_trust::pointer_may_be_opened(&String::from_utf8_lossy(named)) {
        return Err(io::Error::from(io::ErrorKind::InvalidData));
    }
    Ok(from.join(os_text(named.to_vec())?))
}

#[cfg(unix)]
fn os_text(bytes: Vec<u8>) -> io::Result<OsString> {
    use std::os::unix::ffi::OsStringExt;
    Ok(OsString::from_vec(bytes))
}

#[cfg(windows)]
fn os_text(bytes: Vec<u8>) -> io::Result<OsString> {
    String::from_utf8(bytes)
        .map(OsString::from)
        .map_err(|_| io::Error::from(io::ErrorKind::InvalidData))
}

/// The Git directory that `git_dir` shares with the other checkouts of its repository:
/// itself, or the one its `commondir` names. `None` when it should name one and does not.
fn shared_from(git_dir: &Path) -> Option<PathBuf> {
    match read_pointer(&git_dir.join("commondir")) {
        Ok(named) => pointed_at(git_dir, &named).ok(),
        Err(error) if missing(&error) => {
            (!is_worktree_record(git_dir).ok()?).then(|| git_dir.to_path_buf())
        }
        Err(_) => None,
    }
}

/// Whether `git_dir` is what a repository keeps for one linked worktree, and so not a
/// repository of its own: it says where that worktree is, or lies where Git puts them.
fn is_worktree_record(git_dir: &Path) -> io::Result<bool> {
    if exists(&git_dir.join("gitdir"))? {
        return Ok(true);
    }
    let git_dir = disk::canonicalize(git_dir)?;
    match git_dir.parent() {
        Some(records) if records.file_name() == Some("worktrees".as_ref()) => {
            records.parent().map_or(Ok(false), is_git_dir)
        }
        _ => Ok(false),
    }
}

/// The Git directory the checkout at `top` shares with the others of its repository, or
/// `None` when its files do not say.
fn shared_git_dir(top: &Path) -> Option<(PathBuf, FileId)> {
    let mut git_dir = top.join(".git");
    if !disk::metadata(&git_dir).ok()?.is_dir() {
        let text = read_pointer(&git_dir).ok()?;
        let named = text.strip_prefix(b"gitdir: ")?;
        git_dir = pointed_at(top, named).ok()?;
    }
    placed(shared_from(&git_dir)?)
}

/// `dir` with its identity, if it is a folder that is there.
fn placed(dir: PathBuf) -> Option<(PathBuf, FileId)> {
    if !disk::metadata(&dir).ok()?.is_dir() {
        return None;
    }
    let id = file_id(&dir).ok()?;
    Some((dir, id))
}

/// Whether `dir` is itself a Git directory: a bare repository, one kept apart from its
/// checkout, or a submodule's in its superproject's.
fn is_git_dir(dir: &Path) -> io::Result<bool> {
    for part in ["HEAD", "objects", "refs"] {
        match disk::metadata(&dir.join(part)) {
            Ok(_) => {}
            Err(error) if missing(&error) => return Ok(false),
            Err(error) => return Err(error),
        }
    }
    Ok(true)
}

/// What a folder a question is asked for belongs to.
struct Around {
    /// The top of the checkout it is in.
    checkout: Option<PathBuf>,
    /// The nearest Git directory it is or lies in, up to and with `checkout`.
    git_dir: Option<PathBuf>,
    /// With no checkout: the nearest folder with DevCouncil's state in it.
    devcouncil: Option<PathBuf>,
}

/// Looks up from `start`, a canonical path, to the nearest `.git`. It stops there on
/// purpose: a home folder kept in Git must not reach into every repository beneath it.
/// A folder that cannot be examined is an error, never "none".
fn around(start: &Path) -> io::Result<Around> {
    let mut found = Around {
        checkout: None,
        git_dir: None,
        devcouncil: None,
    };
    for dir in start.ancestors() {
        if found.git_dir.is_none() && is_git_dir(dir)? {
            found.git_dir = Some(dir.to_path_buf());
        }
        if exists(&dir.join(".git"))? {
            found.checkout = Some(dir.to_path_buf());
            return Ok(found);
        }
        if found.devcouncil.is_none() && is_dir(&dir.join(".devcouncil"))? {
            found.devcouncil = Some(dir.to_path_buf());
        }
    }
    Ok(found)
}

/// Whether `top`, a folder in no repository, is the root of the disk or holds the home
/// folder. Such a folder does not stand for itself: an app started from the Dock works
/// in `/`, and there would be no program left to start.
fn holds_the_home_folder(top: &Path, home: Option<&Path>) -> bool {
    top.parent().is_none()
        || home
            .and_then(|home| disk::canonicalize(home).ok())
            .is_some_and(|home| home.starts_with(top))
}

/// Something of a repository that says, when it changed, that what was read is old.
#[derive(Debug)]
struct Watched {
    path: PathBuf,
    /// Whether its time counts. Not for a `.git` folder, whose time changes with every
    /// lock file Git makes in it.
    timed: bool,
    seen: Option<Seen>,
}

/// What is at a path, and on Windows its number, which `meta` does not hold there.
struct Looked {
    meta: std::fs::Metadata,
    #[cfg(windows)]
    number: Option<Number>,
}

/// Looks at `path`, a link itself and not where it leads.
fn look(path: &Path) -> io::Result<Looked> {
    #[cfg(unix)]
    {
        disk::symlink_metadata(path).map(|meta| Looked { meta })
    }
    #[cfg(windows)]
    {
        disk::numbered(path).map(|(meta, number)| Looked { meta, number })
    }
}

#[derive(Debug, PartialEq, Eq)]
struct Seen {
    #[cfg(unix)]
    id: FileId,
    /// The times alone do not tell two folders apart that were made in one tick.
    #[cfg(windows)]
    id: (Option<Number>, Option<SystemTime>),
    changed: Option<(Option<SystemTime>, u64)>,
}

impl Seen {
    fn of(looked: &Looked, timed: bool) -> Self {
        let meta = &looked.meta;
        Self {
            #[cfg(unix)]
            id: id_of(meta),
            #[cfg(windows)]
            id: (looked.number, meta.created().ok()),
            changed: (timed || !meta.is_dir()).then(|| (meta.modified().ok(), meta.len())),
        }
    }
}

fn seen(path: &Path, timed: bool) -> Option<Seen> {
    Some(Seen::of(&look(path).ok()?, timed))
}

/// Where a path is, seen from the repositories in question.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Place {
    /// Every step of it is outside.
    Outside,
    /// Every step there is of it is outside, and the rest is not there.
    Missing,
    /// It is in one of the repositories, or goes through one.
    Inside,
    /// It could not be followed to its end.
    Unreadable,
}

enum Step {
    Up,
    Into(OsString),
}

/// The part of `path` that says where it starts, and the steps after it.
fn steps(path: &Path) -> (PathBuf, Vec<Step>) {
    let mut start = PathBuf::new();
    let mut steps = Vec::new();
    for component in path.components() {
        match component {
            Component::Prefix(_) | Component::RootDir => start.push(component),
            Component::CurDir => {}
            Component::ParentDir => steps.push(Step::Up),
            Component::Normal(name) => steps.push(Step::Into(name.to_os_string())),
        }
    }
    (start, steps)
}

/// What a program has to stay outside of.
#[derive(Debug, Default)]
pub(super) struct Boundary {
    tops: Vec<FileId>,
    shared: Vec<FileId>,
    /// A root is in a checkout whose repository is not known.
    unplaced: bool,
    /// Folders that are outside and no checkout, as they were when they were judged. One
    /// that was replaced, or got a `.git`, looks different and is judged again.
    judged: HashMap<PathBuf, Seen>,
    /// Folders the question being answered has been through already. The folders of `PATH`
    /// share most of their way; it is forgotten with each question.
    walked: HashSet<PathBuf>,
    watched: Vec<Watched>,
    /// The roots' folders that are in no repository, each as it was found there last.
    /// Nothing in such a folder says what it is, so another one made in its place is
    /// noticed by its number alone. On Windows its name says it.
    #[cfg(unix)]
    alone: Vec<(PathBuf, FileId)>,
}

impl Boundary {
    fn of(roots: &[PathBuf], home: Option<&Path>) -> io::Result<Self> {
        if roots.is_empty() {
            return Err(io::Error::other("no folder to stay outside of"));
        }
        let mut boundary = Self::default();
        for root in roots {
            // What cannot be examined counts against the folders, not against the search:
            // one such repository must not take a program away from all the others.
            if boundary.add(root, home).is_err() {
                boundary.unplaced = true;
            }
        }
        Ok(boundary)
    }

    fn add(&mut self, root: &Path, home: Option<&Path>) -> io::Result<()> {
        let start = match disk::canonicalize(root) {
            Ok(start) => start,
            Err(error) if missing(&error) => {
                self.watch(root.to_path_buf(), false); // nothing is in it yet
                return Ok(());
            }
            Err(error) => return Err(error),
        };
        let Around {
            checkout,
            git_dir,
            devcouncil,
        } = around(&start)?;
        let in_a_repository = checkout.is_some() || git_dir.is_some();
        if let Some(checkout) = &checkout {
            self.tops.push(file_id(checkout)?);
            self.watch(checkout.join(".git"), false);
            match shared_git_dir(checkout) {
                Some((shared, id)) => self.add_repository(&shared, id),
                None => self.unplaced = true,
            }
        }
        if let Some(git_dir) = git_dir {
            match shared_from(&git_dir).and_then(placed) {
                Some((shared, id)) => self.add_repository(&shared, id),
                None => self.unplaced = true,
            }
        }
        if checkout.is_none() {
            self.watch(start.join(".git"), false);
            let top = devcouncil.unwrap_or(start);
            if in_a_repository || !holds_the_home_folder(&top, home) {
                let id = file_id(&top)?;
                #[cfg(unix)]
                self.alone.push((top, id.clone()));
                self.tops.push(id);
            }
        }
        Ok(())
    }

    fn add_repository(&mut self, shared: &Path, id: FileId) {
        if self.shared.contains(&id) {
            return;
        }
        self.shared.push(id.clone());
        self.tops.push(id);
        self.add_worktrees(shared.join("worktrees"));
    }

    /// The checkouts the repository has on record. What a checkout's own `.git` says is
    /// asked for every folder as well, but that is a file in the checkout.
    fn add_worktrees(&mut self, records: PathBuf) {
        // Watched before it is read: a change in between is then seen as one.
        self.watch(records.clone(), true);
        let entries = match disk::read_dir(&records) {
            Ok(entries) => entries,
            Err(error) => {
                self.unplaced |= !missing(&error);
                return;
            }
        };
        for entry in entries {
            let Ok(entry) = entry else {
                self.unplaced = true;
                continue;
            };
            let record = entry.path();
            let named = read_pointer(&record.join("gitdir"));
            let named = match named.and_then(|named| pointed_at(&record, &named)) {
                Ok(named) => named,
                // One that is being added or taken away.
                Err(error) if missing(&error) => continue,
                Err(_) => {
                    self.unplaced = true;
                    continue;
                }
            };
            match named.parent().map(file_id) {
                Some(Ok(id)) => self.tops.push(id),
                Some(Err(error)) if missing(&error) => {}
                _ => self.unplaced = true,
            }
        }
    }

    fn watch(&mut self, path: PathBuf, timed: bool) {
        let seen = seen(&path, timed);
        self.watched.push(Watched { path, timed, seen });
    }

    fn unchanged(&self) -> bool {
        self.watched
            .iter()
            .all(|watched| seen(&watched.path, watched.timed) == watched.seen)
    }

    /// Takes in a folder made where a root in no repository was. The one that was there
    /// stays inside as long as this reading is used: moved, it can still be put on `PATH`.
    /// Where the path cannot be looked at, that is all there is to do: reading again could
    /// not place the root either, and nothing behind such a path gets started.
    #[cfg(unix)]
    fn follow(&mut self) {
        for (path, last) in &mut self.alone {
            let Ok(meta) = disk::symlink_metadata(path) else {
                continue;
            };
            // A link put there leads to another name, which is asked about anew.
            if !meta.is_dir() {
                continue;
            }
            let now = id_of(&meta);
            if now == *last {
                continue;
            }
            *last = now.clone();
            if !self.tops.contains(&now) {
                self.tops.push(now);
                // What was judged outside can be this very folder, under another name.
                self.judged.clear();
            }
        }
    }

    #[cfg(windows)]
    fn follow(&mut self) {}

    /// Whether `dir`, where `looked` was found, is one of the tops or a checkout of the same
    /// repository. What it lies in is not asked: a walk has been there before.
    fn inside(&mut self, dir: &Path, looked: &Looked) -> io::Result<bool> {
        let now = Seen::of(looked, true);
        if self.judged.get(dir) == Some(&now) {
            return Ok(false);
        }
        #[cfg(unix)]
        let id = id_of(&looked.meta);
        #[cfg(windows)]
        let id = FileId {
            name: disk::canonicalize(dir)?,
            number: looked.number,
        };
        if self.tops.contains(&id) {
            return Ok(true);
        }
        if exists(&dir.join(".git"))? {
            return Ok(match shared_git_dir(dir) {
                Some((_, id)) => self.unplaced || self.shared.contains(&id),
                None => true,
            });
        }
        self.judged.insert(dir.to_path_buf(), now);
        Ok(false)
    }

    /// [`Self::inside`] for the root a path or a link starts from.
    fn start_inside(&mut self, dir: &Path) -> io::Result<bool> {
        if self.walked.contains(dir) {
            return Ok(false);
        }
        let looked = Looked {
            meta: disk::metadata(dir)?,
            #[cfg(windows)]
            number: disk::number(dir),
        };
        let inside = self.inside(dir, &looked)?;
        if !inside {
            self.walked.insert(dir.to_path_buf());
        }
        Ok(inside)
    }

    /// Follows `path` from the root to its end. Each folder it enters is judged, so the
    /// one a `..` leaves and the one that holds a link have been, too: which file a name
    /// means is decided where the name is, wherever it leads from there.
    pub(super) fn place(&mut self, path: &Path) -> Place {
        self.walk(path).unwrap_or(Place::Unreadable)
    }

    fn walk(&mut self, path: &Path) -> io::Result<Place> {
        if !path.is_absolute() {
            return Ok(Place::Unreadable);
        }
        let (mut current, first) = steps(path);
        // Windows takes a `..` out of the text before it looks at a link in front of it.
        // The walk below does not, so what it says would be about another folder.
        if cfg!(windows) && first.iter().any(|step| matches!(step, Step::Up)) {
            return Ok(Place::Unreadable);
        }
        let mut ahead = VecDeque::from(first);
        let mut hops = 0;
        if self.start_inside(&current)? {
            return Ok(Place::Inside);
        }
        while let Some(step) = ahead.pop_front() {
            let Step::Into(name) = step else {
                current.pop();
                continue;
            };
            let next = current.join(name);
            if self.walked.contains(&next) {
                current = next;
                continue;
            }
            let looked = match look(&next) {
                Ok(looked) => looked,
                Err(error) if missing(&error) => return Ok(Place::Missing),
                Err(error) => return Err(error),
            };
            if looked.meta.is_symlink() {
                hops += 1;
                if hops > MAX_LINK_HOPS {
                    return Ok(Place::Unreadable);
                }
                let (start, steps) = steps(&disk::read_link(&next)?);
                // Without a start it is relative to the folder the link is in. On Windows
                // a start can leave out the disk, and `join` keeps it then.
                if !start.as_os_str().is_empty() {
                    current = current.join(start);
                    if self.start_inside(&current)? {
                        return Ok(Place::Inside);
                    }
                }
                for step in steps.into_iter().rev() {
                    ahead.push_front(step);
                }
                continue;
            }
            current = next;
            if looked.meta.is_dir() {
                if self.inside(&current, &looked)? {
                    return Ok(Place::Inside);
                }
                self.walked.insert(current.clone());
            }
        }
        Ok(Place::Outside)
    }
}

/// Why no program was found.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum NotFound {
    /// There is one, in this folder, and it is inside.
    OnlyInside(PathBuf),
    /// There is none.
    Nowhere,
    /// The repositories themselves could not be looked at, or there is one, but where it
    /// is could not be told. The text is for the log.
    Unreadable(String),
}

/// What a search found.
#[derive(Debug)]
pub(super) struct Searched {
    /// The program as it is named on `PATH`: some programs go by the name they are
    /// started with. It may be a link, followed to its end and outside all the way.
    pub(super) program: Result<PathBuf, NotFound>,
    /// The folders that were let through, for what the program starts by name.
    pub(super) folders: Vec<PathBuf>,
}

/// Finds the first of `rounds` in the first of `dirs` that is outside the repositories
/// `roots` are in. One round of names is looked for in every folder before the next is.
///
/// A folder that is not there yet stays among the folders when what there is of its path
/// is outside. Each search walks it again, so a link put there later is judged then.
pub(super) fn search(
    dirs: &[PathBuf],
    rounds: &[Vec<String>],
    roots: &[PathBuf],
    home: Option<&OsStr>,
    executable: impl Fn(&Path) -> bool,
) -> Searched {
    let remembered = match boundary(roots, home.map(Path::new)) {
        Ok(remembered) => remembered,
        Err(error) => {
            return Searched {
                program: Err(NotFound::Unreadable(error.to_string())),
                folders: Vec::new(),
            }
        }
    };
    let mut held = lock(&remembered);
    let boundary = &mut held.boundary;
    boundary.walked.clear();
    let (mut folders, mut left_out, mut unclear) = (Vec::new(), Vec::new(), Vec::new());
    // A folder that is not there holds no program, and each name asked for in it would
    // cost another access.
    let mut gone = HashSet::new();
    for dir in dirs.iter().filter(|dir| dir.is_absolute()) {
        match boundary.place(dir) {
            Place::Outside => folders.push(dir.clone()),
            Place::Missing => {
                gone.insert(dir.clone());
                folders.push(dir.clone());
            }
            Place::Inside => left_out.push(dir.clone()),
            Place::Unreadable => unclear.push(dir.clone()),
        }
    }
    let there = |candidate: &Path| {
        disk::count(candidate);
        executable(candidate)
    };
    let mut found = None;
    for names in rounds {
        let mut kept = Vec::with_capacity(folders.len());
        for dir in std::mem::take(&mut folders) {
            let candidate = match found {
                None if !gone.contains(&dir) => names
                    .iter()
                    .map(|name| dir.join(name))
                    .find(|candidate| there(candidate)),
                _ => None,
            };
            match candidate.map(|candidate| (boundary.place(&candidate), candidate)) {
                None => kept.push(dir),
                Some((Place::Outside, candidate)) => {
                    found = Some(candidate);
                    kept.push(dir);
                }
                // What starts it by name would get the one from inside.
                Some((Place::Inside, _)) => left_out.push(dir),
                Some(_) => unclear.push(dir),
            }
        }
        folders = kept;
    }
    let program = found.ok_or_else(|| {
        let holds_one = |dir: &PathBuf| {
            let mut names = rounds.iter().flatten();
            names.any(|name| there(&dir.join(name)))
        };
        if let Some(dir) = left_out.into_iter().find(holds_one) {
            return NotFound::OnlyInside(dir);
        }
        // Not the same as none: nobody decided to do without it.
        match unclear.into_iter().find(holds_one) {
            Some(dir) => NotFound::Unreadable(format!("{} cannot be followed", dir.display())),
            None => NotFound::Nowhere,
        }
    });
    Searched { program, folders }
}

/// Whether every step of `path` is outside the repositories `roots` are in.
pub(crate) fn is_outside(path: &Path, roots: &[PathBuf], home: Option<&OsStr>) -> bool {
    let Ok(remembered) = boundary(roots, home.map(Path::new)) else {
        return false;
    };
    let mut held = lock(&remembered);
    held.boundary.walked.clear();
    held.boundary.place(path) == Place::Outside
}

#[derive(Debug)]
struct Remembered {
    boundary: Boundary,
    at: Instant,
}

type Asked = (Vec<PathBuf>, Option<PathBuf>);

static BOUNDARIES: Mutex<Option<HashMap<Asked, Arc<Mutex<Remembered>>>>> = Mutex::new(None);

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    // Nothing here is left half done by a panic: a boundary is put in when it is whole.
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Whether Windows reads `path` differently in the plain spelling than behind `\\?\`: a
/// name that ends in a dot or a space loses it there, and a device's name is the device,
/// with whatever extension. Saying so too often only remembers a root under its own name.
pub(super) fn only_verbatim(path: &str) -> bool {
    path.split('\\').skip(3).any(|name| {
        let stem = name
            .split('.')
            .next()
            .unwrap_or_default()
            .trim_end_matches(' ');
        let stem = stem.to_ascii_uppercase();
        let numbered = ["COM", "LPT"].iter().any(|port| {
            let number = stem.strip_prefix(port).and_then(|rest| {
                let mut digits = rest.chars();
                digits.next().filter(|_| digits.next().is_none())
            });
            number.is_some_and(|c| c.is_ascii_digit() || "¹²³".contains(c))
        });
        name.ends_with(['.', ' '])
            || numbered
            || ["CON", "PRN", "AUX", "NUL", "CONIN$", "CONOUT$"].contains(&stem.as_str())
    })
}

/// What is known about the repositories `roots` are in, read again when it is old or a
/// repository has changed.
///
/// Remembered by where the system finds the roots now, not by how they are written: a link
/// on the way, or a `..` behind one, can lead elsewhere the next time. One that is gone is
/// remembered as it is written, so both are put in the plain spelling, unless that one
/// would name something else; what is opened is left as it is.
fn boundary(roots: &[PathBuf], home: Option<&Path>) -> io::Result<Arc<Mutex<Remembered>>> {
    let found: Vec<PathBuf> = roots
        .iter()
        .map(|root| disk::canonicalize(root).unwrap_or_else(|_| root.clone()))
        .collect();
    let roots = &found[..];
    let plain = |root: &PathBuf| match root.to_str() {
        Some(text) if !(cfg!(windows) && only_verbatim(text)) => {
            PathBuf::from(super::plain_path_text(text))
        }
        _ => root.clone(),
    };
    let asked = (
        roots.iter().map(plain).collect(),
        home.map(Path::to_path_buf),
    );
    let known = lock(&BOUNDARIES)
        .as_ref()
        .and_then(|boundaries| boundaries.get(&asked).cloned());
    // The disk is asked without the lock on all of them: one repository on a slow disk
    // must not hold up the others.
    if let Some(known) = known {
        let fresh = {
            let mut known = lock(&known);
            let fresh = known.at.elapsed() < BOUNDARY_AGE && known.boundary.unchanged();
            if fresh {
                known.boundary.follow();
            }
            fresh
        };
        if fresh {
            return Ok(known);
        }
    }
    let at = Instant::now();
    let boundary = Boundary::of(roots, home)?;
    let remembered = Arc::new(Mutex::new(Remembered { boundary, at }));
    let mut boundaries = lock(&BOUNDARIES);
    let boundaries = boundaries.get_or_insert_with(HashMap::new);
    if boundaries.len() >= MAX_BOUNDARIES {
        boundaries.clear();
    }
    boundaries.insert(asked, remembered.clone());
    Ok(remembered)
}

/// The repositories this process has been asked about, for a program that answers for
/// all of them: one Manvi serves every repository that is open.
static KNOWN: Mutex<BTreeSet<PathBuf>> = Mutex::new(BTreeSet::new());

/// What is told when a repository is noted for the first time.
static ON_NEW_REPOSITORY: std::sync::OnceLock<fn()> = std::sync::OnceLock::new();

/// Has `tell` called whenever a repository becomes known, for what was found before and is
/// kept outside this process. It is called on the thread that notes the repository, so it
/// must be quick. There is one: a second is not taken.
pub(crate) fn on_new_repository(tell: fn()) {
    let _ = ON_NEW_REPOSITORY.set(tell);
}

/// Remembers that `path` is, or is in, a repository Waylode works on.
pub(crate) fn note_repository(path: &Path) {
    {
        let mut known = lock(&KNOWN);
        if known.contains(path) {
            return;
        }
        known.insert(path.to_path_buf());
    }
    if let Some(tell) = ON_NEW_REPOSITORY.get() {
        tell();
    }
}

/// Takes the repositories off the list that by themselves let no checkout be trusted.
///
/// The list is the process's and never gets shorter. When a test leaves a worktree on it
/// whose repository is gone, or another damaged one, every later test fails that expects
/// a program in a checkout nobody opened to be found. So those call this first. What is
/// taken off is named.
#[cfg(test)]
pub(crate) fn forget_damaged_repositories() {
    let known: Vec<PathBuf> = lock(&KNOWN).iter().cloned().collect();
    for root in damaged_among(&known) {
        eprintln!("another test left a damaged repository: {}", root.display());
        lock(&KNOWN).remove(&root);
    }
}

/// Those of `known` that by themselves let no checkout be trusted.
#[cfg(test)]
pub(super) fn damaged_among(known: &[PathBuf]) -> Vec<PathBuf> {
    let home = std::env::var_os("HOME").map(PathBuf::from);
    let damaged = |root: &&PathBuf| {
        let one = std::slice::from_ref(*root);
        Boundary::of(one, home.as_deref()).map_or(true, |boundary| boundary.unplaced)
    };
    known.iter().filter(damaged).cloned().collect()
}

/// Whether [`search`] would keep every one of `paths` as a folder: it is outside the
/// repositories `roots` are in, as far as it is there.
pub(super) fn none_is_inside<P: AsRef<Path>>(
    paths: &[P],
    roots: &[PathBuf],
    home: Option<&OsStr>,
) -> bool {
    let Ok(remembered) = boundary(roots, home.map(Path::new)) else {
        return false;
    };
    let mut held = lock(&remembered);
    held.boundary.walked.clear();
    paths
        .iter()
        .all(|path| match held.boundary.place(path.as_ref()) {
            Place::Outside | Place::Missing => true,
            Place::Inside | Place::Unreadable => false,
        })
}

/// Every repository noted so far, and the folder this process works in.
pub(crate) fn known_repositories() -> Vec<PathBuf> {
    let known: Vec<PathBuf> = lock(&KNOWN).iter().cloned().collect();
    with_working_folder(known)
}

/// `roots` and the folder this process works in. For one that is gone stands the root of
/// the disk, which holds nothing by itself (see [`holds_the_home_folder`]).
pub(crate) fn with_working_folder(mut roots: Vec<PathBuf>) -> Vec<PathBuf> {
    let dir = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("/"));
    if !roots.contains(&dir) {
        roots.push(dir);
    }
    roots
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;

    #[test]
    fn a_pointer_that_names_a_share_or_a_device_is_not_followed() {
        let from = Path::new(r"C:\repo\.git\worktrees\lane");
        for named in [
            r"\\waylode.invalid\share\x",
            "//waylode.invalid/share/x",
            r"\\.\C:\repo\.git",
        ] {
            let error = pointed_at(from, named.as_bytes()).expect_err(named);
            assert_eq!(error.kind(), io::ErrorKind::InvalidData, "{named}");
        }
        for named in [r"C:\repo\.git", r"\\?\C:\repo\.git"] {
            let found = pointed_at(from, named.as_bytes()).expect(named);
            assert_eq!(found, Path::new(named));
        }
        assert_eq!(
            pointed_at(from, b"../..").expect("a relative pointer"),
            from.join("../..")
        );
    }
}
