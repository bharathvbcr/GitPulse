// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Going back to an op snapshot.
//!
//! Everything that can stop it is asked first, and every command it may run is
//! judged as it will run, before the first change. Then what was checked is
//! read again. The order after that keeps each step reversible: `HEAD` is
//! detached at the snapshot's commit, which git refuses as a whole; the refs
//! move in one transaction; the branch is checked out; the stash is applied. A
//! step that fails is taken back.
//!
//! No branch moves under a worktree that has it, no protected or locked-in one
//! moves at all, and what does move or go keeps a backup. Only the first step
//! may discard files, and only those a person agreed to: taking back never
//! does, so it leaves what somebody wrote in the meantime and says so.

use super::*;

/// The commands of one undo, each `None` when it is not needed.
#[derive(Default)]
struct Steps {
    /// Checks out the snapshot's commit, without a branch.
    detach: Option<HostCommand>,
    /// Moves, creates and deletes the refs.
    refs: Option<HostCommand>,
    /// Checks out the snapshot's branch, which is at that commit by then.
    attach: Option<HostCommand>,
    stash: Option<HostCommand>,
    /// `detach` without discarding anything, for the way back. `None` when
    /// `detach` discards nothing itself.
    leave: Option<HostCommand>,
    /// Back to what was checked out before the undo.
    back: Option<HostCommand>,
}

impl Steps {
    fn all(&self) -> impl Iterator<Item = &HostCommand> + '_ {
        [
            &self.detach,
            &self.refs,
            &self.attach,
            &self.stash,
            &self.leave,
            &self.back,
        ]
        .into_iter()
        .flatten()
    }
}

/// Where `HEAD` is: its branch, unless it is detached, and its commit.
#[derive(Clone, PartialEq, Eq)]
struct Head {
    symbolic: Option<String>,
    oid: Option<String>,
}

impl Head {
    fn read(repo: &Path) -> Result<Self, CommandError> {
        Ok(Self {
            symbolic: read_head_symbolic_ref(repo)?,
            oid: read_head_oid(repo)?,
        })
    }

    fn branch(&self) -> Option<&str> {
        self.symbolic.as_deref()?.strip_prefix("refs/heads/")
    }

    /// The line that checks this out again. `None` for a branch with no commit.
    fn checkout(&self) -> Option<HostCommand> {
        let oid = self.oid.as_deref()?;
        match (&self.symbolic, self.branch()) {
            (Some(_), Some(branch)) => Some(attach_command(branch)),
            (Some(_), None) => None,
            (None, _) => Some(HostCommand::git(["switch", "--detach"]).oid(oid)),
        }
    }
}

fn attach_command(branch: &str) -> HostCommand {
    HostCommand::git(["switch", "--no-guess"]).reference(branch)
}

/// Runs a `git switch` to `to`. It exits with the status of the repository's
/// `post-checkout` hook, so a failure counts only if `HEAD` did not get there.
fn switch(repo: &Path, command: &HostCommand, to: &Head) -> Result<(), CommandError> {
    let there_already = Head::read(repo)? == *to;
    match git_text(repo, &command.args()) {
        Ok(_) => Ok(()),
        Err(_) if !there_already && Head::read(repo)? == *to => Ok(()),
        Err(error) => Err(error),
    }
}

/// What an undo was checked against. Asking the gate can take a while, so it is
/// read again right before the first change.
#[derive(PartialEq)]
struct Ground {
    head: Head,
    /// The branches other worktrees have, and where.
    elsewhere: HashMap<String, String>,
    /// Each changed file, its size and when it was written.
    changed: Vec<(String, u64, Option<std::time::SystemTime>)>,
}

impl Ground {
    fn read(repo: &Path) -> Result<Self, CommandError> {
        let listed = git_text(
            repo,
            &["status", "--porcelain=v1", "-z", "-u", "--no-renames"],
        )?;
        let changed = listed
            .split('\0')
            .filter_map(|line| Some((line, line.get(3..)?)))
            .filter(|(_, path)| !path.is_empty() && !path.starts_with(".devcouncil/"))
            .map(|(line, path)| {
                let found = std::fs::symlink_metadata(repo.join(path)).ok();
                (
                    line.to_string(),
                    found.as_ref().map_or(0, std::fs::Metadata::len),
                    found.and_then(|found| found.modified().ok()),
                )
            })
            .collect();
        Ok(Self {
            head: Head::read(repo)?,
            elsewhere: checked_out_elsewhere(repo)?,
            changed,
        })
    }

    /// Whether `now` has the same checkout, and changes in the same files. The
    /// ones a person agreed to lose may be gone.
    fn is_back(&self, now: &Self, may_be_gone: bool) -> bool {
        let listed = |ground: &Self| -> HashSet<String> {
            ground
                .changed
                .iter()
                .map(|(line, ..)| line.clone())
                .collect()
        };
        let (was, is) = (listed(self), listed(now));
        now.head == self.head && (is == was || may_be_gone && is.is_subset(&was))
    }
}

/// How a prepared ref transaction ends.
#[derive(Clone, Copy)]
enum End {
    Commit,
    /// Leaves every ref as it is: the transaction was only tried.
    Abort,
}

/// Runs `lines` as one `git update-ref --stdin` transaction: all or nothing.
fn transact(
    repo: &Path,
    command: &HostCommand,
    lines: &[String],
    end: End,
) -> Result<(), CommandError> {
    let end = match end {
        End::Commit => "commit",
        End::Abort => "abort",
    };
    let text = format!("start\n{}\nprepare\n{end}\n", lines.join("\n"));
    let run = git_captured_with_stdin(repo, &command.args(), text.as_bytes())?;
    if run.success {
        return Ok(());
    }
    Err(CommandError::plain(
        String::from_utf8_lossy(&run.stderr).trim().to_string(),
    ))
}

/// What is in the working tree untracked where `stash` brings files that are not
/// in `commit`, so that applying it there would be refused. The untracked files
/// a stash keeps are in its third parent, when it has one.
fn in_the_stashs_way(repo: &Path, commit: &str, stash: &str) -> Result<Vec<String>, CommandError> {
    let untracked = format!("{stash}^3");
    let mut brings = vec![stash];
    if git_captured(repo, &["rev-parse", "--verify", "-q", &untracked])?.success {
        brings.push(&untracked);
    }
    let mut there = Vec::new();
    for tree in brings {
        let added = git_text(
            repo,
            &[
                "diff",
                "--name-only",
                "-z",
                "--no-renames",
                "--diff-filter=A",
                commit,
                tree,
            ],
        )?;
        there.extend(
            added
                .split('\0')
                .filter(|path| !path.is_empty())
                .filter_map(|path| at_or_above(repo, path))
                .map(|path| format!(":(literal){path}")),
        );
    }
    there.sort_unstable();
    there.dedup();
    untracked_among(repo, &there, &[])
}

/// The untracked files that `there` names, narrowed by the options `only`.
fn untracked_among(
    repo: &Path,
    there: &[String],
    only: &[&str],
) -> Result<Vec<String>, CommandError> {
    let mut untracked = Vec::new();
    for part in there.chunks(MAX_INDEX_CHUNK_PATHS) {
        let mut args = vec!["ls-files", "--others", "-z"];
        args.extend(only);
        args.push("--");
        args.extend(part.iter().map(String::as_str));
        let listed = git_text(repo, &args)?;
        untracked.extend(
            listed
                .split('\0')
                .filter(|path| !path.is_empty())
                .map(str::to_string),
        );
    }
    Ok(untracked)
}

/// What is at `path` in the working tree, or a file where it needs a folder.
fn at_or_above(repo: &Path, path: &str) -> Option<String> {
    let ends = path.match_indices('/').map(|(at, _)| at);
    for end in ends.chain([path.len()]) {
        let part = &path[..end];
        let found = std::fs::symlink_metadata(repo.join(part)).ok()?;
        if !found.is_dir() || end == path.len() {
            return Some(part.to_string());
        }
    }
    None
}

/// Refuses when checking out `commit` would write over a file git ignores, such
/// as `.env`. `git switch` does that without a word, whether or not it was told
/// to discard changes, and `git status` never showed the file to anybody.
fn refuse_over_ignored_files(repo: &Path, commit: &str) -> Result<(), CommandError> {
    let brought = git_text(
        repo,
        &[
            "diff",
            "--cached",
            "--name-only",
            "-z",
            "--no-renames",
            "--diff-filter=D",
            commit,
        ],
    )?;
    // On a disk that takes `.ENV` for `.env`, that is the file in the way.
    let mut there: Vec<String> = brought
        .split('\0')
        .filter(|path| !path.is_empty())
        .filter_map(|path| at_or_above(repo, path))
        .map(|path| format!(":(literal,icase){path}"))
        .collect();
    there.sort_unstable();
    there.dedup();
    let blocked = untracked_among(repo, &there, &["--ignored", "--exclude-standard"])?;
    let Some(first) = blocked.first() else {
        return Ok(());
    };
    Err(format!(
        "This snapshot's commit would write over {first}{}, which Git ignores here and has no \
         copy of. Move it away first. Nothing was changed.",
        match blocked.len() {
            1 => String::new(),
            n => format!(" and {} more", n - 1),
        }
    )
    .into())
}

thread_local! {
    /// The snapshot of the last operation this thread finished that can be
    /// undone, for [`GitWriter::noting_op_seq`].
    static FINISHED: std::cell::Cell<Option<u64>> = const { std::cell::Cell::new(None) };
}

impl GitWriter {
    /// Runs one write and answers with it the number of the snapshot it can be
    /// undone with. An Undo button carries that number: the newest snapshot can
    /// be another operation's by the time it is clicked.
    pub(crate) fn noting_op_seq<T>(
        write: impl FnOnce() -> Result<T, CommandError>,
    ) -> Result<(T, Option<u64>), CommandError> {
        FINISHED.set(None);
        let output = write()?;
        Ok((output, FINISHED.take()))
    }

    /// The operation `snapshot` was taken for is done. Keeps beside it where
    /// that left the branches and tags, so that an undo can tell what changed
    /// later. The operation stands whether or not this can be written; an undo
    /// then asks about every ref it would change.
    pub(crate) fn finish_op_snapshot(repo: &Path, snapshot: &OpSnapshotSummary) {
        match write_result(repo, snapshot) {
            // Its undo is refused, so none is offered.
            Ok(Some(_parked)) => return,
            Ok(None) => {}
            Err(why) => log::warn!(
                "op snapshot {} has no record of where its operation left the refs: {}",
                snapshot.op_ref,
                why.message()
            ),
        }
        FINISHED.set(Some(snapshot.seq));
    }

    /// Goes back to snapshot `plan.seq`: its branches and tags, what was checked
    /// out, and the uncommitted changes it kept.
    ///
    /// Refuses before the first change if an operation is parked, the working
    /// tree is dirty without `confirm_dirty`, a ref moved since the review, the
    /// snapshot's commit cannot be checked out here or would write over a file
    /// git ignores, or `gate` refuses any one of the commands, and also if
    /// anything changed while it was asked.
    /// Branches and tags that moved go back and those made since are deleted,
    /// each with a backup under `refs/gitpulse/backups/`; a protected or
    /// locked-in branch, and one another worktree has checked out, stays as it
    /// is and is named. Appends a `git.op.undo` ledger row with
    /// `before_ref`/`after_ref`.
    pub(crate) fn undo_op_snapshot_with_gate(
        repo_path: &str,
        plan: &OpUndoPlan,
        gate: crate::engine::worktree::GitWriteGate<'_>,
    ) -> Result<OpUndoOutcome, CommandError> {
        let repo = validate_repo(repo_path)?;
        let lock = repo_mutation_lock(&repo);
        let _guard = lock.lock()?;

        if let Some(parked) = crate::engine::repo_op::detect(&repo)? {
            return Err(format!(
                "Cannot undo op snapshot while a {} is in progress. Finish or abort it first.",
                parked.kind.label()
            )
            .into());
        }

        let op_ref = format!("{OP_REF_PREFIX}{}", plan.seq);
        let tips = list_op_ref_tips(&repo)?;
        let (_, _, snapshot_oid) = tips
            .into_iter()
            .find(|(s, _, _)| *s == plan.seq)
            .ok_or_else(|| format!("Op snapshot {op_ref} does not exist"))?;
        let payload = read_op_payload(&repo, plan.seq, &op_ref, &snapshot_oid)?;
        if let Some(parked) = &payload.parked {
            return Err(format!(
                "{} ran while a {parked} was in progress, and Waylode cannot bring that {parked} \
                 back: a commit made after the undo would not be part of it. Nothing was changed.",
                Self::format_op_snapshot_label(&payload.command)
            )
            .into());
        }

        let ground = Ground::read(&repo)?;
        let (before, elsewhere) = (ground.head.clone(), &ground.elsewhere);
        let live: HashMap<String, String> = read_heads_and_tags(&repo)?
            .into_iter()
            .map(|row| (row.refname, row.oid))
            .collect();
        check_review(plan, &payload, &live)?;
        if let Some(reviewed) = &plan.reviewed_since {
            if *reviewed != refs_to_review(&repo, &payload, &live)? {
                return Err(
                    "Branches or tags changed since this undo was reviewed. Nothing was changed. \
                     Review it again."
                        .into(),
                );
            }
        }

        if !plan.confirm_dirty && working_tree_has_user_changes(&repo)? {
            return Err(CommandError::typed(
                IpcErrorKind::RestoreWouldOverwrite,
                "Working tree has uncommitted changes; confirm dirty-worktree overwrite before undoing this op.",
            ));
        }

        let changes = RefChanges::plan(&repo, plan.seq, &payload, &live, elsewhere)?;
        let to = Head {
            symbolic: payload.head_ref.clone(),
            oid: payload.head_oid.clone(),
        };
        let mut steps = Steps::default();
        if !changes.forward.is_empty() {
            steps.refs = Some(HostCommand::git(["update-ref", "--stdin"]));
        }
        // A checkpoint restore saves a commit of its own before it rewrites the
        // files. One recorded by an earlier build kept no stash from a clean
        // tree, and `HEAD` has not moved: the files are all there is to put back.
        let files_changed =
            payload.stash_oid.is_some() || payload.command == "turn_checkpoint.restore";
        if before != to || (plan.confirm_dirty && files_changed) {
            let commit = reachable_target(&to, &payload, elsewhere)?;
            if let Some(why) = to.symbolic.as_ref().and_then(|on| changes.held.get(on)) {
                return Err(format!(
                    "This snapshot had {} checked out, which has moved since and may not be moved \
                     back: {why}. Nothing was changed.",
                    to.branch().unwrap_or_default()
                )
                .into());
            }
            refuse_over_ignored_files(&repo, commit)?;
            steps.detach = Some(
                HostCommand::git(["switch", "--detach"])
                    .word_if(plan.confirm_dirty, "--discard-changes")
                    .oid(commit),
            );
            steps.leave = plan
                .confirm_dirty
                .then(|| HostCommand::git(["switch", "--detach"]).oid(commit));
            steps.attach = to.branch().map(attach_command);
            steps.back = before.checkout();
        }
        if let Some(stash) = &payload.stash_oid {
            check_stash(&repo, plan.seq, &to, stash)?;
            steps.stash = Some(HostCommand::git(["stash", "apply", "--index"]).stash_entry(stash));
        }
        // All of it, so a refusal cannot come between two changes.
        for command in steps.all() {
            gate(&command.line())?;
        }

        if Ground::read(&repo)? != ground {
            return Err(
                "Files, branches or worktrees changed while this undo was being checked. Nothing \
                 was changed by it. Review it again."
                    .into(),
            );
        }

        // Not part of the ground: git does not list what it ignores.
        if let Some(commit) = to.oid.as_deref().filter(|_| steps.detach.is_some()) {
            refuse_over_ignored_files(&repo, commit)?;
        }

        // Record a pre-undo snapshot while still holding `repo_mutation_lock`
        // so every undo is itself undoable (Redo). If `run_steps` fails and
        // rolls back, the unused snapshot ref is deleted before returning.
        let pre_undo_cmd = if let Some(rest) = payload.command.strip_prefix("undo: ") {
            format!("redo: {rest}")
        } else if let Some(rest) = payload.command.strip_prefix("redo: ") {
            format!("undo: {rest}")
        } else {
            format!("undo: {}", payload.command)
        };
        let pre_undo = Self::record_op_snapshot_under_repo_lock(&repo, repo_path, &pre_undo_cmd)?;

        let undone = run_steps(&repo, &steps, &changes, &before, &to);
        if let Err(stopped) = undone {
            let Stopped { why, went_back } = *stopped;
            // A command that stopped halfway, or was stopped, can have changed
            // files although `HEAD` never moved. So it is looked at, not assumed.
            let mut untouched = false;
            let is_back = went_back.and_then(|()| {
                let now = Ground::read(&repo)?;
                untouched = now == ground;
                if ground.is_back(&now, plan.confirm_dirty) {
                    Ok(())
                } else {
                    Err("files in this checkout are not as they were".into())
                }
            });
            // The snapshot can hold the only copy of what was discarded.
            let kept = match &pre_undo.stash_oid {
                Some(stash) if !untouched => format!(
                    " The uncommitted changes to tracked files are kept in {}; `git stash apply \
                     --index {stash}` brings them back.",
                    pre_undo.op_ref
                ),
                _ => {
                    Self::cleanup_unused_op_snapshot(&repo, &pre_undo);
                    String::new()
                }
            };
            let state = match is_back {
                Ok(()) if plan.confirm_dirty => {
                    "Every branch, tag and checkout is as it was. The uncommitted changes you \
                     agreed to overwrite may be gone."
                        .to_string()
                }
                Ok(()) => "Everything is as it was.".to_string(),
                Err(e) => format!(
                    "Not everything is as it was, and nothing more was changed so that no file is \
                     lost. Look at the repository with `git status`: {}",
                    e.message()
                ),
            };
            return Err(format!(
                "Snapshot {} was not restored: {} {state}{kept}",
                plan.seq,
                why.message()
            )
            .into());
        }

        Self::finish_op_snapshot(&repo, &pre_undo);
        let head_after = read_head_oid(&repo)?;
        let restored_refs = payload.refs.len() - changes.held.len() + changes.deleted;
        crate::ledger::record_op_undo_event(
            repo_path,
            plan.seq,
            &op_ref,
            before.oid.as_deref(),
            head_after.as_deref(),
            restored_refs,
            crate::ledger::ids::now_millis(),
        );
        Ok(OpUndoOutcome {
            seq: plan.seq,
            op_ref,
            restored_refs,
            head_before: before.oid,
            head_after,
            kept: changes.kept,
            pre_undo_seq: Some(pre_undo.seq),
        })
    }
}

/// Rewrites `snapshot`, under the same ref, with what its operation did to the
/// refs. Answers with the operation that was under way around it.
fn write_result(repo: &Path, snapshot: &OpSnapshotSummary) -> Result<Option<String>, CommandError> {
    let OpSnapshotSummary {
        seq,
        op_ref,
        snapshot_oid,
        ..
    } = snapshot;
    let raw = git_text(repo, &["cat-file", "commit", snapshot_oid])?;
    let mut payload = parse_op_payload(&raw, *seq, op_ref, snapshot_oid)?;
    let live: HashMap<String, String> = read_heads_and_tags(repo)?
        .into_iter()
        .map(|row| (row.refname, row.oid))
        .collect();
    let recorded: HashMap<&str, &str> = payload
        .refs
        .iter()
        .map(|record| (record.refname.as_str(), record.oid.as_str()))
        .collect();
    let moved = live
        .iter()
        .filter(|(refname, oid)| recorded.get(refname.as_str()) != Some(&oid.as_str()))
        .map(|(refname, oid)| OpRefLeft {
            refname: refname.clone(),
            oid: Some(oid.clone()),
        });
    let gone = recorded
        .keys()
        .filter(|refname| !live.contains_key(**refname))
        .map(|refname| OpRefLeft {
            refname: (*refname).to_string(),
            oid: None,
        });
    let left = moved.chain(gone).collect();
    payload.left = Some(left);

    let header = raw.split("\n\n").next().unwrap_or_default();
    let named = |kind: &str| -> Vec<String> {
        header
            .lines()
            .filter_map(|line| line.strip_prefix(kind))
            .map(str::to_string)
            .collect()
    };
    let tree = named("tree ").pop().ok_or("the snapshot has no tree")?;
    let rewritten = write_snapshot_commit(repo, &tree, &named("parent "), &payload)?;
    git_text(repo, &["update-ref", op_ref, &rewritten, snapshot_oid])?;
    Ok(payload.parked)
}

/// The branches and tags an undo of `payload` would change although its
/// operation did not leave them where they are now. Without a record of where
/// it left them, that is every one the undo would change.
pub(super) fn refs_to_review(
    repo: &Path,
    payload: &OpSnapshotPayload,
    live: &HashMap<String, String>,
) -> Result<Vec<OpRefSince>, CommandError> {
    let recorded: HashMap<&str, &str> = payload
        .refs
        .iter()
        .map(|record| (record.refname.as_str(), record.oid.as_str()))
        .collect();
    let left = payload.left.as_ref().map(|left| {
        let mut at = recorded.clone();
        for OpRefLeft { refname, oid } in left {
            match oid {
                Some(oid) => at.insert(refname, oid),
                None => at.remove(refname.as_str()),
            };
        }
        at
    });
    let mut names: Vec<&str> = live.keys().map(String::as_str).collect();
    names.extend(recorded.keys().filter(|name| !live.contains_key(**name)));
    names.sort_unstable();
    let mut since: Vec<OpRefSince> = names
        .into_iter()
        .filter_map(|refname| {
            let current = live.get(refname).map(String::as_str);
            let restored = recorded.get(refname).copied();
            let as_left = left
                .as_ref()
                .is_some_and(|left| left.get(refname).copied() == current);
            (current != restored && !as_left).then(|| OpRefSince {
                refname: refname.to_string(),
                current_oid: current.map(str::to_string),
                restored_oid: restored.map(str::to_string),
            })
        })
        .collect();
    if !since.is_empty() {
        let elsewhere = checked_out_elsewhere(repo)?;
        since.retain(|changed| {
            changed.current_oid.is_none() || held(repo, &elsewhere, &changed.refname).is_none()
        });
    }
    Ok(since)
}

/// The plan covers the snapshot's refs, and none has moved since it was made.
fn check_review(
    plan: &OpUndoPlan,
    payload: &OpSnapshotPayload,
    live: &HashMap<String, String>,
) -> Result<(), CommandError> {
    let mut expected: HashSet<&str> = HashSet::with_capacity(plan.expected_refs.len());
    for exp in &plan.expected_refs {
        validate_agent_ref_name(&exp.refname)?;
        if let Some(oid) = &exp.expected_oid {
            validate_oid(oid)?;
        }
        if !expected.insert(&exp.refname) {
            return Err(format!(
                "Undo plan contains duplicate expectation for {}",
                exp.refname
            )
            .into());
        }
    }
    for recorded in &payload.refs {
        validate_agent_ref_name(&recorded.refname)?;
        validate_oid(&recorded.oid)?;
        if !expected.contains(recorded.refname.as_str()) {
            return Err(format!(
                "Undo plan omits recorded ref {} from snapshot {}",
                recorded.refname, plan.seq
            )
            .into());
        }
    }
    let moved: Vec<&str> = plan
        .expected_refs
        .iter()
        .filter(|exp| live.get(&exp.refname) != exp.expected_oid.as_ref())
        .map(|exp| exp.refname.as_str())
        .collect();
    if moved.is_empty() {
        return Ok(());
    }
    Err(format!(
        "Cannot undo op snapshot {}: ref moved since review ({}). Refresh snapshots and review again.",
        plan.seq,
        moved.join(", ")
    )
    .into())
}

/// The branch a rebase or bisect in the checkout at `path` will come back to.
/// Git lists that checkout as being on none.
fn branch_to_return_to(path: &str) -> Option<String> {
    let git_dir = crate::engine::git_cli::resolve_git_dir(Path::new(path)).ok()?;
    [
        "rebase-merge/head-name",
        "rebase-apply/head-name",
        "BISECT_START",
    ]
    .iter()
    .find_map(|name| std::fs::read_to_string(git_dir.join(name)).ok())
    .map(|name| name.trim().trim_start_matches("refs/heads/").to_string())
}

/// The branches other worktrees of this repository have checked out.
fn checked_out_elsewhere(repo: &Path) -> Result<HashMap<String, String>, CommandError> {
    let here = |path: &str| {
        Path::new(path)
            .canonicalize()
            .is_ok_and(|path| path == *repo)
    };
    Ok(crate::engine::worktree::read_worktree_entries(repo)?
        .into_iter()
        .filter(|entry| !here(&entry.path))
        .filter_map(|entry| {
            let branch = entry.branch.or_else(|| branch_to_return_to(&entry.path))?;
            Some((branch, entry.path))
        })
        .collect())
}

/// The commit to check out, or why that cannot be done here.
fn reachable_target<'a>(
    to: &'a Head,
    payload: &OpSnapshotPayload,
    elsewhere: &HashMap<String, String>,
) -> Result<&'a str, CommandError> {
    let Some(commit) = to.oid.as_deref() else {
        return Err(
            "This snapshot was taken before its branch had a first commit, and Waylode \
                    cannot go back to that. Nothing was changed."
                .into(),
        );
    };
    validate_oid(commit)?;
    let Some(symbolic) = &to.symbolic else {
        return Ok(commit);
    };
    validate_agent_ref_name(symbolic)?;
    let recorded = payload
        .refs
        .iter()
        .any(|recorded| recorded.refname == *symbolic && recorded.oid == commit);
    let Some(branch) = to.branch().filter(|_| recorded) else {
        return Err(format!(
            "This snapshot had {symbolic} checked out but did not record it as a branch, so \
             Waylode cannot go back to it. Nothing was changed."
        )
        .into());
    };
    if let Some(path) = elsewhere.get(branch) {
        return Err(format!(
            "This snapshot had {branch} checked out, and now the worktree at {path} has it. Switch \
             that worktree to another branch first. Nothing was changed."
        )
        .into());
    }
    Ok(commit)
}

/// The stash exists and nothing untracked is in its way.
fn check_stash(repo: &Path, seq: u64, to: &Head, stash: &str) -> Result<(), CommandError> {
    validate_oid(stash)?;
    let kind = format!("{stash}^{{commit}}");
    if !git_captured(repo, &["cat-file", "-e", &kind])?.success {
        return Err(format!(
            "Cannot undo op snapshot {seq}: pre-op stash {stash} is missing or invalid."
        )
        .into());
    }
    let Some(commit) = to.oid.as_deref() else {
        return Ok(());
    };
    // On the commit it was made from it applies whole or, over files somebody
    // changed, not at all. On another one it could stop with half of it done.
    let made_from = git_text(repo, &["rev-parse", "--verify", &format!("{stash}^1")])?;
    if made_from.trim() != commit {
        return Err(format!(
            "Snapshot {seq} kept uncommitted changes (stash {stash}) that belong to another \
             commit. Nothing was changed."
        )
        .into());
    }
    let blocked = in_the_stashs_way(repo, commit, stash)?;
    let Some(first) = blocked.first() else {
        return Ok(());
    };
    Err(format!(
        "Snapshot {seq} kept uncommitted changes (stash {stash}) that include {first}{}, and an \
         untracked file is there now. Move it away first. Nothing was changed.",
        match blocked.len() {
            1 => String::new(),
            n => format!(" and {} more", n - 1),
        }
    )
    .into())
}

/// The branch `refname` names and why it stays as it is: moving it under a
/// worktree would change that worktree's files against its branch, whoever works
/// there.
fn held(
    repo: &Path,
    elsewhere: &HashMap<String, String>,
    refname: &str,
) -> Option<(String, String)> {
    let branch = refname.strip_prefix("refs/heads/")?;
    let why = match elsewhere.get(branch) {
        Some(path) => format!("the worktree at {path} has it checked out"),
        None => crate::harness::branch_protection::branch_hold(repo, branch)?.reason,
    };
    Some((branch.to_string(), why))
}

/// The ref transaction, its opposite, and what it leaves alone.
#[derive(Default)]
struct RefChanges {
    forward: Vec<String>,
    reverse: Vec<String>,
    deleted: usize,
    /// The recorded refs that moved and stay where they are, with the reason.
    held: HashMap<String, String>,
    /// All that stays, in words for a person.
    kept: Vec<String>,
}

impl RefChanges {
    fn plan(
        repo: &Path,
        seq: u64,
        payload: &OpSnapshotPayload,
        live: &HashMap<String, String>,
        elsewhere: &HashMap<String, String>,
    ) -> Result<Self, CommandError> {
        let mut changes = Self::default();
        let at = crate::ledger::ids::now_millis();
        for OpSnapshotRefRecord { refname, oid } in &payload.refs {
            match live.get(refname) {
                Some(now) if now == oid => changes.forward.push(format!("verify {refname} {oid}")),
                Some(now) => {
                    if let Some((branch, why)) = held(repo, elsewhere, refname) {
                        changes
                            .kept
                            .push(format!("{branch} was not moved back: {why}"));
                        changes.held.insert(refname.clone(), why);
                        continue;
                    }
                    changes.back_up(refname, now, seq, at)?;
                    changes
                        .forward
                        .push(format!("update {refname} {oid} {now}"));
                    changes
                        .reverse
                        .push(format!("update {refname} {now} {oid}"));
                }
                None => {
                    changes.forward.push(format!("create {refname} {oid}"));
                    changes.reverse.push(format!("delete {refname} {oid}"));
                }
            }
        }

        let recorded: HashSet<&str> = payload.refs.iter().map(|r| r.refname.as_str()).collect();
        let mut made_since: Vec<(&String, &String)> = live
            .iter()
            .filter(|(refname, _)| !recorded.contains(refname.as_str()))
            .collect();
        made_since.sort_unstable();
        for (refname, oid) in made_since {
            validate_agent_ref_name(refname)?;
            validate_oid(oid)?;
            if let Some((branch, why)) = held(repo, elsewhere, refname) {
                changes.kept.push(format!("{branch} was kept: {why}"));
                continue;
            }
            changes.back_up(refname, oid, seq, at)?;
            changes.forward.push(format!("delete {refname} {oid}"));
            changes.reverse.push(format!("create {refname} {oid}"));
            changes.deleted += 1;
        }
        Ok(changes)
    }

    /// Keeps where `refname` is now, in the same transaction that changes it.
    fn back_up(&mut self, refname: &str, oid: &str, seq: u64, at: u64) -> Result<(), CommandError> {
        let short = refname
            .strip_prefix("refs/heads/")
            .unwrap_or_else(|| refname.trim_start_matches("refs/"));
        let backup = format!(
            "refs/gitpulse/backups/{}-{at}-undo{seq}-{}",
            crate::engine::worktree::backup_label(short),
            self.reverse.len()
        );
        validate_ref_name(&backup)?;
        self.forward.push(format!("create {backup} {oid}"));
        self.reverse.push(format!("delete {backup} {oid}"));
        Ok(())
    }
}

/// Why an undo stopped, and whether what it had changed could be taken back.
struct Stopped {
    why: CommandError,
    went_back: Result<(), CommandError>,
}

impl Stopped {
    fn after(why: CommandError, went_back: Result<(), CommandError>) -> Box<Self> {
        Box::new(Self { why, went_back })
    }
}

/// Runs the judged steps.
fn run_steps(
    repo: &Path,
    steps: &Steps,
    changes: &RefChanges,
    before: &Head,
    to: &Head,
) -> Result<(), Box<Stopped>> {
    let detached = Head {
        symbolic: None,
        oid: to.oid.clone(),
    };
    let refs = |lines: &[String], end: End| match &steps.refs {
        Some(command) if !lines.is_empty() => transact(repo, command, lines, end),
        _ => Ok(()),
    };
    // Nothing here discards a file: git refuses to go back over one that was
    // written since, and then that is what the person is told.
    let go_back = |refs_moved: bool| -> Result<(), CommandError> {
        if refs_moved {
            if let Some(leave) = steps.leave.as_ref().or(steps.detach.as_ref()) {
                switch(repo, leave, &detached)?;
            }
            refs(&changes.reverse, End::Commit)?;
        }
        match &steps.back {
            Some(back) => switch(repo, back, before),
            None => Ok(()),
        }
    };

    // Tried before anything changes: a ref that cannot move says so here.
    refs(&changes.forward, End::Abort).map_err(|e| Stopped::after(e, Ok(())))?;
    if let Some(detach) = &steps.detach {
        switch(repo, detach, &detached).map_err(|e| Stopped::after(e, Ok(())))?;
    }
    refs(&changes.forward, End::Commit).map_err(|e| Stopped::after(e, go_back(false)))?;
    if let Some(attach) = &steps.attach {
        switch(repo, attach, to).map_err(|e| Stopped::after(e, go_back(true)))?;
    }
    if let Some(stash) = &steps.stash {
        crate::engine::stash::stash_once(repo, &stash.args()).map_err(|error| {
            let error = error.wrap(|why| {
                format!(
                    "the uncommitted changes it kept (`git {}`) did not apply: {why}",
                    stash.args().join(" ")
                )
            });
            Stopped::after(error, go_back(true))
        })?;
    }
    Ok(())
}

#[cfg(test)]
#[path = "git_writer_op_undo_tests.rs"]
mod tests;
