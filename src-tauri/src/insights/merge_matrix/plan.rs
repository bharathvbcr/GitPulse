// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! What two commits' merge depends on, worked out by comparing trees.
//!
//! `git merge-tree` reads two whole trees for each pair it is asked about. Most
//! of that is the same work again for the next pair. Here each pair's trees are
//! walked together with their merge base, a directory at a time, and a walk
//! stops wherever one side left the base alone. Directories repeat between
//! pairs, so each walk is remembered. What is left is a list of files both
//! sides changed ([`Content`]), and the same one is usually shared by many
//! pairs. Git still decides every one of those: nothing here merges text.
//!
//! The rules follow git's own merge (`merge-ort.c`, git 2.56):
//!
//! - A path only one side changed takes that side. No content is read.
//! - Renames matter only where a side lost a file the other side changed or
//!   also lost, or lost a directory the other side added to. Everywhere else
//!   git skips rename detection, and so does the plan.
//! - Where they could matter, and a file that side gained resembles the lost
//!   one, git merges trees cut down to every file either side added or removed
//!   ([`Planner::rename_job`]). What is left out was moved by neither.
//! - A renamed directory takes along files the other side adds to it, wherever
//!   they land. Such a pair is git's.
//! - Git breaks a tie between equally good renames by the order it met them,
//!   which the files left out can change. A pair with such a tie is git's.
//! - Anything else (a file against a directory, symlinks and submodules changed
//!   on both sides) is [`Plan::Git`]: git merges the whole pair.

use crate::engine::process::read_cancel;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::rc::Rc;
use std::time::Instant;

pub(super) type Oid = gix::ObjectId;

const TREE: u32 = 0o040000;
const FILE: u32 = 0o100644;
const EXECUTABLE: u32 = 0o100755;

/// Most entries, of trees and of everything worked out from them, held at once:
/// some hundreds of megabytes. Past this the rest of the pairs go to git.
const MAX_HELD: usize = 6_000_000;
/// Deepest directory nesting walked.
const MAX_DEPTH: usize = 512;
/// Git looks at this many files identical to a new one and no further.
const MAX_IDENTICAL: usize = 100;
/// A file larger than this is taken to resemble any file of like size.
const MAX_FINGERPRINT_BYTES: u64 = 8 << 20;
/// Git gives up on inexact renames past `merge.renameLimit` squared, 7000 when
/// it is not set. The small tree could stay under a limit the whole one is over.
const MAX_RENAME_MATRIX: usize = 7_000 * 7_000;
/// Most files in a rename job. Merging the pair whole is no slower past this.
const MAX_JOB_FILES: usize = 4_000;
/// The entry that keeps a directory in a rename job looking as it does in the
/// whole tree: there, and changed or not.
const DIR_WITNESS: &[u8] = b".waylode-dir";
/// What the witness holds on a side that changed something in its directory.
pub(super) const DIR_CHANGED: &[u8] = b"changed\n";
/// A perfect likeness, on git's scale.
const MAX_SCORE: u64 = 60_000;

/// One tree entry: a file's mode and id, or a directory's.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug, PartialOrd, Ord)]
pub(super) struct Entry {
    pub(super) mode: u32,
    pub(super) oid: Oid,
}

impl Entry {
    fn is_tree(self) -> bool {
        self.mode == TREE
    }

    fn is_file(self) -> bool {
        self.mode == FILE || self.mode == EXECUTABLE
    }

    /// What makes two entries the same file to git's rename detection: the
    /// content, and being a file, a link or a submodule.
    fn identity(self) -> (u32, Oid) {
        (if self.is_file() { FILE } else { self.mode }, self.oid)
    }
}

fn leaf(entry: Option<Entry>) -> Option<Entry> {
    entry.filter(|e| !e.is_tree())
}

fn subtree(entry: Option<Entry>) -> Option<Oid> {
    entry.filter(|e| e.is_tree()).map(|e| e.oid)
}

type Tree = Rc<Vec<(Box<[u8]>, Entry)>>;
type PathEntry = (Vec<u8>, Entry);

/// One file both sides changed: git is asked whether it merges.
#[derive(Clone, PartialEq, Eq, Hash, Debug, PartialOrd, Ord)]
pub(super) struct Content {
    pub(super) path: Vec<u8>,
    /// `None` when both sides added it.
    pub(super) base: Option<Entry>,
    pub(super) a: Entry,
    pub(super) b: Entry,
}

/// What one three-way walk of a directory found; paths are relative to it.
#[derive(Default, Debug)]
struct Walk {
    content: Vec<Content>,
    /// Changed on one side and gone from the other (`true`: gone from side a).
    changed_and_gone: Vec<(Vec<u8>, bool)>,
    /// In the base and on neither side.
    gone_from_both: Vec<PathEntry>,
    /// Added by both sides with different modes, a conflict whatever is in it.
    mode_conflict: Vec<Vec<u8>>,
    /// Per side: directories it no longer has, in which the other added a file.
    gone_dirs: [Vec<Vec<u8>>; 2],
    needs_git: Option<&'static str>,
}

/// Files one tree lacks and gained relative to another, by path.
#[derive(Default)]
struct Moves {
    lost: Vec<PathEntry>,
    gained: Vec<PathEntry>,
}

/// [`Moves`] of one side, arranged for looking up rename candidates.
#[derive(Default)]
struct Candidates {
    moves: Rc<Moves>,
    /// What was both lost and gained: git pairs these first, whatever their
    /// names.
    exact: HashSet<(u32, Oid)>,
    /// Those of `exact` where which file became which depends on order.
    tied: HashSet<(u32, Oid)>,
    /// Something was gained more often than lost, so that a copy is left which
    /// another lost file may be paired with.
    copy_left: bool,
    /// Those of `exact` lost more often than gained: one is left without its twin,
    /// and may still be paired with a file like it.
    twinless: HashSet<(u32, Oid)>,
    /// Names of gained files that two lost or two gained files have.
    repeated: HashSet<Vec<u8>>,
    /// Every directory some file of `exact` was lost from, at any depth.
    exact_dirs: HashSet<Vec<u8>>,
    /// (size, index into `moves.gained`), ascending, without the exact ones.
    gained_by_size: Vec<(u64, usize)>,
}

/// How one pair is answered.
#[derive(Debug, Clone)]
pub(super) enum Plan {
    /// It conflicts in `conflicts`, in each of `content` git says does not
    /// merge, and in whatever the job conflicts in; with none, it is clean.
    Parts {
        conflicts: Vec<Vec<u8>>,
        content: Vec<usize>,
        job: Option<usize>,
    },
    /// Only a merge of the whole pair answers it, and why.
    Git(&'static str),
}

/// A merge git runs in full over small trees: base, then the two sides. `None`
/// is an empty tree.
pub(super) type Job = [Option<Oid>; 3];

/// Plans pairs over one repository. Trees, walks, moves and similarities are
/// kept for its lifetime, which is one call.
pub(super) struct Planner {
    repo: gix::Repository,
    deadline: Instant,
    /// `merge.renameLimit` or `diff.renameLimit` is set, so a job over fewer
    /// files could find renames the whole merge would not look for.
    rename_limit_set: bool,
    held: usize,
    trees: HashMap<Oid, Tree>,
    walks: HashMap<[Option<Oid>; 3], Rc<Walk>>,
    moves: HashMap<(Option<Oid>, Option<Oid>), Rc<Moves>>,
    candidates: HashMap<(Oid, Oid), Rc<Candidates>>,
    sizes: HashMap<Oid, u64>,
    fingerprints: HashMap<Oid, Rc<Vec<Weights>>>,
    likeness: HashMap<(Oid, Oid), Rc<Vec<u64>>>,
    resembled: HashMap<(Oid, Oid, Vec<u8>), bool>,
    /// Stand-ins for files of a virtual base whose content only git knows.
    undecided: HashSet<Oid>,
    content_ids: HashMap<Content, usize>,
    contents: Vec<Content>,
    job_ids: HashMap<Job, usize>,
    jobs: Vec<Job>,
    /// Trees built here and not yet handed over by [`Planner::take_trees`].
    built: Vec<(Oid, Vec<u8>)>,
}

impl Planner {
    pub(super) fn new(repo: gix::Repository, deadline: Instant, rename_limit_set: bool) -> Self {
        Self {
            repo,
            deadline,
            rename_limit_set,
            held: 0,
            trees: HashMap::new(),
            walks: HashMap::new(),
            moves: HashMap::new(),
            candidates: HashMap::new(),
            sizes: HashMap::new(),
            fingerprints: HashMap::new(),
            likeness: HashMap::new(),
            resembled: HashMap::new(),
            undecided: HashSet::new(),
            content_ids: HashMap::new(),
            contents: Vec::new(),
            job_ids: HashMap::new(),
            jobs: Vec::new(),
            built: Vec::new(),
        }
    }

    /// Every distinct collision found so far; [`Plan::Parts`] indexes it.
    pub(super) fn contents(&self) -> &[Content] {
        &self.contents
    }

    /// Every distinct rename job found so far; [`Plan::Parts`] indexes it.
    pub(super) fn jobs(&self) -> &[Job] {
        &self.jobs
    }

    /// Trees built since the last call. Git must be able to read them before it
    /// is given a job.
    pub(super) fn take_trees(&mut self) -> Vec<(Oid, Vec<u8>)> {
        std::mem::take(&mut self.built)
    }

    /// The root tree of a commit.
    pub(super) fn root(&self, commit: Oid) -> Result<Oid, String> {
        let commit = self.repo.find_commit(commit).map_err(|e| e.to_string())?;
        Ok(commit.tree_id().map_err(|e| e.to_string())?.detach())
    }

    /// Plans the merge of roots `a` and `b` over the root `base`.
    pub(super) fn plan(&mut self, base: Oid, a: Oid, b: Oid) -> Result<Plan, String> {
        let walk = self.walk([Some(base), Some(a), Some(b)], 0)?;
        if let Some(reason) = walk.needs_git {
            return Ok(Plan::Git(reason));
        }
        let mut job = None;
        let mut decided = BTreeSet::new();
        match self.rename_job(&walk, base, a, b)? {
            Renames::None => {}
            Renames::Git(reason) => return Ok(Plan::Git(reason)),
            Renames::Possible(_, _) if self.rename_limit_set => {
                return Ok(Plan::Git("a rename under a configured rename limit"));
            }
            Renames::Possible(key, paths) => {
                let next = self.jobs.len();
                let id = *self.job_ids.entry(key).or_insert(next);
                if id == next {
                    self.jobs.push(key);
                }
                job = Some(id);
                decided = paths;
            }
        }
        let mut content = Vec::with_capacity(walk.content.len());
        for found in walk.content.iter().filter(|c| !decided.contains(&c.path)) {
            let mut found = found.clone();
            if found.a > found.b {
                std::mem::swap(&mut found.a, &mut found.b);
            }
            let next = self.contents.len();
            let id = *self.content_ids.entry(found.clone()).or_insert(next);
            if id == next {
                self.contents.push(found);
            }
            content.push(id);
        }
        let conflicts = walk
            .changed_and_gone
            .iter()
            .map(|(path, _)| path)
            .chain(&walk.mode_conflict)
            .filter(|path| !decided.contains(*path))
            .cloned()
            .collect();
        Ok(Plan::Parts {
            conflicts,
            content,
            job,
        })
    }

    /// The base git makes of two merge bases by merging them over `base`, for
    /// when that merge involves no rename. `resolve` answers the files both
    /// changed: the merged file, or `None` where they conflict. Those, and files
    /// changed on one side and gone from the other, are marked undecided, and a
    /// pair whose sides differ there is git's.
    pub(super) fn virtual_base(
        &mut self,
        base: Oid,
        m: Oid,
        n: Oid,
        resolve: &mut dyn FnMut(&[Content]) -> Result<Vec<Option<Oid>>, String>,
    ) -> Result<Option<Oid>, String> {
        let walk = self.walk([Some(base), Some(m), Some(n)], 0)?;
        if walk.needs_git.is_some()
            || !walk.mode_conflict.is_empty()
            || !matches!(self.rename_job(&walk, base, m, n)?, Renames::None)
        {
            return Ok(None);
        }
        let answers = resolve(&walk.content)?;
        if answers.len() != walk.content.len() {
            return Err("a virtual base got an answer for only some of its files".into());
        }
        let mut merged = HashMap::new();
        for (content, answer) in walk.content.iter().zip(answers) {
            let oid = match answer {
                Some(oid) => oid,
                None => self.undecided_file(&content.path, [base, m, n])?,
            };
            merged.insert(content.path.clone(), oid);
        }
        for (path, _) in &walk.changed_and_gone {
            let oid = self.undecided_file(path, [base, m, n])?;
            merged.insert(path.clone(), oid);
        }
        self.merge_trees([Some(base), Some(m), Some(n)], &mut Vec::new(), &merged)
    }

    fn undecided_file(&mut self, path: &[u8], over: [Oid; 3]) -> Result<Oid, String> {
        let mut name = b"waylode: undecided in a virtual merge base\0".to_vec();
        for oid in over {
            name.extend_from_slice(oid.as_slice());
        }
        name.extend_from_slice(path);
        let oid = self.hash(gix::objs::Kind::Blob, &name)?;
        self.undecided.insert(oid);
        Ok(oid)
    }

    fn hash(&self, kind: gix::objs::Kind, bytes: &[u8]) -> Result<Oid, String> {
        gix::objs::compute_hash(self.repo.object_hash(), kind, bytes).map_err(|e| e.to_string())
    }

    /// Called before anything is read or compared for the first time.
    fn may_go_on(&self) -> Result<(), String> {
        if Instant::now() >= self.deadline {
            return Err("deadline exceeded while comparing trees".into());
        }
        if read_cancel::current().is_some_and(|cancel| cancel.is_cancelled()) {
            return Err("the request was cancelled".into());
        }
        if self.held >= MAX_HELD {
            return Err("there is too much to hold".into());
        }
        Ok(())
    }

    fn tree(&mut self, id: Option<Oid>) -> Result<Tree, String> {
        let Some(id) = id else {
            return Ok(Tree::default());
        };
        if let Some(tree) = self.trees.get(&id) {
            return Ok(tree.clone());
        }
        self.may_go_on()?;
        let object = self.repo.find_object(id).map_err(|e| e.to_string())?;
        if object.kind != gix::object::Kind::Tree {
            return Err(format!("{id} is not a tree"));
        }
        let entries = parse_tree(&object.data, self.repo.object_hash().len_in_bytes())
            .ok_or_else(|| format!("{id} is not a readable tree"))?;
        self.held += entries.len();
        let tree = Rc::new(entries);
        self.trees.insert(id, tree.clone());
        Ok(tree)
    }

    /// Builds a tree object from entries in any order; none is no tree.
    fn make_tree(&mut self, mut entries: Vec<(Box<[u8]>, Entry)>) -> Result<Option<Oid>, String> {
        if entries.is_empty() {
            return Ok(None);
        }
        // Git orders a directory as if its name ended in a slash.
        entries.sort_by_cached_key(|(name, entry)| {
            let mut key = name.to_vec();
            if entry.is_tree() {
                key.push(b'/');
            }
            key
        });
        let mut raw = Vec::new();
        for (name, entry) in &entries {
            push_entry(&mut raw, name, *entry);
        }
        let id = self.hash(gix::objs::Kind::Tree, &raw)?;
        if !self.trees.contains_key(&id) {
            entries.sort_by(|x, y| x.0.cmp(&y.0));
            self.held += entries.len();
            self.trees.insert(id, Rc::new(entries));
            self.built.push((id, raw));
        }
        Ok(Some(id))
    }

    fn walk(&mut self, roots: [Option<Oid>; 3], depth: usize) -> Result<Rc<Walk>, String> {
        if let Some(walk) = self.walks.get(&roots) {
            return Ok(walk.clone());
        }
        if depth > MAX_DEPTH {
            return Err("directories are nested too deeply".into());
        }
        let trees = [
            self.tree(roots[0])?,
            self.tree(roots[1])?,
            self.tree(roots[2])?,
        ];
        let mut walk = Walk::default();
        for (name, [base, a, b]) in zip([&trees[0], &trees[1], &trees[2]]) {
            if a == base || b == base {
                continue;
            }
            if base.is_some_and(|e| self.undecided.contains(&e.oid)) && (a != b || a.is_none()) {
                walk.needs_git
                    .get_or_insert("its merge bases conflict where it differs");
                continue;
            }
            if a == b {
                // The same change twice settles the path, but a file gone from
                // both sides can still have been renamed by either.
                if let (Some(gone), None) = (leaf(base), leaf(a)) {
                    walk.gone_from_both.push((name.to_vec(), gone));
                }
                if let Some(directory) = subtree(base) {
                    let moves = self.moves(Some(directory), subtree(a), depth + 1)?;
                    let gone = moves.lost.iter().map(|(p, e)| (join(name, p), *e));
                    walk.gone_from_both.extend(gone);
                }
                continue;
            }
            let sides = [base, a, b];
            if sides.iter().any(|e| subtree(*e).is_some()) {
                if sides.iter().any(|e| leaf(*e).is_some()) {
                    walk.needs_git.get_or_insert("a file against a directory");
                    continue;
                }
                let below = self.walk(sides.map(subtree), depth + 1)?;
                for (side, gone, other) in [(0, a, b), (1, b, a)] {
                    if base.is_some() && gone.is_none() {
                        let moves = self.moves(subtree(base), subtree(other), depth + 1)?;
                        if !moves.gained.is_empty() {
                            walk.gone_dirs[side].push(name.to_vec());
                        }
                    }
                }
                walk.absorb(name, &below);
                continue;
            }
            walk.file(name, base, a, b);
        }
        let walk = Rc::new(walk);
        self.walks.insert(roots, walk.clone());
        Ok(walk)
    }

    /// Every file path `to` lacks and gained relative to `from`.
    fn moves(
        &mut self,
        from: Option<Oid>,
        to: Option<Oid>,
        depth: usize,
    ) -> Result<Rc<Moves>, String> {
        if let Some(moves) = self.moves.get(&(from, to)) {
            return Ok(moves.clone());
        }
        if depth > MAX_DEPTH {
            return Err("directories are nested too deeply".into());
        }
        let mut out = Moves::default();
        if from != to {
            let (x, y) = (self.tree(from)?, self.tree(to)?);
            for (name, [old, new, _]) in zip([&x, &y, &Tree::default()]) {
                if old == new {
                    continue;
                }
                match (leaf(old), leaf(new)) {
                    (Some(entry), None) => out.lost.push((name.to_vec(), entry)),
                    (None, Some(entry)) => out.gained.push((name.to_vec(), entry)),
                    _ => {}
                }
                if subtree(old).is_some() || subtree(new).is_some() {
                    let below = self.moves(subtree(old), subtree(new), depth + 1)?;
                    let under = |(p, e): &PathEntry| (join(name, p), *e);
                    out.lost.extend(below.lost.iter().map(under));
                    out.gained.extend(below.gained.iter().map(under));
                }
            }
        }
        self.held += out.lost.len() + out.gained.len();
        let out = Rc::new(out);
        self.moves.insert((from, to), out.clone());
        Ok(out)
    }

    fn size(&mut self, id: Oid) -> Result<u64, String> {
        if let Some(size) = self.sizes.get(&id) {
            return Ok(*size);
        }
        let size = self.repo.find_header(id).map_err(|e| e.to_string())?.size();
        self.sizes.insert(id, size);
        Ok(size)
    }

    fn candidates(&mut self, base: Oid, side: Oid) -> Result<Rc<Candidates>, String> {
        if let Some(found) = self.candidates.get(&(base, side)) {
            return Ok(found.clone());
        }
        let moves = self.moves(Some(base), Some(side), 0)?;
        let empty = self.repo.object_hash().empty_blob();
        let mut same: HashMap<(u32, Oid), [Vec<&[u8]>; 2]> = HashMap::new();
        for (at, files) in [&moves.lost, &moves.gained].into_iter().enumerate() {
            // An empty file is never a rename to git's merge.
            for (path, entry) in files.iter().filter(|(_, entry)| entry.oid != empty) {
                let names = &mut same.entry(entry.identity()).or_default()[at];
                names.push(file_name(path));
            }
        }
        let mut out = Candidates::default();
        for (identity, [lost, gained]) in same {
            if lost.is_empty() || gained.is_empty() {
                continue;
            }
            out.exact.insert(identity);
            // Git prefers a file of the same name, so names that pair every
            // gained file with one lost file leave nothing to order.
            let once = |names: &[&[u8]], name: &[u8]| {
                names.iter().filter(|other| **other == name).count() == 1
            };
            let paired = lost.len() <= MAX_IDENTICAL
                && gained
                    .iter()
                    .all(|name| once(&gained, name) && once(&lost, name));
            if !paired && (lost.len() > 1 || gained.len() > 1) {
                out.tied.insert(identity);
            }
            out.copy_left |= gained.len() > lost.len();
            if lost.len() > gained.len() {
                out.twinless.insert(identity);
            }
        }
        for (at, (_, entry)) in moves.gained.iter().enumerate() {
            if entry.is_file() && entry.oid != empty && !out.exact.contains(&entry.identity()) {
                out.gained_by_size.push((self.size(entry.oid)?, at));
            }
        }
        out.gained_by_size.sort_unstable();
        let mut names: HashMap<&[u8], [usize; 2]> = HashMap::new();
        for (at, files) in [&moves.lost, &moves.gained].into_iter().enumerate() {
            for (path, _) in files {
                names.entry(file_name(path)).or_default()[at] += 1;
            }
        }
        let repeated = names
            .iter()
            .filter(|(_, [lost, gained])| *gained > 0 && (*lost > 1 || *gained > 1));
        out.repeated = repeated.map(|(name, _)| name.to_vec()).collect();
        for (path, entry) in &moves.lost {
            if out.exact.contains(&entry.identity()) {
                let mut at = &path[..];
                while let Some(parent) = directory_of(at) {
                    if !out.exact_dirs.insert(parent.to_vec()) {
                        break;
                    }
                    at = parent;
                }
            }
        }
        out.moves = moves;
        let out = Rc::new(out);
        self.candidates.insert((base, side), out.clone());
        Ok(out)
    }

    /// Git's own count of a file's lines ([`line_weights`]), in each way git may
    /// take it. A file with a CR before a LF counts one way as text and another
    /// as binary, and an attribute or a setting can make it either.
    fn fingerprint(&mut self, id: Oid) -> Result<Rc<Vec<Weights>>, String> {
        if let Some(found) = self.fingerprints.get(&id) {
            return Ok(found.clone());
        }
        let object = self.repo.find_object(id).map_err(|e| e.to_string())?;
        let mut found = vec![line_weights(&object.data, true)];
        if object.data.windows(2).any(|two| two == b"\r\n") {
            found.push(line_weights(&object.data, false));
        }
        // An eighth of an entry's size each.
        self.held += found.iter().map(Vec::len).sum::<usize>() / 8;
        let found = Rc::new(found);
        self.fingerprints.insert(id, found.clone());
        Ok(found)
    }

    /// The share of the larger file the two have in common, as git scores it: one
    /// score for each way git may take the two, without repeats.
    fn likeness(&mut self, lost: Oid, gained: Oid) -> Result<Rc<Vec<u64>>, String> {
        if let Some(known) = self.likeness.get(&(lost, gained)) {
            return Ok(known.clone());
        }
        self.may_go_on()?;
        self.held += 1;
        let larger = self.size(lost)?.max(self.size(gained)?);
        let mut scores = Vec::new();
        if lost == gained || larger > MAX_FINGERPRINT_BYTES {
            scores.push(MAX_SCORE);
        } else {
            let (lost, gained) = (self.fingerprint(lost)?, self.fingerprint(gained)?);
            for x in lost.iter() {
                scores.extend(gained.iter().map(|y| score_of(x, y, larger)));
            }
            scores.sort_unstable();
            scores.dedup();
        }
        let scores = Rc::new(scores);
        self.likeness.insert((lost, gained), scores.clone());
        Ok(scores)
    }

    /// Whether some file `side` gained could be the lost file at `path`.
    fn has_new_home(
        &mut self,
        (base, side): (Oid, Oid),
        candidates: &Candidates,
        path: &[u8],
        lost: Entry,
    ) -> Result<bool, String> {
        if candidates.exact.contains(&lost.identity()) {
            return Ok(true);
        }
        if !lost.is_file() {
            // Git renames symlinks and submodules on an exact match only.
            return Ok(false);
        }
        let key = (base, side, path.to_vec());
        if let Some(known) = self.resembled.get(&key) {
            return Ok(*known);
        }
        let mut found = false;
        for at in like_sized(candidates, self.size(lost.oid)?) {
            let gained = candidates.moves.gained[at].1.oid;
            if self.likeness(lost.oid, gained)?.iter().any(is_near) {
                found = true;
                break;
            }
        }
        self.resembled.insert(key, found);
        Ok(found)
    }

    /// The same merge over only the files a side added or removed, with the paths
    /// it then decides.
    fn rename_job(&mut self, walk: &Walk, base: Oid, a: Oid, b: Oid) -> Result<Renames, String> {
        let mut possible = false;
        for (at, side) in [a, b].into_iter().enumerate() {
            let mut sources = walk.gone_from_both.clone();
            for (path, gone_from_a) in &walk.changed_and_gone {
                if *gone_from_a == (at == 0) {
                    let entry = self
                        .entry_at(base, path)?
                        .ok_or("a file that was changed is not in the merge base")?;
                    sources.push((path.clone(), entry));
                }
            }
            if sources.is_empty() && walk.gone_dirs[at].is_empty() {
                continue;
            }
            let candidates = self.candidates(base, side)?;
            let (lost, gained) = (&candidates.moves.lost, &candidates.moves.gained);
            if lost.len().saturating_mul(gained.len()) > MAX_RENAME_MATRIX {
                return Ok(Renames::Git("more rename candidates than git compares"));
            }
            if candidates.copy_left {
                return Ok(Renames::Git("a copy beside a rename"));
            }
            for (path, entry) in lost {
                let mut dirs = walk.gone_dirs[at].iter();
                let inside =
                    dirs.any(|dir| path.starts_with(dir) && path.get(dir.len()) == Some(&b'/'));
                if inside && self.has_new_home((base, side), &candidates, path, *entry)? {
                    return Ok(Renames::Git("a renamed directory the other side added to"));
                }
            }
            sources.sort();
            sources.dedup();
            // By lost and by gained file: the scores met so far.
            let mut scores: HashSet<(bool, usize, u64, bool)> = HashSet::new();
            for (source, (path, entry)) in sources.iter().enumerate() {
                if !self.has_new_home((base, side), &candidates, path, *entry)? {
                    continue;
                }
                possible = true;
                if candidates.tied.contains(&entry.identity()) {
                    return Ok(Renames::Git("a tie between renames"));
                }
                let identity = entry.identity();
                let has_twin = candidates.exact.contains(&identity)
                    && !candidates.twinless.contains(&identity);
                if !entry.is_file() || has_twin {
                    continue;
                }
                // For a name that is not unique, git guesses where the file went
                // from where the identical files of its lost directory went, and
                // picks among several places by the order of a hash table. What
                // is left out of the job changes that order.
                if let Some(directory) = directory_of(path) {
                    if candidates.repeated.contains(file_name(path))
                        && candidates.exact_dirs.contains(directory)
                        && subtree(self.entry_at(side, directory)?).is_none()
                    {
                        return Ok(Renames::Git("a repeated name from a lost directory"));
                    }
                }
                for at in like_sized(&candidates, self.size(entry.oid)?) {
                    let (new_path, new) = &gained[at];
                    let named_alike = file_name(new_path) == file_name(path);
                    for score in self
                        .likeness(entry.oid, new.oid)?
                        .iter()
                        .filter(|s| is_near(s))
                    {
                        if !(scores.insert((true, source, *score, named_alike))
                            && scores.insert((false, at, *score, named_alike)))
                        {
                            return Ok(Renames::Git("a tie between renames"));
                        }
                    }
                }
            }
        }
        if !possible {
            return Ok(Renames::None);
        }
        let mut paths: BTreeSet<Vec<u8>> = BTreeSet::new();
        for side in [a, b] {
            let moves = self.moves(Some(base), Some(side), 0)?;
            let moved = moves.lost.iter().chain(&moves.gained);
            paths.extend(moved.map(|(path, _)| path.clone()));
        }
        if paths.len() > MAX_JOB_FILES {
            return Ok(Renames::Git("too many files were moved"));
        }
        let mut job = [None; 3];
        for (slot, root) in job.iter_mut().zip([base, a, b]) {
            *slot = self.pick(root, [base, a, b], &paths)?;
        }
        Ok(Renames::Possible(job, paths))
    }

    fn entry_at(&mut self, root: Oid, path: &[u8]) -> Result<Option<Entry>, String> {
        let mut at = Entry {
            mode: TREE,
            oid: root,
        };
        for part in path.split(|b| *b == b'/') {
            let Some(directory) = subtree(Some(at)) else {
                return Ok(None);
            };
            let tree = self.tree(Some(directory))?;
            match tree.binary_search_by(|(name, _)| (**name).cmp(part)) {
                Ok(found) => at = tree[found].1,
                Err(_) => return Ok(None),
            }
        }
        Ok(Some(at))
    }

    /// The tree of `root` cut down to `paths`.
    fn pick(
        &mut self,
        root: Oid,
        all_roots: [Oid; 3],
        paths: &BTreeSet<Vec<u8>>,
    ) -> Result<Option<Oid>, String> {
        let mut files: Vec<PathEntry> = Vec::new();
        let mut directories: BTreeSet<&[u8]> = BTreeSet::new();
        for path in paths {
            if let Some(entry) = leaf(self.entry_at(root, path)?) {
                files.push((path.clone(), entry));
            }
            let mut parent = &path[..];
            while let Some(slash) = parent.iter().rposition(|b| *b == b'/') {
                parent = &parent[..slash];
                if !directories.insert(parent) {
                    break;
                }
            }
        }
        // A directory a side still has must not look removed because the files that
        // keep it were left out. Nor may one all three have look unchanged on a
        // side that changed it: git reads those last, and so meets their files in
        // another order.
        for directory in directories {
            let mut found = [None; 3];
            for (slot, root) in found.iter_mut().zip(all_roots) {
                *slot = subtree(self.entry_at(root, directory)?);
            }
            let this = subtree(self.entry_at(root, directory)?);
            let ([Some(base), a, b], Some(this)) = (found, this) else {
                // A new directory holds only new files, and those are all here.
                continue;
            };
            if a.or(b).is_none() {
                continue;
            }
            let oid = if this != base && a.is_some() && b.is_some() {
                self.hash(gix::objs::Kind::Blob, DIR_CHANGED)?
            } else {
                self.repo.object_hash().empty_blob()
            };
            files.push((join(directory, DIR_WITNESS), Entry { mode: FILE, oid }));
        }
        self.nest(&files, 0)
    }

    fn nest(&mut self, files: &[PathEntry], from: usize) -> Result<Option<Oid>, String> {
        let mut entries: Vec<(Box<[u8]>, Entry)> = Vec::new();
        let mut below: BTreeMap<&[u8], Vec<PathEntry>> = BTreeMap::new();
        for file in files {
            let rest = &file.0[from..];
            match rest.iter().position(|b| *b == b'/') {
                Some(slash) => below.entry(&rest[..slash]).or_default().push(file.clone()),
                None => entries.push((rest.into(), file.1)),
            }
        }
        for (name, files) in below {
            if let Some(oid) = self.nest(&files, from + name.len() + 1)? {
                entries.push((name.into(), Entry { mode: TREE, oid }));
            }
        }
        self.make_tree(entries)
    }

    /// The merged tree, where every path is settled by which side changed it or
    /// by `merged`.
    fn merge_trees(
        &mut self,
        roots: [Option<Oid>; 3],
        at: &mut Vec<u8>,
        merged: &HashMap<Vec<u8>, Oid>,
    ) -> Result<Option<Oid>, String> {
        let trees = [
            self.tree(roots[0])?,
            self.tree(roots[1])?,
            self.tree(roots[2])?,
        ];
        let mut entries: Vec<(Box<[u8]>, Entry)> = Vec::new();
        for (name, [base, m, n]) in zip([&trees[0], &trees[1], &trees[2]]) {
            let entry = if m == base {
                n
            } else if n == base || m == n {
                m
            } else {
                let parent = at.len();
                at.extend_from_slice(name);
                let entry = if let (Some(m), Some(n)) = (leaf(m), leaf(n)) {
                    // At most one side left the base's mode, or both left it
                    // alike; the content is git's answer, or the side that
                    // changed it when the other changed only the mode.
                    let kept = |e: Entry| base.is_some_and(|b| b.mode == e.mode);
                    let same = |e: Entry| base.is_some_and(|b| b.oid == e.oid);
                    Some(Entry {
                        mode: if kept(m) { n.mode } else { m.mode },
                        oid: match merged.get(at.as_slice()) {
                            Some(oid) => *oid,
                            None if same(m) => n.oid,
                            None => m.oid,
                        },
                    })
                } else if let Some(oid) = merged.get(at.as_slice()) {
                    Some(Entry {
                        mode: FILE,
                        oid: *oid,
                    })
                } else if leaf(m).is_some() || leaf(n).is_some() {
                    return Err("a virtual base has a path nothing settled".into());
                } else {
                    at.push(b'/');
                    self.merge_trees([base, m, n].map(subtree), at, merged)?
                        .map(|oid| Entry { mode: TREE, oid })
                };
                at.truncate(parent);
                entry
            };
            entries.extend(entry.map(|entry| (name.into(), entry)));
        }
        self.make_tree(entries)
    }
}

/// Whether renames can change a merge.
enum Renames {
    None,
    /// They can, in a way only the whole merge settles, and why.
    Git(&'static str),
    /// They can, and this merge settles the paths beside it.
    Possible(Job, BTreeSet<Vec<u8>>),
}

impl Walk {
    /// One path that is a file wherever it exists, and differs in all three.
    fn file(&mut self, name: &[u8], base: Option<Entry>, a: Option<Entry>, b: Option<Entry>) {
        match (base, a, b) {
            (_, None, Some(_)) => self.changed_and_gone.push((name.to_vec(), true)),
            (_, Some(_), None) => self.changed_and_gone.push((name.to_vec(), false)),
            (_, Some(a), Some(b))
                if a.is_file() && b.is_file() && base.is_none_or(Entry::is_file) =>
            {
                match base {
                    // Git calls it a mode conflict when neither side kept the
                    // base's mode and they differ, which two kinds of file can
                    // only do with no base.
                    None if a.mode != b.mode => self.mode_conflict.push(name.to_vec()),
                    Some(base) if a.oid == b.oid || a.oid == base.oid || b.oid == base.oid => {}
                    _ => {
                        let plain = |entry: Entry| Entry {
                            mode: FILE,
                            ..entry
                        };
                        self.content.push(Content {
                            path: name.to_vec(),
                            base: base.map(plain),
                            a: plain(a),
                            b: plain(b),
                        });
                    }
                }
            }
            _ => {
                self.needs_git
                    .get_or_insert("a symlink or submodule both sides changed");
            }
        }
    }

    fn absorb(&mut self, name: &[u8], below: &Walk) {
        self.content.extend(below.content.iter().map(|c| Content {
            path: join(name, &c.path),
            ..c.clone()
        }));
        let changed = below.changed_and_gone.iter();
        self.changed_and_gone
            .extend(changed.map(|(p, side)| (join(name, p), *side)));
        let gone = below.gone_from_both.iter();
        self.gone_from_both
            .extend(gone.map(|(p, entry)| (join(name, p), *entry)));
        self.mode_conflict
            .extend(below.mode_conflict.iter().map(|p| join(name, p)));
        for (mine, theirs) in self.gone_dirs.iter_mut().zip(&below.gone_dirs) {
            mine.extend(theirs.iter().map(|p| join(name, p)));
        }
        self.needs_git = self.needs_git.or(below.needs_git);
    }
}

/// Three flat trees with one entry per collision, named by its number, so one
/// merge answers all of them.
pub(super) fn flat_trees(batch: &[(usize, &Content)]) -> [Vec<u8>; 3] {
    let mut numbered: Vec<(String, &Content)> = batch
        .iter()
        .map(|(id, content)| (flat_name(*id), *content))
        .collect();
    numbered.sort_by(|x, y| x.0.cmp(&y.0));
    let mut out = [Vec::new(), Vec::new(), Vec::new()];
    for (name, content) in &numbered {
        let sides = [content.base, Some(content.a), Some(content.b)];
        for (raw, entry) in out.iter_mut().zip(sides) {
            if let Some(entry) = entry {
                push_entry(raw, name.as_bytes(), entry);
            }
        }
    }
    out
}

/// The name [`flat_trees`] gives collision `id`.
pub(super) fn flat_name(id: usize) -> String {
    format!("{id:010}")
}

fn push_entry(raw: &mut Vec<u8>, name: &[u8], entry: Entry) {
    raw.extend_from_slice(format!("{:o} ", entry.mode).as_bytes());
    raw.extend_from_slice(name);
    raw.push(0);
    raw.extend_from_slice(entry.oid.as_slice());
}

/// The merge bases of every pair of `heads`, by index, lower first. `commits`
/// lists each commit before its parents.
///
/// A commit is a best common ancestor of two heads exactly when both reach it
/// and no child of it is reached by both: a common ancestor's own ancestors are
/// all common, so a path down from a better one would enter through such a child.
pub(super) fn merge_bases(
    commits: &[(Oid, Vec<Oid>)],
    heads: &[Oid],
) -> HashMap<(usize, usize), Vec<Oid>> {
    let words = heads.len().div_ceil(64);
    let index: HashMap<Oid, usize> = commits
        .iter()
        .enumerate()
        .map(|(at, (oid, _))| (*oid, at))
        .collect();
    let mut reached_by = vec![vec![0u64; words]; commits.len()];
    let mut children: Vec<Vec<usize>> = vec![Vec::new(); commits.len()];
    for (head, oid) in heads.iter().enumerate() {
        if let Some(&at) = index.get(oid) {
            reached_by[at][head / 64] |= 1 << (head % 64);
        }
    }
    let has = |bits: &[u64], head: usize| bits[head / 64] >> (head % 64) & 1 == 1;
    let mut out: HashMap<(usize, usize), Vec<Oid>> = HashMap::new();
    for (at, (oid, parents)) in commits.iter().enumerate() {
        let mine = reached_by[at].clone();
        for parent in parents.iter().filter_map(|p| index.get(p)) {
            for (to, from) in reached_by[*parent].iter_mut().zip(&mine) {
                *to |= from;
            }
            children[*parent].push(at);
        }
        if children[at].iter().any(|&child| reached_by[child] == mine) {
            continue;
        }
        for i in (0..heads.len()).filter(|&i| has(&mine, i)) {
            let mut through_a_child = vec![0u64; words];
            for &child in &children[at] {
                if has(&reached_by[child], i) {
                    for (to, from) in through_a_child.iter_mut().zip(&reached_by[child]) {
                        *to |= from;
                    }
                }
            }
            for j in (i + 1..heads.len()).filter(|&j| has(&mine, j)) {
                if !has(&through_a_child, j) {
                    out.entry((i, j)).or_default().push(*oid);
                }
            }
        }
    }
    out
}

fn parse_tree(mut data: &[u8], hash_len: usize) -> Option<Vec<(Box<[u8]>, Entry)>> {
    let mut entries: Vec<(Box<[u8]>, Entry)> = Vec::new();
    while !data.is_empty() {
        let space = data.iter().position(|b| *b == b' ')?;
        let nul = data.iter().position(|b| *b == 0)?;
        let mode = std::str::from_utf8(&data[..space]).ok()?;
        let mode = canonical(u32::from_str_radix(mode, 8).ok()?);
        let name = data.get(space + 1..nul)?;
        let end = nul + 1 + hash_len;
        let oid = Oid::try_from(data.get(nul + 1..end)?).ok()?;
        entries.push((name.into(), Entry { mode, oid }));
        data = &data[end..];
    }
    // By name alone, so a file and a directory of one name meet in a walk.
    entries.sort_by(|x, y| x.0.cmp(&y.0));
    // One name twice is a broken tree, and git says so.
    entries
        .windows(2)
        .all(|pair| pair[0].0 != pair[1].0)
        .then_some(entries)
}

/// A mode as git reads it: old trees hold others, such as 100664.
fn canonical(mode: u32) -> u32 {
    match mode & 0o170000 {
        0o100000 if mode & 0o100 != 0 => EXECUTABLE,
        0o100000 => FILE,
        0o120000 => 0o120000,
        TREE => TREE,
        _ => 0o160000,
    }
}

/// The entries of three trees side by side, by name.
fn zip<'t>(trees: [&'t Tree; 3]) -> Vec<(&'t [u8], [Option<Entry>; 3])> {
    let mut at = [0usize; 3];
    let mut out = Vec::with_capacity(trees[0].len().max(trees[1].len()));
    loop {
        let next = (0..3).filter_map(|k| trees[k].get(at[k]).map(|(name, _)| &**name));
        let Some(name) = next.min() else {
            return out;
        };
        let mut row = [None; 3];
        for k in 0..3 {
            if let Some((_, entry)) = trees[k].get(at[k]).filter(|(n, _)| **n == *name) {
                row[k] = Some(*entry);
                at[k] += 1;
            }
        }
        out.push((name, row));
    }
}

/// The directory a path is in, unless that is the root.
fn directory_of(path: &[u8]) -> Option<&[u8]> {
    let slash = path.iter().rposition(|b| *b == b'/')?;
    Some(&path[..slash])
}

fn file_name(path: &[u8]) -> &[u8] {
    path.rsplit(|b| *b == b'/').next().unwrap_or(path)
}

fn join(directory: &[u8], path: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(directory.len() + 1 + path.len());
    out.extend_from_slice(directory);
    out.push(b'/');
    out.extend_from_slice(path);
    out
}

/// Indexes of the gained files git would compare with a lost file of `size`:
/// it passes over a file less than half, or more than twice, as large.
fn like_sized(candidates: &Candidates, size: u64) -> Vec<usize> {
    let sizes = &candidates.gained_by_size;
    let from = sizes.partition_point(|(gained, _)| gained.saturating_mul(2) < size);
    sizes[from..]
        .iter()
        .take_while(|(gained, _)| *gained <= size.saturating_mul(2))
        .map(|(_, at)| *at)
        .collect()
}

/// The bytes in each distinct line of a file, by a hash of the line, ascending.
type Weights = Vec<(u32, u32)>;

/// Counts a file's lines, a line being cut every 64 bytes. This is `hash_chars` of
/// git's `diffcore-delta.c` to the letter, collisions included, since they count
/// towards a rename. Git leaves out a CR before a LF in what it takes for text.
fn line_weights(data: &[u8], is_text: bool) -> Weights {
    const HASHBASE: u32 = 107_927;
    let mut out = Weights::new();
    let (mut one, mut two, mut bytes) = (0u32, 0u32, 0u32);
    for (at, &byte) in data.iter().enumerate() {
        if is_text && byte == b'\r' && data.get(at + 1) == Some(&b'\n') {
            continue;
        }
        let old = one;
        one = (one << 7) ^ (two >> 25);
        two = (two << 7) ^ (old >> 25);
        one = one.wrapping_add(u32::from(byte));
        bytes += 1;
        if bytes == 64 || byte == b'\n' {
            out.push((one.wrapping_add(two.wrapping_mul(0x61)) % HASHBASE, bytes));
            (one, two, bytes) = (0, 0, 0);
        }
    }
    if bytes > 0 {
        out.push((one.wrapping_add(two.wrapping_mul(0x61)) % HASHBASE, bytes));
    }
    out.sort_unstable();
    out.dedup_by(|next, kept| {
        let same = next.0 == kept.0;
        if same {
            kept.1 += next.1;
        }
        same
    });
    out
}

/// Git's score for one file being the other renamed, out of [`MAX_SCORE`].
fn score_of(lost: &Weights, gained: &Weights, larger: u64) -> u64 {
    weight_in_common(lost, gained) * MAX_SCORE / larger.max(1)
}

/// Whether two files are near enough to be one renamed. Git wants half, and what
/// is well under that is no rename to it.
fn is_near(score: &u64) -> bool {
    score * 5 >= MAX_SCORE * 2
}

/// [`score_of`] two files that no attribute or setting says anything about.
#[cfg(test)]
pub(super) fn score(lost: &[u8], gained: &[u8]) -> u64 {
    // As `buffer_is_binary` tells.
    let weights = |data: &[u8]| line_weights(data, !data[..data.len().min(8000)].contains(&0));
    let larger = lost.len().max(gained.len()) as u64;
    score_of(&weights(lost), &weights(gained), larger)
}

fn weight_in_common(x: &[(u32, u32)], y: &[(u32, u32)]) -> u64 {
    let (mut i, mut j, mut common) = (0, 0, 0u64);
    while i < x.len() && j < y.len() {
        match x[i].0.cmp(&y[j].0) {
            std::cmp::Ordering::Less => i += 1,
            std::cmp::Ordering::Greater => j += 1,
            std::cmp::Ordering::Equal => {
                common += u64::from(x[i].1.min(y[j].1));
                i += 1;
                j += 1;
            }
        }
    }
    common
}
