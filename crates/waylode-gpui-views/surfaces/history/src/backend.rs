// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! What History asks of the host. Each method is one command of the app; they
//! block, so a view calls them in the background.

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard, PoisonError};

use crate::wire::*;

pub trait HistoryBackend: Send + Sync {
    /// The graph, filtered as `request` says. `cmd_get_commit_graph`
    fn commit_graph(
        &self,
        repo: &Path,
        request: &GraphRequest,
    ) -> Result<CommitGraphPayload, String>;

    /// One commit with the files it changed, against one of its parents (from 1). `cmd_get_commit_details`
    fn commit_details(
        &self,
        repo: &Path,
        commit_id: &str,
        parent_index: Option<usize>,
    ) -> Result<CommitDetails, String>;

    /// The whole diff of a commit. `cmd_get_commit_diff`
    fn commit_diff(
        &self,
        repo: &Path,
        commit_id: &str,
        ignore_whitespace: bool,
        parent_index: Option<usize>,
    ) -> Result<DiffPayload, String>;

    /// The diff of one file of a commit. `cmd_get_commit_file_diff`
    fn commit_file_diff(
        &self,
        repo: &Path,
        commit_id: &str,
        file_path: &str,
        ignore_whitespace: bool,
        parent_index: Option<usize>,
    ) -> Result<DiffPayload, String>;

    /// Runs the signature check of a commit. `cmd_verify_commit_signature`
    fn verify_commit_signature(
        &self,
        repo: &Path,
        commit_id: &str,
    ) -> Result<CommitSignatureCheck, String>;

    /// Runs the signature check of a tag. `cmd_verify_tag_signature`
    fn verify_tag_signature(
        &self,
        repo: &Path,
        tag_name: &str,
    ) -> Result<CommitSignatureCheck, String>;

    /// Every tag and where it stands. `cmd_list_tags`
    fn list_tags(&self, repo: &Path) -> Result<TagList, String>;

    /// Local and remote branches. `cmd_list_branches`
    fn list_branches(&self, repo: &Path) -> Result<Vec<BranchInfo>, String>;

    /// The latest moves of a reference. `cmd_get_reflog`
    fn reflog(
        &self,
        repo: &Path,
        max_entries: usize,
        ref_name: &str,
    ) -> Result<Vec<ReflogEntry>, String>;

    /// What a reset would leave behind. Changes nothing. `cmd_reset_preview`
    fn reset_preview(&self, repo: &Path, target: &str) -> Result<ResetPreview, String>;

    /// Moves the current branch. `cmd_reset`
    fn reset(&self, repo: &Path, mode: ResetMode, target: &str) -> Result<Guarded<String>, String>;

    /// Checks out a commit with no branch. `cmd_checkout_detached`
    fn checkout_detached(
        &self,
        repo: &Path,
        revision: &str,
    ) -> Result<Guarded<CheckoutOutcome>, String>;

    /// Starts a branch at a commit. `cmd_create_branch`
    fn create_branch(
        &self,
        repo: &Path,
        name: &str,
        start_point: &str,
    ) -> Result<Guarded<()>, String>;

    /// Points a branch that is not checked out elsewhere, and says where it was. `cmd_force_move_branch`
    fn force_move_branch(
        &self,
        repo: &Path,
        name: &str,
        target: &str,
    ) -> Result<Guarded<String>, String>;

    /// References as they were before recent Git writes of agents. `cmd_list_op_snapshots`
    fn list_op_snapshots(&self, repo: &Path, limit: usize) -> Result<OpSnapshotList, String>;

    /// Puts the references of a snapshot back. `cmd_undo_op_snapshot`
    fn undo_op_snapshot(
        &self,
        repo: &Path,
        plan: &OpUndoPlan,
    ) -> Result<Guarded<OpUndoOutcome>, String>;

    /// The commits after `onto`, oldest first. `cmd_list_rebase_commits`
    fn list_rebase_commits(
        &self,
        repo: &Path,
        onto: &str,
    ) -> Result<Vec<RebaseRangeCommit>, String>;

    /// Replays commits as `steps` says. `cmd_rebase_interactive`
    fn rebase_interactive(
        &self,
        repo: &Path,
        onto: &str,
        steps: &[RebaseStep],
        update_refs: bool,
    ) -> Result<Guarded<RebaseOutcome>, String>;

    /// Copies commits onto the current branch, oldest first. `cmd_cherry_pick`
    fn cherry_pick(
        &self,
        repo: &Path,
        commits: &[String],
        no_commit: bool,
        record_origin: bool,
        mainline: Option<u32>,
    ) -> Result<Guarded<String>, String>;

    /// Undoes commits with new ones. `cmd_revert`
    fn revert(
        &self,
        repo: &Path,
        commits: &[String],
        no_commit: bool,
        mainline: Option<u32>,
    ) -> Result<Guarded<String>, String>;

    /// Starts a search between a bad and a good commit. `cmd_bisect_start`
    fn bisect_start(&self, repo: &Path, bad: &str, good: &str) -> Result<Guarded<String>, String>;

    /// Puts a file back as it was at a commit, or before it with `parent`.
    /// `Some` means nothing was restored: the loss must be confirmed with its
    /// token first. `cmd_restore_file_from_commit`
    fn restore_file_from_commit(
        &self,
        repo: &Path,
        commit: &str,
        file_path: &str,
        parent: bool,
        confirmed: Option<&str>,
    ) -> Result<Guarded<Option<RestoreLoss>>, String>;

    /// What is recorded about who made and checked a commit. `cmd_provenance_freshness`
    fn provenance_freshness(
        &self,
        repo: &Path,
        commit_sha: &str,
        base_branch: Option<&str>,
    ) -> Result<ProvenanceFreshness, String>;

    /// Ranks commits by what they touched near a symptom. `cmd_codeintel_suspects`
    fn suspects(
        &self,
        repo: &Path,
        symptom: &str,
        since: &str,
        depth: u32,
    ) -> Result<CodeintelSuspectsPayload, String>;

    /// Asks a model what a commit does. `cmd_ai_explain_commit`
    fn ai_explain_commit(
        &self,
        repo: &Path,
        commit_id: &str,
        base_url: Option<&str>,
        model: Option<&str>,
    ) -> Result<AiGeneration, String>;

    /// Asks a model to review a change. A cloud model only runs when it is the
    /// one in `confirmed_model`. `cmd_ai_review`
    fn ai_review(
        &self,
        repo: &Path,
        target: &ReviewTarget,
        confirmed_model: Option<&str>,
        base_url: Option<&str>,
        model: Option<&str>,
    ) -> Result<AiReview, String>;
}

/// Answers the host would give, held in memory: for tests and previews.
#[derive(Clone, Debug, Default)]
pub struct Memory {
    /// The whole graph, newest first. A request gets the page and the filter it
    /// asks for.
    pub graph: CommitGraphPayload,
    pub details: HashMap<String, CommitDetails>,
    /// By commit, or by `commit:path` for one file.
    pub diffs: HashMap<String, DiffPayload>,
    /// By commit or tag.
    pub signatures: HashMap<String, CommitSignatureCheck>,
    pub tags: Vec<TagInfo>,
    pub branches: Vec<BranchInfo>,
    pub reflogs: HashMap<String, Vec<ReflogEntry>>,
    pub reset: Option<ResetPreview>,
    pub snapshots: Vec<OpSnapshotSummary>,
    pub rebase: HashMap<String, Vec<RebaseRangeCommit>>,
    pub rebase_outcome: RebaseOutcome,
    /// What a restore must ask about, by path.
    pub losses: HashMap<String, RestoreLoss>,
    pub provenance: HashMap<String, ProvenanceFreshness>,
    pub suspects: Option<CodeintelSuspectsPayload>,
    pub generation: Option<AiGeneration>,
    pub review: Option<AiReview>,
    /// The verdict of every write.
    pub policy: PolicyVerdict,
    /// What a method fails with, by its name.
    pub failures: BTreeMap<&'static str, String>,
}

#[derive(Debug, Default)]
pub struct MemoryBackend {
    memory: Mutex<Memory>,
    calls: Mutex<Vec<(PathBuf, String)>>,
}

fn held<T>(lock: &Mutex<T>) -> MutexGuard<'_, T> {
    lock.lock().unwrap_or_else(PoisonError::into_inner)
}

impl MemoryBackend {
    pub fn new(memory: Memory) -> Self {
        Self {
            memory: Mutex::new(memory),
            calls: Mutex::default(),
        }
    }

    pub fn change(&self, change: impl FnOnce(&mut Memory)) {
        change(&mut held(&self.memory));
    }

    /// Every call as `method argument argument`, oldest first.
    pub fn calls(&self) -> Vec<String> {
        held(&self.calls)
            .iter()
            .map(|(_, call)| call.clone())
            .collect()
    }

    /// The calls of one method.
    pub fn calls_of(&self, method: &str) -> Vec<String> {
        let mut calls = self.calls();
        calls.retain(|call| call.split(' ').next() == Some(method));
        calls
    }

    fn answer<T>(
        &self,
        repo: &Path,
        method: &'static str,
        arguments: String,
        answer: impl FnOnce(&mut Memory) -> Result<T, String>,
    ) -> Result<T, String> {
        let call = format!("{method} {arguments}").trim_end().to_string();
        held(&self.calls).push((repo.to_path_buf(), call));
        let mut memory = held(&self.memory);
        match memory.failures.get(method) {
            Some(problem) => Err(problem.clone()),
            None => answer(&mut memory),
        }
    }

    fn write<T>(
        &self,
        repo: &Path,
        method: &'static str,
        arguments: String,
        answer: impl FnOnce(&mut Memory) -> Result<T, String>,
    ) -> Result<Guarded<T>, String> {
        self.answer(repo, method, arguments, |memory| {
            let output = answer(memory)?;
            Ok(Guarded {
                policy: memory.policy.clone(),
                output,
            })
        })
    }
}

fn found<T: Clone>(map: &HashMap<String, T>, key: &str, what: &str) -> Result<T, String> {
    map.get(key)
        .cloned()
        .ok_or_else(|| format!("no {what} for {key}"))
}

/// Free words and `author:` against subject and author. The host knows more.
fn keeps(row: &VisualCommitRow, query: &str) -> bool {
    query.split_whitespace().all(|word| {
        let word = word.to_lowercase();
        match word.strip_prefix("author:") {
            Some(author) => row
                .author_name
                .to_lowercase()
                .contains(author.trim_matches('"')),
            None => row.summary.to_lowercase().contains(&word),
        }
    })
}

impl HistoryBackend for MemoryBackend {
    fn commit_graph(
        &self,
        repo: &Path,
        request: &GraphRequest,
    ) -> Result<CommitGraphPayload, String> {
        self.answer(
            repo,
            "commit_graph",
            format!(
                "{} {:?} {:?}",
                request.max_commits,
                request.query.as_deref().unwrap_or_default(),
                request.revision.as_deref().unwrap_or_default()
            ),
            |memory| {
                let query = request.query.as_deref().unwrap_or_default();
                let mut graph = memory.graph.clone();
                graph.rows.retain(|row| keeps(row, query));
                graph.has_more |= graph.rows.len() > request.max_commits;
                graph.rows.truncate(request.max_commits);
                Ok(graph)
            },
        )
    }

    fn commit_details(
        &self,
        repo: &Path,
        commit_id: &str,
        parent_index: Option<usize>,
    ) -> Result<CommitDetails, String> {
        self.answer(
            repo,
            "commit_details",
            format!("{commit_id} {parent_index:?}"),
            |memory| found(&memory.details, commit_id, "details"),
        )
    }

    fn commit_diff(
        &self,
        repo: &Path,
        commit_id: &str,
        ignore_whitespace: bool,
        parent_index: Option<usize>,
    ) -> Result<DiffPayload, String> {
        self.answer(
            repo,
            "commit_diff",
            format!("{commit_id} {ignore_whitespace} {parent_index:?}"),
            |memory| Ok(memory.diffs.get(commit_id).cloned().unwrap_or_default()),
        )
    }

    fn commit_file_diff(
        &self,
        repo: &Path,
        commit_id: &str,
        file_path: &str,
        ignore_whitespace: bool,
        parent_index: Option<usize>,
    ) -> Result<DiffPayload, String> {
        self.answer(
            repo,
            "commit_file_diff",
            format!("{commit_id} {file_path} {ignore_whitespace} {parent_index:?}"),
            |memory| {
                let key = format!("{commit_id}:{file_path}");
                Ok(memory.diffs.get(&key).cloned().unwrap_or_default())
            },
        )
    }

    fn verify_commit_signature(
        &self,
        repo: &Path,
        commit_id: &str,
    ) -> Result<CommitSignatureCheck, String> {
        self.answer(
            repo,
            "verify_commit_signature",
            commit_id.into(),
            |memory| found(&memory.signatures, commit_id, "signature"),
        )
    }

    fn verify_tag_signature(
        &self,
        repo: &Path,
        tag_name: &str,
    ) -> Result<CommitSignatureCheck, String> {
        self.answer(repo, "verify_tag_signature", tag_name.into(), |memory| {
            found(&memory.signatures, tag_name, "signature")
        })
    }

    fn list_tags(&self, repo: &Path) -> Result<TagList, String> {
        self.answer(repo, "list_tags", String::new(), |memory| {
            Ok(TagList {
                tags: memory.tags.clone(),
                truncated: false,
            })
        })
    }

    fn list_branches(&self, repo: &Path) -> Result<Vec<BranchInfo>, String> {
        self.answer(repo, "list_branches", String::new(), |memory| {
            Ok(memory.branches.clone())
        })
    }

    fn reflog(
        &self,
        repo: &Path,
        max_entries: usize,
        ref_name: &str,
    ) -> Result<Vec<ReflogEntry>, String> {
        self.answer(
            repo,
            "reflog",
            format!("{max_entries} {ref_name}"),
            |memory| {
                let mut entries = found(&memory.reflogs, ref_name, "reflog")?;
                entries.truncate(max_entries);
                Ok(entries)
            },
        )
    }

    fn reset_preview(&self, repo: &Path, target: &str) -> Result<ResetPreview, String> {
        self.answer(repo, "reset_preview", target.into(), |memory| {
            memory
                .reset
                .clone()
                .ok_or_else(|| format!("no commit {target}"))
        })
    }

    fn reset(&self, repo: &Path, mode: ResetMode, target: &str) -> Result<Guarded<String>, String> {
        self.write(repo, "reset", format!("{mode:?} {target}"), |_| {
            Ok(String::new())
        })
    }

    fn checkout_detached(
        &self,
        repo: &Path,
        revision: &str,
    ) -> Result<Guarded<CheckoutOutcome>, String> {
        self.write(repo, "checkout_detached", revision.into(), |_| {
            Ok(CheckoutOutcome { detached: true })
        })
    }

    fn create_branch(
        &self,
        repo: &Path,
        name: &str,
        start_point: &str,
    ) -> Result<Guarded<()>, String> {
        self.write(
            repo,
            "create_branch",
            format!("{name} {start_point}"),
            |_| Ok(()),
        )
    }

    fn force_move_branch(
        &self,
        repo: &Path,
        name: &str,
        target: &str,
    ) -> Result<Guarded<String>, String> {
        self.write(
            repo,
            "force_move_branch",
            format!("{name} {target}"),
            |memory| {
                let branch = memory
                    .branches
                    .iter_mut()
                    .find(|branch| branch.name == name && !branch.is_remote)
                    .ok_or_else(|| format!("no branch {name}"))?;
                Ok(std::mem::replace(&mut branch.tip_commit_id, target.into()))
            },
        )
    }

    fn list_op_snapshots(&self, repo: &Path, limit: usize) -> Result<OpSnapshotList, String> {
        self.answer(repo, "list_op_snapshots", limit.to_string(), |memory| {
            let total = memory.snapshots.len();
            let entries: Vec<_> = memory.snapshots.iter().take(limit).cloned().collect();
            Ok(OpSnapshotList {
                truncated: entries.len() < total,
                entries,
                total,
            })
        })
    }

    fn undo_op_snapshot(
        &self,
        repo: &Path,
        plan: &OpUndoPlan,
    ) -> Result<Guarded<OpUndoOutcome>, String> {
        self.write(
            repo,
            "undo_op_snapshot",
            format!("{} {}", plan.seq, plan.confirm_dirty),
            |memory| {
                let snapshot = memory
                    .snapshots
                    .iter()
                    .find(|snapshot| snapshot.seq == plan.seq)
                    .ok_or_else(|| format!("no snapshot {}", plan.seq))?;
                Ok(OpUndoOutcome {
                    seq: plan.seq,
                    op_ref: snapshot.op_ref.clone(),
                    restored_refs: snapshot.refs.len(),
                    ..Default::default()
                })
            },
        )
    }

    fn list_rebase_commits(
        &self,
        repo: &Path,
        onto: &str,
    ) -> Result<Vec<RebaseRangeCommit>, String> {
        self.answer(repo, "list_rebase_commits", onto.into(), |memory| {
            found(&memory.rebase, onto, "commits")
        })
    }

    fn rebase_interactive(
        &self,
        repo: &Path,
        onto: &str,
        steps: &[RebaseStep],
        update_refs: bool,
    ) -> Result<Guarded<RebaseOutcome>, String> {
        self.write(
            repo,
            "rebase_interactive",
            {
                let steps: Vec<_> = steps
                    .iter()
                    .map(|step| format!("{}={:?}", step.commit_id, step.action))
                    .collect();
                format!("{onto} {} {update_refs}", steps.join(","))
            },
            |memory| Ok(memory.rebase_outcome.clone()),
        )
    }

    fn cherry_pick(
        &self,
        repo: &Path,
        commits: &[String],
        no_commit: bool,
        record_origin: bool,
        mainline: Option<u32>,
    ) -> Result<Guarded<String>, String> {
        self.write(
            repo,
            "cherry_pick",
            format!(
                "{} {no_commit} {record_origin} {mainline:?}",
                commits.join(",")
            ),
            |_| Ok(String::new()),
        )
    }

    fn revert(
        &self,
        repo: &Path,
        commits: &[String],
        no_commit: bool,
        mainline: Option<u32>,
    ) -> Result<Guarded<String>, String> {
        self.write(
            repo,
            "revert",
            format!("{} {no_commit} {mainline:?}", commits.join(",")),
            |_| Ok(String::new()),
        )
    }

    fn bisect_start(&self, repo: &Path, bad: &str, good: &str) -> Result<Guarded<String>, String> {
        self.write(repo, "bisect_start", format!("{bad} {good}"), |_| {
            Ok(String::new())
        })
    }

    fn restore_file_from_commit(
        &self,
        repo: &Path,
        commit: &str,
        file_path: &str,
        parent: bool,
        confirmed: Option<&str>,
    ) -> Result<Guarded<Option<RestoreLoss>>, String> {
        self.write(
            repo,
            "restore_file_from_commit",
            format!("{commit} {file_path} {parent} {confirmed:?}"),
            |memory| {
                let loss = memory.losses.get(file_path);
                Ok(loss
                    .filter(|loss| confirmed != Some(loss.token.as_str()))
                    .cloned())
            },
        )
    }

    fn provenance_freshness(
        &self,
        repo: &Path,
        commit_sha: &str,
        base_branch: Option<&str>,
    ) -> Result<ProvenanceFreshness, String> {
        self.answer(
            repo,
            "provenance_freshness",
            format!("{commit_sha} {base_branch:?}"),
            |memory| found(&memory.provenance, commit_sha, "record"),
        )
    }

    fn suspects(
        &self,
        repo: &Path,
        symptom: &str,
        since: &str,
        depth: u32,
    ) -> Result<CodeintelSuspectsPayload, String> {
        self.answer(
            repo,
            "suspects",
            format!("{symptom} {since} {depth}"),
            |memory| memory.suspects.clone().ok_or_else(|| "no code map".into()),
        )
    }

    fn ai_explain_commit(
        &self,
        repo: &Path,
        commit_id: &str,
        base_url: Option<&str>,
        model: Option<&str>,
    ) -> Result<AiGeneration, String> {
        self.answer(
            repo,
            "ai_explain_commit",
            format!("{commit_id} {base_url:?} {model:?}"),
            |memory| memory.generation.clone().ok_or_else(|| "no model".into()),
        )
    }

    fn ai_review(
        &self,
        repo: &Path,
        target: &ReviewTarget,
        confirmed_model: Option<&str>,
        base_url: Option<&str>,
        model: Option<&str>,
    ) -> Result<AiReview, String> {
        self.answer(
            repo,
            "ai_review",
            format!("{target:?} {confirmed_model:?} {base_url:?} {model:?}"),
            |memory| memory.review.clone().ok_or_else(|| "no model".into()),
        )
    }
}
