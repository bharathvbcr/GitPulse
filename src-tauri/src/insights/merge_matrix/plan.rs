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
//!   a rename changes nothing, and none is looked for.
//! - Where they could matter, and a file that side gained is anything like the
//!   lost one, the pair is git's. Which file git would pair with which hangs on
//!   names, copies, ties and the order it meets files in, all over the tree, and
//!   none of that is worked out here. It is enough never to miss that a rename is
//!   possible ([`Planner::rename_possible`]).
//! - Anything else (a file against a directory, symlinks and submodules changed
//!   on both sides) is [`Plan::Git`]: git merges the whole pair.

use crate::engine::process::read_cancel;
use std::collections::{HashMap, HashSet};
use std::rc::Rc;
use std::time::Instant;

pub(super) type Oid = gix::ObjectId;
/// Merges each file asked for, or says which it could not.
type ResolveContents<'a> = dyn FnMut(&[Content]) -> Result<Vec<Option<Oid>>, String> + 'a;

const TREE: u32 = 0o040000;
const FILE: u32 = 0o100644;
const EXECUTABLE: u32 = 0o100755;

/// Most entries, of trees and of everything worked out from them, held at once:
/// some hundreds of megabytes. Past this the rest of the pairs go to git.
const MAX_HELD: usize = 6_000_000;
/// Longest list of paths kept for a directory. A longer one is put together again
/// from its parts: kept at every level above a file, paths took most of the memory.
const MAX_KEPT: usize = 64;
/// Deepest directory nesting walked.
const MAX_DEPTH: usize = 512;
/// A file larger than this is taken to resemble any file of like size.
const MAX_FINGERPRINT_BYTES: u64 = 8 << 20;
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
    /// Something in it only a merge of the whole pair settles.
    needs_git: bool,
}

/// Files one tree lacks and gained relative to another, by path.
#[derive(Default)]
struct Moves {
    lost: Vec<PathEntry>,
    gained: Vec<PathEntry>,
}

/// What one side gained, arranged for looking up where a lost file went. An empty
/// file is left out: it is never a rename to git's merge.
#[derive(Default)]
struct Gained {
    identities: HashSet<(u32, Oid)>,
    /// The size and content of each file, ascending.
    by_size: Vec<(u64, Oid)>,
}

/// How one pair is answered.
#[derive(Debug, Clone)]
pub(super) enum Plan {
    /// It conflicts in `conflicts` and in each of `content` git says does not
    /// merge; with none, it is clean.
    Parts {
        conflicts: Vec<Vec<u8>>,
        content: Vec<usize>,
    },
    /// Only a merge of the whole pair answers it.
    Git,
}

/// Plans pairs over one repository. Trees, walks, moves and similarities are
/// kept for its lifetime, which is one call.
pub(super) struct Planner {
    repo: gix::Repository,
    deadline: Instant,
    held: usize,
    trees: HashMap<Oid, Tree>,
    walks: HashMap<[Option<Oid>; 3], Rc<Walk>>,
    moves: HashMap<(Option<Oid>, Option<Oid>), Rc<Moves>>,
    gained: HashMap<(Oid, Oid), Rc<Gained>>,
    sizes: HashMap<Oid, u64>,
    fingerprints: HashMap<Oid, Rc<Vec<Weights>>>,
    likeness: HashMap<(Oid, Oid), bool>,
    resembled: HashMap<(Oid, Oid, Vec<u8>), bool>,
    /// Stand-ins for files of a virtual base whose content only git knows.
    undecided: HashSet<Oid>,
    /// Every file made for a virtual base, those included. The repository has none
    /// of them to read.
    made: HashSet<Oid>,
    content_ids: HashMap<Content, usize>,
    contents: Vec<Content>,
}

impl Planner {
    pub(super) fn new(repo: gix::Repository, deadline: Instant) -> Self {
        Self {
            repo,
            deadline,
            held: 0,
            trees: HashMap::new(),
            walks: HashMap::new(),
            moves: HashMap::new(),
            gained: HashMap::new(),
            sizes: HashMap::new(),
            fingerprints: HashMap::new(),
            likeness: HashMap::new(),
            resembled: HashMap::new(),
            undecided: HashSet::new(),
            made: HashSet::new(),
            content_ids: HashMap::new(),
            contents: Vec::new(),
        }
    }

    /// Every distinct collision found so far; [`Plan::Parts`] indexes it.
    pub(super) fn contents(&self) -> &[Content] {
        &self.contents
    }

    /// The root tree of a commit.
    pub(super) fn root(&self, commit: Oid) -> Result<Oid, String> {
        let commit = self.repo.find_commit(commit).map_err(|e| e.to_string())?;
        Ok(commit.tree_id().map_err(|e| e.to_string())?.detach())
    }

    /// Plans the merge of roots `a` and `b` over the root `base`.
    pub(super) fn plan(&mut self, base: Oid, a: Oid, b: Oid) -> Result<Plan, String> {
        let walk = self.walk([Some(base), Some(a), Some(b)], 0)?;
        if walk.needs_git || self.rename_possible(&walk, base, a, b)? {
            return Ok(Plan::Git);
        }
        let mut content = Vec::with_capacity(walk.content.len());
        for mut found in walk.content.iter().cloned() {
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
            .cloned()
            .collect();
        Ok(Plan::Parts { conflicts, content })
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
        resolve: &mut ResolveContents<'_>,
    ) -> Result<Option<Oid>, String> {
        let walk = self.walk([Some(base), Some(m), Some(n)], 0)?;
        if walk.needs_git
            || !walk.mode_conflict.is_empty()
            || self.rename_possible(&walk, base, m, n)?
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
        self.made.extend(merged.values());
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

    /// Names the tree of these entries, given in any order, and keeps it as if it
    /// had been read; none is no tree.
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
                // The merge bases conflict where the pair differs.
                walk.needs_git = true;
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
                    walk.needs_git = true;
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
        // The walk of two whole trees is this pair's alone.
        let paths = walk.paths();
        if depth > 0 && paths <= MAX_KEPT {
            self.held += paths;
            self.walks.insert(roots, walk.clone());
        }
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
        let paths = out.lost.len() + out.gained.len();
        let out = Rc::new(out);
        if paths <= MAX_KEPT {
            self.held += paths;
            self.moves.insert((from, to), out.clone());
        }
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

    fn gained(&mut self, base: Oid, side: Oid) -> Result<Rc<Gained>, String> {
        if let Some(found) = self.gained.get(&(base, side)) {
            return Ok(found.clone());
        }
        let moves = self.moves(Some(base), Some(side), 0)?;
        let empty = self.repo.object_hash().empty_blob();
        let mut out = Gained::default();
        for (_, entry) in moves.gained.iter().filter(|(_, entry)| entry.oid != empty) {
            if out.identities.insert(entry.identity()) && entry.is_file() {
                out.by_size.push((self.size(entry.oid)?, entry.oid));
            }
        }
        out.by_size.sort_unstable();
        let out = Rc::new(out);
        self.gained.insert((base, side), out.clone());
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

    /// Whether git could take `gained` for `lost` renamed, in any of the ways it may
    /// count the two.
    fn is_like(&mut self, lost: Oid, gained: Oid) -> Result<bool, String> {
        if let Some(known) = self.likeness.get(&(lost, gained)) {
            return Ok(*known);
        }
        self.may_go_on()?;
        self.held += 1;
        let larger = self.size(lost)?.max(self.size(gained)?);
        let like = if lost == gained || larger > MAX_FINGERPRINT_BYTES {
            true
        } else {
            let (lost, gained) = (self.fingerprint(lost)?, self.fingerprint(gained)?);
            let mut ways = lost.iter().flat_map(|x| gained.iter().map(move |y| (x, y)));
            ways.any(|(x, y)| is_near(score_of(x, y, larger)))
        };
        self.likeness.insert((lost, gained), like);
        Ok(like)
    }

    /// Whether some file `side` gained could be the lost file at `path`.
    fn has_new_home(
        &mut self,
        (base, side): (Oid, Oid),
        path: &[u8],
        lost: Entry,
    ) -> Result<bool, String> {
        let gained = self.gained(base, side)?;
        if gained.identities.contains(&lost.identity()) {
            return Ok(true);
        }
        if !lost.is_file() {
            // Git renames symlinks and submodules on an exact match only.
            return Ok(false);
        }
        if self.made.contains(&lost.oid) {
            // It cannot be compared, and a link or a submodule may be behind it, so
            // anything new will do.
            return Ok(!gained.identities.is_empty());
        }
        let key = (base, side, path.to_vec());
        if let Some(known) = self.resembled.get(&key) {
            return Ok(*known);
        }
        let mut found = false;
        for new in like_sized(&gained.by_size, self.size(lost.oid)?) {
            if self.is_like(lost.oid, new)? {
                found = true;
                break;
            }
        }
        self.resembled.insert(key, found);
        Ok(found)
    }

    /// Whether git could find a rename that has a say in this merge. It may be
    /// wrong in saying yes, which costs a merge of the whole pair, and never in
    /// saying no.
    fn rename_possible(&mut self, walk: &Walk, base: Oid, a: Oid, b: Oid) -> Result<bool, String> {
        for (at, side) in [a, b].into_iter().enumerate() {
            let mut lost = walk.gone_from_both.clone();
            for (path, gone_from_a) in &walk.changed_and_gone {
                if *gone_from_a == (at == 0) {
                    let entry = self
                        .entry_at(base, path)?
                        .ok_or("a file that was changed is not in the merge base")?;
                    lost.push((path.clone(), entry));
                }
            }
            if !walk.gone_dirs[at].is_empty() {
                let moves = self.moves(Some(base), Some(side), 0)?;
                let inside = |path: &[u8]| {
                    walk.gone_dirs[at].iter().any(|directory| {
                        path.starts_with(directory) && path.get(directory.len()) == Some(&b'/')
                    })
                };
                let below = moves.lost.iter().filter(|(path, _)| inside(path));
                lost.extend(below.cloned());
            }
            for (path, entry) in lost {
                if self.has_new_home((base, side), &path, entry)? {
                    return Ok(true);
                }
            }
        }
        Ok(false)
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

impl Walk {
    /// How many paths it lists.
    fn paths(&self) -> usize {
        let files = self.content.len() + self.changed_and_gone.len() + self.gone_from_both.len();
        let directories: usize = self.gone_dirs.iter().map(Vec::len).sum();
        files + self.mode_conflict.len() + directories
    }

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
            // A symlink or submodule both sides changed.
            _ => self.needs_git = true,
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
        self.needs_git |= below.needs_git;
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
fn zip(trees: [&Tree; 3]) -> Vec<(&[u8], [Option<Entry>; 3])> {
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

fn join(directory: &[u8], path: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(directory.len() + 1 + path.len());
    out.extend_from_slice(directory);
    out.push(b'/');
    out.extend_from_slice(path);
    out
}

/// The gained files git would compare with a lost file of `size`:
/// it passes over a file less than half, or more than twice, as large.
fn like_sized(sizes: &[(u64, Oid)], size: u64) -> Vec<Oid> {
    let from = sizes.partition_point(|(gained, _)| gained.saturating_mul(2) < size);
    sizes[from..]
        .iter()
        .take_while(|(gained, _)| *gained <= size.saturating_mul(2))
        .map(|(_, oid)| *oid)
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
    out.shrink_to_fit();
    out
}

/// Git's score for one file being the other renamed, out of [`MAX_SCORE`].
fn score_of(lost: &Weights, gained: &Weights, larger: u64) -> u64 {
    weight_in_common(lost, gained) * MAX_SCORE / larger.max(1)
}

/// Whether two files are near enough to be one renamed. Git wants half, and what
/// is well under that is no rename to it.
fn is_near(score: u64) -> bool {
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
