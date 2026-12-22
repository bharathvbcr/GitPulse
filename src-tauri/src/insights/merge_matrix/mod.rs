// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Merge verdicts for many pairs of commits at once.
//!
//! One `git merge-tree` of a large repository costs about a second of CPU, and
//! sixty worktrees make over a thousand pairs. [`answer`] compares the trees in
//! this process ([`plan`]) and asks git only about the files both sides of some
//! pair changed, each distinct one once, many to a merge. It answers with the
//! verdict and the paths `git merge-tree` would give, or not at all: a pair it
//! cannot vouch for is `None`, and the caller has git merge that pair whole.

mod plan;
#[cfg(test)]
mod plan_tests;
#[cfg(test)]
mod tests;

use crate::engine::git_cli::{git_captured_with_stdin_timeout, without_lazy_fetch};
use crate::engine::object_quarantine::{
    conflict_of, BatchAnswer, MergeCandidate, ObjectQuarantine,
};
use crate::engine::process::read_cancel::{self, CallerScope};
use crate::engine::process::{is_deferred_under_load, BoundedRun};
use crate::lru_map::LruMap;
use gix::objs::Write as _;
use plan::{Content, Job, Oid, Plan, Planner};
use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::{mpsc, Arc, Mutex, OnceLock, PoisonError};
use std::time::Instant;

/// Fewest pairs worth planning. Below this, merging each one is as quick.
pub(super) const MIN_PAIRS: usize = 16;

/// Most git processes one call runs at a time, and never more than the spawn gate
/// has slots for work of the caller's class.
const MAX_WORKERS: usize = 6;

/// Most commits read to find merge bases. A longer history is left to git.
const MAX_COMMITS: usize = 400_000;

/// Collisions, and rename jobs, put to one git process.
const CONTENT_BATCH: usize = 256;
const JOB_BATCH: usize = 8;

/// Times a batch is put to the spawn gate before it is given up.
const BATCH_TRIES: usize = 3;

/// New collisions gathered before they are handed out. Pairs come most
/// important first, so a deadline costs the later rounds and not every pair.
const ROUND: usize = 2048;

/// Collisions whose verdict is remembered between calls. A key is a hash, so
/// this holds a few megabytes at most.
const MERGES_CACHE_CAP: usize = 100_000;

/// Whether each collision merges, by [`collision_key`]. The answer is a function
/// of the key, so it never goes stale, and a call cut off by its deadline
/// leaves the next one less to do.
static MERGES: OnceLock<Mutex<LruMap<Oid, bool>>> = OnceLock::new();

fn merges_cache() -> &'static Mutex<LruMap<Oid, bool>> {
    MERGES.get_or_init(|| Mutex::new(LruMap::new(MERGES_CACHE_CAP)))
}

/// Forgets every remembered collision, so that a benchmark measures a first call.
#[cfg(test)]
pub(super) fn forget() {
    merges_cache()
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .clear();
}

/// What git's `merge` attribute says about a path.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum MergeAttribute {
    /// Not set: git's text merge, the one a flat name gets as well.
    Text,
    /// Unset, as `binary` does: two different changes always conflict.
    Never,
    /// A driver of the repository's choosing.
    Driver,
}

/// Verdicts for `pairs` of commit names, in order. `None` is a pair git has to
/// merge whole, for whatever reason; it is never a verdict. An error is why none
/// of them has one.
pub(super) fn answer(
    repo: &Path,
    pairs: &[(&str, &str)],
    deadline: Instant,
) -> Result<Vec<Option<MergeCandidate>>, String> {
    without_lazy_fetch(|| Call::start(repo, pairs, deadline)?.run(pairs))
}

/// One call's repository, history and scratch object directory.
struct Call<'r> {
    repo: &'r Path,
    deadline: Instant,
    planner: Planner,
    quarantine: Arc<ObjectQuarantine>,
    store: gix::odb::loose::Store,
    heads: HashMap<String, usize>,
    head_ids: Vec<Oid>,
    merge_bases: HashMap<(usize, usize), Vec<Oid>>,
    virtual_bases: HashMap<(Oid, Oid), Option<Oid>>,
    attributes: HashMap<Vec<u8>, MergeAttribute>,
    /// Part of every remembered answer: what [`settings`] gave.
    cache_scope: Vec<u8>,
}

/// Work handed to a git process.
enum Batch {
    Contents([Oid; 3], Vec<usize>),
    Jobs(Vec<(usize, Job)>),
}

/// What the processes have answered. A number that is missing was not.
#[derive(Default)]
struct Answers {
    merges: HashMap<usize, bool>,
    jobs: HashMap<usize, Vec<Vec<u8>>>,
    /// A batch of collisions failed, as each does on a git older than 2.45,
    /// which merges commits only. Planning more pairs would waste their time.
    failed: bool,
}

impl<'r> Call<'r> {
    fn start(repo: &'r Path, pairs: &[(&str, &str)], deadline: Instant) -> Result<Self, String> {
        let git = crate::engine::gix_pool::open_unaltered_repo(repo, "gix merge-tree")
            .map_err(|e| e.into_message())?
            .ok_or("this repository is not one to read in process")?;
        if git.workdir().is_none() {
            return Err("a bare repository keeps its attributes somewhere else".into());
        }
        let cache_scope = settings(repo, deadline)?;
        if let Some(value) = setting(&cache_scope, "merge.renormalize") {
            if !matches!(
                &value.to_ascii_lowercase()[..],
                b"false" | b"no" | b"off" | b"0" | b""
            ) {
                return Err("merge.renormalize rewrites files before they are compared".into());
            }
        }
        if setting(&cache_scope, "merge.default").is_some() {
            return Err("merge.default names a driver, which may read the path".into());
        }
        let rename_limit_set = ["merge.renamelimit", "diff.renamelimit"]
            .iter()
            .any(|name| setting(&cache_scope, name).is_some());

        let mut heads: HashMap<String, usize> = HashMap::new();
        let mut head_ids = Vec::new();
        for name in pairs.iter().flat_map(|(a, b)| [*a, *b]) {
            if !heads.contains_key(name) {
                let id = Oid::from_hex(name.as_bytes()).map_err(|e| e.to_string())?;
                heads.insert(name.to_string(), head_ids.len());
                head_ids.push(id);
            }
        }
        let commits = history(repo, &head_ids, deadline)?;
        let merge_bases = plan::merge_bases(&commits, &head_ids);
        let quarantine = ObjectQuarantine::new(repo).map_err(|e| e.to_string())?;
        let store = gix::odb::loose::Store::at(quarantine.path(), git.object_hash());
        // Rename jobs and flat trees may name either of these.
        store
            .write_buf(gix::objs::Kind::Tree, b"")
            .and_then(|_| store.write_buf(gix::objs::Kind::Blob, b""))
            .and_then(|_| store.write_buf(gix::objs::Kind::Blob, plan::DIR_CHANGED))
            .map_err(|e| e.to_string())?;
        Ok(Self {
            repo,
            deadline,
            planner: Planner::new(git, deadline, rename_limit_set),
            quarantine: Arc::new(quarantine),
            store,
            heads,
            head_ids,
            merge_bases,
            virtual_bases: HashMap::new(),
            attributes: HashMap::new(),
            cache_scope,
        })
    }

    fn run(&mut self, pairs: &[(&str, &str)]) -> Result<Vec<Option<MergeCandidate>>, String> {
        let workers = crate::engine::process::class_slots().min(MAX_WORKERS);
        let caller = CallerScope::capture();
        let answers: Mutex<Answers> = Mutex::default();
        let (repo, deadline) = (self.repo, self.deadline);
        let scratch = self.quarantine.clone();
        let empty = Oid::empty_tree(self.head_ids[0].kind());
        let (send, receive) = mpsc::channel::<Batch>();
        let receive = Mutex::new(receive);

        let plans = std::thread::scope(|scope| {
            for _ in 0..workers {
                scope.spawn(|| {
                    caller.run(|| {
                        without_lazy_fetch(|| loop {
                            let next = receive
                                .lock()
                                .unwrap_or_else(PoisonError::into_inner)
                                .recv();
                            let Ok(batch) = next else { return };
                            if Instant::now() < deadline {
                                merge_batch(repo, &scratch, batch, empty, deadline, &answers);
                            }
                        })
                    })
                });
            }
            let plans = self.plan_all(pairs, &send, &answers);
            // Closes the queue: each worker leaves once it is empty.
            drop(send);
            plans
        });

        let answers = answers.into_inner().unwrap_or_else(PoisonError::into_inner);
        self.remember(&answers);
        Ok(plans
            .into_iter()
            .map(|planned| self.verdict(planned?, &answers))
            .collect())
    }

    /// Plans every pair, handing out what git has to answer as it goes.
    fn plan_all(
        &mut self,
        pairs: &[(&str, &str)],
        send: &mpsc::Sender<Batch>,
        answers: &Mutex<Answers>,
    ) -> Vec<Option<Planned>> {
        let mut plans = Vec::with_capacity(pairs.len());
        let (mut contents_sent, mut jobs_sent) = (0, 0);
        for (at, (a, b)) in pairs.iter().enumerate() {
            let failed = answers
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .failed;
            let stopped = failed
                || Instant::now() >= self.deadline
                || read_cancel::current().is_some_and(|cancel| cancel.is_cancelled());
            plans.push(if stopped {
                None
            } else {
                self.plan(self.heads[*a], self.heads[*b]).ok().flatten()
            });
            let last = at + 1 == pairs.len();
            if last || self.planner.contents().len() - contents_sent >= ROUND {
                let handed = self.hand_out(contents_sent, jobs_sent, send, answers);
                (contents_sent, jobs_sent) =
                    (self.planner.contents().len(), self.planner.jobs().len());
                if handed.is_err() {
                    // What was not handed out has no answer, so its pairs have
                    // no verdict either.
                    plans.resize(pairs.len(), None);
                    break;
                }
            }
        }
        plans
    }

    fn plan(&mut self, a: usize, b: usize) -> Result<Option<Planned>, String> {
        if self.head_ids[a] == self.head_ids[b] {
            let tree = self.planner.root(self.head_ids[a])?;
            return Ok(Some(Planned::Contained(tree)));
        }
        let bases = self.merge_bases.get(&(a.min(b), a.max(b)));
        let Some(bases) = bases.cloned() else {
            return Ok(Some(Planned::Unrelated));
        };
        for (inside, other) in [(a, b), (b, a)] {
            if bases.contains(&self.head_ids[inside]) {
                let tree = self.planner.root(self.head_ids[other])?;
                return Ok(Some(Planned::Contained(tree)));
            }
        }
        let Some(base) = self.base_root(&bases)? else {
            return Ok(None);
        };
        let (a, b) = (
            self.planner.root(self.head_ids[a])?,
            self.planner.root(self.head_ids[b])?,
        );
        Ok(match self.planner.plan(base, a, b)? {
            Plan::Git(_reason) => None,
            Plan::Parts {
                conflicts,
                content,
                job,
            } => Some(Planned::Parts {
                conflicts,
                content,
                job,
            }),
        })
    }

    /// The root tree of a pair's merge base, or of the one git would make of two
    /// merge bases. `None`: only git can tell.
    fn base_root(&mut self, bases: &[Oid]) -> Result<Option<Oid>, String> {
        let mut roots = Vec::with_capacity(bases.len());
        for base in bases {
            roots.push(self.planner.root(*base)?);
        }
        roots.sort_unstable();
        roots.dedup();
        match (&roots[..], bases) {
            ([root], _) => Ok(Some(*root)),
            ([m, n], [one, two]) => {
                let key = (*one.min(two), *one.max(two));
                if let Some(known) = self.virtual_bases.get(&key) {
                    return Ok(*known);
                }
                let made = self.make_virtual_base(key, (*m, *n))?;
                self.virtual_bases.insert(key, made);
                Ok(made)
            }
            _ => Ok(None),
        }
    }

    fn make_virtual_base(
        &mut self,
        (one, two): (Oid, Oid),
        (m, n): (Oid, Oid),
    ) -> Result<Option<Oid>, String> {
        // What was read of the history may stop above this one.
        let names = [one.to_string(), two.to_string()];
        let args = ["merge-base", "--all", &names[0], &names[1]];
        let below = ask(self.repo, &args, b"", self.deadline)?;
        let below = String::from_utf8_lossy(&below.stdout).into_owned();
        let mut below = below.lines();
        let (Some(base), None) = (below.next(), below.next()) else {
            return Ok(None);
        };
        let base = Oid::from_hex(base.as_bytes()).map_err(|e| e.to_string())?;
        let base = self.planner.root(base)?;
        let Self {
            planner,
            repo,
            deadline,
            store,
            quarantine,
            attributes,
            ..
        } = self;
        planner.virtual_base(base, m, n, &mut |contents| {
            let all = contents.iter().enumerate();
            read_attributes(repo, quarantine, all, attributes, *deadline)?;
            let numbered: Vec<(usize, &Content)> = contents
                .iter()
                .enumerate()
                .filter(|(id, c)| attribute_of(attributes, *id, &c.path) == MergeAttribute::Text)
                .collect();
            let mut merged = vec![None; contents.len()];
            if numbered.is_empty() {
                return Ok(merged);
            }
            let job = write_flat_trees(store, &numbered)?;
            let answers = quarantine
                .merge_trees(repo, &[job], false, *deadline)
                .map_err(|e| e.to_string())?;
            let [answer] = &answers[..] else {
                return Err("git answered another number of merges than it was asked".into());
            };
            let conflicted: HashSet<&[u8]> = answer.paths.iter().map(Vec::as_slice).collect();
            let files = quarantine
                .list_tree(repo, &answer.tree, *deadline)
                .map_err(|e| e.to_string())?;
            for (id, _) in numbered {
                let name = plan::flat_name(id);
                if !conflicted.contains(name.as_bytes()) {
                    let oid = files.get(&name).ok_or("a merged file is missing")?;
                    merged[id] = Some(Oid::from_hex(oid.as_bytes()).map_err(|e| e.to_string())?);
                }
            }
            Ok(merged)
        })
    }

    /// Sends every collision and job numbered past what was already sent.
    fn hand_out(
        &mut self,
        contents_from: usize,
        jobs_from: usize,
        send: &mpsc::Sender<Batch>,
        answers: &Mutex<Answers>,
    ) -> Result<(), String> {
        for (id, raw) in self.planner.take_trees() {
            let written = self
                .store
                .write_buf(gix::objs::Kind::Tree, &raw)
                .map_err(|e| e.to_string())?;
            if written != id {
                return Err("a tree was written under another name".into());
            }
        }
        let gone = |_| "every merge worker stopped".to_string();
        let jobs: Vec<(usize, Job)> = self.planner.jobs()[jobs_from..]
            .iter()
            .enumerate()
            .map(|(at, job)| (jobs_from + at, *job))
            .collect();
        for batch in jobs.chunks(JOB_BATCH) {
            send.send(Batch::Jobs(batch.to_vec())).map_err(gone)?;
        }

        let contents = &self.planner.contents()[contents_from..];
        let numbered = contents
            .iter()
            .enumerate()
            .map(|(at, content)| (contents_from + at, content));
        read_attributes(
            self.repo,
            &self.quarantine,
            numbered,
            &mut self.attributes,
            self.deadline,
        )?;
        let mut ask: Vec<(usize, &Content)> = Vec::new();
        {
            let mut known = answers.lock().unwrap_or_else(PoisonError::into_inner);
            let mut cache = merges_cache()
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            for (at, content) in contents.iter().enumerate() {
                let id = contents_from + at;
                match attribute_of(&self.attributes, id, &content.path) {
                    MergeAttribute::Never => {
                        known.merges.insert(id, false);
                    }
                    MergeAttribute::Text => {
                        match cache.get(&collision_key(&self.cache_scope, content)?) {
                            Some(merges) => {
                                known.merges.insert(id, *merges);
                            }
                            None => ask.push((id, content)),
                        }
                    }
                    // Left unanswered, so its pairs are git's.
                    MergeAttribute::Driver => {}
                }
            }
        }
        // One file's versions together: git keeps what it last unpacked.
        ask.sort_by(|x, y| x.1.cmp(y.1));
        for batch in ask.chunks(CONTENT_BATCH) {
            let trees = write_flat_trees(&self.store, batch)?;
            let ids = batch.iter().map(|(id, _)| *id).collect();
            send.send(Batch::Contents(trees, ids)).map_err(gone)?;
        }
        Ok(())
    }

    fn remember(&self, answers: &Answers) {
        let mut cache = merges_cache()
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        for (id, merges) in &answers.merges {
            let content = &self.planner.contents()[*id];
            if attribute_of(&self.attributes, *id, &content.path) == MergeAttribute::Text {
                if let Ok(key) = collision_key(&self.cache_scope, content) {
                    cache.insert(key, *merges);
                }
            }
        }
    }

    /// `None` when any part of the pair went unanswered.
    fn verdict(&self, planned: Planned, answers: &Answers) -> Option<MergeCandidate> {
        match planned {
            Planned::Unrelated => Some(MergeCandidate::Unknown {
                reason: "refusing to merge unrelated histories".to_string(),
            }),
            Planned::Contained(tree) => Some(MergeCandidate::Clean {
                tree: tree.to_string(),
            }),
            Planned::Parts {
                conflicts,
                content,
                job,
            } => {
                let mut paths = conflicts;
                for id in content {
                    if !*answers.merges.get(&id)? {
                        paths.push(self.planner.contents()[id].path.clone());
                    }
                }
                if let Some(job) = job {
                    paths.extend(answers.jobs.get(&job)?.iter().cloned());
                }
                // In the order of git's index, as git lists them.
                paths.sort_unstable();
                paths.dedup();
                Some(if paths.is_empty() {
                    MergeCandidate::Clean {
                        tree: String::new(),
                    }
                } else {
                    conflict_of(&paths)
                })
            }
        }
    }
}

/// How a pair's verdict is put together.
#[derive(Clone)]
enum Planned {
    /// Nothing in common: git refuses to merge the two.
    Unrelated,
    /// One commit contains the other; merging gives the later one's tree.
    Contained(Oid),
    Parts {
        conflicts: Vec<Vec<u8>>,
        content: Vec<usize>,
        job: Option<usize>,
    },
}

/// Runs one batch. A failure leaves its numbers unanswered.
fn merge_batch(
    repo: &Path,
    scratch: &ObjectQuarantine,
    batch: Batch,
    empty: Oid,
    deadline: Instant,
    answers: &Mutex<Answers>,
) {
    #[cfg(test)]
    super::merge_conflicts::note_merge_tree_execution();
    let merge = |merges: &[[Oid; 3]], renames| {
        let mut tries = 0;
        loop {
            tries += 1;
            match scratch.merge_trees(repo, merges, renames, deadline) {
                // The gate asks for patience, and the work is already planned.
                Err(e) if tries < BATCH_TRIES && is_deferred_under_load(&e.to_string()) => {}
                answered => return answered,
            }
        }
    };
    match batch {
        Batch::Contents(trees, ids) => {
            let answered = merge(&[trees], false);
            let mut answers = answers.lock().unwrap_or_else(PoisonError::into_inner);
            match answered.as_deref() {
                Ok([answer]) => match collisions_that_merge(&ids, answer) {
                    Some(found) => answers.merges.extend(found),
                    None => answers.failed = true,
                },
                _ => answers.failed = true,
            }
        }
        Batch::Jobs(jobs) => {
            let trees: Vec<[Oid; 3]> = jobs
                .iter()
                .map(|(_, job)| job.map(|tree| tree.unwrap_or(empty)))
                .collect();
            let Ok(answered) = merge(&trees, true) else {
                return;
            };
            if answered.len() != jobs.len() {
                return;
            }
            let mut answers = answers.lock().unwrap_or_else(PoisonError::into_inner);
            for (((id, _), answer), [_, ours, theirs]) in jobs.into_iter().zip(answered).zip(trees)
            {
                // A conflict that names no path is one git has to explain.
                if answer.clean == answer.paths.is_empty()
                    && !names_a_side(&answer.paths, [ours, theirs])
                {
                    answers.jobs.insert(id, answer.paths);
                }
            }
        }
    }
}

/// Whether each collision of a batch merges. `None` when git's answer names
/// something else, or a conflict without saying where.
fn collisions_that_merge(ids: &[usize], answer: &BatchAnswer) -> Option<Vec<(usize, bool)>> {
    let conflicted: HashSet<&[u8]> = answer.paths.iter().map(Vec::as_slice).collect();
    let found: Vec<(usize, bool)> = ids
        .iter()
        .map(|&id| (id, !conflicted.contains(plan::flat_name(id).as_bytes())))
        .collect();
    let named = found.iter().filter(|(_, merges)| !merges).count();
    (answer.clean == conflicted.is_empty() && named == conflicted.len()).then_some(found)
}

/// Whether a path carries the name of a side. Git moves a file out of a
/// directory's way to `name~<side>`, and the sides of a job are trees, where the
/// whole merge would name the commits.
fn names_a_side(paths: &[Vec<u8>], sides: [Oid; 2]) -> bool {
    let marks = sides.map(|side| format!("~{side}").into_bytes());
    paths.iter().any(|path| {
        marks
            .iter()
            .any(|mark| path.windows(mark.len()).any(|part| part == &mark[..]))
    })
}

fn write_flat_trees(
    store: &gix::odb::loose::Store,
    batch: &[(usize, &Content)],
) -> Result<[Oid; 3], String> {
    let [base, a, b] = plan::flat_trees(batch);
    let write = |raw: &[u8]| {
        store
            .write_buf(gix::objs::Kind::Tree, raw)
            .map_err(|e| e.to_string())
    };
    Ok([write(&base)?, write(&a)?, write(&b)?])
}

fn collision_key(scope: &[u8], content: &Content) -> Result<Oid, String> {
    let mut key = scope.to_vec();
    for entry in [content.base, Some(content.a), Some(content.b)] {
        match entry {
            Some(entry) => key.extend_from_slice(entry.oid.as_slice()),
            None => key.push(b'-'),
        }
        key.push(0);
    }
    gix::objs::compute_hash(content.a.oid.kind(), gix::objs::Kind::Blob, &key)
        .map_err(|e| e.to_string())
}

/// Every setting that can change what a merge does, as `git config -z` lists them.
/// Git is asked, and not this process's own reader: a git may be built to keep the
/// system's settings in a place of its own.
pub(super) fn settings(repo: &Path, deadline: Instant) -> Result<Vec<u8>, String> {
    let wanted = r"^(merge|diff|attr)\.|^core\.(attributesfile|ignorecase)$";
    let run = ask(
        repo,
        &["config", "-z", "--get-regexp", wanted],
        b"",
        deadline,
    )?;
    match run.status_code {
        // 1 is "none of these is set".
        0 | 1 => Ok(run.stdout),
        code => Err(format!("git config ended with {code}")),
    }
}

/// The value in force of the setting `name`, in lower case, among [`settings`].
/// One that is named without a value is `true`.
pub(super) fn setting<'s>(settings: &'s [u8], name: &str) -> Option<&'s [u8]> {
    let entries = settings
        .split(|b| *b == 0)
        .filter(|entry| !entry.is_empty());
    entries.rev().find_map(|entry| {
        let rest = entry.strip_prefix(name.as_bytes())?;
        match rest.split_first() {
            None => Some(&b"true"[..]),
            Some((b'\n', value)) => Some(value),
            Some(_) => None,
        }
    })
}

/// Runs git in the time left. Its whole output is there, or this is an error; the
/// caller reads the exit status.
fn ask(repo: &Path, args: &[&str], stdin: &[u8], deadline: Instant) -> Result<BoundedRun, String> {
    let left = deadline.saturating_duration_since(Instant::now());
    git_captured_with_stdin_timeout(repo, args, stdin, left)
        .and_then(|run| run.require_complete("git"))
        .map_err(|e| e.into_message())
}

/// Every commit any of `heads` reaches down to their nearest common ancestor,
/// each before its parents. Every merge base two of them can have is among
/// those: whatever lies below that ancestor is reached through it, so it is not
/// a best one.
fn history(repo: &Path, heads: &[Oid], deadline: Instant) -> Result<Vec<(Oid, Vec<Oid>)>, String> {
    let names: Vec<String> = heads.iter().map(ToString::to_string).collect();
    let mut stdin = names.join("\n");
    let mut args = vec!["merge-base", "--octopus"];
    args.extend(names.iter().map(String::as_str));
    let common = ask(repo, &args, b"", deadline)?;
    // Exit 1 is "none": the histories are unrelated and all of them is read.
    let common = String::from_utf8_lossy(&common.stdout).trim().to_string();
    if let Ok(common) = Oid::from_hex(common.as_bytes()) {
        stdin.push_str(&format!("\n^{common}^@"));
    }
    stdin.push('\n');
    let most = format!("--max-count={}", MAX_COMMITS + 1);
    let args = ["rev-list", "--parents", "--topo-order", &most, "--stdin"];
    let run = ask(repo, &args, stdin.as_bytes(), deadline)?;
    if !run.success {
        return Err("git rev-list failed".into());
    }
    let mut commits = Vec::new();
    for line in String::from_utf8_lossy(&run.stdout).lines() {
        let mut ids = line.split(' ').map(|id| Oid::from_hex(id.as_bytes()));
        let commit = ids.next().and_then(Result::ok);
        let commit = commit.ok_or("git rev-list gave a line that is not a commit")?;
        let parents: Result<Vec<Oid>, _> = ids.collect();
        commits.push((commit, parents.map_err(|e| e.to_string())?));
    }
    if commits.len() > MAX_COMMITS {
        return Err("the history is too long to read in one call".into());
    }
    Ok(commits)
}

/// The `merge` attribute of `path`, and of the flat name that stands in for it
/// when the two are not alike: a pattern may match either.
fn attribute_of(
    known: &HashMap<Vec<u8>, MergeAttribute>,
    id: usize,
    path: &[u8],
) -> MergeAttribute {
    match known.get(path) {
        Some(MergeAttribute::Never) => MergeAttribute::Never,
        Some(MergeAttribute::Text) => known
            .get(plan::flat_name(id).as_bytes())
            .copied()
            .filter(|flat| *flat == MergeAttribute::Text)
            .unwrap_or(MergeAttribute::Driver),
        Some(MergeAttribute::Driver) | None => MergeAttribute::Driver,
    }
}

/// Adds the `merge` attribute of every numbered collision's path, and of its flat
/// name, to `known`. Git reads them from the files a merge reads them from: those
/// in the working tree, and never from the index, which a merge does not consult.
fn read_attributes<'c>(
    repo: &Path,
    quarantine: &ObjectQuarantine,
    collisions: impl Iterator<Item = (usize, &'c Content)>,
    known: &mut HashMap<Vec<u8>, MergeAttribute>,
    deadline: Instant,
) -> Result<(), String> {
    let mut wanted: Vec<Vec<u8>> = collisions
        .flat_map(|(id, content)| [content.path.clone(), plan::flat_name(id).into_bytes()])
        .filter(|path| !known.contains_key(path))
        .collect();
    wanted.sort_unstable();
    wanted.dedup();
    if wanted.is_empty() {
        return Ok(());
    }
    let mut stdin = Vec::new();
    for path in &wanted {
        stdin.extend_from_slice(path);
        stdin.push(0);
    }
    let args = ["check-attr", "-z", "--stdin", "merge"];
    let run = quarantine
        .run_without_index(repo, &args, &stdin, deadline)
        .map_err(|e| e.to_string())?;
    let fields: Vec<&[u8]> = run.stdout.split(|b| *b == 0).collect();
    // `<path> NUL merge NUL <value> NUL`, for each path in the order asked.
    if !run.success || fields.len() != wanted.len() * 3 + 1 {
        return Err("git check-attr did not answer for every path".into());
    }
    for (path, row) in wanted.into_iter().zip(fields.chunks_exact(3)) {
        if row[0] != path {
            return Err("git check-attr answered for another path".into());
        }
        let value = match row[2] {
            b"unspecified" => MergeAttribute::Text,
            b"unset" => MergeAttribute::Never,
            _ => MergeAttribute::Driver,
        };
        known.insert(path, value);
    }
    Ok(())
}
