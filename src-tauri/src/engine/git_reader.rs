use crate::analyzer::{
    DiffChurn, HistoryFilterSpec, LanguageDetector, LanguageInfo, LocCounter, MergeFilter,
};
use crate::engine::blame_cache;
use crate::engine::budget;
use crate::engine::churn_store::{self, Churn, ZERO_CHURN};
use crate::engine::commit_signature::{read_walk_signatures, CommitSignature, WalkSignatures};
use crate::engine::git_cli::{
    self, git, git_text, git_text_capped, git_text_shared, git_text_with_timeout, sandbox_join,
    sandbox_join_canonical, sandbox_join_entry, validate_repo_git_safe,
};
use crate::engine::git_writer::validate_ref_name;
use crate::engine::process::{self, Incomplete};
use crate::engine::ref_cache;
use crate::engine::remotes;
use crate::engine::text_shape::{self, LineEnding};
use crate::graph::lane_solver::RawCommitNode;
use crate::graph::RefScope;
use crate::ipc_error::CommandError;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeSet, HashMap, HashSet};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock, PoisonError};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

const MAX_BRANCH_STAT_TARGETS: usize = 96;
/// How long one `branch_stats` call may spend walking uncached tips. A cold
/// pass of 96 tips is two git children each; measured at up to 32.7 s in one
/// call. Past this the call stops starting new tips and reports `capped`, and
/// the next call resumes (the oid-keyed churn cache is the cursor). The tip in
/// progress finishes, so a call can overrun by one walk, never by a pass.
const BRANCH_STATS_CALL_BUDGET: Duration = Duration::from_secs(5);
/// Most distinct bases a call asks `merge-base --is-ancestor` about when it
/// carries stored answers over a default-branch advance: one process each. The
/// bases rows were kept against are normally one (the default branch's previous
/// tip); rows left against more than this are measured instead.
const MAX_CARRY_BASES: usize = 4;

/// Sidebar tag ceiling: newest-first via `--sort=-creatordate`, then cut here
/// so a 10k-tag monorepo cannot ship megabytes over IPC. The payload says
/// when it was cut (`TagList.truncated`) and carries the true total
/// (`TagList.total_count`); omitting either is how "the newest 400" comes to
/// look like the whole history.
pub(crate) const TAG_LIST_CAP: usize = 400;

/// Commit graph ref decoration tag ceiling: newest-first, capped so massive tag histories do not bloat the graph payload.
pub const REFS_TAG_CAP: usize = 200;

/// Hard ceiling for reading one file from disk or from a Git object.
///
/// `get_file_blob` loads whole files into memory (and base64-expands binaries
/// ~1.33x before they cross the IPC boundary), so an unbounded read lets a
/// multi-GB working-tree or index blob OOM the app. Working-tree reads go
/// through [`read_working_tree_file`]; Git-object reads check `cat-file -s`
/// before `cat-file blob`.
const MAX_WORKING_TREE_BYTES: u64 = budget::MAX_FILE_BYTES;

/// Hard ceiling on [`GitReader::list_repo_files`]'s payload.
///
/// The file explorer ships every visible path over IPC in one `Vec<String>`;
/// without a bound, a monorepo with millions of entries would serialize an
/// unbounded allocation into the frontend on every open. Past the cap the
/// call fails loudly instead of truncating silently — a partial tree rendered
/// as complete would read as fact.
const MAX_REPO_FILES: usize = 200_000;

/// Ceiling on the changed-file list shipped with a single commit.
///
/// A vendored-dependency drop or an initial import touches six figures of
/// paths, and every one crosses IPC as a `CommitFileChange`. The frontend has
/// been able to render a capped list honestly since hardening wave 2 — the
/// `files_list_truncated` flag drives both the "+only first N listed" note and
/// a header that reports the true count rather than the slice's — but the
/// backend never set the flag, so the list stayed unbounded and the notice
/// could never fire. Totals are summed over the full list before the cut, so a
/// capped commit still reports its real churn.
const MAX_COMMIT_FILES: usize = 5_000;

/// serde `skip_serializing_if` for a flag that should be absent, not `false`,
/// when it does not apply — the frontend declares it optional.
fn is_false(value: &bool) -> bool {
    !*value
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BranchInfo {
    pub name: String,
    pub is_current: bool,
    pub is_remote: bool,
    pub remote_name: Option<String>,
    pub tip_commit_id: String,
    pub ahead_count: usize,
    pub behind_count: usize,
    pub upstream: Option<String>,
    pub is_default: bool,
    pub is_gone: bool,
    pub last_commit_timestamp: i64,
    pub last_author: String,
    pub last_summary: String,
    pub commits_ahead_of_base: usize,
    pub commits_behind_base: usize,
    pub additions: usize,
    pub deletions: usize,
    pub files_changed: usize,
    pub compared_to: Option<String>,
    pub worktree_path: Option<String>,
}

/// Fast ref-only branch totals returned by [`GitReader::count_branches`].
/// Computed from `git for-each-ref --format=%(refname)` without reading commit
/// objects or ahead/behind counts, so repositories with hundreds of remote
/// branches report exact totals immediately.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct BranchCounts {
    pub local_total: usize,
    pub remote_total: usize,
    pub remote_totals_by_remote: std::collections::BTreeMap<String, usize>,
    pub ref_generation: Option<String>,
}

/// Scope filter for [`GitReader::list_branches_page`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum BranchListScope {
    #[default]
    All,
    Local,
    Remote,
}

impl BranchListScope {
    pub fn parse(value: Option<&str>) -> Self {
        match value.map(str::trim) {
            Some("local") => Self::Local,
            Some("remote") => Self::Remote,
            _ => Self::All,
        }
    }
}

/// Optional server-side filtering and pagination parameters for
/// [`GitReader::list_branches_page`].
#[derive(Debug, Clone, Default)]
pub struct BranchListQuery {
    pub scope: BranchListScope,
    pub remote: Option<String>,
    pub offset: usize,
    pub limit: Option<usize>,
    pub query: Option<String>,
}

/// Paginated response envelope returned by `cmd_list_branches`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BranchPage {
    pub branches: Vec<BranchInfo>,
    pub total: usize,
    pub has_more: bool,
    pub next_offset: Option<usize>,
    pub ref_generation: Option<String>,
}

/// Wire shape for one branch's churn numbers from [`GitReader::branch_stats`].
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BranchStatsUpdate {
    pub name: String,
    pub tip_commit_id: String,
    pub is_remote: bool,
    pub remote_name: Option<String>,
    pub additions: usize,
    pub deletions: usize,
    pub files_changed: usize,
    pub commits_ahead_of_base: usize,
    pub commits_behind_base: usize,
}

/// Progressive churn refresh for the branch list. `list_branches` ships fast
/// with ahead/behind from the batched for-each-ref atom and zero churn; this
/// report backfills churn per branch and is the only caller that pays for
/// subprocess-heavy shortstat walks.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BranchStatsReport {
    pub compared_to: String,
    pub updates: Vec<BranchStatsUpdate>,
    /// Freshly computed this call (cache misses).
    pub computed: usize,
    /// Served from the oid-keyed churn cache.
    pub cached: usize,
    /// True when more unique uncached tips existed than MAX_BRANCH_STAT_TARGETS;
    /// callers re-invoke to drain the rest (the oid-keyed churn cache is the
    /// implicit cursor: already-computed tips hit the cache, so each re-call
    /// advances to the next tranche). Already-cached tips ride along so a
    /// warm refresh hydrates every eligible branch in one payload.
    pub capped: bool,
    /// Eligible branches whose churn walk FAILED this call (not capped —
    /// attempted, errored). A failed branch silently missing from `updates`
    /// must stay countable: "checked and failed" is not "not yet reached".
    pub compute_failures: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TagInfo {
    pub name: String,
    /// The COMMIT this tag names. An annotated tag's own object id is not a
    /// commit, so it is peeled here — an unpeeled id matches nothing on the
    /// graph.
    pub commit_id: String,
    pub message: Option<String>,
    /// Commits reachable from the tag but not from `compared_to`: the answer
    /// to "is the work on this tag merged?". Work preserved on a tag is off
    /// every branch, so `git branch --contains` reports nothing about it.
    pub commits_ahead_of_base: usize,
    pub commits_behind_base: usize,
    /// The base the two counts are measured against, or `None` when the
    /// comparison could not be made. `None` and "zero ahead" are different
    /// answers — the first is "not asked", the second is "already merged" —
    /// and a caller must never render the first as the second.
    pub compared_to: Option<String>,
}

/// `cmd_list_tags` payload. A bare `Vec<TagInfo>` could not say when the
/// cap cut older tags, so a 10k-tag repo looked like it had exactly 400.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TagList {
    pub tags: Vec<TagInfo>,
    pub truncated: bool,
    /// Total number of tags in the repository before offset/limit slicing.
    pub total_count: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FileStatus {
    pub path: String,
    pub old_path: Option<String>,
    pub status_code: String,
    pub is_staged: bool,
    pub is_conflicted: bool,
    pub additions: usize,
    pub deletions: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub staged_additions: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub staged_deletions: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unstaged_additions: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unstaged_deletions: Option<usize>,
    /// Why this row's additions/deletions may understate reality: its numstat
    /// record could not be parsed, or it is an untracked file whose lines were
    /// not counted (scan budget spent, over the size limit, unreadable).
    /// Absent from the JSON entirely while empty, so existing consumers see
    /// no shape change.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub warnings: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BlameLine {
    pub line_no: usize,
    pub commit_id: String,
    pub author_name: String,
    pub author_email: String,
    pub timestamp: i64,
    pub content: String,
    /// The parent of `commit_id` that git blamed through, from porcelain's
    /// `previous <oid> <path>`. Absent when the line was introduced by a root
    /// commit or is uncommitted, so "blame the parent" has nowhere to go.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub previous_commit: Option<String>,
    /// The file's path in `previous_commit`, which differs from the blamed
    /// path across a rename. Present exactly when `previous_commit` is.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub previous_path: Option<String>,
    /// Origin filename reported by porcelain `filename <path>` when it differs
    /// from the blamed file path (e.g. `-C` copy detection or pre-rename origin).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub origin_path: Option<String>,
    /// True when `--ignore-revs-file` caused git to skip the original commit
    /// and attribute this line to a fallback commit.
    #[serde(default, skip_serializing_if = "is_false")]
    pub ignored: bool,
}

/// One line in [`DiffPayload::text`] that matched `dc_redact::find_secret`.
///
/// Deliberately carries only the 0-based line index and matched rule name —
/// never the credential value or raw line content.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SecretFinding {
    /// 0-based line index in `DiffPayload::text` (split on `\n`).
    pub line_index: usize,
    /// The `dc_redact` rule name that matched, e.g. `"github personal access token"`.
    pub rule: String,
}

/// Scans `text` line-by-line with `dc_redact::find_secret`, returning at most
/// [`crate::leak_scan::MAX_REPORTED_HITS`] findings alongside the total match count.
pub(crate) fn scan_diff_secrets(text: &str) -> (Vec<SecretFinding>, usize) {
    let mut findings = Vec::new();
    let mut total = 0usize;
    for (line_index, raw_line) in text.split('\n').enumerate() {
        let line = raw_line.strip_suffix('\r').unwrap_or(raw_line);
        if let Some(found) = dc_redact::find_secret(line) {
            total += 1;
            if findings.len() < crate::leak_scan::MAX_REPORTED_HITS {
                findings.push(SecretFinding {
                    line_index,
                    rule: found.name.to_string(),
                });
            }
        }
    }
    (findings, total)
}

/// Diff text plus whether it was cut at [`budget::MAX_DIFF_BYTES`].
///
/// A bare `String` could not say that what it carries is a prefix, so a
/// 43 MB commit rendered as though the last hunk on screen were the last hunk
/// in the commit. Every diff-returning command ships this instead.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DiffPayload {
    pub text: String,
    /// True when the text is a prefix of the real diff, for any reason, or when
    /// a one-file commit diff could not pair every rename because the rename
    /// list it read was cut (`truncation_reason` says which).
    pub truncated: bool,
    /// Which reason, as a clause the viewer can render after naming its
    /// subject; `None` when the diff is whole. Carried rather than assumed:
    /// "larger than we read in one go" and "we could not read it to the end"
    /// are different facts, and the banner used to assert the first for both.
    pub truncation_reason: Option<String>,
    /// Lines in `text` that matched `dc_redact::find_secret`, capped at
    /// [`crate::leak_scan::MAX_REPORTED_HITS`]. `text` itself is never mutated
    /// so hunk and line staging operate on exact Git diff bytes.
    #[serde(default)]
    pub secret_findings: Vec<SecretFinding>,
    /// Total number of lines in `text` that matched `dc_redact::find_secret`
    /// (may exceed `secret_findings.len()` when capped).
    #[serde(default)]
    pub secret_findings_total: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CommitFileChange {
    pub path: String,
    pub status_code: String,
    pub additions: usize,
    pub deletions: usize,
}

/// The files two commits differ by ([`GitReader::get_compare_files`]).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CompareFiles {
    pub files: Vec<CommitFileChange>,
    /// True when the list was cut at its byte budget: `files` is a prefix.
    #[serde(default, skip_serializing_if = "is_false")]
    pub truncated: bool,
    /// Why it was cut, as a clause the rail renders; absent when whole.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub truncation_reason: Option<String>,
}

/// One commit's plain git note ([`GitReader::get_commit_notes`]).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CommitNote {
    pub commit_id: String,
    /// The note's text, or `None` when the commit carries no note.
    pub note: Option<String>,
}

/// One commit's message body ([`GitReader::get_commit_bodies`]).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CommitBody {
    pub commit_id: String,
    /// Everything after the summary line; empty when the message has none.
    pub body: String,
}

/// How many commits one notes or bodies read may name: the hover card asks for one at a
/// time, so this bounds a caller that asks for a whole history.
pub const MAX_NOTES_BATCH: usize = 200;

/// How two revisions are compared: directly (`from..to`) or from their merge
/// base (`from...to`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CompareMode {
    /// Direct tree difference between `from` and `to` (`git diff from to`).
    #[default]
    TwoDot,
    /// Changes on `to` since the merge base of `from` and `to` (`git diff from...to`).
    ThreeDot,
}

/// What a patch is read from: one commit against its first parent, or the
/// change between two revisions in either two-dot or three-dot mode.
#[derive(Debug, Clone, Copy)]
enum PatchSource<'a> {
    Commit(&'a str),
    Between {
        from: &'a str,
        to: &'a str,
        mode: CompareMode,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CommitDetails {
    pub id: String,
    pub parent_ids: Vec<String>,
    pub author_name: String,
    pub author_email: String,
    pub author_date: String,
    pub committer_name: String,
    pub committer_email: String,
    pub committer_date: String,
    pub summary: String,
    pub body: String,
    pub co_authors: Vec<String>,
    pub changed_files: Vec<CommitFileChange>,
    pub total_additions: usize,
    pub total_deletions: usize,
    /// The true changed-file count, set only when [`MAX_COMMIT_FILES`] cut the
    /// list so the header can say "12,000 files" above a 5,000-row slice.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub files_total_count: Option<usize>,
    /// Absent rather than `false` for an uncapped commit, matching the
    /// frontend interface that has declared both optional all along.
    #[serde(default, skip_serializing_if = "is_false")]
    pub files_list_truncated: bool,
    /// Why git's output was cut short of the end, as a clause the pane can
    /// render after naming its subject ("git output exceeded 4 MB"); absent
    /// when it was read whole. When set the file list, the file count and the
    /// churn totals all come from a prefix: the totals are a lower bound and
    /// the true count is unknown, so `files_total_count` stays absent too.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub numstat_truncation_reason: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ReflogEntry {
    pub index: usize,
    pub commit_id: String,
    /// Positional, `HEAD@{3}`: the form `git` takes as a revision.
    pub selector: String,
    pub action: String,
    pub message: String,
    /// When the ref moved, in Unix seconds: the reflog's own record of the
    /// move, not the committer date of the commit it moved to. `0` when git's
    /// output named no readable time.
    pub timestamp: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ReflogPage {
    pub entries: Vec<ReflogEntry>,
    pub total: usize,
    pub has_more: bool,
    pub next_offset: usize,
}

/// Splits `HEAD@{1785000000}`, a reflog selector rendered with `--date=unix`,
/// into the ref and the Unix second the ref moved at. `None` for any other
/// spelling, which a caller then keeps as git printed it.
fn split_dated_selector(selector: &str) -> Option<(&str, i64)> {
    let (name, rest) = selector.split_once("@{")?;
    let seconds = rest.strip_suffix('}')?.parse::<i64>().ok()?;
    Some((name, seconds))
}

fn parse_reflog_lines(stdout: &str, offset: usize) -> Vec<ReflogEntry> {
    let mut entries = Vec::new();
    for (idx, line) in stdout.lines().enumerate() {
        let parts: Vec<&str> = line.split('\x00').collect();
        if parts.len() < 3 {
            continue;
        }
        let position = offset.saturating_add(idx);
        // The selector the pane hands back to git as a revision stays
        // positional; the time is read out of the dated spelling.
        let (selector, timestamp) = match split_dated_selector(parts[1]) {
            Some((name, seconds)) => (format!("{name}@{{{position}}}"), seconds),
            None => (parts[1].to_string(), 0),
        };
        let full_msg = parts[2];
        let (action, message) = if let Some(colon_idx) = full_msg.find(':') {
            (
                full_msg[..colon_idx].trim().to_string(),
                full_msg[colon_idx + 1..].trim().to_string(),
            )
        } else {
            ("action".to_string(), full_msg.to_string())
        };
        entries.push(ReflogEntry {
            index: position,
            commit_id: parts[0].to_string(),
            selector,
            action,
            message,
            timestamp,
        });
    }
    entries
}

/// One commit named in a [`ResetPreview`].
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PreviewCommit {
    pub commit_id: String,
    pub summary: String,
    pub author_name: String,
    pub timestamp: i64,
}

/// What moving the current branch (or a detached HEAD) to `target` would
/// take off it, read before the reset so the confirmation can name it.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ResetPreview {
    /// The branch that would move; `None` when HEAD is detached, in which
    /// case only HEAD moves.
    pub branch: Option<String>,
    pub head: String,
    /// `target` peeled to a commit oid: the reset should run against this,
    /// not the name, so a ref moving after the preview cannot change it.
    pub target: String,
    /// Newest first: the commits in `target..HEAD`, at most
    /// [`RESET_PREVIEW_LIMIT`] of them.
    pub leaving: Vec<PreviewCommit>,
    /// Every commit in `target..HEAD`, so a capped list is never read as all.
    pub leaving_total: usize,
    /// Of those, the ones no other branch, tag or remote-tracking ref
    /// reaches: after the reset only the reflog still holds them.
    pub unreachable_total: usize,
    /// Commits in `HEAD..target` the branch would gain (a forward or
    /// sideways move rather than a rewind).
    pub gaining_total: usize,
}

/// How many leaving commits a [`ResetPreview`] lists by name.
pub const RESET_PREVIEW_LIMIT: usize = 20;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RepoLanguageStat {
    pub language: String,
    pub color_hex: String,
    pub category: String,
    pub code_lines: usize,
    pub file_count: usize,
    pub percentage: f64,
}

/// Whole-scan budget for language statistics. Per-file caps (1 MiB reads) do
/// not bound the total: 10k files x 1 MiB is a legitimate multi-gigabyte
/// synchronous read inside one IPC call. The deadline stops the walk and the
/// report says so instead of presenting a capped sample as complete coverage.
pub const LANG_STATS_DEADLINE: Duration = Duration::from_secs(10);

/// [`LANG_STATS_DEADLINE`] as this thread should apply it: the constant, or the
/// bound a test set with [`with_deadline`].
fn lang_stats_deadline() -> Duration {
    deadline_for(Bound::LangStats, LANG_STATS_DEADLINE)
}

/// Candidates one language scan reads at most; see
/// [`LanguageDetector::prioritize_for_stats`].
const LANG_STATS_MAX_FILES: usize = 10_000;

/// Largest file the language scan reads whole.
const LANG_MAX_FILE_BYTES: u64 = 1_048_576;

/// Threads one language scan reads with, the caller's own included. File
/// reads spawn no child, so this pool is the whole of the scan's parallelism
/// and is bounded here rather than borrowed from rayon's global pool, which
/// the insights and dead-branch scans share.
const LANG_SCAN_WORKERS: usize = 4;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LanguageStatsReport {
    pub stats: Vec<RepoLanguageStat>,
    /// True when the scan stopped early: deadline hit, or fewer files counted
    /// than candidates selected.
    pub truncated: bool,
    /// Files actually read and counted.
    pub scanned_files: usize,
    /// Candidate files selected before scanning began.
    pub candidate_files: usize,
}

/// Rows of [`KnowledgeReport::areas`] sent to the UI.
pub const MAX_REPORTED_AREAS: usize = 256;
pub const DEFAULT_PULSE_COMMITS: usize = 5_000;
pub const MAX_PULSE_COMMITS: usize = 25_000;

/// Commits [`GitReader::dora_report`] reads when scanning for reverts, hotfixes
/// and restore intervals.
///
/// This was 200, which cut the scan far short of any window a user would pick:
/// this repository alone puts 532 commits in the default 90 days and 216 in
/// *seven*, so the rate was quoted over the most recent 38% of the window with
/// nothing saying so. The cap bought nothing — measured over a 25,000-commit
/// history with every commit in the window, a date-bounded
/// `git log --format=%s%x00%ct` costs 0.01s at `-n 200` and 0.07s uncapped, against the 0.32s the lead-time
/// loop already spends spawning `git describe --tags --contains` thirty times.
/// Matching [`MAX_PULSE_COMMITS`] keeps a real bound on pathological histories
/// while covering every repository anyone is likely to open, and the scan still
/// reports when it was reached — a bound without that signal is how a partial
/// answer comes to read as a complete one.
const MAX_DORA_SCAN_COMMITS: usize = 25_000;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PulseCommitSummary {
    pub sha: String,
    pub parents: Vec<String>,
    pub timestamp: i64,
    pub summary: String,
    pub author_name: String,
    pub author_email: String,
    /// Whether the commit carries a signature, read from its object: "signed
    /// (not verified)". Verification runs the user's signing program, which
    /// a walk over thousands of commits must never do; the selected commit's
    /// verdict comes from `cmd_verify_commit_signature`.
    pub signature: CommitSignature,
    pub additions: usize,
    pub deletions: usize,
    pub files_changed: usize,
    pub is_merge: bool,
    pub is_revert: bool,
    /// `Co-authored-by:` trailers from the commit body. The subject (`%s`)
    /// never contains them, so a count derived from `summary` is structurally
    /// zero.
    pub co_authors: Vec<String>,
    /// Paths whose numstat line was `-\t-` (binary). They contribute no
    /// line churn; omitting the count made a binary-only commit look empty.
    pub binary_files: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PulseFileChurn {
    pub path: String,
    pub additions: usize,
    pub deletions: usize,
    pub commits_count: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PulseExtensionChurn {
    pub extension: String,
    pub additions: usize,
    pub deletions: usize,
    pub files_count: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PulseReport {
    pub commits: Vec<PulseCommitSummary>,
    pub top_files_by_churn: Vec<PulseFileChurn>,
    pub extensions: Vec<PulseExtensionChurn>,
    pub has_mailmap: bool,
    pub total_commits_scanned: usize,
    /// True when the commit cap dropped older history, or the byte budget
    /// cut the log stream. Either way the tiles are a prefix, not the repo.
    pub truncated: bool,
    /// True when the log stream was a prefix. Distinct from the commit cap so
    /// the UI can hide "Scan Deeper" — raising `-n` makes a byte-capped walk
    /// *more* likely to fail closed.
    pub payload_truncated: bool,
    /// Why the stream was a prefix, when it was; `None` when it was whole.
    /// Hitting [`budget::MAX_PULSE_BYTES`] and failing to read the stream to
    /// its end both set the flag, and only one of them is about size.
    pub payload_truncation_reason: Option<String>,
    pub duration_ms: u64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AuthorOwnership {
    pub author_name: String,
    pub author_email: String,
    pub lines_owned: usize,
    pub percentage: f64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OrphanedFile {
    pub path: String,
    pub primary_author: String,
    pub author_email: String,
    pub lines_count: usize,
    pub last_commit_timestamp: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct CodeAgeDistribution {
    pub fresh_lines: usize,
    pub recent_lines: usize,
    pub maturing_lines: usize,
    pub legacy_lines: usize,
    pub ancient_lines: usize,
    pub total_lines: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct KnowledgeReport {
    pub scanned_files: usize,
    pub candidate_files: usize,
    pub scanned_lines: usize,
    pub bus_factor: usize,
    pub primary_authors: Vec<AuthorOwnership>,
    pub orphaned_files: Vec<OrphanedFile>,
    pub age_distribution: CodeAgeDistribution,
    pub half_life_days: u32,
    pub truncated: bool,
    pub duration_ms: u64,
    /// Which top-level areas the sample drew from, busiest first. An area with
    /// `sampled_files == 0` was not blamed at all, so its authors are missing
    /// from every figure above. Capped at [`MAX_REPORTED_AREAS`] rows;
    /// `areas_total` is the uncapped count.
    pub areas: Vec<AreaCoverage>,
    pub areas_total: usize,
    /// The churn ranking read only the newest [`OWNERSHIP_CHURN_COMMITS`]
    /// commits (or its output was cut), so a file busy only before that
    /// window ranks as untouched.
    pub churn_window_capped: bool,
    /// The churn walk failed, so the sample is in path order, not ranked.
    pub churn_unavailable: bool,
    /// Submodule entries (gitlinks) in the tree: not files, never blamed, and
    /// not counted in `candidate_files`.
    pub submodules_skipped: usize,
}

/// One top-level area (a first path component; empty for files at the top)
/// and how much of it the ownership sample covers.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AreaCoverage {
    pub area: String,
    pub candidate_files: usize,
    pub sampled_files: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DoraReport {
    pub deploy_frequency_per_week: f64,
    pub deploy_rating: String,
    pub total_releases: usize,
    pub median_lead_time_hours: f64,
    pub lead_time_rating: String,
    pub change_failure_rate_pct: f64,
    pub is_cfr_approximation: bool,
    /// Commits the change-failure rate was computed over — its denominator.
    ///
    /// `is_cfr_approximation` only says the rate is a heuristic; it is set
    /// unconditionally and so can never say "there was nothing to measure".
    /// Unlike `mttr_hours`, the rate itself cannot carry that distinction
    /// either: 0% is a real answer when commits were examined and none were
    /// reverts. Zero here is the only signal that the check could not run, so
    /// callers must render it as "no sample" rather than as a confident 0%.
    pub cfr_sample_commits: usize,
    /// True when the commit scan reached [`MAX_DORA_SCAN_COMMITS`] and the
    /// window held more commits than it read.
    ///
    /// `cfr_sample_commits` separates "measured" from "nothing to measure", but
    /// it cannot separate "measured the whole window" from "measured the most
    /// recent N of it" — both are a plain positive number. Card 1 reports
    /// releases over the full window beside it, so a reader has every reason to
    /// assume the same span. `git log -n N` returns the *newest* N, so a
    /// truncated scan drops the oldest commits and skews both the rate and the
    /// restore times recent.
    pub commit_scan_truncated: bool,
    /// Commits in the window before the scan cap, when the scan was cut.
    ///
    /// `None` when nothing was cut, matching `files_total_count`: a total that
    /// equals the sample says nothing worth a wire field. Also `None` when the
    /// scan was cut but the count could not be read — `commit_scan_truncated`
    /// stays true, because reaching the cap is itself evidence the walk stopped
    /// early, and an unavailable count must never let a partial scan report
    /// itself complete.
    pub commit_scan_window_commits: Option<usize>,
    pub mttr_hours: f64,
    pub is_mttr_approximation: bool,
    pub window_days: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FileBlob {
    pub path: String,
    pub is_binary: bool,
    pub is_image: bool,
    pub mime: String,
    pub text: Option<String>,
    pub base64: Option<String>,
    /// Bytes that `text` shows as U+FFFD because they are not valid UTF-8.
    /// Non-zero means `text` is not a faithful copy and must not be saved.
    pub invalid_utf8_bytes: usize,
    /// The file's line-ending style; `None` for binary files.
    pub eol: Option<LineEnding>,
    /// The version of the working-tree file these bytes are (see
    /// `diff::content_token`), which a save hands back as `expected_base`:
    /// `"absent"` when the working tree has no file and the index supplied the
    /// content, `None` for a commit read, which is not a file on disk.
    #[serde(default)]
    pub disk_base: Option<String>,
}

pub struct GitReader;

/// How long an ownership report may spend blaming before it stops and says it
/// is partial. A wall-clock bound on latency, so a report that runs past it is
/// not kept: the next ask measures again. The same value in every build; a test
/// that must not race the machine sets its own with [`with_deadline`].
const OWNERSHIP_DEADLINE: Duration = Duration::from_secs(10);

/// Maximum concurrent `git blame` workers for one ownership report. Capped
/// well below `SPAWN_LIMIT_CEILING` (16) so active child processes stay bounded
/// even when multiple repositories refresh together.
const BLAME_SCAN_WORKERS: usize = 6;

fn ownership_deadline() -> Duration {
    deadline_for(Bound::Ownership, OWNERSHIP_DEADLINE)
}

/// The wall-clock bounds a test may replace on its own thread. Each has one
/// constant; this names the seam, not a second value.
#[derive(Clone, Copy)]
enum Bound {
    Ownership,
    LangStats,
    BranchStats,
}

/// How many [`Bound`]s there are: the size of a thread's override table.
#[cfg(test)]
const BOUNDS: usize = 3;

/// `shipped`, unless this thread's test replaced it. Thread-local, so a test
/// that lifts a bound cannot lift it for its neighbours.
fn deadline_for(bound: Bound, shipped: Duration) -> Duration {
    #[cfg(test)]
    if let Some(deadline) = DEADLINE_OVERRIDES.with(|cell| cell.get()[bound as usize]) {
        return deadline;
    }
    let _ = bound;
    shipped
}

/// The bound for a test that counts on a clean report being kept. 128 blames
/// take over 10 s at load 30-60, the report comes back partial, and the next
/// ask measures them all again: such a test would be measuring the machine.
#[cfg(test)]
const UNHURRIED: Duration = Duration::from_secs(30 * 60);

#[cfg(test)]
thread_local! {
    static DEADLINE_OVERRIDES: std::cell::Cell<[Option<Duration>; BOUNDS]> =
        const { std::cell::Cell::new([None; BOUNDS]) };
}

/// Runs `body` with `bound` set to `deadline` on this thread.
#[cfg(test)]
fn with_deadline<T>(bound: Bound, deadline: Duration, body: impl FnOnce() -> T) -> T {
    let before = DEADLINE_OVERRIDES.with(std::cell::Cell::get);
    let _restore = std::mem::DropGuard::new(before, |prev| {
        DEADLINE_OVERRIDES.with(|cell| cell.set(prev));
    });
    let mut next = before;
    next[bound as usize] = Some(deadline);
    DEADLINE_OVERRIDES.with(|cell| cell.set(next));
    body()
}

impl GitReader {
    /// Hard ceiling for one history walk. Callers paginate past this instead
    /// of lifting it, so no single request can ask git for an unbounded log.
    pub const MAX_HISTORY_COMMITS: usize = 100_000;

    pub fn count_branches(repo_path: &str) -> Result<BranchCounts, CommandError> {
        let repo = validate_repo_git_safe(repo_path)?;
        let remote_names = configured_remote_names(&repo);
        let ref_generation = ref_cache::stamp(&repo, BRANCH_NAMESPACES)
            .and_then(|s| s.settled_fingerprint())
            .map(|fp| format!("{fp:016x}"));
        let listing = list_against(&repo, &BRANCH_COUNT_QUERY, None, false)?;

        let mut local_total = 0usize;
        let mut remote_total = 0usize;
        let mut remote_totals_by_remote: std::collections::BTreeMap<String, usize> =
            std::collections::BTreeMap::new();

        for row in listing.rows()? {
            let refname = row.fields[0];
            if refname.is_empty() || is_remote_head(&remote_names, refname) {
                continue;
            }
            let (short, is_remote) = short_branch_name(refname);
            if is_remote {
                remote_total += 1;
                let owner = remotes::split_tracking_ref(&remote_names, short)
                    .map(|(remote, _)| remote.to_string())
                    .unwrap_or_else(|| "origin".to_string());
                *remote_totals_by_remote.entry(owner).or_insert(0) += 1;
            } else {
                local_total += 1;
            }
        }

        Ok(BranchCounts {
            local_total,
            remote_total,
            remote_totals_by_remote,
            ref_generation,
        })
    }

    pub fn list_branches_page(
        repo_path: &str,
        opts: BranchListQuery,
    ) -> Result<BranchPage, CommandError> {
        let repo = validate_repo_git_safe(repo_path)?;
        let remote_names = configured_remote_names(&repo);
        let ref_generation = ref_cache::stamp(&repo, BRANCH_NAMESPACES)
            .and_then(|s| s.settled_fingerprint())
            .map(|fp| format!("{fp:016x}"));

        let remote_filter = opts
            .remote
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let query_folded = opts
            .query
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_lowercase);

        // Determine the lightweight ref-name scan patterns for the requested scope.
        let remote_prefix;
        let scan_patterns: Vec<&str> = match opts.scope {
            BranchListScope::Local => vec!["refs/heads/"],
            BranchListScope::Remote => {
                if let Some(remote) = remote_filter {
                    if !remote.contains(['*', '?', '[']) {
                        remote_prefix = format!("refs/remotes/{remote}/");
                        vec![remote_prefix.as_str()]
                    } else {
                        vec!["refs/remotes/"]
                    }
                } else {
                    vec!["refs/remotes/"]
                }
            }
            BranchListScope::All => vec!["refs/heads/", "refs/remotes/"],
        };
        let scan_namespaces: &[&str] = match opts.scope {
            BranchListScope::Local => &["refs/heads"],
            BranchListScope::Remote => &["refs/remotes"],
            BranchListScope::All => BRANCH_NAMESPACES,
        };
        let count_query = RefQuery {
            namespaces: scan_namespaces,
            command: &["for-each-ref"],
            patterns: &scan_patterns,
            fields: "%(refname)",
        };
        let ref_listing = list_against(&repo, &count_query, None, false)?;

        let mut all_local_names: Vec<String> = Vec::new();
        let mut matching_refs: Vec<String> = Vec::new();
        for row in ref_listing.rows()? {
            let refname = row.fields[0];
            if refname.is_empty() || is_remote_head(&remote_names, refname) {
                continue;
            }
            let (short, is_remote) = short_branch_name(refname);
            if !is_remote {
                all_local_names.push(short.to_string());
            }
            if opts.scope == BranchListScope::Local && is_remote {
                continue;
            }
            if opts.scope == BranchListScope::Remote && !is_remote {
                continue;
            }
            if let Some(target_remote) = remote_filter {
                if !is_remote {
                    continue;
                }
                let owner = remotes::split_tracking_ref(&remote_names, short)
                    .map(|(remote, _)| remote)
                    .unwrap_or("origin");
                if owner != target_remote {
                    continue;
                }
            }
            if let Some(ref q) = query_folded {
                if !branch_name_matches_folded(q, &short.to_lowercase()) {
                    continue;
                }
            }
            matching_refs.push(refname.to_string());
        }

        let total = matching_refs.len();
        let offset = opts.offset.min(total);
        let end = match opts.limit {
            Some(limit) => offset.saturating_add(limit).min(total),
            None => total,
        };
        let has_more = end < total;
        let next_offset = if has_more { Some(end) } else { None };
        let page_refs = &matching_refs[offset..end];

        if page_refs.is_empty() {
            return Ok(BranchPage {
                branches: Vec::new(),
                total,
                has_more,
                next_offset,
                ref_generation,
            });
        }

        let DefaultBase {
            remote,
            remote_head: origin_head,
            base: default_base,
            ..
        } = default_base(&repo).checked()?;

        // When the requested slice is small and free of glob metacharacters,
        // pass the exact refnames to `for-each-ref` so git only formats and
        // computes ahead-behind for the page rather than the entire namespace.
        const EXACT_REF_ARGV_LIMIT: usize = 200;
        let use_exact_refs = page_refs.len() <= EXACT_REF_ARGV_LIMIT
            && page_refs.iter().all(|r| !r.contains(['*', '?', '[']));

        let exact_patterns: Vec<&str> = if use_exact_refs {
            page_refs.iter().map(String::as_str).collect()
        } else {
            scan_patterns.clone()
        };
        let page_query = RefQuery {
            namespaces: scan_namespaces,
            command: &["for-each-ref"],
            patterns: &exact_patterns,
            fields: BRANCH_LIST_FORMAT,
        };
        let listing = list_against(
            &repo,
            &page_query,
            default_base.as_ref().map(|(_, oid)| oid.as_str()),
            true,
        )?;
        let default_short = default_base.map(|(name, _)| name);

        let page_ref_set: Option<HashSet<&str>> = if use_exact_refs {
            None
        } else {
            Some(page_refs.iter().map(String::as_str).collect())
        };

        let mut branches = Vec::with_capacity(page_refs.len());
        for row in listing.rows()? {
            let refname = row.fields[1];
            if is_remote_head(&remote_names, refname) {
                continue;
            }
            if let Some(ref allowed) = page_ref_set {
                if !allowed.contains(refname) {
                    continue;
                }
            }
            branches.push(parse_branch_row(
                &row,
                &remote_names,
                default_short.as_ref(),
            ));
        }

        if opts.scope != BranchListScope::Remote && !all_local_names.is_empty() {
            let default_branch =
                pick_default_branch(&all_local_names, origin_head.as_deref(), &remote);
            for branch in &mut branches {
                if !branch.is_remote && branch.name == default_branch {
                    branch.is_default = true;
                }
            }
        }

        Ok(BranchPage {
            branches,
            total,
            has_more,
            next_offset,
            ref_generation,
        })
    }

    pub fn list_branches(repo_path: &str) -> Result<Vec<BranchInfo>, CommandError> {
        let repo = validate_repo_git_safe(repo_path)?;
        // The default branch follows the primary remote's HEAD, and the
        // primary remote is not always named "origin" (upstream, gitlab,
        // company forks); guessing origin here mislabels the churn base.
        // Resolving the default base BEFORE listing lets ahead-behind vs that
        // base ride the same for-each-ref process, so this call never blocks
        // on per-branch churn subprocesses.
        let DefaultBase {
            remote,
            remote_head: origin_head,
            base: default_base,
            ..
        } = default_base(&repo).checked()?;
        let remote_names = configured_remote_names(&repo);

        // Older git (<2.42) rejects the ahead-behind atom outright: the listing
        // retries once without it so it still works. Ahead/behind then stay
        // zero and cmd_branch_stats fills them progressively.
        let listing = list_against(
            &repo,
            &BRANCH_QUERY,
            default_base.as_ref().map(|(_, oid)| oid.as_str()),
            true,
        )?;
        let default_short = default_base.map(|(name, _)| name);

        let mut branches = Vec::new();
        // One line per ref; refnames and subjects cannot contain newlines or
        // NULs, so NUL-separated fields stay aligned.
        for row in listing.rows()? {
            let refname = row.fields[1];
            if is_remote_head(&remote_names, refname) {
                continue;
            }
            branches.push(parse_branch_row(
                &row,
                &remote_names,
                default_short.as_ref(),
            ));
        }

        let local_names: Vec<String> = branches
            .iter()
            .filter(|b| !b.is_remote)
            .map(|b| b.name.clone())
            .collect();
        let default_branch = pick_default_branch(&local_names, origin_head.as_deref(), &remote);
        for branch in &mut branches {
            if !branch.is_remote && branch.name == default_branch {
                branch.is_default = true;
            }
        }

        Ok(branches)
    }

    /// Computes churn for eligible branches against the resolved default
    /// branch.
    ///
    /// This is the expensive half of branch loading: up to
    /// MAX_BRANCH_STAT_TARGETS branches x 2 git processes. It runs after (not
    /// during) list_branches so the list renders immediately, and memoizes
    /// through the oid-keyed churn cache so repeat calls are cheap.
    pub fn branch_stats(repo_path: &str) -> Result<BranchStatsReport, CommandError> {
        Self::branch_stats_within(
            repo_path,
            deadline_for(Bound::BranchStats, BRANCH_STATS_CALL_BUDGET),
        )
    }

    /// [`Self::branch_stats`] with the walking budget named, so a test can
    /// exhaust it without a repository that takes five seconds to walk.
    fn branch_stats_within(
        repo_path: &str,
        budget: Duration,
    ) -> Result<BranchStatsReport, CommandError> {
        let repo = validate_repo_git_safe(repo_path)?;
        let DefaultBase {
            remote,
            remote_head: origin_head,
            base: probed_default,
            ..
        } = default_base(&repo).checked()?;
        let remote_names = configured_remote_names(&repo);

        // Cheap listing only: refnames and tips, no history walks here.
        // Refnames and object ids cannot contain NULs, so %00 fields stay
        // aligned where \x01 could be split by hostile ref-adjacent content.
        let stdout = match crate::engine::gix_refs::for_each_ref_name_and_oid(
            &repo,
            &["refs/heads/", "refs/remotes/"],
        )? {
            crate::engine::gix_refs::GixRead::Ok(text) => text,
            crate::engine::gix_refs::GixRead::Fallback(_) => ref_cache::git_text(
                &repo,
                BRANCH_NAMESPACES,
                &[
                    "for-each-ref",
                    "--format=%(refname)%00%(objectname)",
                    "refs/heads/",
                    "refs/remotes/",
                ],
            )?,
        };

        let mut local_names: Vec<String> = Vec::new();
        let mut targets: Vec<BranchStatTarget> = Vec::new();
        for line in stdout.lines() {
            let parts: Vec<&str> = line.split('\0').collect();
            if parts.len() < 2 || parts[1].is_empty() {
                continue;
            }
            let refname = parts[0];
            if is_remote_head(&remote_names, refname) {
                continue;
            }
            let (short, is_remote) = short_branch_name(refname);
            let (name, remote_name) = if is_remote {
                let remote = remotes::split_tracking_ref(&remote_names, short)
                    .map(|(owner, _)| owner.to_string());
                (short.to_string(), remote)
            } else {
                (short.to_string(), None)
            };
            if !is_remote {
                local_names.push(name.clone());
            }
            targets.push(BranchStatTarget {
                name,
                tip_commit_id: parts[1].to_string(),
                is_remote,
                remote_name,
            });
        }

        let default_branch = pick_default_branch(&local_names, origin_head.as_deref(), &remote);
        // Same resolution rules as list_branches' pre-listing probe; when that
        // finds nothing (no origin/HEAD, no conventional name), fall back to
        // pick_default_branch's choice now that the locals are known.
        let resolved_default = probed_default.or_else(|| {
            let full_ref = format!("refs/heads/{default_branch}");
            let oid = match crate::engine::gix_refs::verify_commit_ref(&repo, &full_ref) {
                Ok(crate::engine::gix_refs::GixRead::Ok(oid)) => oid,
                _ => {
                    let refname = format!("{full_ref}^{{commit}}");
                    git_text(&repo, &["rev-parse", "--verify", "--quiet", &refname])
                        .ok()
                        .map(|s| s.trim().to_string())
                        .filter(|s| !s.is_empty())
                }
            };
            oid.filter(|s| !s.is_empty() && validate_oid(s).is_ok())
                .map(|oid| (default_branch.clone(), oid))
        });
        let Some((compared_to, base_oid)) = resolved_default else {
            return Ok(BranchStatsReport {
                compared_to: default_branch.clone(),
                updates: Vec::new(),
                computed: 0,
                cached: 0,
                capped: false,
                compute_failures: 0,
            });
        };

        // Eligibility identical to the enrichment this command replaced:
        // skip the default branch and remote branches shadowed by a local twin.
        let local_set: HashSet<&str> = local_names.iter().map(String::as_str).collect();
        let mut eligible: Vec<BranchStatTarget> = Vec::new();
        for target in targets {
            if !target.is_remote && target.name == default_branch {
                continue;
            }
            if target.name == compared_to {
                continue;
            }
            if target.is_remote {
                let local =
                    strip_remote_prefix(target.name.as_str(), target.remote_name.as_deref());
                if local_set.contains(local) {
                    continue;
                }
            }
            eligible.push(target);
        }

        let (updates, computed, cached, capped, compute_failures) =
            compute_eligible_churn(&repo, &base_oid, eligible, budget);

        Ok(BranchStatsReport {
            compared_to,
            updates,
            computed,
            cached,
            capped,
            compute_failures,
        })
    }

    pub fn head_id(repo_path: &str) -> Result<String, CommandError> {
        let repo = validate_repo_git_safe(repo_path)?;
        if let crate::engine::gix_refs::GixRead::Ok(id) =
            crate::engine::gix_refs::rev_parse_head(&repo)?
        {
            return Ok(id);
        }
        Ok(process::with_spawn_source("git_reader.head_id", || {
            ref_cache::git_text(&repo, &["refs/heads"], &["rev-parse", "HEAD"])
        })?
        .trim()
        .to_string())
    }

    /// Short name of the repository's default branch: the primary remote's
    /// HEAD target when it declares one, else the first conventional name
    /// (`main`, `master`, `trunk`, `develop`) that exists locally or on that
    /// remote — or `None` when nothing resolves. Config and ref probes only,
    /// no history walk, so the graph load can run it alongside the walk.
    pub fn default_branch_name(repo_path: &str) -> Result<Option<String>, CommandError> {
        let repo = validate_repo_git_safe(repo_path)?;
        Ok(default_base(&repo).checked()?.base.map(|(name, _)| name))
    }

    pub fn read_commit_history(
        repo_path: &str,
        max_count: usize,
        revision: Option<&str>,
    ) -> Result<Vec<RawCommitNode>, CommandError> {
        // Named scope: stack hierarchies and AI commit-message context are
        // both about the branches a person works on. Machine-written
        // namespaces (agent turn checkpoints, prefetch mirrors) would supply
        // subjects nobody wrote as style examples.
        Self::read_commit_history_paged(repo_path, 0, max_count, revision, None, RefScope::Named)
    }

    /// Reads one page of history, oldest-first paging via `--skip`.
    ///
    /// A single walk is capped at [`MAX_HISTORY_COMMITS`] (plus one probe row
    /// for the caller's has_more check — see [`Self::page_count_limit`]);
    /// callers that need deeper history paginate rather than raise the cap, so
    /// a request can never ask git for an unbounded log on a monorepo-scale
    /// repository.
    ///
    /// `path` limits the walk to commits touching that path, and git — not the
    /// caller — decides what survives: `--parents` makes a path-limited log
    /// REWRITE each surviving commit's parent list to its nearest surviving
    /// ancestors, so `%P` names commits that are actually in the page. Filtering
    /// a full walk down to a path afterwards cannot do this: the survivors keep
    /// naming parents that were dropped, and the lane solver renders the result
    /// as disconnected stubs instead of a connected history.
    ///
    /// `scope` decides which refs seed the walk when `revision` is `None`.
    /// It is not a preference the walk may reinterpret: the same scope drives
    /// [`crate::graph::list_ref_decorations`], so every commit reached here is
    /// reachable from a ref that listing can name. See
    /// [`crate::graph::ref_scope`] for why the two must not drift.
    pub fn read_commit_history_paged(
        repo_path: &str,
        skip: usize,
        max_count: usize,
        revision: Option<&str>,
        filter: Option<&HistoryFilterSpec>,
        scope: RefScope,
    ) -> Result<Vec<RawCommitNode>, CommandError> {
        let repo = validate_repo_git_safe(repo_path)?;
        let count = Self::page_count_limit(max_count);
        let skipped = skip.min(Self::MAX_HISTORY_COMMITS);
        // History reads Git objects, not today's filesystem. A historical
        // file may now be a dangling link or live below a replaced directory.
        // Lexical confinement and a literal pathspec bound the object query.
        let path = filter.and_then(|f| f.path.as_deref());
        let spec = match path {
            Some(file_path) => {
                sandbox_join(&repo, file_path)?;
                Some(literal_pathspec(file_path))
            }
            None => None,
        };
        let chunk = history_chunk_size();
        // Each kept chunk is `chunk` rows plus the first row of the next one.
        // The graph asks for cap + 1 rows (the has_more probe), and a window
        // of one chunk plus that probe used to cost a second
        // `--skip=chunk -n chunk` walk for a single row. With the overlap a
        // window of n rows needs ceil((n - 1) / chunk) chunks, so chunk + 1
        // rows is one walk, and the chunks stay aligned (and kept) as before.
        let wire = chunk.saturating_add(1);
        // One stamp for the whole window: every chunk is kept under the refs
        // as they were before the first walk started, as a lone walk is.
        let stamp = ref_cache::stamp(&repo, history_namespaces(revision, scope));
        let stash = std::cell::RefCell::new(HashMap::new());
        let mut commits = if count <= wire {
            let run = ChunkRun {
                stamp: stamp.as_ref(),
                stash: &stash,
                chunk,
                last_start: skipped,
                ahead_tried: std::cell::Cell::new(false),
            };
            Self::history_chunk(
                &repo,
                skipped,
                count,
                revision,
                spec.as_deref(),
                filter,
                scope,
                &run,
            )?
        } else {
            // A long window is read as aligned chunks, each kept on its own.
            // One 100k-commit answer exceeded the cache's per-entry cap and
            // was never kept, so every "load more" walked and parsed the whole
            // window again; chunks stay under the cap, and growing the window
            // reads only the chunks it has not seen. A cold read is ONE walk:
            // its output is cut into the chunks the window still needs
            // ([`slice_history_walk`]) and each is kept under the key a walk
            // of that chunk alone would have had, instead of one `--skip`
            // walk per chunk, each of which re-walks every commit before it.
            let end = skipped.saturating_add(count);
            let first = skipped - skipped % chunk;
            let run = ChunkRun {
                stamp: stamp.as_ref(),
                stash: &stash,
                chunk,
                // The loop below reads chunks while `start + 1 < end`.
                last_start: first + ((end - 2 - first) / chunk) * chunk,
                ahead_tried: std::cell::Cell::new(false),
            };
            let mut start = first;
            let mut taken_to = skipped;
            let mut commits = Vec::with_capacity(count);
            while start.saturating_add(1) < end {
                let rows = Self::history_chunk(
                    &repo,
                    start,
                    wire,
                    revision,
                    spec.as_deref(),
                    filter,
                    scope,
                    &run,
                )?;
                let ended = rows.len() < wire;
                let to = end.min(start + rows.len());
                if to > taken_to {
                    commits.extend(rows.into_iter().skip(taken_to - start).take(to - taken_to));
                    taken_to = to;
                }
                if ended {
                    break;
                }
                start += chunk;
            }
            commits
        };
        mark_shallow_boundary(&repo, &mut commits)?;
        Ok(commits)
    }

    /// One `git log` page: `count` commits after `skip`, parsed. Each distinct
    /// (skip, count) is its own kept answer in [`ref_cache`].
    #[allow(clippy::too_many_arguments)]
    fn history_chunk(
        repo: &Path,
        skip: usize,
        count: usize,
        revision: Option<&str>,
        spec: Option<&str>,
        filter: Option<&HistoryFilterSpec>,
        scope: RefScope,
        run: &ChunkRun<'_>,
    ) -> Result<Vec<RawCommitNode>, CommandError> {
        let argv = history_log_args(skip, count, revision, spec, filter, scope)?;
        let args: Vec<&str> = argv.iter().map(String::as_str).collect();
        // The graph, the history list and the AI context ask for the same
        // page at once after a change; queued identical walks share a child.
        // The walk is a function of the refs it starts from and of objects,
        // which never change, so a refresh caused by a working-tree edit is
        // answered without a walk.
        let stdout = ref_cache::through_stamped(repo, &args, run.stamp, || {
            if let Some(text) = run.stash.borrow_mut().remove(&skip) {
                return Ok((text, true));
            }
            if run.last_start > skip && !run.ahead_tried.replace(true) {
                // Chunks follow this one in the window, and none is held:
                // one walk from here to the window's last chunk answers all.
                let wire = run.chunk.saturating_add(1);
                let rows = run.last_start + wire - skip;
                let long = history_log_args(skip, rows, revision, spec, filter, scope)?;
                let long: Vec<&str> = long.iter().map(String::as_str).collect();
                let (text, cut) = git_cli::git_text_capped_shared(repo, &long, history_walk_cap())?;
                let mut pieces =
                    slice_history_walk(&text, skip, run.chunk, wire, run.last_start, cut.is_none())
                        .into_iter();
                // A walk cut at the output cap or a deadline may not even
                // cover this chunk; then it is read on its own, as before.
                if let Some((start, first)) = pieces.next() {
                    debug_assert_eq!(start, skip);
                    run.stash.borrow_mut().extend(pieces);
                    return Ok((first, true));
                }
            }
            git_cli::git_text_shared(repo, &args).map(|text| (text, true))
        })?;

        // Each record is exactly six NUL-delimited fields plus its terminator.
        // `format:` separates entries with a bare newline AFTER our %x00, so
        let mut commits = Vec::new();
        for record in stdout.split('\x00') {
            let record = record.trim_matches('\n');
            if record.is_empty() {
                continue;
            }
            if let Some(node) = parse_history_record(record) {
                commits.push(node);
            }
        }
        Ok(commits)
    }

    /// `-n` bound handed to git for one history page: the caller's cap plus
    /// one overshoot slot.
    ///
    /// The extra slot exists only for the caller's has_more probe:
    /// cmd_get_commit_graph fetches cap+1 rows and drops the overflow before
    /// lanes are solved. Clamping back down to the ceiling here swallowed that
    /// probe at exactly MAX_HISTORY_COMMITS, so a repository at the ceiling
    /// reported has_more=false forever while silently truncating its history —
    /// truncation presented as fact. Only the count widens; `skip` keeps its
    /// own clamp because paging past the window is a separate concern from
    /// probing one row past it.
    pub(crate) fn page_count_limit(max_count: usize) -> usize {
        max_count.clamp(1, Self::MAX_HISTORY_COMMITS.saturating_add(1))
    }

    /// Most branch tips one [`Self::first_parent_pass`] takes on its command
    /// line. More than this is refused (every branch is then reported
    /// unresolved), never silently truncated.
    pub const MAX_PASS_TIPS: usize = 2_048;

    /// One shared first-parent pass over every tip in `tips`: a single
    /// `rev-list --first-parent --parents`, so the first-parent chains of any
    /// number of branches cost one process instead of one each.
    ///
    /// This repairs the stack hierarchy on long-lived repositories where the
    /// global history window ends before a branch's fork point. The pass is
    /// bounded twice: by `max_commits` commits in all (shared between the
    /// tips, since their chains overlap) and by `deadline`. A pass that hits
    /// the commit cap says so ([`FirstParentPass::truncated`]) and a chain it
    /// did not finish is [`FirstParentChain::Unfinished`]; a deadline or a
    /// failed git is an `Err`. Neither is ever read as "rooted".
    ///
    /// The answer is a function of the refs the tips came from, so it goes
    /// through [`ref_cache`] over `refs/heads`: a tick with no ref movement is
    /// answered without a process. Nothing is excluded with `--not`: a tip
    /// that descends from another branch (the default branch, usually) would
    /// remove the very commits the walk is looking for.
    pub fn first_parent_pass(
        repo_path: &str,
        tips: &[String],
        max_commits: usize,
        deadline: Duration,
    ) -> Result<FirstParentPass, CommandError> {
        let repo = validate_repo_git_safe(repo_path)?;
        let mut unique: Vec<&str> = tips.iter().map(String::as_str).collect();
        unique.sort_unstable();
        unique.dedup();
        if unique.len() > Self::MAX_PASS_TIPS {
            return Err(format!(
                "{} branch tips exceed the {} one first-parent pass takes",
                unique.len(),
                Self::MAX_PASS_TIPS
            )
            .into());
        }
        for tip in &unique {
            validate_oid(tip)?;
        }
        let cap = max_commits.clamp(1, Self::MAX_HISTORY_COMMITS);
        let count_arg = format!("--max-count={cap}");
        let mut args: Vec<&str> = vec!["rev-list", "--first-parent", "--parents", &count_arg];
        args.extend(unique);
        let stdout = ref_cache::through(&repo, &["refs/heads"], &args, || {
            git_text_with_timeout(&repo, &args, deadline).map(|text| (text, true))
        })?;
        let mut parents = HashMap::new();
        for line in stdout.lines() {
            let mut ids = line.split_whitespace();
            let Some(commit) = ids.next() else { continue };
            parents.insert(commit.to_string(), ids.next().map(str::to_string));
        }
        Ok(FirstParentPass {
            truncated: parents.len() >= cap,
            parents,
        })
    }

    /// Porcelain status. `PINNED_GIT_CONFIG` sets `core.fsmonitor=false` on
    /// every spawned git command so a deadlocked `fsmonitor--daemon` socket
    /// cannot hang reads, and `worktree::status_cell` uses in-process `gix`
    /// status by default before falling back to this argv.
    pub const STATUS_ARGV: &'static [&'static str] = crate::engine::git_cli::STATUS_ARGV;

    pub fn get_status(repo_path: &str) -> Result<Vec<FileStatus>, CommandError> {
        Self::get_status_since(repo_path, Instant::now())
    }

    /// [`Self::get_status`] that takes the raw status from any read of this
    /// worktree begun at or after `not_before`, whoever made it: the stages of
    /// one pass share a read of each worktree (see
    /// [`crate::engine::worktree`]'s status cell).
    pub fn get_status_since(
        repo_path: &str,
        not_before: Instant,
    ) -> Result<Vec<FileStatus>, CommandError> {
        Self::get_status_in(
            repo_path,
            UntrackedBudget::SHIPPED,
            not_before,
            NumstatReach::ChangedPaths,
        )
    }

    /// Lightweight summary status bounded by `deadline`, skipping `git diff
    /// --numstat -z` and untracked file line-counting for insights snapshots
    /// that only need file counts and status classifications.
    pub(crate) fn get_status_summary_since(
        repo_path: &str,
        deadline: Option<&crate::engine::worktree::ScanDeadline>,
        not_before: Instant,
    ) -> Result<Vec<FileStatus>, CommandError> {
        let repo = validate_repo_git_safe(repo_path)?;
        let stdout = crate::engine::worktree::read_status_since(&repo, deadline, not_before)?.bytes;
        Ok(Self::status_summary_from_porcelain(stdout.as_bytes()))
    }

    /// Parses `git status --porcelain=v1 -z` bytes into [`FileStatus`] rows
    /// without running `numstat` or opening untracked files.
    pub(crate) fn status_summary_from_porcelain(stdout: &[u8]) -> Vec<FileStatus> {
        parse_status_records(stdout)
            .into_iter()
            .map(|record| {
                let RawStatusRecord {
                    index_status,
                    work_status,
                    path,
                    old_path,
                } = record;
                let StatusKind {
                    conflicted: is_conflicted,
                    staged: is_staged,
                    ..
                } = status_kind(index_status, work_status);
                let warnings = undecodable_path_warning(&path).into_iter().collect();
                FileStatus {
                    path,
                    old_path,
                    status_code: format!("{index_status}{work_status}"),
                    is_staged,
                    is_conflicted,
                    additions: 0,
                    deletions: 0,
                    staged_additions: Some(0),
                    staged_deletions: Some(0),
                    unstaged_additions: Some(0),
                    unstaged_deletions: Some(0),
                    warnings,
                }
            })
            .collect()
    }

    /// [`Self::get_status`] with `untracked` as the most it may read to count
    /// untracked files' lines; a row past it carries a warning instead.
    #[cfg(test)]
    fn get_status_with_budget(
        repo_path: &str,
        untracked: UntrackedBudget,
    ) -> Result<Vec<FileStatus>, CommandError> {
        Self::get_status_in(
            repo_path,
            untracked,
            Instant::now(),
            NumstatReach::ChangedPaths,
        )
    }

    /// [`Self::get_status`] with both numstats read over the whole tree, as
    /// every status did before they were limited to the reported paths. The
    /// baseline arm of the `repo_read` benchmark, and the oracle the parity
    /// test compares against.
    #[doc(hidden)]
    pub fn get_status_whole_tree_numstat(repo_path: &str) -> Result<Vec<FileStatus>, CommandError> {
        Self::get_status_in(
            repo_path,
            UntrackedBudget::SHIPPED,
            Instant::now(),
            NumstatReach::WholeTree,
        )
    }

    fn get_status_in(
        repo_path: &str,
        untracked: UntrackedBudget,
        not_before: Instant,
        reach: NumstatReach,
    ) -> Result<Vec<FileStatus>, CommandError> {
        let repo = validate_repo_git_safe(repo_path)?;
        // -z disables path quoting outright; core.quotepath=off is kept as
        // belt-and-braces so a future non-z invocation still gets raw UTF-8.
        // -u ensures all untracked files are individually enumerated rather
        // than collapsed into directory roots. `GIT_OPTIONAL_LOCKS=0` is set
        // on every git child, so this status does not rewrite the index and
        // re-trigger the watcher.
        let stdout = crate::engine::worktree::read_status_since(&repo, None, not_before)?.bytes;
        let records = parse_status_records(stdout.as_bytes());
        // Each numstat is read only for the rows below that look it up, so a
        // tree with nothing staged never needs the cached one, and a clean
        // tree needs neither: the status poll of an idle tab is one process,
        // not three. Skipping is not guessing: no row reads an answer that
        // was not asked for.
        let rows = || records.iter().map(|r| (r.index_status, r.work_status));
        let reads_index = rows().any(|(index, work)| status_kind(index, work).staged);
        let reads_work = rows().any(|(index, work)| status_kind(index, work).work_changed);
        // numstat failures are surfaced, not laundered into "zero churn": a
        // broken diff must fail the report rather than fabricate numbers, and
        // records that decode but carry unparseable counts ride their row as
        // an explicit warning instead of reading as fact.
        //
        // Each numstat is limited to the paths its rows look up (see
        // [`numstat_pathspecs`]); past the bound it reads the whole tree.
        let numstat_work = if reads_work {
            let paths = numstat_pathspecs(
                records
                    .iter()
                    .filter(|r| status_kind(r.index_status, r.work_status).work_changed),
                reach,
                cfg!(windows),
            );
            read_numstat(&repo, &["diff", "--numstat", "-z"], paths)?
        } else {
            NumstatParse::default()
        };
        let numstat_index = if reads_index {
            let paths = numstat_pathspecs(
                records
                    .iter()
                    .filter(|r| status_kind(r.index_status, r.work_status).staged),
                reach,
                cfg!(windows),
            );
            read_numstat(&repo, &["diff", "--cached", "--numstat", "-z"], paths)?
        } else {
            NumstatParse::default()
        };

        let mut untracked_scan = UntrackedScan::new(&repo, untracked);
        let mut statuses = Vec::new();
        for record in records {
            let RawStatusRecord {
                index_status,
                work_status,
                path,
                old_path,
            } = record;
            let StatusKind {
                conflicted: is_conflicted,
                staged: is_staged,
                untracked: is_untracked,
                work_changed: is_work_changed,
            } = status_kind(index_status, work_status);

            // Staged churn from numstat_index (for files with changes staged in index)
            let (staged_add, staged_del) = if is_staged {
                numstat_index
                    .churn
                    .get(&path)
                    .or_else(|| old_path.as_ref().and_then(|op| numstat_index.churn.get(op)))
                    .copied()
                    .unwrap_or((0, 0))
            } else {
                (0, 0)
            };

            let mut warnings: Vec<String> = Vec::new();
            // Unstaged churn: untracked files count file lines directly; modified working-tree files read numstat_work
            let (work_add, work_del) = if is_untracked {
                let lines = match sandbox_join_entry(&repo, &path) {
                    Ok(safe_path) => untracked_scan.lines(&safe_path),
                    Err(_) => UntrackedLines::NotCounted(UNTRACKED_UNREADABLE),
                };
                match lines {
                    UntrackedLines::Counted(lines) => (lines, 0),
                    UntrackedLines::NotCounted(why) => {
                        warnings.push(why.to_string());
                        (0, 0)
                    }
                }
            } else if is_work_changed {
                numstat_work
                    .churn
                    .get(&path)
                    .or_else(|| old_path.as_ref().and_then(|op| numstat_work.churn.get(op)))
                    .copied()
                    .unwrap_or((0, 0))
            } else {
                (0, 0)
            };

            let additions = staged_add + work_add;
            let deletions = staged_del + work_del;

            if is_staged {
                for (warned_path, reason) in &numstat_index.issues {
                    if warned_path == &path || old_path.as_deref() == Some(warned_path) {
                        warnings.push(reason.clone());
                    }
                }
            }
            if is_work_changed {
                for (warned_path, reason) in &numstat_work.issues {
                    if warned_path == &path || old_path.as_deref() == Some(warned_path) {
                        warnings.push(reason.clone());
                    }
                }
            }

            warnings.extend(undecodable_path_warning(&path));
            statuses.push(FileStatus {
                path,
                old_path,
                status_code: format!("{}{}", index_status, work_status),
                is_staged,
                is_conflicted,
                additions,
                deletions,
                staged_additions: Some(staged_add),
                staged_deletions: Some(staged_del),
                unstaged_additions: Some(work_add),
                unstaged_deletions: Some(work_del),
                warnings,
            });
        }
        untracked_scan.finish();
        Ok(statuses)
    }

    /// Blames `file_path` in the working tree, or as it stood at `revision`.
    ///
    /// The revision form reads only the object database: the working-tree
    /// file may be gone, renamed, or differ, so none of the on-disk checks or
    /// the uncommitted-file fallback apply. The revision is peeled to a
    /// commit oid first, so a branch moving mid-read cannot change which
    /// commit the answer describes.
    pub fn get_file_blame(
        repo_path: &str,
        file_path: &str,
        revision: Option<&str>,
        options: Option<&crate::engine::investigation::BlameOptions>,
    ) -> Result<Vec<BlameLine>, CommandError> {
        let repo = validate_repo_git_safe(repo_path)?;
        if let Some(revision) = revision {
            return blame_at_revision(&repo, file_path, revision, options);
        }
        // Canonical join resolves existing prefixes through symlinks so a
        // symlinked directory cannot redirect the read outside the repository;
        // not-yet-tracked leaves stay lexical.
        let dest = sandbox_join_canonical(&repo, file_path)?;
        let metadata = std::fs::metadata(&dest)
            .map_err(|e| format!("Blame unavailable: cannot read file: {e}"))?;
        if !metadata.is_file() {
            return Err("Blame unavailable: selected path is not a regular file".into());
        }
        check_working_tree_size(&dest, MAX_WORKING_TREE_BYTES)?;
        // NOTE: no :(literal) magic here. `git blame` treats its <file>
        // argument as a literal path, NOT a pathspec (globs do not widen:
        // "weird?.txt" with no such literal file fails outright), and it
        // rejects pathspec magic entirely ("fatal: no such path
        // ':(literal)...' in HEAD"), so prefixing would break every call.
        // `--porcelain` states a commit's ~10 metadata lines once and then
        // costs one header line per source line, so a file's blame is a small
        // multiple of the file itself (`--line-porcelain` repeated the metadata
        // for every line). This Vec-only API cannot label a prefix as
        // incomplete, so hitting the cap must fail visibly instead of
        // returning partial data.
        let owned_args =
            crate::engine::investigation::build_blame_args(&repo, file_path, None, options)?;
        let arg_refs: Vec<&str> = owned_args.iter().map(String::as_str).collect();
        let result = git_text_capped(&repo, &arg_refs, budget::MAX_BLAME_BYTES);
        let (stdout, incomplete) = match result {
            Ok(result) => result,
            Err(error) => {
                // Classify via Git's status protocol, not English stderr.
                // Try real blame first to preserve Git's own attribution.
                let spec = literal_pathspec(file_path);
                let status = git_text(
                    &repo,
                    &[
                        "status",
                        "--porcelain=v1",
                        "-z",
                        "--untracked-files=all",
                        "--ignored=matching",
                        "--",
                        &spec,
                    ],
                )?;
                let records = parse_status_records(status.as_bytes());
                let mut new_file = false;
                for record in records.iter().filter(|record| record.path == file_path) {
                    let codes = (record.index_status, record.work_status);
                    if matches!(codes, ('?', '?') | ('!', '!') | ('A', ' ' | 'M')) {
                        new_file = true;
                    } else {
                        // Conflicts and staged deletions still need real
                        // history; an untracked duplicate must not hide them.
                        return Err(error);
                    }
                }
                if !new_file {
                    return Err(error);
                }
                return uncommitted_file_blame(&repo, &dest);
            }
        };
        if let Some(reason) = incomplete {
            return Err(format!("Blame unavailable: {}", reason.describe()).into());
        }
        bound_blame_payload(parse_blame_porcelain_for_path(
            &stdout,
            false,
            Some(file_path),
        )?)
    }

    /// Lists every path the file explorer may show: tracked files plus
    /// untracked-but-not-ignored working-tree files.
    ///
    /// Returns working-tree file paths from `git ls-files -z --cached --others
    /// --exclude-standard`. This deliberately does not go through `dcgrep
    /// files`: on a 4,000-file repository `scripts/bench-dcgrep.mjs` measured
    /// it 2.2-2.5x slower than `git ls-files` (dcgrep search is the faster arm
    /// and stays on dcgrep).
    ///
    /// `--cached --others --exclude-standard` is deliberately the same
    /// enumeration [`GitReader::get_repo_language_stats`] uses: `--cached`
    /// covers the index; `--others --exclude-standard` adds untracked files
    /// while excluding exactly what standard ignore rules (.gitignore,
    /// .git/info/exclude, core.excludesFile) ignore — so build output never
    /// appears and a freshly saved source file does. `-z` with
    /// `core.quotepath=off` delivers raw UTF-8 paths NUL-separated, the same
    /// belt-and-braces pairing as [`GitReader::get_status`], so spaces,
    /// quotes, glob characters, and non-ASCII names survive verbatim.
    pub fn list_repo_files(repo_path: &str) -> Result<Vec<String>, CommandError> {
        let repo = validate_repo_git_safe(repo_path)?;
        let stdout = git_text(
            &repo,
            &[
                "-c",
                "core.quotepath=off",
                "ls-files",
                "-z",
                "--cached",
                "--others",
                "--exclude-standard",
            ],
        )?;
        let mut files = parse_ls_files_entries(&stdout);
        if files.len() > MAX_REPO_FILES {
            return Err(format!(
                "File explorer unavailable: this repository contains more than {MAX_REPO_FILES} files"
            )
            .into());
        }
        let empty_dirs = list_empty_non_ignored_dirs(&repo, &files)?;
        if !empty_dirs.is_empty() {
            files.extend(empty_dirs);
            files.sort();
            files.dedup();
            if files.len() > MAX_REPO_FILES {
                return Err(format!(
                    "File explorer unavailable: this repository contains more than {MAX_REPO_FILES} files"
                )
                .into());
            }
        }
        Ok(files)
    }

    /// Diff text plus whether it was cut at [`budget::MAX_DIFF_BYTES`].
    ///
    /// The flag is not decoration: the viewer disables hunk staging on a
    /// truncated diff, because staging from a prefix would silently stage less
    /// than the rows on screen imply.
    pub fn diff_payload(text: String) -> DiffPayload {
        let (text, truncated) = budget::truncate_at_line_boundary(text, budget::MAX_DIFF_BYTES);
        let (secret_findings, secret_findings_total) = scan_diff_secrets(&text);
        DiffPayload {
            text,
            truncated,
            truncation_reason: truncated
                .then(|| Incomplete::OverCap(budget::MAX_DIFF_BYTES).describe()),
            secret_findings,
            secret_findings_total,
        }
    }

    pub fn get_file_diff(
        repo_path: &str,
        file_path: &str,
        is_staged: bool,
        ignore_whitespace: bool,
    ) -> Result<DiffPayload, CommandError> {
        let repo = validate_repo_git_safe(repo_path)?;
        if is_staged {
            sandbox_join(&repo, file_path)?;
        } else {
            sandbox_join_entry(&repo, file_path)?;
        }
        if !is_staged {
            // `git diff` emits nothing for untracked paths, which rendered a
            // blank diff pane for brand-new files. Synthesize git-shaped
            // new-file output from the worktree bytes instead.
            if let Some(synthesized) = untracked_new_file_diff(&repo, file_path)? {
                return Ok(Self::diff_payload(synthesized));
            }
        }
        // :(literal) stops `*?[` in a filename from widening the pathspec.
        let spec = literal_pathspec(file_path);
        let mut args = vec!["-c", "core.quotepath=off", "diff"];
        if is_staged {
            args.push("--cached");
        }
        if ignore_whitespace {
            args.push("-w");
        }
        args.push("--");
        args.push(spec.as_str());
        Self::capped_diff(&repo, &args)
    }

    /// Every diff read funnels here so no reader can forget the budget.
    fn capped_diff(repo: &Path, args: &[&str]) -> Result<DiffPayload, CommandError> {
        let (text, cut_by_engine) = git_text_capped(repo, args, budget::MAX_DIFF_BYTES)?;
        if let Some(reason) = cut_by_engine {
            // The drain stopped at a byte offset, so the last row is a
            // fragment (and, past a multi-byte character, a replacement char).
            // Drop it rather than render half a hunk line as a whole one.
            let text = budget::drop_partial_last_line(text);
            let (secret_findings, secret_findings_total) = scan_diff_secrets(&text);
            return Ok(DiffPayload {
                text,
                truncated: true,
                truncation_reason: Some(reason.describe()),
                secret_findings,
                secret_findings_total,
            });
        }
        Ok(Self::diff_payload(text))
    }

    /// The argv words that make `git show` render a merge as ordinary changes
    /// against its first parent: the one owner of "how a merge is rendered".
    /// The default (`--cc`) draws the patch as @@@ hunks the frontend cannot
    /// number and a clean merge as nothing at all. `--diff-merges` (git 2.31)
    /// is below the app's git floor ([`git_cli::MIN_GIT_VERSION`], 2.36), so
    /// there is one spelling and no capability probe on this path.
    fn merge_render_args_here() -> &'static [&'static str] {
        &["--diff-merges=first-parent"]
    }

    /// The one argv for a patch from `source`, whole or narrowed to
    /// `pathspecs`. A commit's file list and details take their merge
    /// rendering from [`Self::merge_render_args_here`] too, so the list, the counts
    /// and the hunks cannot disagree about a merge. A narrowed read must carry
    /// every path a rename or copy pairs (see [`Self::paired_sources`]).
    fn patch_args(
        source: PatchSource<'_>,
        pathspecs: &[String],
        diff_filter: Option<&'static str>,
    ) -> Vec<String> {
        let mut args: Vec<String> = vec!["-c".into(), "core.quotepath=off".into()];
        match source {
            PatchSource::Commit(commit_id) => {
                args.extend(["show".into(), "--unified=3".into()]);
                args.extend(
                    Self::merge_render_args_here()
                        .iter()
                        .map(|s| (*s).to_string()),
                );
                if let Some(filter) = diff_filter {
                    args.push(filter.into());
                }
                args.push("--format=".into());
                args.push(commit_id.into());
            }
            PatchSource::Between { from, to, mode } => {
                args.extend(["diff".into(), "--unified=3".into()]);
                if let Some(filter) = diff_filter {
                    args.push(filter.into());
                }
                match mode {
                    CompareMode::TwoDot => {
                        args.push(from.into());
                        args.push(to.into());
                    }
                    CompareMode::ThreeDot => {
                        args.push(format!("{from}...{to}"));
                    }
                }
            }
        }
        if !pathspecs.is_empty() {
            args.push("--".into());
            args.extend(pathspecs.iter().cloned());
        } else if matches!(source, PatchSource::Between { .. }) {
            args.push("--".into());
        }
        args
    }

    /// Runs [`Self::capped_diff`] with owned argv strings from [`Self::patch_args`].
    fn capped_diff_owned(repo: &Path, args: &[String]) -> Result<DiffPayload, CommandError> {
        let refs: Vec<&str> = args.iter().map(String::as_str).collect();
        Self::capped_diff(repo, &refs)
    }

    /// The source paths of the renames and copies `source` shows for `path`
    /// (or, for a directory, for anything under it), read with the same merge
    /// rendering and rename detection as the whole view. Git pairs a rename
    /// only when both its ends survive the pathspec, so a one-path read that
    /// leaves the old path out shows the new file as wholly added while the
    /// file list, which was never narrowed, counts it as the rename it is.
    ///
    /// The second value says why the list was cut at the byte cap, when it
    /// was: a rename whose record fell past the cut stays unpaired and is
    /// shown as an addition, which the caller must report rather than hide.
    fn paired_sources(
        repo: &Path,
        source: PatchSource<'_>,
        path: &str,
    ) -> Result<(Vec<String>, Option<String>), CommandError> {
        let mut args: Vec<String> = Vec::new();
        match source {
            PatchSource::Commit(commit_id) => {
                args.extend([
                    "show".into(),
                    "--name-status".into(),
                    "--diff-filter=RC".into(),
                    "-z".into(),
                ]);
                args.extend(
                    Self::merge_render_args_here()
                        .iter()
                        .map(|s| (*s).to_string()),
                );
                args.push("--format=".into());
                args.push(commit_id.into());
            }
            PatchSource::Between { from, to, mode } => {
                args.extend([
                    "diff".into(),
                    "--name-status".into(),
                    "--diff-filter=RC".into(),
                    "-z".into(),
                ]);
                match mode {
                    CompareMode::TwoDot => {
                        args.push(from.into());
                        args.push(to.into());
                    }
                    CompareMode::ThreeDot => {
                        args.push(format!("{from}...{to}"));
                    }
                }
                args.push("--".into());
            }
        }
        let refs: Vec<&str> = args.iter().map(String::as_str).collect();
        let (stdout, cut) = git_text_capped(repo, &refs, budget::MAX_COMMIT_NUMSTAT_BYTES)?;
        Ok((
            parse_paired_sources(&stdout, path),
            cut.map(|reason| reason.describe()),
        ))
    }

    pub fn get_commit_diff(repo_path: &str, commit_id: &str) -> Result<DiffPayload, CommandError> {
        let repo = validate_repo_git_safe(repo_path)?;
        validate_oid(commit_id)?;
        Self::capped_diff_owned(
            &repo,
            &Self::patch_args(PatchSource::Commit(commit_id), &[], None),
        )
    }

    pub fn get_commit_file_diff(
        repo_path: &str,
        commit_id: &str,
        file_path: &str,
    ) -> Result<DiffPayload, CommandError> {
        let repo = validate_repo_git_safe(repo_path)?;
        validate_oid(commit_id)?;
        Self::file_diff_paired(&repo, PatchSource::Commit(commit_id), file_path)
    }

    /// The change from `from` to `to` in either [`CompareMode::TwoDot`]
    /// (`git diff from to`, direct tree difference) or [`CompareMode::ThreeDot`]
    /// (`git diff from...to`, changes on `to` since the merge base). Both commit
    /// OIDs and branch refs are accepted.
    pub fn get_compare_diff(
        repo_path: &str,
        from: &str,
        to: &str,
        mode: CompareMode,
    ) -> Result<DiffPayload, CommandError> {
        let repo = validate_repo_git_safe(repo_path)?;
        validate_compare_ref(from)?;
        validate_compare_ref(to)?;
        Self::capped_diff_owned(
            &repo,
            &Self::patch_args(PatchSource::Between { from, to, mode }, &[], None),
        )
    }

    /// One file of [`Self::get_compare_diff`], with a rename paired to its
    /// source in both two-dot and three-dot modes.
    pub fn get_compare_file_diff(
        repo_path: &str,
        from: &str,
        to: &str,
        file_path: &str,
        mode: CompareMode,
    ) -> Result<DiffPayload, CommandError> {
        let repo = validate_repo_git_safe(repo_path)?;
        validate_compare_ref(from)?;
        validate_compare_ref(to)?;
        Self::file_diff_paired(&repo, PatchSource::Between { from, to, mode }, file_path)
    }

    /// The files [`Self::get_compare_diff`] changes, with their counts, capped
    /// like a commit's list and saying so when it was cut.
    pub fn get_compare_files(
        repo_path: &str,
        from: &str,
        to: &str,
        mode: CompareMode,
    ) -> Result<CompareFiles, CommandError> {
        let repo = validate_repo_git_safe(repo_path)?;
        validate_compare_ref(from)?;
        validate_compare_ref(to)?;
        let spec;
        let args: Vec<&str> = match mode {
            CompareMode::TwoDot => vec!["diff", "--numstat", "-z", from, to, "--"],
            CompareMode::ThreeDot => {
                spec = format!("{from}...{to}");
                vec!["diff", "--numstat", "-z", &spec, "--"]
            }
        };
        let (stdout, cut) = git_text_capped(&repo, &args, budget::MAX_COMMIT_NUMSTAT_BYTES)?;
        Ok(CompareFiles {
            files: parse_numstat_files(&stdout),
            truncated: cut.is_some(),
            truncation_reason: cut.map(|reason| reason.describe()),
        })
    }

    /// The plain git notes attached to each of `commit_ids`, in input order:
    /// whatever `git log --notes` displays, which is the default notes ref
    /// (`refs/notes/commits` unless `core.notesRef` says otherwise) plus any
    /// refs `notes.displayRef` adds. One `git log --no-walk` for the whole batch. A commit with
    /// no note answers `None`, which is a measured "no note", never a failed
    /// read: a failed read fails the call.
    pub fn get_commit_notes(
        repo_path: &str,
        commit_ids: &[String],
    ) -> Result<Vec<CommitNote>, CommandError> {
        let found = Self::log_field_per_commit(repo_path, commit_ids, "--notes", "%N", "notes")?;
        Ok(commit_ids
            .iter()
            .zip(found)
            .map(|(id, note)| CommitNote {
                commit_id: id.clone(),
                note: note.filter(|text| !text.trim().is_empty()),
            })
            .collect())
    }

    /// The message body (everything after the summary line) of each of
    /// `commit_ids`, in input order: one `git log --no-walk` that reads the
    /// commit objects and nothing else. The hover card's read, kept apart
    /// from [`Self::get_commit_details`], whose `git show --numstat` walks the
    /// whole patch — seconds on a commit that touched thousands of files, to
    /// answer a question about its message. An empty body is a real answer.
    pub fn get_commit_bodies(
        repo_path: &str,
        commit_ids: &[String],
    ) -> Result<Vec<CommitBody>, CommandError> {
        let found =
            Self::log_field_per_commit(repo_path, commit_ids, "--no-notes", "%b", "messages")?;
        Ok(commit_ids
            .iter()
            .zip(found)
            .map(|(id, body)| CommitBody {
                commit_id: id.clone(),
                body: body.unwrap_or_default(),
            })
            .collect())
    }

    /// One `git log --no-walk` field per commit, in input order; `None` for an
    /// id git printed nothing for. Bounded by [`MAX_NOTES_BATCH`] and refused
    /// whole when git's answer was cut, so a partial read never passes for a
    /// set of commits with nothing to say.
    fn log_field_per_commit(
        repo_path: &str,
        commit_ids: &[String],
        notes_flag: &str,
        placeholder: &str,
        what: &str,
    ) -> Result<Vec<Option<String>>, CommandError> {
        let repo = validate_repo_git_safe(repo_path)?;
        if commit_ids.len() > MAX_NOTES_BATCH {
            return Err(format!(
                "asked for the {what} of {} commits; at most {MAX_NOTES_BATCH} are read at once",
                commit_ids.len()
            )
            .into());
        }
        for id in commit_ids {
            validate_oid(id)?;
        }
        if commit_ids.is_empty() {
            return Ok(Vec::new());
        }
        let format = format!("--format=%H%x00{placeholder}%x1e");
        let mut args = vec!["log", "--no-walk=unsorted", notes_flag, format.as_str()];
        args.extend(commit_ids.iter().map(String::as_str));
        let (stdout, cut) = git_text_capped(&repo, &args, budget::MAX_COMMIT_NUMSTAT_BYTES)?;
        if let Some(reason) = cut {
            return Err(
                format!("the {what} could not be read whole: {}", reason.describe()).into(),
            );
        }
        let by_id = parse_log_fields(&stdout);
        Ok(commit_ids
            .iter()
            .map(|id| {
                by_id
                    .iter()
                    .find(|(full, _)| full.starts_with(id.as_str()))
                    .map(|(_, field)| field.clone().unwrap_or_default())
            })
            .collect())
    }

    /// One path of a patch from `source`, with renames and copies paired to
    /// their sources so the file reads as the rename it is.
    fn file_diff_paired(
        repo: &Path,
        source: PatchSource<'_>,
        file_path: &str,
    ) -> Result<DiffPayload, CommandError> {
        sandbox_join(repo, file_path)?;
        let mut specs = vec![literal_pathspec(file_path)];
        let narrowed = Self::capped_diff_owned(repo, &Self::patch_args(source, &specs, None))?;
        // Only an added file can be the other end of a rename or copy, so a
        // modified or deleted one costs exactly the one `git show` above, and
        // no path costs more than three.
        if !has_new_file_section(&narrowed.text) {
            return Ok(narrowed);
        }
        let (sources, list_cut) = Self::paired_sources(repo, source, file_path)?;
        if sources.is_empty() {
            return Ok(Self::note_pairing_list_cut(narrowed, list_cut, source));
        }
        // A file is read as added, copied or renamed whatever happened to its
        // source, so the source's own edit is left out of the read; a
        // directory also holds modified and deleted files, which stay.
        let diff_filter = has_section_at(&narrowed.text, file_path).then_some("--diff-filter=ACR");
        // The sources go on the command line, which has a size limit (32 KiB
        // on Windows); past a bounded few the commit is read whole and cut
        // down to the path instead.
        let fits = sources.len() <= MAX_PAIRED_SOURCES
            && sources
                .iter()
                .map(|source| source.len() + 16)
                .sum::<usize>()
                <= MAX_PAIRED_SOURCE_BYTES;
        let read = if fits {
            specs.extend(sources.iter().map(|source| literal_pathspec(source)));
            Self::capped_diff_owned(repo, &Self::patch_args(source, &specs, diff_filter))?
        } else {
            Self::capped_diff_owned(repo, &Self::patch_args(source, &[], diff_filter))?
        };
        // The source pathspecs can pull in another file's section (an old path
        // reused by a new file), and the whole read is every file's.
        let paired = keep_payload_under(read, file_path).unwrap_or(narrowed);
        Ok(Self::note_pairing_list_cut(paired, list_cut, source))
    }

    /// `payload` marked incomplete when the rename list it was paired from was
    /// cut: the text is not a prefix, but it may show a rename as an addition,
    /// and a view that may be wrong must not read as a whole one. The reason is
    /// a clause the viewer renders after "This diff".
    fn note_pairing_list_cut(
        mut payload: DiffPayload,
        list_cut: Option<String>,
        source: PatchSource<'_>,
    ) -> DiffPayload {
        if let Some(reason) = list_cut {
            let whose = match source {
                PatchSource::Commit(_) => "the commit's",
                PatchSource::Between { .. } => "the comparison's",
            };
            payload.truncated = true;
            payload.truncation_reason.get_or_insert(format!(
                "may show a renamed file as added: {whose} list of renames and copies {reason}"
            ));
        }
        payload
    }

    pub fn get_commit_files(
        repo_path: &str,
        commit_id: &str,
    ) -> Result<Vec<CommitFileChange>, CommandError> {
        let repo = validate_repo_git_safe(repo_path)?;
        validate_oid(commit_id)?;
        let mut args = vec!["show", "--pretty=format:", "--numstat", "-z"];
        args.extend_from_slice(Self::merge_render_args_here());
        args.push(commit_id);
        let stdout = git_text(&repo, &args)?;
        // Not capped here: this returns a bare `Vec`, which cannot say it is
        // a prefix, and a cut slice read as the whole list is the failure the
        // payload budgets exist to prevent. The commit pane no longer comes
        // through here; `get_commit_details` reads the same records in its
        // one capped `git show` and reports a cut.
        Ok(parse_numstat_files(&stdout))
    }

    pub fn get_file_content(
        repo_path: &str,
        file_path: &str,
        commit_id: Option<&str>,
    ) -> Result<String, CommandError> {
        Self::get_file_content_with_options(repo_path, file_path, commit_id, false)
    }

    /// Reads UTF-8 file text from a commit, the Git index (`from_index = true`
    /// when `commit_id` is `None`), or the working tree.
    pub fn get_file_content_with_options(
        repo_path: &str,
        file_path: &str,
        commit_id: Option<&str>,
        from_index: bool,
    ) -> Result<String, CommandError> {
        let blob = Self::read_file_blob(repo_path, file_path, commit_id, false, from_index)?;
        if let Some(text) = blob.text {
            Ok(text)
        } else {
            Err("File is binary".into())
        }
    }

    /// The editor open: the blob carries `disk_base`, the version a save of
    /// the draft is judged against, so it names the very bytes the user saw
    /// and is computed eagerly here.
    pub fn get_file_blob(
        repo_path: &str,
        file_path: &str,
        commit_id: Option<&str>,
    ) -> Result<FileBlob, CommandError> {
        Self::read_file_blob(repo_path, file_path, commit_id, true, false)
    }

    /// [`Self::get_file_blob`] for a read that only looks (file text for the
    /// code graph, `get_file_content`): no draft will be saved from it, so it
    /// does not pay the digest pass and `disk_base` is `None`.
    pub fn get_file_blob_view(
        repo_path: &str,
        file_path: &str,
        commit_id: Option<&str>,
    ) -> Result<FileBlob, CommandError> {
        Self::read_file_blob(repo_path, file_path, commit_id, false, false)
    }

    fn read_file_blob(
        repo_path: &str,
        file_path: &str,
        commit_id: Option<&str>,
        with_base: bool,
        from_index: bool,
    ) -> Result<FileBlob, CommandError> {
        let repo = validate_repo_git_safe(repo_path)?;
        sandbox_join(&repo, file_path)?;
        let mut disk_base = None;
        let bytes = if let Some(id) = commit_id {
            crate::engine::git_writer::validate_oid_or_revision(id)?;
            if id.contains(':') {
                return Err("Invalid revision".into());
            }
            read_commit_blob(&repo, id, file_path)?
        } else if from_index {
            read_index_blob(&repo, file_path)?
        } else {
            match sandbox_join_canonical(&repo, file_path) {
                Ok(dest) if dest.exists() => {
                    let bytes = read_working_tree_file(&dest, MAX_WORKING_TREE_BYTES)?;
                    if with_base {
                        disk_base = Some(crate::diff::content_token(Some(&bytes)));
                    }
                    bytes
                }
                Ok(_) => {
                    if with_base {
                        disk_base = Some(crate::diff::content_token(None));
                    }
                    read_index_blob(&repo, file_path)?
                }
                Err(err) if git_cli::is_sandbox_symlink_escape(&err) => {
                    // Outbound Git symlink: return the link text, never the
                    // target. Coverage and the file viewer both hit this for
                    // workspace vendor crates (dc-verify → Manvi).
                    let entry = sandbox_join_entry(&repo, file_path)?;
                    std::fs::read_link(&entry)
                        .map_err(|e| format!("Cannot read symlink '{file_path}': {e}"))?
                        .into_os_string()
                        .into_encoded_bytes()
                }
                Err(err) => return Err(err.into()),
            }
        };

        Ok(build_file_blob(file_path, &bytes, disk_base))
    }

    /// One commit's metadata and changed files, from a single `git show`.
    ///
    /// A commit is immutable by object id, so a complete answer for a full id
    /// is kept in [`ref_cache`] and re-selecting the commit spawns nothing. An
    /// abbreviated id is not a stable name (it can become ambiguous as objects
    /// arrive), so it is read every time rather than keyed.
    pub fn get_commit_details(
        repo_path: &str,
        commit_id: &str,
    ) -> Result<CommitDetails, CommandError> {
        Self::commit_details_capped(repo_path, commit_id, budget::MAX_COMMIT_NUMSTAT_BYTES)
    }

    fn commit_details_capped(
        repo_path: &str,
        commit_id: &str,
        cap: usize,
    ) -> Result<CommitDetails, CommandError> {
        let repo = validate_repo_git_safe(repo_path)?;
        validate_oid(commit_id)?;
        let mut args = vec!["show", "--numstat", "-z"];
        args.extend_from_slice(Self::merge_render_args_here());
        // `%ad`/`%cd` follow `log.date`; pin git's default rendering
        // so a developer's `relative` or `human` does not stale the
        // dates the panel shows.
        args.push("--date=default");
        args.push(COMMIT_SHOW_FORMAT);
        args.push(commit_id);
        let (stdout, cut) = if crate::engine::git_writer::is_full_oid(commit_id) {
            ref_cache::git_text_capped(&repo, &[], &args, cap)?
        } else {
            git_text_capped(&repo, &args, cap)?
        };
        parse_commit_show(&stdout, cut.as_ref())
    }

    /// [`tip_counts_against`] by repository path, for the command benches, which
    /// cannot reach the crate-private function.
    #[doc(hidden)]
    pub fn bench_tip_counts(repo_path: &str, base_oid: &str) -> Option<usize> {
        let repo = validate_repo_git_safe(repo_path).ok()?;
        tip_counts_against(&repo, base_oid).map(|counts| counts.len())
    }

    pub fn list_tags(repo_path: &str) -> Result<TagList, CommandError> {
        Self::list_tags_page(repo_path, 0, Some(TAG_LIST_CAP))
    }

    /// Lists tags newest-first with offset/limit pagination while preserving
    /// the true `total_count` before slicing. `limit: None` returns every
    /// remaining tag from `offset` onward; an `offset` past `total_count`
    /// clamps cleanly and returns an empty page.
    pub fn list_tags_page(
        repo_path: &str,
        offset: usize,
        limit: Option<usize>,
    ) -> Result<TagList, CommandError> {
        let repo = validate_repo_git_safe(repo_path)?;
        // A tag row could name a commit but never say where that commit stood.
        // Work parked on a tag (`retired/...`) sits on no branch, so the branch
        // list and the cleanup plan — both of which read only refs/heads and
        // refs/remotes — are blind to it, while the graph still draws it a lane
        // shaped exactly like an unmerged branch. Resolving the base the way
        // `list_branches` resolves it means a tag and a branch are measured
        // against the same thing, and it rides this one listing process.
        let default_base = default_base(&repo).checked()?.base;

        // Older git (<2.42) rejects the ahead-behind atom outright: the listing
        // retries once without it. Every tag is then UNCOMPARED rather than
        // zero-ahead — see `TagInfo::compared_to`.
        let listing = list_against(
            &repo,
            &TAG_QUERY,
            default_base.as_ref().map(|(_, oid)| oid.as_str()),
            true,
        )?;
        let base_name = listing
            .measured()
            .then(|| default_base.map(|(name, _)| name))
            .flatten();

        let mut tags = Vec::new();
        for row in listing.rows()? {
            let parts = row.fields;
            // Lightweight tags have no peeled id; theirs is already a commit.
            let peeled = parts[3].trim();
            let commit_id = if peeled.is_empty() { parts[1] } else { peeled };
            // Per ROW, not per listing: one tag git could not compare must
            // not blind the rest, nor borrow their base.
            let measured = base_name
                .as_ref()
                .and_then(|name| row.counts.map(|counts| (counts, name.clone())));
            let (commits_ahead_of_base, commits_behind_base) =
                measured.as_ref().map(|(c, _)| *c).unwrap_or((0, 0));
            tags.push(TagInfo {
                name: parts[0].to_string(),
                commit_id: commit_id.to_string(),
                message: Some(parts[2]).filter(|s| !s.is_empty()).map(String::from),
                commits_ahead_of_base,
                commits_behind_base,
                compared_to: measured.map(|(_, name)| name),
            });
        }
        let total_count = tags.len();
        let start = offset.min(total_count);
        let end = match limit {
            Some(n) => start.saturating_add(n).min(total_count),
            None => total_count,
        };
        let truncated = end < total_count;
        let page = tags.drain(start..end).collect();
        Ok(TagList {
            tags: page,
            truncated,
            total_count,
        })
    }

    /// Lists every tag in the repository, newest first, with peeled commit IDs
    /// and ahead/behind counts against the default branch. Unlike [`Self::list_tags`],
    /// this does not cut at [`TAG_LIST_CAP`] so paginated callers can walk all tags
    /// without silent truncation.
    pub fn list_all_tags(repo_path: &str) -> Result<Vec<TagInfo>, CommandError> {
        Self::list_tags_page(repo_path, 0, None).map(|list| list.tags)
    }

    /// Counts all tag refs under `refs/tags/` without applying [`TAG_LIST_CAP`]
    /// or computing ahead/behind counts, so callers that only need an exact
    /// `tag_count` avoid per-tag commit graph walks.
    pub fn count_tags(repo_path: &str) -> Result<usize, CommandError> {
        let repo = validate_repo_git_safe(repo_path)?;
        let text = ref_cache::git_text(
            &repo,
            &["refs/tags"],
            &["for-each-ref", "--format=%(refname)", "refs/tags/"],
        )?;
        Ok(text.lines().filter(|line| !line.is_empty()).count())
    }

    pub fn get_reflog(
        repo_path: &str,
        max_entries: usize,
    ) -> Result<Vec<ReflogEntry>, CommandError> {
        Self::get_reflog_within(repo_path, "HEAD", max_entries, None)
    }

    /// Reads one offset-paginated slice of `HEAD`'s reflog along with the true
    /// total entry count from `git rev-list --walk-reflogs --count HEAD`.
    pub fn get_reflog_page(
        repo_path: &str,
        limit: usize,
        offset: usize,
    ) -> Result<ReflogPage, CommandError> {
        let repo = validate_repo_git_safe(repo_path)?;
        let capped_limit = limit.clamp(1, 1_000);
        let count_stdout = git_text(&repo, &["rev-list", "--walk-reflogs", "--count", "HEAD"])?;
        let total = count_stdout
            .trim()
            .parse::<usize>()
            .map_err(|e| CommandError::from(format!("Failed to parse reflog count: {e}")))?;
        if total == 0 || offset >= total {
            return Ok(ReflogPage {
                entries: Vec::new(),
                total,
                has_more: false,
                next_offset: offset.min(total),
            });
        }
        let skip_arg = format!("--skip={offset}");
        let limit_arg = format!("-n{capped_limit}");
        let args = [
            "reflog",
            "show",
            skip_arg.as_str(),
            limit_arg.as_str(),
            "--date=unix",
            "--format=%H%x00%gd%x00%gs",
            "HEAD",
        ];
        let stdout = git_text(&repo, &args)?;
        let entries = parse_reflog_lines(&stdout, offset);
        let next_offset = offset.saturating_add(entries.len());
        let has_more = !entries.is_empty() && next_offset < total;
        Ok(ReflogPage {
            entries,
            total,
            has_more,
            next_offset,
        })
    }

    /// The newest `max_entries` of `ref_name`'s reflog (`HEAD`, or a full ref
    /// such as `refs/heads/main`), newest first, with the Git child held to
    /// `timeout` when one is given, so a caller on a deadline is not left behind
    /// the default ninety-second ceiling.
    ///
    /// `repo_path` is any checkout of the repository: a linked worktree's
    /// `HEAD` is its own log, while `refs/heads/*` logs are shared. A ref with
    /// no reflog at all (a remote-only default branch, a branch created with
    /// logging off) is an empty answer, not an error; any other failure is one.
    pub fn get_reflog_within(
        repo_path: &str,
        ref_name: &str,
        max_entries: usize,
        timeout: Option<std::time::Duration>,
    ) -> Result<Vec<ReflogEntry>, CommandError> {
        let repo = validate_repo_git_safe(repo_path)?;
        validate_ref_name(ref_name)?;
        let limit = format!("-n{}", max_entries.clamp(1, 10_000));
        // `%gd` under `--date=unix` is `HEAD@{<seconds the ref moved at>}`:
        // the reflog's own time. `%ct` is the committer date of the commit
        // HEAD landed on, which a checkout of an old commit leaves where it was.
        let args = [
            "reflog",
            "show",
            limit.as_str(),
            "--date=unix",
            "--format=%H%x00%gd%x00%gs",
            ref_name,
        ];
        let read = match timeout {
            Some(timeout) => crate::engine::git_cli::git_text_with_timeout(&repo, &args, timeout),
            None => git_text(&repo, &args),
        };
        let stdout = match read {
            Ok(stdout) => stdout,
            Err(error) if ref_name != "HEAD" => {
                // `git reflog exists` answers 1 for "no log", which is not
                // a failure to read one.
                let probe = git_cli::git_captured(&repo, &["reflog", "exists", ref_name]);
                return match probe {
                    Ok(run) if run.status_code == 1 => Ok(Vec::new()),
                    _ => Err(error),
                };
            }
            Err(error) => return Err(error),
        };
        Ok(parse_reflog_lines(&stdout, 0))
    }

    /// The branch HEAD is on, validated as a ref name; `None` when detached.
    ///
    /// Exit 1 is git's answer "HEAD is detached"; any other failure is a read
    /// that did not happen and is an error, never reported as detached.
    pub fn current_branch(repo_path: &str) -> Result<Option<String>, CommandError> {
        head_branch(&validate_repo_git_safe(repo_path)?)
    }

    /// Reads what a reset of HEAD's branch to `target` would take off it.
    ///
    /// Read-only and ungated: it answers the question the confirmation must
    /// ask before the guarded `cmd_reset` runs.
    pub fn reset_preview(repo_path: &str, target: &str) -> Result<ResetPreview, CommandError> {
        let repo = validate_repo_git_safe(repo_path)?;
        crate::engine::git_writer::validate_oid_or_revision(target)?;
        let peel = |rev: &str| -> Result<String, String> {
            let spec = format!("{rev}^{{commit}}");
            let oid = git_text(&repo, &["rev-parse", "--verify", "--quiet", spec.as_str()])
                .map_err(|_| format!("'{rev}' does not name a commit"))?;
            let oid = oid.trim().to_string();
            validate_oid(&oid).map_err(|_| format!("'{rev}' does not name a commit"))?;
            Ok(oid)
        };
        let target_oid = peel(target)?;
        let head = peel("HEAD")?;
        let branch = Self::current_branch(repo_path)?;

        let count = |args: &[&str]| -> Result<usize, CommandError> {
            let text = git_text(&repo, args)?;
            git_cli::parse_count_saturating(text.trim())
                .ok_or_else(|| format!("git rev-list returned an unreadable count: {text}").into())
        };
        let not_target = format!("^{target_oid}");
        let leaving_total = count(&["rev-list", "--count", &head, &not_target])?;
        let gaining_total = count(&["rev-list", "--count", &target_oid, &format!("^{head}")])?;
        // Every other ref keeps its commits alive; the moving branch itself
        // must not, or nothing would ever count as left behind.
        let exclude = branch.as_ref().map(|name| format!("--exclude={name}"));
        let mut unreachable_args = vec![
            "rev-list",
            "--count",
            head.as_str(),
            not_target.as_str(),
            "--not",
        ];
        if let Some(exclude) = &exclude {
            unreachable_args.push(exclude);
        }
        unreachable_args.extend_from_slice(&["--branches", "--tags", "--remotes"]);
        let unreachable_total = count(&unreachable_args)?;

        let limit = format!("--max-count={RESET_PREVIEW_LIMIT}");
        let listed = git_text(
            &repo,
            &[
                "log",
                limit.as_str(),
                "--format=%H%x00%ct%x00%an%x00%s",
                &head,
                &not_target,
            ],
        )?;
        let leaving = listed
            .lines()
            .filter_map(|line| {
                let mut parts = line.splitn(4, '\0');
                let commit_id = parts.next()?.to_string();
                let timestamp = parts.next()?.parse().unwrap_or(0);
                let author_name = parts.next()?.to_string();
                let summary = parts.next().unwrap_or("").to_string();
                validate_oid(&commit_id).ok()?;
                Some(PreviewCommit {
                    commit_id,
                    summary,
                    author_name,
                    timestamp,
                })
            })
            .collect();
        Ok(ResetPreview {
            branch,
            head,
            target: target_oid,
            leaving,
            leaving_total,
            unreachable_total,
            gaining_total,
        })
    }

    /// Language statistics for the working tree, bounded by
    /// [`LANG_STATS_DEADLINE`].
    ///
    /// Callers asking about one repository while its scan runs share that
    /// scan: the metric strip, the fleet view and a watcher-driven refresh
    /// routinely ask at once, and each used to start its own read of the
    /// whole tree. The key carries the admission class so a reactive caller
    /// never inherits a refusal that only a background leader could get.
    pub fn get_repo_language_stats(repo_path: &str) -> Result<LanguageStatsReport, CommandError> {
        type Flights = crate::singleflight::SingleFlight<
            (std::path::PathBuf, process::Admission),
            Result<LanguageStatsReport, CommandError>,
        >;
        static FLIGHTS: OnceLock<Flights> = OnceLock::new();
        let repo = validate_repo_git_safe(repo_path)?;
        let key = (
            repo.canonicalize().unwrap_or(repo),
            process::current_admission(),
        );
        FLIGHTS.get_or_init(Flights::default).run(key, || {
            Self::get_repo_language_stats_bounded(repo_path, Some(lang_stats_deadline()))
        })
    }

    /// Like [`Self::get_repo_language_stats`] with an explicit budget;
    /// `None` means unbounded (tests).
    ///
    /// Each file's result is remembered against its identity (see
    /// [`lang_cache`]), so a rescan reads only the files that changed since
    /// the last one; the rest cost one `lstat` each. What does need reading is
    /// read by up to [`LANG_SCAN_WORKERS`] threads.
    pub fn get_repo_language_stats_bounded(
        repo_path: &str,
        deadline: Option<Duration>,
    ) -> Result<LanguageStatsReport, CommandError> {
        let started = Instant::now();
        let repo = validate_repo_git_safe(repo_path)?;
        #[cfg(test)]
        lang_probe::note_scan(&repo);
        let candidates = language_candidates(&repo)?;
        let candidate_files = candidates.len();
        let selected = LanguageDetector::prioritize_for_stats(candidates, LANG_STATS_MAX_FILES);

        let cache_key = repo.canonicalize().unwrap_or_else(|_| repo.clone());
        let mut previous = lang_cache::take(&cache_key);
        let outcomes = scan_language_files(&repo, &selected, &previous, started, deadline);

        let mut lang_counts: HashMap<&'static str, (usize, usize, &'static str, &'static str)> =
            HashMap::new();
        let mut total_lines = 0usize;
        let mut scanned_files = 0usize;
        let mut deadline_hit = false;
        let mut incomplete = selected.len() < candidate_files;
        let mut remembered = lang_cache::RepoMap::with_capacity(selected.len());

        for ((rel_path, path_info), outcome) in selected.into_iter().zip(outcomes) {
            let tally = match outcome {
                None => {
                    deadline_hit = true;
                    continue;
                }
                Some(ScanOutcome::Remembered(tally)) => {
                    if let Some(entry) = previous.remove(&rel_path) {
                        remembered.insert(rel_path, entry);
                    }
                    tally
                }
                Some(ScanOutcome::Read { tally, remember }) => {
                    previous.remove(&rel_path);
                    if let Some(entry) = remember {
                        remembered.insert(rel_path, entry);
                    }
                    tally
                }
                Some(ScanOutcome::Unreadable) => {
                    previous.remove(&rel_path);
                    incomplete = true;
                    record_lang(&mut lang_counts, path_info, 0);
                    continue;
                }
            };
            scanned_files += 1;
            if let FileTally::Counted { lang, code_lines } = tally {
                record_lang(&mut lang_counts, lang, code_lines);
                total_lines += code_lines;
            }
        }
        // A finished pass saw every selected file, so what it did not see is
        // gone (deleted, ignored, past the cap) and is not kept. A pass the
        // deadline cut short keeps what it never reached, which is what lets
        // the next pass get further instead of starting over.
        if deadline_hit {
            for (rel_path, entry) in previous {
                remembered.entry(rel_path).or_insert(entry);
            }
        }
        lang_cache::put(cache_key, remembered);

        let mut stats: Vec<RepoLanguageStat> = lang_counts
            .into_iter()
            .map(|(name, (code_lines, file_count, color_hex, category))| {
                let percentage = if total_lines > 0 {
                    (code_lines as f64 / total_lines as f64) * 100.0
                } else {
                    0.0
                };
                RepoLanguageStat {
                    language: name.to_string(),
                    color_hex: color_hex.to_string(),
                    category: category.to_string(),
                    code_lines,
                    file_count,
                    percentage: (percentage * 10.0).round() / 10.0,
                }
            })
            .collect();
        stats.sort_by(|a, b| {
            b.code_lines
                .cmp(&a.code_lines)
                .then_with(|| a.language.cmp(&b.language))
        });
        Ok(LanguageStatsReport {
            stats,
            // Deadline hit, or the 10k prioritization cap dropped candidates,
            // mean the reported numbers cover only part of the worktree.
            truncated: deadline_hit || incomplete,
            scanned_files,
            candidate_files,
        })
    }

    pub fn pulse_report(
        repo_path: &str,
        max_commits: Option<usize>,
    ) -> Result<PulseReport, CommandError> {
        let started = Instant::now();
        let repo = validate_repo_git_safe(repo_path)?;
        let has_mailmap = repo.join(".mailmap").is_file();

        let cap = max_commits
            .unwrap_or(DEFAULT_PULSE_COMMITS)
            .clamp(1, MAX_PULSE_COMMITS);
        let probe_limit = cap.saturating_add(1);
        let count_arg = format!("-n{}", probe_limit);

        let mut args = vec![
            "log",
            count_arg.as_str(),
            "--topo-order",
            "--numstat",
            // `%b` is required: Co-authored-by trailers live in the body, never
            // in `%s`. A metric that can only ever be zero is not a metric.
            "--format=format:__GP_PULSE__%x00%H%x00%P%x00%at%x00%s%x00%aN%x00%aE%x00%b%x00",
        ];
        args.extend(mailmap_flag("log"));
        // The same named ref set the graph walks. Contributor counts and churn
        // are claims about what people did; a `--all` walk credits them with
        // machine-written checkpoint commits from agent-harness namespaces,
        // which is a metric measuring the tooling rather than the team.
        args.extend_from_slice(crate::graph::history_rev_args(RefScope::Named));

        // Signature presence comes from the commit objects' own headers, read
        // by a `rev-list --header` over the same refs that runs beside the log
        // instead of after it (a `cat-file --batch` fed the log's ids cost a
        // whole extra process on the critical path). No `%G` placeholder can
        // say "signed" without running the verifier, and `--pretty=raw` skips
        // `--use-mailmap`, so the log keeps its own format.
        let mut header_args = vec!["rev-list", count_arg.as_str(), "--topo-order", "--header"];
        header_args.extend_from_slice(crate::graph::history_rev_args(RefScope::Named));
        let admission = process::current_admission();
        let (log, signatures) = std::thread::scope(|scope| {
            let headers = scope.spawn(|| {
                process::with_admission(admission, || read_walk_signatures(&repo, &header_args))
            });
            let log = git_text_capped(&repo, &args, budget::MAX_PULSE_BYTES);
            // A reader that panicked is a walk with no signatures read: every
            // commit is `Unknown`, never `None`.
            let signatures = headers.join().unwrap_or_else(|_| WalkSignatures {
                signatures: HashMap::new(),
                failure: Some("the signature reader panicked".into()),
            });
            (log, signatures)
        });
        if let Some(why) = &signatures.failure {
            log::warn!(target: "pulse", "pulse signatures for {}: {why}", repo.display());
        }
        let (stdout, payload_incomplete) = match log {
            Ok(out) => out,
            Err(e) => {
                if head_is_unborn(&repo, e.message()) {
                    return Ok(PulseReport {
                        commits: Vec::new(),
                        top_files_by_churn: Vec::new(),
                        extensions: Vec::new(),
                        has_mailmap,
                        total_commits_scanned: 0,
                        truncated: false,
                        payload_truncated: false,
                        payload_truncation_reason: None,
                        duration_ms: started.elapsed().as_millis() as u64,
                    });
                }
                return Err(e);
            }
        };

        if stdout.trim().is_empty() {
            verify_empty_history_is_real(&repo)?;
        }
        let mut captured = assemble_pulse_capture(&stdout, payload_incomplete, cap)?;
        apply_signatures(&mut captured.commits, signatures.signatures);
        Ok(PulseReport {
            commits: captured.commits,
            top_files_by_churn: captured.top_files,
            extensions: captured.extensions,
            has_mailmap,
            total_commits_scanned: captured.total_commits_scanned,
            truncated: captured.truncated,
            payload_truncated: captured.payload_truncated,
            payload_truncation_reason: captured.payload_truncation_reason,
            duration_ms: started.elapsed().as_millis() as u64,
        })
    }

    /// Whether `file_path` is in the index.
    ///
    /// Exists to let a caller declare the operation it is about to perform
    /// accurately. Discarding a *tracked* file restores it; discarding an
    /// *untracked* one deletes it, and a gate told "modify" for a deletion is
    /// judging — and recording — a weaker act than the one that runs.
    ///
    /// `:(literal)` for the same reason stage/unstage use it: a `*` in a user
    /// path must match a file named `*`, never expand across the worktree.
    /// Emptiness of the listing is the answer, so an untracked path is an
    /// ordinary `Ok(false)` rather than an error to be interpreted. The
    /// listed path must equal the request: a leaked glob match must not
    /// answer for a different file.
    pub fn is_tracked(repo_path: &str, file_path: &str) -> Result<bool, CommandError> {
        let repo = validate_repo_git_safe(repo_path)?;
        let spec = literal_pathspec(file_path);
        let stdout = git_text(&repo, &["ls-files", "-z", "--", spec.as_str()])?;
        Ok(stdout.split('\0').any(|p| !p.is_empty() && p == file_path))
    }

    pub fn knowledge_report(
        repo_path: &str,
        max_files: Option<usize>,
    ) -> Result<KnowledgeReport, CommandError> {
        Self::knowledge_report_with(repo_path, max_files, budget::MAX_BLAME_BYTES)
    }

    /// [`Self::knowledge_report`] with the per-file blame budget injected, so a
    /// test can cut a blame short without a 16 MiB fixture.
    fn knowledge_report_with(
        repo_path: &str,
        max_files: Option<usize>,
        blame_cap: usize,
    ) -> Result<KnowledgeReport, CommandError> {
        let now_secs = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs() as i64)
            .unwrap_or(0);
        Self::knowledge_report_at_with(repo_path, max_files, blame_cap, now_secs)
    }

    /// [`Self::knowledge_report_with`] with the current Unix timestamp injected
    /// so tests can verify age recomputation and cold-vs-incremental equivalence.
    fn knowledge_report_at_with(
        repo_path: &str,
        max_files: Option<usize>,
        blame_cap: usize,
        now_secs: i64,
    ) -> Result<KnowledgeReport, CommandError> {
        let started = Instant::now();
        let repo = validate_repo_git_safe(repo_path)?;
        let cap = max_files.unwrap_or(128).clamp(1, 512);

        // The report describes the commit HEAD names, not the worktree: it is
        // blamed at that oid, so the oid is the content half of the memo key.
        let head = match git_text(&repo, &["log", "-n1", "--format=%H"]) {
            Ok(out) => out.trim().to_string(),
            Err(e) if head_is_unborn(&repo, e.message()) => {
                return Ok(KnowledgeReport {
                    scanned_files: 0,
                    candidate_files: 0,
                    scanned_lines: 0,
                    bus_factor: 0,
                    primary_authors: Vec::new(),
                    orphaned_files: Vec::new(),
                    age_distribution: CodeAgeDistribution::default(),
                    half_life_days: 0,
                    truncated: false,
                    duration_ms: started.elapsed().as_millis() as u64,
                    areas: Vec::new(),
                    areas_total: 0,
                    churn_window_capped: false,
                    churn_unavailable: false,
                    submodules_skipped: 0,
                });
            }
            Err(e) => return Err(e),
        };

        // Kept against the ref stamp (config, HEAD, replace refs, shallow and
        // grafts files) and keyed by the oid, the sample size, the blame
        // budget and the mailmap inputs the stamp cannot see. An answer that
        // was cut short, or whose mailmap could not be fingerprinted, is
        // measured again next time rather than kept.
        let mailmap = ownership_mailmap_inputs(&repo);
        let (cap_key, blame_key) = (cap.to_string(), blame_cap.to_string());
        let key = [
            KNOWLEDGE_MEMO_KEY,
            head.as_str(),
            cap_key.as_str(),
            blame_key.as_str(),
            mailmap.as_deref().unwrap_or(""),
        ];
        let stamp = ref_cache::stamp(&repo, &[]);
        let answered = ref_cache::through_stamped_coalesced(&repo, &key, stamp.as_ref(), || {
            let (report, complete) = Self::measure_ownership(
                &repo,
                &head,
                cap,
                blame_cap,
                mailmap.as_deref(),
                now_secs,
                started,
            )?;
            let text = serde_json::to_string(&report)
                .map_err(|e| format!("could not encode the ownership report: {e}"))?;
            Ok((text, complete && mailmap.is_some()))
        })?;
        serde_json::from_str(&answered)
            .map_err(|e| format!("could not decode the kept ownership report: {e}").into())
    }

    /// Blames the sample of `head`'s files and folds it into the report. The
    /// flag is true when nothing was cut short or failed, so the answer is the
    /// same one a later call would measure.
    fn measure_ownership(
        repo: &Path,
        head: &str,
        cap: usize,
        blame_cap: usize,
        mailmap: Option<&str>,
        now_secs: i64,
        started: Instant,
    ) -> Result<(KnowledgeReport, bool), CommandError> {
        let stdout = git_text(repo, &["ls-tree", "-r", "-z", head])?;
        let entries = parse_ls_tree_z(stdout.as_bytes())?;
        // A gitlink is a pointer into another repository: blame cannot read
        // it, and it is not a file this report missed.
        let submodules_skipped = entries.iter().filter(|e| e.mode == "160000").count();

        let mut blob_oids: HashMap<String, String> = HashMap::new();
        let mut all_candidates: Vec<String> = Vec::new();
        for entry in entries {
            if entry.mode == "160000" {
                continue;
            }
            let ext = entry.path.rsplit('.').next().unwrap_or("");
            if matches!(
                ext,
                "png"
                    | "jpg"
                    | "jpeg"
                    | "gif"
                    | "svg"
                    | "ico"
                    | "lock"
                    | "map"
                    | "woff"
                    | "woff2"
                    | "ttf"
                    | "eot"
                    | "mp4"
                    | "zip"
                    | "tar"
                    | "gz"
            ) {
                continue;
            }
            blob_oids.insert(entry.path.clone(), entry.oid);
            all_candidates.push(entry.path);
        }

        let candidate_files = all_candidates.len();
        let truncated = candidate_files > cap;
        // One log walk ranks every file; a sample that fits needs no ranking.
        let churn = if truncated {
            ownership_churn(repo, head)
        } else {
            OwnershipChurn::default()
        };
        let sample = select_ownership_sample(all_candidates, &churn.by_path, cap);
        let selected_files = sample.files;

        let canonical_repo = repo.canonicalize().unwrap_or_else(|_| repo.to_path_buf());
        let blame_cache_key = match (mailmap, ref_cache::blame_env_stamp(repo)) {
            (Some(mailmap), Some(env_stamp)) => Some(blame_cache::RepoBlameKey {
                blame_cap,
                mailmap: mailmap.to_string(),
                env_stamp,
            }),
            _ => None,
        };
        let mut reusable = match &blame_cache_key {
            Some(key) => {
                let prev = blame_cache::take(&canonical_repo);
                reusable_blame_files(repo, head, key, prev, &blob_oids)
            }
            None => {
                let _ = blame_cache::take(&canonical_repo);
                HashMap::new()
            }
        };

        let mut cached_by_slot: Vec<Option<blame_cache::FileBlameSummary>> =
            Vec::with_capacity(selected_files.len());
        let mut uncached_work: Vec<(usize, String, String)> = Vec::new();
        for (slot, file_path) in selected_files.iter().enumerate() {
            if let Some(summary) = reusable.remove(file_path) {
                cached_by_slot.push(Some(summary));
            } else {
                cached_by_slot.push(None);
                let oid = blob_oids.get(file_path).cloned().unwrap_or_default();
                uncached_work.push((slot, file_path.clone(), oid));
            }
        }

        let blame_started = Instant::now();
        let limit = ownership_deadline();
        let uncached_outcomes = blame_files_parallel(
            repo,
            head,
            &uncached_work,
            blame_cap,
            blame_started,
            limit,
            ownership_blame_file_limit(),
        );

        let mut slot_outcomes: Vec<Option<BlameFileOutcome>> = cached_by_slot
            .into_iter()
            .map(|summary| summary.map(BlameFileOutcome::Cached))
            .collect();
        for ((slot, _, _), outcome) in uncached_work.into_iter().zip(uncached_outcomes) {
            slot_outcomes[slot] = outcome;
        }

        let mut author_lines: HashMap<(String, String), usize> = HashMap::new();
        let mut line_ages_days: Vec<u32> = Vec::new();
        let mut age_dist = CodeAgeDistribution::default();
        let mut orphaned_files: Vec<OrphanedFile> = Vec::new();
        let mut scanned_files = 0;
        // A blame cut off at its byte cap or its deadline is a prefix of the
        // file, so every count built from it is a lower bound.
        let mut blame_cut_short = false;
        let mut scanned_lines = 0;
        let mut deadline_hit = false;
        let mut blame_failed = false;
        let mut next_cache_files: HashMap<String, blame_cache::FileBlameSummary> =
            HashMap::with_capacity(selected_files.len());

        for (file_path, outcome) in selected_files.into_iter().zip(slot_outcomes) {
            let summary = match outcome {
                None => {
                    deadline_hit = true;
                    continue;
                }
                Some(BlameFileOutcome::Failed) => {
                    blame_failed = true;
                    continue;
                }
                Some(BlameFileOutcome::CutShort(summary)) => {
                    blame_cut_short = true;
                    summary
                }
                Some(BlameFileOutcome::Cached(summary))
                | Some(BlameFileOutcome::Complete(summary)) => {
                    next_cache_files.insert(file_path.clone(), summary.clone());
                    summary
                }
            };

            if summary.total_lines == 0 {
                continue;
            }

            scanned_files += 1;
            scanned_lines += summary.total_lines;

            for author in &summary.author_lines {
                *author_lines
                    .entry((author.author_name.clone(), author.author_email.clone()))
                    .or_insert(0) += author.lines;
            }

            for &(ts, count) in &summary.commit_timestamps {
                let age_days = ((now_secs.saturating_sub(ts)).max(0) / 86400) as u32;
                line_ages_days.resize(line_ages_days.len() + count, age_days);
                age_dist.total_lines += count;
                if age_days < 30 {
                    age_dist.fresh_lines += count;
                } else if age_days < 90 {
                    age_dist.recent_lines += count;
                } else if age_days < 365 {
                    age_dist.maturing_lines += count;
                } else if age_days < 730 {
                    age_dist.legacy_lines += count;
                } else {
                    age_dist.ancient_lines += count;
                }
            }

            if let Some((p_name, p_email, count)) = &summary.primary_author {
                let days_since_commit =
                    (now_secs.saturating_sub(summary.latest_commit_timestamp)) / 86400;
                if days_since_commit >= 180 {
                    orphaned_files.push(OrphanedFile {
                        path: file_path,
                        primary_author: p_name.clone(),
                        author_email: p_email.clone(),
                        lines_count: *count,
                        last_commit_timestamp: summary.latest_commit_timestamp,
                    });
                }
            }
        }

        // Retain valid entries from the previous state that were outside this
        // call's sample (e.g., an earlier max_files = 512 scan followed by 128).
        for (path, summary) in reusable {
            next_cache_files.entry(path).or_insert(summary);
        }
        if let Some(key) = blame_cache_key {
            blame_cache::put(
                canonical_repo,
                blame_cache::RepoBlameState::new(key, head.to_string(), next_cache_files),
            );
        }

        let mut primary_authors: Vec<AuthorOwnership> = author_lines
            .into_iter()
            .map(|((author_name, author_email), lines_owned)| {
                let percentage = if scanned_lines > 0 {
                    ((lines_owned as f64 / scanned_lines as f64) * 1000.0).round() / 10.0
                } else {
                    0.0
                };
                AuthorOwnership {
                    author_name,
                    author_email,
                    lines_owned,
                    percentage,
                }
            })
            .collect();

        primary_authors.sort_by(|a, b| {
            b.lines_owned
                .cmp(&a.lines_owned)
                .then_with(|| a.author_email.cmp(&b.author_email))
                .then_with(|| a.author_name.cmp(&b.author_name))
        });

        let mut bus_factor = 0;
        let mut cumulative = 0;
        let threshold = scanned_lines.div_ceil(2);
        for author in &primary_authors {
            bus_factor += 1;
            cumulative += author.lines_owned;
            if cumulative >= threshold {
                break;
            }
        }
        if primary_authors.is_empty() {
            bus_factor = 0;
        }

        line_ages_days.sort_unstable();
        let half_life_days = if !line_ages_days.is_empty() {
            line_ages_days[line_ages_days.len() / 2]
        } else {
            0
        };

        orphaned_files.sort_by(|a, b| {
            b.lines_count
                .cmp(&a.lines_count)
                .then_with(|| a.path.cmp(&b.path))
        });
        orphaned_files.truncate(50);

        // A report ranked by a walk that failed is not what the next call
        // would measure, so it is answered but not kept.
        let complete = !(blame_cut_short || deadline_hit || blame_failed || churn.unavailable);
        let report = KnowledgeReport {
            scanned_files,
            candidate_files,
            scanned_lines,
            bus_factor,
            primary_authors,
            orphaned_files,
            age_distribution: age_dist,
            half_life_days,
            truncated: truncated || blame_cut_short || scanned_files < candidate_files,
            duration_ms: started.elapsed().as_millis() as u64,
            areas: sample.areas,
            areas_total: sample.areas_total,
            churn_window_capped: churn.window_capped,
            churn_unavailable: churn.unavailable,
            submodules_skipped,
        };
        Ok((report, complete))
    }

    pub fn dora_report(
        repo_path: &str,
        window_days: Option<u32>,
    ) -> Result<DoraReport, CommandError> {
        let now_secs = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs() as i64)
            .unwrap_or(0);
        Self::dora_report_scanning(
            repo_path,
            window_days,
            MAX_DORA_SCAN_COMMITS,
            now_secs,
            DateWalk::from_preflight(),
        )
    }

    /// [`Self::dora_report`] with the commit-scan cap, "now" and the date-walk
    /// strategy injected.
    ///
    /// The cap exists to bound a pathological history, so in production it sits
    /// far above any real window — which would leave the truncation signal
    /// untestable, because no fixture repository can reach 25,000 commits. A
    /// signal whose reporting path never runs in a test is the same unexamined
    /// -reads-as-verified failure it was added to prevent, so the cap is a
    /// parameter and the tests drive the real scan with a small one. `now_secs`
    /// is one clock for the tag window and the commit window alike (git's own
    /// `--since=N.days` read a second one), and `walk` lets a test take the
    /// path an old git would, on a git that has both.
    fn dora_report_scanning(
        repo_path: &str,
        window_days: Option<u32>,
        max_scan_commits: usize,
        now_secs: i64,
        walk: DateWalk,
    ) -> Result<DoraReport, CommandError> {
        let repo = validate_repo_git_safe(repo_path)?;
        let started = Instant::now();
        let window = window_days.unwrap_or(90).clamp(7, 365);
        let since_secs = now_secs.saturating_sub((window as i64) * 86400);

        let stdout = match crate::engine::gix_refs::for_each_tag_creatordate(&repo)? {
            crate::engine::gix_refs::GixRead::Ok(out) => out,
            crate::engine::gix_refs::GixRead::Fallback(_) => match git_text(
                &repo,
                &[
                    "for-each-ref",
                    "--sort=-creatordate",
                    "--format=%(refname:short)%00%(objectname)%00%(creatordate:unix)",
                    "refs/tags",
                ],
            ) {
                Ok(out) => out,
                Err(e) => {
                    if head_is_unborn(&repo, e.message()) {
                        return Ok(DoraReport {
                            deploy_frequency_per_week: 0.0,
                            deploy_rating: "Low".to_string(),
                            total_releases: 0,
                            median_lead_time_hours: 0.0,
                            lead_time_rating: "None".to_string(),
                            change_failure_rate_pct: 0.0,
                            is_cfr_approximation: true,
                            // No commit log was ever read on this path, so the
                            // rate has an empty sample behind it, not a clean one.
                            cfr_sample_commits: 0,
                            // Nothing was cut: the scan never reached the cap
                            // because there was no history to walk. The empty
                            // sample is `cfr_sample_commits`, not truncation.
                            commit_scan_truncated: false,
                            commit_scan_window_commits: None,
                            mttr_hours: 0.0,
                            is_mttr_approximation: true,
                            window_days: window,
                        });
                    }
                    return Err(e);
                }
            },
        };

        let mut releases_in_window = 0usize;
        let mut release_tags: Vec<(String, String, i64)> = Vec::new();

        for line in stdout.lines() {
            let parts: Vec<&str> = line.split('\0').collect();
            if parts.len() >= 3 {
                let tag_name = parts[0].to_string();
                let commit_id = parts[1].to_string();
                let tag_time: i64 = parts[2].parse().unwrap_or(0);
                if tag_time >= since_secs {
                    releases_in_window += 1;
                }
                release_tags.push((tag_name, commit_id, tag_time));
            }
        }

        let weeks = (window as f64) / 7.0;
        let deploy_freq = if weeks > 0.0 {
            ((releases_in_window as f64 / weeks) * 10.0).round() / 10.0
        } else {
            0.0
        };

        let deploy_rating = if deploy_freq >= 7.0 {
            "Elite".to_string()
        } else if deploy_freq >= 1.0 {
            "High".to_string()
        } else if deploy_freq >= 0.25 {
            "Medium".to_string()
        } else {
            "Low".to_string()
        };

        let mut lead_times_hours: Vec<f64> = Vec::new();
        if !release_tags.is_empty() {
            let commit_stdout = dora_git(
                &repo,
                started,
                &["log", "-n", "30", "--format=%H%x00%ct"],
                "the recent-commit read",
            )?;
            let commits: Vec<(&str, i64)> = commit_stdout
                .lines()
                .filter_map(|line| {
                    let (sha, ts) = line.split_once('\0')?;
                    Some((sha, ts.parse().unwrap_or(0)))
                })
                .collect();
            if !commits.is_empty() {
                // One `name-rev` for all of them: this was one `describe
                // --contains` process per commit, thirty in a row. It prints
                // one line per argument, in order; `undefined` marks a commit
                // no tag contains.
                let mut args = vec!["name-rev", "--tags", "--name-only"];
                args.extend(commits.iter().map(|(sha, _)| *sha));
                let names = dora_git(&repo, started, &args, "the tag lookup")?;
                let names: Vec<&str> = names.lines().collect();
                if names.len() != commits.len() {
                    return Err(format!(
                        "DORA tag lookup answered {} lines for {} commits",
                        names.len(),
                        commits.len()
                    )
                    .into());
                }
                for ((_, commit_ts), name) in commits.iter().zip(names) {
                    let tag_ref = name
                        .trim()
                        .trim_start_matches("tags/")
                        .split('~')
                        .next()
                        .unwrap_or("")
                        .split('^')
                        .next()
                        .unwrap_or("");
                    if let Some((_, _, tag_ts)) = release_tags.iter().find(|(t, _, _)| t == tag_ref)
                    {
                        if *tag_ts >= *commit_ts {
                            lead_times_hours.push(((*tag_ts - *commit_ts) as f64) / 3600.0);
                        }
                    }
                }
            }
        }

        lead_times_hours.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
        let median_lead_time_hours = if !lead_times_hours.is_empty() {
            (lead_times_hours[lead_times_hours.len() / 2] * 10.0).round() / 10.0
        } else {
            0.0
        };

        let lead_time_rating = if lead_times_hours.is_empty() {
            "None".to_string()
        } else if median_lead_time_hours < 24.0 {
            "Elite".to_string()
        } else if median_lead_time_hours < 168.0 {
            "High".to_string()
        } else if median_lead_time_hours < 720.0 {
            "Medium".to_string()
        } else {
            "Low".to_string()
        };

        let scan = dora_commit_scan(&repo, started, walk, since_secs, max_scan_commits)?;

        let mut total_commits = 0usize;
        let mut revert_or_fix_commits = 0usize;
        let mut restore_times_hours: Vec<f64> = Vec::new();
        let mut prev_time: Option<i64> = None;

        for (subject, commit_ts) in &scan.rows {
            total_commits += 1;
            let subject = subject.to_lowercase();
            let commit_ts = *commit_ts;

            let is_failure_remedy = subject.starts_with("revert")
                || subject.contains("hotfix")
                || subject.starts_with("fix:")
                || subject.starts_with("fix(");

            if is_failure_remedy {
                revert_or_fix_commits += 1;
                if let Some(prev) = prev_time {
                    let diff_h = ((prev - commit_ts).abs() as f64) / 3600.0;
                    if diff_h > 0.0 && diff_h < 720.0 {
                        restore_times_hours.push(diff_h);
                    }
                }
            }
            prev_time = Some(commit_ts);
        }

        let cfr_pct = if total_commits > 0 {
            (((revert_or_fix_commits as f64) / (total_commits as f64)) * 1000.0).round() / 10.0
        } else {
            // A check that could not run must never report a made-up failure
            // rate. 0% is indistinguishable from a real, measured 0%, so the
            // empty-sample signal is `cfr_sample_commits`, not this value.
            0.0
        };

        let commit_scan_truncated = scan.truncated;
        let commit_scan_window_commits = scan.window_commits;

        restore_times_hours.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
        let mttr_hours = if !restore_times_hours.is_empty() {
            (restore_times_hours[restore_times_hours.len() / 2] * 10.0).round() / 10.0
        } else {
            // A check that could not run must never report a made-up restore
            // time. Zero plus `is_mttr_approximation` is "could not estimate".
            0.0
        };

        Ok(DoraReport {
            deploy_frequency_per_week: deploy_freq,
            deploy_rating,
            total_releases: releases_in_window,
            median_lead_time_hours,
            lead_time_rating,
            change_failure_rate_pct: cfr_pct,
            is_cfr_approximation: true,
            cfr_sample_commits: total_commits,
            commit_scan_truncated,
            commit_scan_window_commits,
            mttr_hours,
            is_mttr_approximation: true,
            window_days: window,
        })
    }
}

/// True when git's error says the repository has no commit to read yet: an
/// empty history, which is an answer, not a failed read.
/// The one mailmap rule for every author a report names: the mailmap is always
/// applied, and git finds the map itself (`.mailmap` in the worktree,
/// `mailmap.file`, `mailmap.blob`, at any config level); no caller probes for
/// a file of its own. What differs is only how each subcommand is told: `log`
/// applies a map when asked with `--use-mailmap`, while `blame` applies it
/// unconditionally and rejects the flag (`error: unknown option`, git 2.56),
/// so passing it there fails every blame in a repository that has a `.mailmap`.
fn mailmap_flag(subcommand: &str) -> Option<&'static str> {
    (subcommand == "log").then_some("--use-mailmap")
}

/// Memo namespace of the ownership report in [`ref_cache`]; bump it when the
/// report's meaning changes so an older kept answer cannot be read.
const KNOWLEDGE_MEMO_KEY: &str = "knowledge-report/v1";

/// Commits the churn ranking reads. The ranking only orders candidates, so a
/// bounded recent window is the right measure of "what changes".
const OWNERSHIP_CHURN_COMMITS: usize = DEFAULT_PULSE_COMMITS;

/// Largest mailmap file folded into the memo key. A bigger one is not
/// fingerprinted, so nothing is kept.
const MAX_MAILMAP_BYTES: u64 = 1024 * 1024;

/// What git reads to resolve authors that the ref stamp does not cover: the
/// `mailmap.*` settings, the content of the worktree `.mailmap` and of the file
/// `mailmap.file` names, and the blob `mailmap.blob` resolves to. `None` when
/// any of them cannot be read exactly, which means the answer is not kept.
fn ownership_mailmap_inputs(repo: &Path) -> Option<String> {
    fn content_of(path: &Path) -> Option<String> {
        match std::fs::metadata(path) {
            Ok(meta) if meta.is_file() && meta.len() <= MAX_MAILMAP_BYTES => {
                let bytes = std::fs::read(path).ok()?;
                Some(format!("{:016x}", crate::ledger::ids::fnv1a64(&bytes)))
            }
            Ok(meta) if meta.is_file() => None,
            Ok(_) => Some("not-a-file".to_string()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Some("absent".to_string()),
            Err(_) => None,
        }
    }

    let config = git_text(repo, &["config", "--list", "-z"]).ok()?;
    let mut settings: Vec<&str> = config
        .split('\0')
        .filter(|entry| entry.to_ascii_lowercase().starts_with("mailmap."))
        .collect();
    settings.sort_unstable();
    let mut inputs = vec![
        format!("settings={settings:?}"),
        format!("tree={}", content_of(&repo.join(".mailmap"))?),
    ];
    for entry in &settings {
        let (name, value) = entry.split_once('\n').unwrap_or((entry, ""));
        match name.to_ascii_lowercase().as_str() {
            "mailmap.file" => {
                // `~/` is the caller's home, as git reads it. `~user/` is
                // another account's, which is looked up in the password
                // database, not here: a path that cannot be resolved the way
                // git does is not fingerprinted, so nothing is kept.
                let path = match value.strip_prefix("~/") {
                    Some(rest) => std::path::PathBuf::from(std::env::var_os("HOME")?).join(rest),
                    None if value.starts_with('~') => return None,
                    None => repo.join(value),
                };
                inputs.push(format!("file={}", content_of(&path)?));
            }
            "mailmap.blob" => {
                // A value git would read as an option is not a revision.
                if value.starts_with('-') {
                    return None;
                }
                let spec = format!("{value}^{{blob}}");
                let oid = git_text(repo, &["rev-parse", "--verify", "-q", spec.as_str()])
                    .map(|out| out.trim().to_string())
                    .unwrap_or_else(|_| "unresolved".to_string());
                inputs.push(format!("blob={oid}"));
            }
            _ => {}
        }
    }
    Some(inputs.join("\u{1}"))
}

enum BlameFileOutcome {
    Cached(blame_cache::FileBlameSummary),
    Complete(blame_cache::FileBlameSummary),
    CutShort(blame_cache::FileBlameSummary),
    Failed,
}

#[cfg(test)]
thread_local! {
    static OWNERSHIP_BLAME_FILE_LIMIT: std::cell::Cell<Option<usize>> =
        const { std::cell::Cell::new(None) };
}

fn ownership_blame_file_limit() -> Option<usize> {
    #[cfg(test)]
    {
        OWNERSHIP_BLAME_FILE_LIMIT.with(std::cell::Cell::get)
    }
    #[cfg(not(test))]
    {
        None
    }
}

#[cfg(test)]
fn with_ownership_blame_file_limit<T>(limit: usize, body: impl FnOnce() -> T) -> T {
    let previous = OWNERSHIP_BLAME_FILE_LIMIT.with(|cell| cell.replace(Some(limit)));
    let _restore = std::mem::DropGuard::new(previous, |prev| {
        OWNERSHIP_BLAME_FILE_LIMIT.with(|cell| cell.set(prev));
    });
    body()
}

/// Filters `prev`'s cached per-file summaries down to those provably still
/// valid for `head`:
/// - Any key mismatch (`blame_cap`, mailmap, or config/replace/shallow/grafts)
///   invalidates the entire cache.
/// - Same `HEAD` reuses every cached file whose blob OID still matches.
/// - Fast-forward `HEAD` advance (`git merge-base --is-ancestor`) reuses only
///   paths absent from `git diff --name-only -z` whose blob OID still matches.
/// - Non-fast-forward moves or diff failures invalidate the entire cache.
fn reusable_blame_files(
    repo: &Path,
    head: &str,
    current_key: &blame_cache::RepoBlameKey,
    prev: Option<blame_cache::RepoBlameState>,
    blob_oids: &HashMap<String, String>,
) -> HashMap<String, blame_cache::FileBlameSummary> {
    let Some(prev) = prev else {
        return HashMap::new();
    };
    if &prev.key != current_key {
        return HashMap::new();
    }
    if prev.head == head {
        return prev
            .files
            .into_iter()
            .filter(|(path, summary)| {
                blob_oids
                    .get(path)
                    .is_some_and(|oid| oid == &summary.blob_oid)
            })
            .collect();
    }

    let is_ff = git_cli::git_captured(
        repo,
        &["merge-base", "--is-ancestor", prev.head.as_str(), head],
    )
    .is_ok_and(|run| run.success);
    if !is_ff {
        return HashMap::new();
    }

    let Ok((diff_out, None)) = git_text_capped(
        repo,
        &["diff", "--name-only", "-z", prev.head.as_str(), head],
        budget::MAX_PULSE_BYTES,
    ) else {
        return HashMap::new();
    };
    let changed: HashSet<&str> = diff_out.split('\0').filter(|p| !p.is_empty()).collect();
    prev.files
        .into_iter()
        .filter(|(path, summary)| {
            !changed.contains(path.as_str())
                && blob_oids
                    .get(path)
                    .is_some_and(|oid| oid == &summary.blob_oid)
        })
        .collect()
}

/// Blames `uncached` files across a bounded `std::thread::scope` worker pool
/// (at most [`BLAME_SCAN_WORKERS`] threads), preserving caller `Admission` and
/// `ReadCancel` via [`process::read_cancel::CallerScope`]. Results are returned
/// in `uncached`'s order; `None` marks a file not reached before `limit`.
fn blame_files_parallel(
    repo: &Path,
    head: &str,
    uncached: &[(usize, String, String)],
    blame_cap: usize,
    started: Instant,
    limit: Duration,
    file_limit: Option<usize>,
) -> Vec<Option<BlameFileOutcome>> {
    use std::sync::atomic::{AtomicUsize, Ordering};

    if uncached.is_empty() {
        return Vec::new();
    }
    if limit.is_zero() || started.elapsed() >= limit {
        return std::iter::repeat_with(|| None)
            .take(uncached.len())
            .collect();
    }

    let caller = process::read_cancel::CallerScope::capture();
    let next = AtomicUsize::new(0);
    let work = || {
        let mut done = Vec::new();
        while started.elapsed() < limit {
            let index = next.fetch_add(1, Ordering::Relaxed);
            if file_limit.is_some_and(|max| index >= max) {
                break;
            }
            let Some((_, file_path, blob_oid)) = uncached.get(index) else {
                break;
            };
            done.push((
                index,
                blame_one_file(repo, head, file_path, blob_oid, blame_cap),
            ));
        }
        done
    };

    let workers = std::thread::available_parallelism()
        .map_or(1, std::num::NonZeroUsize::get)
        .min(BLAME_SCAN_WORKERS)
        .min(uncached.len());

    let batches: Vec<Vec<(usize, BlameFileOutcome)>> = std::thread::scope(|scope| {
        let helpers: Vec<_> = (1..workers)
            .filter_map(|_| {
                let caller = caller.clone();
                std::thread::Builder::new()
                    .name("gitpulse-blame-scan".into())
                    .spawn_scoped(scope, move || caller.run(work))
                    .ok()
            })
            .collect();
        let mut batches = vec![work()];
        for helper in helpers {
            batches.push(
                helper
                    .join()
                    .unwrap_or_else(|panic| std::panic::resume_unwind(panic)),
            );
        }
        batches
    });

    let mut outcomes: Vec<Option<BlameFileOutcome>> = std::iter::repeat_with(|| None)
        .take(uncached.len())
        .collect();
    for (index, outcome) in batches.into_iter().flatten() {
        outcomes[index] = Some(outcome);
    }
    outcomes
}

fn blame_one_file(
    repo: &Path,
    head: &str,
    file_path: &str,
    blob_oid: &str,
    blame_cap: usize,
) -> BlameFileOutcome {
    let mut args = vec!["blame", "--porcelain", "-w"];
    args.extend(mailmap_flag("blame"));
    args.extend([head, "--", file_path]);

    let (stdout, cut) = match git_text_capped(repo, &args, blame_cap) {
        Ok((out, incomplete)) => (out, incomplete.is_some()),
        Err(_) => return BlameFileOutcome::Failed,
    };

    // A prefix is kept as a lower bound (flagged above); anything else
    // the parser refuses is a failed blame, never a partial one.
    let Ok(lines) = parse_blame_porcelain(&stdout, cut) else {
        return BlameFileOutcome::Failed;
    };
    let summary = summarize_blame_lines(blob_oid, lines);
    if cut {
        BlameFileOutcome::CutShort(summary)
    } else {
        BlameFileOutcome::Complete(summary)
    }
}

fn summarize_blame_lines(blob_oid: &str, lines: Vec<BlameLine>) -> blame_cache::FileBlameSummary {
    let total_lines = lines.len();
    let mut file_author_lines: HashMap<(String, String), usize> = HashMap::new();
    let mut ts_counts: HashMap<i64, usize> = HashMap::new();
    let mut latest_commit_timestamp = 0i64;

    for line in lines {
        *file_author_lines
            .entry((line.author_name, line.author_email))
            .or_insert(0) += 1;
        *ts_counts.entry(line.timestamp).or_insert(0) += 1;
        if line.timestamp > latest_commit_timestamp {
            latest_commit_timestamp = line.timestamp;
        }
    }

    let mut author_lines: Vec<blame_cache::AuthorLineCount> = file_author_lines
        .into_iter()
        .map(
            |((author_name, author_email), lines)| blame_cache::AuthorLineCount {
                author_name,
                author_email,
                lines,
            },
        )
        .collect();
    author_lines.sort_by(|a, b| {
        b.lines
            .cmp(&a.lines)
            .then_with(|| a.author_email.cmp(&b.author_email))
            .then_with(|| a.author_name.cmp(&b.author_name))
    });

    let primary_author = author_lines
        .first()
        .map(|a| (a.author_name.clone(), a.author_email.clone(), a.lines));

    let mut commit_timestamps: Vec<(i64, usize)> = ts_counts.into_iter().collect();
    commit_timestamps.sort_unstable_by_key(|(ts, _)| *ts);

    blame_cache::FileBlameSummary {
        blob_oid: blob_oid.to_string(),
        total_lines,
        author_lines,
        commit_timestamps,
        latest_commit_timestamp,
        primary_author,
    }
}

/// Most renames one churn walk follows. A history with more moves than this
/// stops carrying older history onto new names (and says the walk is capped).
const MAX_CHURN_RENAMES: usize = 50_000;

/// What the churn walk measured, and how far it could be trusted.
#[derive(Default)]
struct OwnershipChurn {
    by_path: HashMap<String, usize>,
    /// The walk saw only the newest [`OWNERSHIP_CHURN_COMMITS`] commits, or
    /// its output or rename tracking was cut.
    window_capped: bool,
    /// The walk failed; `by_path` is empty and the sample is in path order.
    unavailable: bool,
}

/// Lines changed per current path over the recent history `head` reaches, from
/// one `git log --numstat` walk (never a spawn per file). The walk is newest
/// first, so a rename `old -> new` moves everything older that was recorded
/// under `old` onto `new`'s current name, through any chain of moves; a moved
/// hot file or directory keeps its rank.
fn ownership_churn(repo: &Path, head: &str) -> OwnershipChurn {
    // One commit past the window tells a history that ends exactly at it from
    // one that goes on.
    let count = (OWNERSHIP_CHURN_COMMITS + 1).to_string();
    let args = [
        "log",
        "-n",
        count.as_str(),
        "--no-merges",
        "--numstat",
        "-z",
        "--format=%x01",
        head,
    ];
    let (stdout, cut) = match git_text_capped(repo, &args, budget::MAX_PULSE_BYTES) {
        Ok(out) => out,
        Err(e) => {
            log::warn!(target: "pulse", "ownership churn for {}: {e}", repo.display(), e = e.message());
            return OwnershipChurn {
                unavailable: true,
                ..OwnershipChurn::default()
            };
        }
    };
    let stream = parse_numstat_records(&stdout);
    let mut churn = OwnershipChurn {
        window_capped: cut.is_some() || stream.commits > OWNERSHIP_CHURN_COMMITS,
        ..OwnershipChurn::default()
    };
    // Name in an older commit -> the path it has at `head`.
    let mut current: HashMap<String, String> = HashMap::new();
    for record in stream.records {
        if record.commit > OWNERSHIP_CHURN_COMMITS {
            break;
        }
        let path = current
            .get(&record.path)
            .cloned()
            .unwrap_or_else(|| record.path.clone());
        *churn.by_path.entry(path.clone()).or_insert(0) += record.additions + record.deletions;
        if let Some(old) = record.old_path {
            if current.len() < MAX_CHURN_RENAMES {
                current.insert(old, path);
            } else {
                churn.window_capped = true;
            }
        }
    }
    churn
}

/// The files ownership will blame, and what that leaves out.
struct OwnershipSample {
    files: Vec<String>,
    areas: Vec<AreaCoverage>,
    areas_total: usize,
}

/// Area of files at the top level. Empty, which no path component can be, so a
/// directory with any name stays a different area; the UI supplies the label.
const ROOT_AREA: &str = "";

/// First path component, or [`ROOT_AREA`] for a file at the top level.
fn ownership_area(path: &str) -> &str {
    path.split_once('/').map_or(ROOT_AREA, |(area, _)| area)
}

/// Picks up to `cap` of `candidates`: the busiest file of each area first
/// (busiest areas first when there are more areas than slots), then the rest
/// by churn. Path order breaks ties. The result is ordered busiest first, so a
/// deadline that cuts the blame short drops the least relevant files.
fn select_ownership_sample(
    candidates: Vec<String>,
    churn: &HashMap<String, usize>,
    cap: usize,
) -> OwnershipSample {
    let weight = |path: &String| churn.get(path).copied().unwrap_or(0);
    let mut by_area: std::collections::BTreeMap<String, Vec<String>> =
        std::collections::BTreeMap::new();
    for path in candidates {
        by_area
            .entry(ownership_area(&path).to_string())
            .or_default()
            .push(path);
    }
    for files in by_area.values_mut() {
        files.sort_by(|a, b| weight(b).cmp(&weight(a)).then_with(|| a.cmp(b)));
    }
    let mut areas: Vec<(String, Vec<String>)> = by_area.into_iter().collect();
    let area_weight = |files: &Vec<String>| files.iter().map(&weight).sum::<usize>();
    areas.sort_by(|a, b| {
        area_weight(&b.1)
            .cmp(&area_weight(&a.1))
            .then_with(|| a.0.cmp(&b.0))
    });

    let mut chosen: Vec<String> = Vec::new();
    let mut rest: Vec<String> = Vec::new();
    for (index, (_, files)) in areas.iter().enumerate() {
        let mut files = files.iter();
        if index < cap {
            chosen.extend(files.next().cloned());
        }
        rest.extend(files.cloned());
    }
    rest.sort_by(|a, b| weight(b).cmp(&weight(a)).then_with(|| a.cmp(b)));
    chosen.extend(rest.into_iter().take(cap.saturating_sub(chosen.len())));
    chosen.sort_by(|a, b| weight(b).cmp(&weight(a)).then_with(|| a.cmp(b)));

    let sampled: HashSet<&str> = chosen.iter().map(String::as_str).collect();
    let areas_total = areas.len();
    let coverage = areas
        .iter()
        .take(MAX_REPORTED_AREAS)
        .map(|(area, files)| {
            let in_sample = files
                .iter()
                .filter(|f| sampled.contains(f.as_str()))
                .count();
            AreaCoverage {
                area: area.clone(),
                candidate_files: files.len(),
                sampled_files: in_sample,
            }
        })
        .collect();
    OwnershipSample {
        files: chosen,
        areas: coverage,
        areas_total,
    }
}

/// The phrases git uses when `HEAD` did not resolve, per command. Kept in one
/// place so the two readers of "is this branch unborn?" (this module and
/// `commands::commit_graph`) cannot drift into different answers.
///
/// - `git rev-parse HEAD`: `ambiguous argument 'HEAD'`, `Needed a single
///   revision`, `unknown revision ... HEAD`.
/// - `git log` / `for-each-ref`: `your current branch 'x' does not have any
///   commits yet`, `bad default revision 'HEAD'`, `Needed a single revision`.
///
/// `fatal: your current branch` is a prefix git ALSO prints for a damaged ref
/// (`... appears to be broken`), and rev-parse words an unborn branch and an
/// unreadable ref file identically, so a phrase match alone only says "HEAD did
/// not resolve"; [`head_is_unborn`] is the answer.
const UNBORN_HEAD_PHRASES: &[&str] = &[
    "does not have any commits",
    "bad default revision 'head'",
    "fatal: your current branch",
    "needed a single revision",
    "ambiguous argument 'head'",
];

/// True when `error` is one of the ways git says `HEAD` did not resolve. Not
/// proof the branch is unborn: use [`head_is_unborn`] before treating it as an
/// empty repository.
pub(crate) fn is_unborn_head_error(error: &str) -> bool {
    let msg = error.to_lowercase();
    UNBORN_HEAD_PHRASES
        .iter()
        .any(|phrase| msg.contains(phrase))
        || (msg.contains("unknown revision") && msg.contains("head"))
}

/// Whether a failed HEAD read means the checked-out branch has no commits.
///
/// The branch is unborn when HEAD names a ref that is absent; if that ref is
/// present and still did not resolve, it is damaged, and calling it "no
/// commits yet" would present a fault as a repository fact. Any probe that
/// cannot answer (detached HEAD, git refusing) counts as "not unborn": the
/// caller then reports the original error.
pub(crate) fn head_is_unborn(repo: &Path, error: &str) -> bool {
    is_unborn_head_error(error) && head_ref_is_absent(repo)
}

/// True when `HEAD` is symbolic and the ref it names has no file: the branch
/// has never had a commit. A present ref is not absent, so a damaged one is
/// never reported as unborn. A probe that cannot answer is not "absent".
fn head_ref_is_absent(repo: &Path) -> bool {
    let target = match crate::engine::gix_refs::symbolic_ref_target(repo, "HEAD") {
        Ok(crate::engine::gix_refs::GixRead::Ok(Some(t))) => t,
        Ok(crate::engine::gix_refs::GixRead::Ok(None)) => return false,
        _ => {
            let Ok(t) = git_text(repo, &["symbolic-ref", "-q", "HEAD"]) else {
                return false;
            };
            t.trim().to_string()
        }
    };
    let Ok(located) = git_text(repo, &["rev-parse", "--git-path", target.trim()]) else {
        return false;
    };
    let located = Path::new(located.trim());
    let located = if located.is_absolute() {
        located.to_path_buf()
    } else {
        repo.join(located)
    };
    // A ref is a regular file. A directory at the ref path (a leftover
    // `refs/heads/feature/` after `feature/x` was deleted) holds no ref, and
    // git calls that branch unborn. Asking git instead (`rev-parse --verify`)
    // cannot help: it fails the same way for an absent ref and a garbage one.
    !located.is_file()
}

/// How the DORA commit scan bounds itself by date.
///
/// Plain `--since` is not an option for either: it ends the walk at the first
/// commit older than the cutoff, so one commit with an inverted committer date
/// (`--committer-date-is-author-date`, imported or rewritten history, a skewed
/// clock) hides every in-window commit behind it, and the truncation probe,
/// given the same flag, prunes identically and reports the short answer as
/// complete.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DateWalk {
    /// `--since-as-filter=<epoch>` (git 2.37): the walk continues past old
    /// commits and only filters them from the output, so `-n` counts in-window
    /// commits and a separate `rev-list --count` gives the true window size.
    SinceAsFilter,
    /// An older git has no such flag. The walk is bounded by count alone
    /// (`-n cap+1`, no date flag) and the window is applied here, to the
    /// committer dates git printed. The sample is the in-window rows among the
    /// first `cap`; any further row is reported as a possibly-cut window (the
    /// walk has no date bound to say nothing in the window lies behind it); the true window
    /// size is not known and is not claimed.
    CountBounded,
}

impl DateWalk {
    /// The strategy the git this app drives supports. Fails closed to
    /// [`Self::CountBounded`]: a git that could not be probed is not assumed
    /// to know the flag.
    fn from_preflight() -> Self {
        if git_cli::git_supports(git_cli::SINCE_AS_FILTER) {
            Self::SinceAsFilter
        } else {
            Self::CountBounded
        }
    }
}

/// The commits of a DORA window as `(subject, committer epoch)` rows, newest
/// walk-order first, and what is known about the rows the cap cut.
struct DoraCommitScan {
    rows: Vec<(String, i64)>,
    truncated: bool,
    /// The true count of commits in the window, only when it was read and the
    /// scan was cut short of it.
    window_commits: Option<usize>,
}

/// Reads the commits at or after `since_secs`, at most `cap` of them.
///
/// A scan that reached the cap can have been cut, so the second git call (the
/// window's true size) is paid for only then. The count and the log are given
/// the same date flag so they describe one population; comparing a
/// differently filtered total against the sample would invent truncation.
fn dora_commit_scan(
    repo: &Path,
    started: Instant,
    walk: DateWalk,
    since_secs: i64,
    cap: usize,
) -> Result<DoraCommitScan, CommandError> {
    let parse = |stdout: &str| -> Vec<(String, i64)> {
        stdout
            .lines()
            .filter_map(|line| {
                let (subject, ts) = line.split_once('\0')?;
                Some((subject.to_string(), ts.trim().parse().unwrap_or(0)))
            })
            .collect()
    };
    match walk {
        DateWalk::SinceAsFilter => {
            let since_arg = format!("--since-as-filter={since_secs}");
            let limit = cap.to_string();
            let stdout = dora_git(
                repo,
                started,
                &["log", "-n", &limit, &since_arg, "--format=%s%x00%ct"],
                "the commit scan",
            )?;
            let rows = parse(&stdout);
            let reached_cap = rows.len() >= cap;
            let window_commits = if reached_cap {
                git_text(repo, &["rev-list", "--count", &since_arg, "HEAD"])
                    .ok()
                    .and_then(|out| out.trim().parse::<usize>().ok())
            } else {
                None
            };
            // A count that could not be read must not report the scan
            // complete: reaching the cap is itself evidence the walk stopped
            // early.
            let truncated = window_commits.map_or(reached_cap, |total| total > rows.len());
            Ok(DoraCommitScan {
                window_commits: truncated.then_some(window_commits).flatten(),
                truncated,
                rows,
            })
        }
        DateWalk::CountBounded => {
            let limit = cap.saturating_add(1).to_string();
            let stdout = dora_git(
                repo,
                started,
                &["log", "-n", &limit, "--format=%s%x00%ct"],
                "the commit scan",
            )?;
            let mut rows = parse(&stdout);
            // A row past the cap means the walk stopped before the end of history, and
            // without a date bound it cannot be said that nothing in the window lies
            // behind it (an inverted date can put one anywhere): "possibly cut" is
            // reported as cut, never as complete.
            let truncated = rows.len() > cap;
            rows.truncate(cap);
            rows.retain(|(_, ts)| *ts >= since_secs);
            Ok(DoraCommitScan {
                rows,
                truncated,
                window_commits: None,
            })
        }
    }
}

/// Refuses to let an empty history stand when `HEAD` names a branch ref that is
/// present but unreadable. A walk over named refs skips a broken one with a
/// warning and exits 0, so the empty answer never passes through the unborn
/// classifier at all; the only evidence is that `HEAD` itself will not resolve
/// while its branch exists. An unborn branch (ref absent) is a real empty
/// history and passes.
fn verify_empty_history_is_real(repo: &Path) -> Result<(), CommandError> {
    match git_text(repo, &["rev-parse", "--verify", "--quiet", "HEAD"]) {
        Ok(_) => Ok(()),
        Err(_) if head_ref_is_absent(repo) => Ok(()),
        Err(error) => Err(error.wrap(|error| format!(
            "History is empty but HEAD does not resolve: the branch ref is present and unreadable ({error})"
        ))),
    }
}

/// Wall-clock budget for one DORA report across all of its git reads.
const DORA_DEADLINE: Duration = Duration::from_secs(60);

/// One git read of the DORA report, bounded by what is left of
/// [`DORA_DEADLINE`]. A failed or out-of-time read is an error naming the
/// step: the report used to swallow it (`unwrap_or_default`), so an empty
/// answer from a read that never ran looked like a repository with no
/// commits and published a 0% failure rate and no lead time.
fn dora_git(
    repo: &Path,
    started: Instant,
    args: &[&str],
    step: &str,
) -> Result<String, CommandError> {
    let left = DORA_DEADLINE
        .checked_sub(started.elapsed())
        .filter(|left| !left.is_zero())
        .ok_or_else(|| {
            format!(
                "DORA report ran out of its {}s budget before {step}",
                DORA_DEADLINE.as_secs()
            )
        })?;
    match git_text_with_timeout(repo, args, left) {
        Ok(text) => Ok(text),
        Err(error) if head_is_unborn(repo, error.message()) => Ok(String::new()),
        Err(error) => Err(error.wrap(|error| format!("DORA {step} failed: {error}"))),
    }
}

fn is_revert_subject(summary: &str) -> bool {
    let lower = summary.trim().to_ascii_lowercase();
    lower.starts_with("revert ") || lower.starts_with("revert:") || lower.starts_with("revert(")
}

fn extract_target_path(raw_path: &str) -> String {
    let trimmed = raw_path.trim();
    if let Some((_, right)) = trimmed.split_once(" => ") {
        if let Some((_, suffix)) = right.split_once('}') {
            let prefix = trimmed.split('{').next().unwrap_or("");
            return format!(
                "{}{}{}",
                prefix,
                right.split('}').next().unwrap_or(""),
                suffix
            );
        }
        return right.trim().to_string();
    }
    trimmed.to_string()
}

fn extract_extension(path: &str) -> String {
    let clean = path.trim();
    Path::new(clean)
        .extension()
        .and_then(|e| e.to_str())
        .map(|e| e.to_lowercase())
        .filter(|e| !e.is_empty())
        .unwrap_or_else(|| {
            if let Some(name) = Path::new(clean).file_name().and_then(|n| n.to_str()) {
                if name.starts_with('.') && !name[1..].contains('.') {
                    return name[1..].to_lowercase();
                }
                return name.to_lowercase();
            }
            "other".to_string()
        })
}

/// Stamps each pulse row with the signature the header read found for it.
///
/// The log and the header read are two walks over the same refs, so the refs
/// can move between them: a row the header read did not see is `Unknown`, never
/// `None`, and a header entry for a commit the log did not return is ignored.
fn apply_signatures(
    commits: &mut [PulseCommitSummary],
    mut found: HashMap<String, CommitSignature>,
) {
    for commit in commits {
        commit.signature = found
            .remove(&commit.sha)
            .unwrap_or(CommitSignature::Unknown);
    }
}

#[derive(Debug)]
struct PulseCapture {
    commits: Vec<PulseCommitSummary>,
    top_files: Vec<PulseFileChurn>,
    extensions: Vec<PulseExtensionChurn>,
    total_commits_scanned: usize,
    truncated: bool,
    payload_truncated: bool,
    payload_truncation_reason: Option<String>,
}

/// Turns a capped `git log` capture into pulse rows.
///
/// A cut-off stream ends mid-commit, so the last record is dropped. A
/// deadline that still leaves at least one complete commit is that prefix,
/// marked truncated. A deadline that leaves none is a failure: an empty
/// report would read as a repository with no history.
fn assemble_pulse_capture(
    stdout: &str,
    incomplete: Option<Incomplete>,
    cap: usize,
) -> Result<PulseCapture, CommandError> {
    let (mut commits, top_files, extensions) = parse_pulse_stream(stdout);
    let payload_truncated = incomplete.is_some();
    if payload_truncated && !commits.is_empty() {
        commits.pop();
    }
    if commits.is_empty() {
        if let Some(Incomplete::Deadline {
            message,
            over_cap: None,
        }) = &incomplete
        {
            return Err(message.clone().into());
        }
    }
    let commit_capped = commits.len() > cap;
    if commit_capped {
        commits.truncate(cap);
    }
    let total_commits_scanned = commits.len();
    Ok(PulseCapture {
        commits,
        top_files,
        extensions,
        total_commits_scanned,
        truncated: commit_capped || payload_truncated,
        payload_truncated,
        payload_truncation_reason: incomplete.map(|reason| reason.describe()),
    })
}

pub(crate) fn parse_pulse_stream(
    stdout: &str,
) -> (
    Vec<PulseCommitSummary>,
    Vec<PulseFileChurn>,
    Vec<PulseExtensionChurn>,
) {
    let mut commits = Vec::new();
    let mut file_churn_map: HashMap<String, (usize, usize, usize)> = HashMap::new();
    let mut ext_churn_map: HashMap<String, (usize, usize, HashSet<String>)> = HashMap::new();

    for chunk in stdout.split("__GP_PULSE__\0") {
        let chunk = chunk.trim_matches('\n');
        if chunk.is_empty() {
            continue;
        }

        let mut fields = chunk.splitn(8, '\0');
        let sha = match fields.next().map(str::trim).filter(|s| !s.is_empty()) {
            Some(id) => id.to_string(),
            None => continue,
        };
        let parents_str = fields.next().unwrap_or("");
        let parents: Vec<String> = parents_str.split_whitespace().map(String::from).collect();
        let timestamp = fields
            .next()
            .and_then(|s| s.trim().parse::<i64>().ok())
            .unwrap_or(0);
        let summary = fields.next().unwrap_or("").trim().to_string();
        let author_name = fields.next().unwrap_or("").trim().to_string();
        let author_email = fields.next().unwrap_or("").trim().to_string();
        let body = fields.next().unwrap_or("");
        let numstat_body = fields.next().unwrap_or("");

        let mut commit_adds = 0usize;
        let mut commit_dels = 0usize;
        let mut commit_files = 0usize;
        let mut commit_binary = 0usize;

        for line in numstat_body.lines() {
            let line = line.trim();
            if line.is_empty() {
                continue;
            }
            let mut parts = line.split('\t');
            let add_raw = parts.next().unwrap_or("");
            let del_raw = parts.next().unwrap_or("");
            let path_raw = parts.next().unwrap_or("");
            if path_raw.is_empty() {
                continue;
            }

            let is_binary = add_raw == "-" && del_raw == "-";
            let adds = add_raw.parse::<usize>().unwrap_or(0);
            let dels = del_raw.parse::<usize>().unwrap_or(0);
            let target_path = extract_target_path(path_raw);
            let ext = extract_extension(&target_path);

            commit_adds = commit_adds.saturating_add(adds);
            commit_dels = commit_dels.saturating_add(dels);
            commit_files = commit_files.saturating_add(1);
            if is_binary {
                commit_binary = commit_binary.saturating_add(1);
            }

            let entry = file_churn_map
                .entry(target_path.clone())
                .or_insert((0, 0, 0));
            entry.0 = entry.0.saturating_add(adds);
            entry.1 = entry.1.saturating_add(dels);
            entry.2 = entry.2.saturating_add(1);

            let ext_entry = ext_churn_map
                .entry(ext)
                .or_insert_with(|| (0, 0, HashSet::new()));
            ext_entry.0 = ext_entry.0.saturating_add(adds);
            ext_entry.1 = ext_entry.1.saturating_add(dels);
            ext_entry.2.insert(target_path);
        }

        let is_merge = parents.len() > 1;
        let is_revert = is_revert_subject(&summary);
        let co_authors = parse_co_authors(body);

        commits.push(PulseCommitSummary {
            sha,
            parents,
            timestamp,
            summary,
            author_name,
            author_email,
            // Not in the log stream: `pulse_report` fills it from the objects.
            signature: CommitSignature::Unknown,
            additions: commit_adds,
            deletions: commit_dels,
            files_changed: commit_files,
            is_merge,
            is_revert,
            co_authors,
            binary_files: commit_binary,
        });
    }

    let mut top_files: Vec<PulseFileChurn> = file_churn_map
        .into_iter()
        .map(|(path, (adds, dels, count))| PulseFileChurn {
            path,
            additions: adds,
            deletions: dels,
            commits_count: count,
        })
        .collect();
    top_files.sort_by(|a, b| {
        (b.additions.saturating_add(b.deletions)).cmp(&(a.additions.saturating_add(a.deletions)))
    });
    top_files.truncate(100);

    let mut extensions: Vec<PulseExtensionChurn> = ext_churn_map
        .into_iter()
        .map(|(extension, (adds, dels, set))| PulseExtensionChurn {
            extension,
            additions: adds,
            deletions: dels,
            files_count: set.len(),
        })
        .collect();
    extensions.sort_by(|a, b| {
        (b.additions.saturating_add(b.deletions)).cmp(&(a.additions.saturating_add(a.deletions)))
    });
    extensions.truncate(50);

    (commits, top_files, extensions)
}

/// Resolves the remote whose HEAD marks the repository's default branch.
///
/// Priority: `checkout.defaultRemote`, the current branch's configured
/// upstream remote (each only when it names a configured remote, so `.` for a
/// branch tracking a local branch falls through), a lone configured remote,
/// else "origin".
#[cfg(test)]
pub(crate) fn resolve_default_remote(repo: &Path) -> String {
    default_remote_from(
        repo,
        Reads::Cached,
        config_snapshot_with(repo, Reads::Cached),
    )
    .0
}

/// [`resolve_default_remote`] plus the reason, when a read it depends on
/// produced no answer (config, the current branch, the remote list). The name
/// is then a guess built from "not set"; a caller guarding a destructive
/// action refuses on the reason instead of trusting the guess. It takes a
/// config the caller already read, so a caller that needed the config first
/// (to name what it stamps) does not ask git for it a second time.
fn default_remote_from(
    repo: &Path,
    reads: Reads,
    config: Result<HashMap<String, String>, CommandError>,
) -> (String, Option<CommandError>) {
    let mut unread: Option<CommandError> = None;
    // One read of the effective config answers what used to be two
    // `config --get` processes and, usually, `git remote` too.
    let config = match config {
        Ok(config) => config,
        Err(error) => {
            unread = Some(error);
            HashMap::new()
        }
    };
    let configured = configured_remotes(&config);
    if let Some(named) = config.get("checkout.defaultremote") {
        let trimmed = named.trim();
        if names_a_remote(repo, &configured, trimmed, &mut unread) {
            return (trimmed.to_string(), unread);
        }
    }
    let branch = match reads.head_branch(repo) {
        Ok(branch) => branch,
        Err(error) => {
            unread.get_or_insert(error);
            None
        }
    };
    if let Some(branch) = branch.filter(|branch| !branch.is_empty()) {
        if let Some(upstream) = config.get(&format!("branch.{branch}.remote")) {
            let trimmed = upstream.trim();
            if names_a_remote(repo, &configured, trimmed, &mut unread) {
                return (trimmed.to_string(), unread);
            }
        }
    }
    let legacy = has_legacy_remotes(repo);
    let names: Vec<String> = if configured.is_empty() || legacy {
        // `git remote` also lists `.git/remotes` and `.git/branches` entries,
        // which no config key names; only it can count those. When no legacy
        // remotes exist, read configured remotes in-process via `gix` first.
        match crate::engine::gix_refs::configured_remote_names(repo, legacy) {
            Ok(crate::engine::gix_refs::GixRead::Ok(remotes)) => remotes,
            Ok(crate::engine::gix_refs::GixRead::Fallback(_)) => {
                match git_text(repo, &["remote"]) {
                    Ok(remotes) => remotes
                        .lines()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(str::to_string)
                        .collect(),
                    Err(error) => {
                        unread.get_or_insert(error);
                        Vec::new()
                    }
                }
            }
            Err(error) => {
                unread.get_or_insert(error);
                Vec::new()
            }
        }
    } else {
        configured
    };
    if let [only] = names.as_slice() {
        return (only.clone(), unread);
    }
    ("origin".to_string(), unread)
}

/// Whether `name` is a remote of `repo`. `branch.<b>.remote` is `.` for a
/// branch tracking a local branch and `checkout.defaultRemote` may hold any
/// text; neither is a remote unless it is configured. Only a name no config key
/// lists, in a repository with legacy `.git/remotes` or `.git/branches`
/// entries, is checked against `git remote`, which alone counts those.
fn names_a_remote(
    repo: &Path,
    configured: &[String],
    name: &str,
    unread: &mut Option<CommandError>,
) -> bool {
    if name.is_empty() || name == "." {
        return false;
    }
    if configured.iter().any(|remote| remote == name) {
        return true;
    }
    let legacy = has_legacy_remotes(repo);
    if !legacy {
        return match crate::engine::gix_refs::configured_remote_names(repo, false) {
            Ok(crate::engine::gix_refs::GixRead::Ok(remotes)) => {
                remotes.iter().any(|remote| remote == name)
            }
            Ok(crate::engine::gix_refs::GixRead::Fallback(_)) => false,
            Err(error) => {
                unread.get_or_insert(error);
                false
            }
        };
    }
    match git_text(repo, &["remote"]) {
        Ok(remotes) => remotes.lines().any(|remote| remote.trim() == name),
        Err(error) => {
            unread.get_or_insert(error);
            false
        }
    }
}

/// The effective config as `git config --list -z` prints it, last value of a
/// key winning as it does for `git config --get`. Section and variable names
/// arrive lowercased; a subsection keeps its case (`branch.Feature.remote`).
pub(crate) fn config_snapshot(repo: &Path) -> Result<HashMap<String, String>, CommandError> {
    config_snapshot_with(repo, Reads::Cached)
}

/// [`config_snapshot`] straight from git, never from the cache. For a caller
/// that decides on what the config says (the commit identity gate), since the
/// cache's stamp does not see a file pulled in by `include.path`.
pub(crate) fn config_snapshot_fresh(repo: &Path) -> Result<HashMap<String, String>, CommandError> {
    config_snapshot_with(repo, Reads::Fresh)
}

/// How the default-base lookup reads the two inputs that live outside the
/// ref store: the effective config and HEAD.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Reads {
    /// Through [`ref_cache`]. Its stamp does not see files pulled in by
    /// `include.path` or the system config. A recompute reads `config --list`
    /// through its own cache entry, which can itself be up to a TTL old, so a
    /// change to such a file is seen within about twice the 60 s TTL: the
    /// display readers' admitted gap. (Reading config fresh on every cached
    /// recompute would cost a process each time, so the gap is stated.)
    Cached,
    /// Straight from git, every time. For a caller that destroys something on
    /// the answer.
    Fresh,
}

impl Reads {
    fn head_branch(self, repo: &Path) -> Result<Option<String>, CommandError> {
        match self {
            Self::Cached => head_branch_cached(repo),
            Self::Fresh => head_branch_name(repo),
        }
    }
}

fn config_snapshot_with(
    repo: &Path,
    reads: Reads,
) -> Result<HashMap<String, String>, CommandError> {
    let args = ["config", "--list", "-z"];
    let text = match reads {
        Reads::Cached => ref_cache::git_text(repo, &[], &args)?,
        Reads::Fresh => git_text(repo, &args)?,
    };
    Ok(parse_config_list(&text))
}

fn parse_config_list(text: &str) -> HashMap<String, String> {
    text.split('\0')
        .filter(|entry| !entry.is_empty())
        .map(|entry| match entry.split_once('\n') {
            Some((key, value)) => (key.to_string(), value.to_string()),
            // A key with no `=` at all, which `--get` prints as empty.
            None => (entry.to_string(), String::new()),
        })
        .collect()
}

/// Which config file layer a value came from, as `git config --show-scope`
/// names it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ConfigScope {
    System,
    Global,
    /// The repository's own `.git/config`.
    Local,
    /// A linked worktree's `config.worktree`.
    Worktree,
    /// `-c` or `GIT_CONFIG_*`: never a file the user can edit for this repo.
    Command,
    /// A scope git did not name (some distributions' system config).
    Unknown,
}

impl ConfigScope {
    fn parse(word: &str) -> Self {
        match word {
            "system" => Self::System,
            "global" => Self::Global,
            "local" => Self::Local,
            "worktree" => Self::Worktree,
            "command" => Self::Command,
            _ => Self::Unknown,
        }
    }
}

/// One value of the effective config with the layer it was read from. Unlike
/// [`config_snapshot`] every value of a multi-valued key is kept, in git's
/// reading order (later wins for a single-valued key).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ConfigEntry {
    /// Lowercased section and variable, subsection case kept.
    pub key: String,
    pub value: String,
    pub scope: ConfigScope,
}

/// The effective config with each value's scope, through the same cache as
/// [`config_snapshot`] (a distinct entry: the arguments differ). The repository
/// tuning detector reads this so it spawns nothing of its own.
pub fn config_entries(repo: &Path) -> Result<Vec<ConfigEntry>, CommandError> {
    config_entries_with(repo, Reads::Cached)
}

/// [`config_entries`] straight from git, never from the cache. For the apply,
/// which decides what to write, and reports what it wrote, on the answer: the
/// cache's stamp does not see the global config `git maintenance start` edits.
pub(crate) fn config_entries_fresh(repo: &Path) -> Result<Vec<ConfigEntry>, CommandError> {
    config_entries_with(repo, Reads::Fresh)
}

fn config_entries_with(repo: &Path, reads: Reads) -> Result<Vec<ConfigEntry>, CommandError> {
    let args = ["config", "--list", "-z", "--show-origin", "--show-scope"];
    let text = match reads {
        Reads::Cached => ref_cache::git_text(repo, &[], &args)?,
        Reads::Fresh => git_text(repo, &args)?,
    };
    parse_config_entries(&text).map_err(CommandError::from)
}

/// `scope NUL origin NUL key NL value NUL` per entry. A stream that is not a
/// whole number of entries is refused rather than read part-way.
fn parse_config_entries(text: &str) -> Result<Vec<ConfigEntry>, String> {
    let mut tokens: Vec<&str> = text.split('\0').collect();
    if tokens.last() == Some(&"") {
        tokens.pop();
    }
    if !tokens.len().is_multiple_of(3) {
        return Err("git config --show-scope printed a truncated entry".to_string());
    }
    Ok(tokens
        .as_chunks::<3>()
        .0
        .iter()
        .map(|entry| {
            let (key, value) = match entry[2].split_once('\n') {
                Some((key, value)) => (key, value),
                None => (entry[2], ""),
            };
            ConfigEntry {
                key: key.to_string(),
                value: value.to_string(),
                scope: ConfigScope::parse(entry[0]),
            }
        })
        .collect())
}

#[cfg(test)]
mod config_entries_tests {
    use super::*;

    #[test]
    fn scope_origin_key_value_triples_keep_every_value_of_a_multi_valued_key() {
        let text = "global\0file:/h/.gitconfig\0maintenance.repo\n/a\0global\0file:/h/.gitconfig\0maintenance.repo\n/b\0local\0file:.git/config\0core.bare\nfalse\0unknown\0file:/x\0credential.helper\n\0";
        let entries = parse_config_entries(text).unwrap();
        assert_eq!(entries.len(), 4);
        assert_eq!(entries[0].value, "/a");
        assert_eq!(entries[1].value, "/b");
        assert_eq!(entries[2].scope, ConfigScope::Local);
        assert_eq!(entries[3].scope, ConfigScope::Unknown);
        assert_eq!(entries[3].value, "");
    }

    #[test]
    fn a_truncated_stream_is_an_error_not_a_shorter_config() {
        assert!(parse_config_entries("global\0file:/h\0a.b\nc\0local\0file:x\0").is_err());
        assert_eq!(parse_config_entries("").unwrap(), Vec::new());
    }
}

/// Remote names configured as `remote.<name>.<key>`, deduplicated. A name
/// may itself contain dots, so it is everything between the section and the
/// last component.
fn configured_remotes(config: &HashMap<String, String>) -> Vec<String> {
    let mut names: Vec<String> = config
        .keys()
        .filter_map(|key| {
            let rest = key.strip_prefix("remote.")?;
            let (name, _variable) = rest.rsplit_once('.')?;
            (!name.is_empty()).then(|| name.to_string())
        })
        .collect();
    names.sort();
    names.dedup();
    names
}

/// True for a remote's own HEAD pointer, `refs/remotes/<remote>/HEAD`, which
/// names the branch the remote considers default rather than being one. Only
/// that exact shape: a branch *called* `release/HEAD` (`refs/remotes/origin/
/// release/HEAD`, or a local `refs/heads/release/HEAD`) is a real branch and
/// was hidden by an "ends in /HEAD" test.
pub(crate) fn is_remote_head(remote_names: &[String], refname: &str) -> bool {
    refname
        .strip_prefix("refs/remotes/")
        .and_then(|rest| remotes::split_tracking_ref(remote_names, rest))
        .is_some_and(|(_, branch)| branch == "HEAD")
}

/// Names of the remotes configured for `repo`, for attributing remote-tracking
/// refs through [`remotes::split_tracking_ref`].
pub(crate) fn configured_remote_names(repo: &Path) -> Vec<String> {
    config_snapshot(repo)
        .map(|config| configured_remotes(&config))
        .unwrap_or_default()
}

/// The configured remote names read straight from git, never from the cache,
/// and an unreadable config is an error rather than "no remotes". For a caller
/// that creates or moves a branch on the answer.
pub(crate) fn configured_remote_names_fresh(repo: &Path) -> Result<Vec<String>, CommandError> {
    config_snapshot_with(repo, Reads::Fresh).map(|config| configured_remotes(&config))
}

/// Whether the repository still has pre-config remote definitions, which
/// `git remote` lists and no config key shows.
fn has_legacy_remotes(repo: &Path) -> bool {
    let Ok((_private, common)) = crate::repository_trust::git_directories(repo) else {
        return true;
    };
    ["remotes", "branches"].iter().any(|dir| {
        std::fs::read_dir(common.join(dir)).is_ok_and(|mut entries| entries.next().is_some())
    })
}

/// The primary remote, its HEAD symref, and the default base it resolves to:
/// everything `list_branches`, `list_tags`, `branch_stats` and the graph's
/// default-branch label each derived on their own.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DefaultBase {
    pub remote: String,
    pub remote_head: Option<String>,
    /// (short name, commit oid), or `None` when no candidate resolves.
    pub base: Option<(String, String)>,
    /// Set when a lookup above produced no answer at all (refused or
    /// deferred by the spawn gate, killed at its deadline), naming why. The
    /// fields are then a guess built from "not set" readings, so callers go
    /// through [`DefaultBase::checked`] rather than present the guess.
    pub incomplete: Option<CommandError>,
}

impl DefaultBase {
    /// The answer, or the reason it is not one. A missing default branch read
    /// through a refusal used to render as a repository with no default
    /// branch; with the reason, a deferral is retried instead.
    pub fn checked(self) -> Result<Self, CommandError> {
        match self.incomplete {
            Some(reason) => Err(reason),
            None => Ok(self),
        }
    }
}

/// The ref-cache key of the default-base answer. It is not a git argv and
/// cannot become one: the cached closure owns the spawn, and a NUL cannot be
/// passed to a process, so it never collides with a listing's key.
const DEFAULT_BASE_KEY: &str = "\0gitpulse:default-base";

/// What the default base is a function of: every head and remote-tracking ref
/// (the default may be nested, `release/main`), plus the HEAD, config and
/// packed-ref files [`ref_cache`] always stamps.
const DEFAULT_BASE_NAMESPACES: &[&str] = &["refs/heads", "refs/remotes"];

/// The ref files [`default_base`] is a function of, named exactly, so that a
/// branch another worktree commits on or a fetch of an unrelated remote branch
/// does not move the stamp. Computing the answer reads the config, HEAD, the
/// remote HEAD symref of whichever remote it settles on, and the oids of the
/// candidate branches: `main`, `master`, `trunk` and `develop`, and the branch
/// the remote HEAD names (as a local head and as a remote-tracking ref). With
/// dozens of agents moving refs, the whole-namespace stamp was rarely three
/// seconds old, so the answer was rarely kept and every catch-up pass paid the
/// five-child lookup again.
///
/// The remote is a function of the config and HEAD's branch, so the candidates
/// are every remote the config names, `origin` (the fallback), the configured
/// default remote and the HEAD branch's remote. `None`, which makes the caller
/// stamp the whole of [`DEFAULT_BASE_NAMESPACES`], when the files cannot name
/// the inputs exactly: a reftable store, a legacy `.git/remotes` entry (no
/// config key names it), a config that cannot be read, a name that is not a
/// plain path, or a candidate that is itself a symref (it moves with another
/// ref the single path does not see).
fn narrow_default_base_namespaces(
    repo: &Path,
    config: Option<&HashMap<String, String>>,
) -> Option<Vec<String>> {
    let (private, common) = crate::repository_trust::git_directories(repo).ok()?;
    if common.join("reftable").exists() || has_legacy_remotes(repo) {
        return None;
    }
    let config = config?;
    let mut remotes: BTreeSet<String> = configured_remotes(config).into_iter().collect();
    remotes.insert("origin".to_string());
    if let Some(default) = config.get("checkout.defaultremote") {
        let default = default.trim();
        if !default.is_empty() {
            remotes.insert(default.to_string());
        }
    }
    // HEAD is stamped on its own, so reading it here cannot go stale unseen.
    let head = std::fs::read_to_string(private.join("HEAD")).ok();
    let branch = head
        .as_deref()
        .and_then(|text| text.trim().strip_prefix("ref:"))
        .and_then(|target| target.trim().strip_prefix("refs/heads/"));
    if let Some(upstream) = branch.and_then(|branch| config.get(&format!("branch.{branch}.remote")))
    {
        let upstream = upstream.trim();
        if !upstream.is_empty() {
            remotes.insert(upstream.to_string());
        }
    }
    let plain = |path: &str| {
        Path::new(path)
            .components()
            .all(|part| matches!(part, std::path::Component::Normal(_)))
    };
    let read_ref = |path: &str| {
        [&private, &common]
            .into_iter()
            .find_map(|dir| std::fs::read_to_string(dir.join(path)).ok())
    };
    let mut candidates: BTreeSet<String> = ["main", "master", "trunk", "develop"]
        .iter()
        .map(|name| format!("refs/heads/{name}"))
        .collect();
    let mut heads: BTreeSet<String> = BTreeSet::new();
    for remote in &remotes {
        let head_ref = remote_head_ref(remote);
        if !plain(&head_ref) {
            return None;
        }
        if let Some(content) = read_ref(&head_ref) {
            if let Some(target) = content.trim().strip_prefix("ref:").map(str::trim) {
                if let Some(short) = strip_remote_tracking(target, remote) {
                    if !plain(target) || !plain(short) {
                        return None;
                    }
                    candidates.insert(format!("refs/heads/{short}"));
                    candidates.insert(target.to_string());
                }
            }
        }
        heads.insert(head_ref);
    }
    if candidates
        .iter()
        .any(|path| read_ref(path).is_some_and(|content| content.trim_start().starts_with("ref:")))
    {
        return None;
    }
    Some(candidates.into_iter().chain(heads).collect())
}

/// What [`default_base`] stamps: [`narrow_default_base_namespaces`], or the
/// whole of [`DEFAULT_BASE_NAMESPACES`] when that cannot be said exactly.
fn default_base_namespaces(repo: &Path, config: Option<&HashMap<String, String>>) -> Vec<String> {
    narrow_default_base_namespaces(repo, config).unwrap_or_else(|| {
        DEFAULT_BASE_NAMESPACES
            .iter()
            .map(|namespace| (*namespace).to_string())
            .collect()
    })
}

/// A complete answer's text, for the ref cache: six NUL-separated fields (the
/// remote, then the remote HEAD and the base each as a presence flag followed
/// by its value). Refnames, remote names and oids contain no NUL. An
/// incomplete answer is never kept, so it has no encoding.
fn encode_default_base(value: &DefaultBase) -> String {
    let (head_flag, head) = match &value.remote_head {
        Some(head) => ("1", head.as_str()),
        None => ("0", ""),
    };
    let (base_flag, short, oid) = match &value.base {
        Some((short, oid)) => ("1", short.as_str(), oid.as_str()),
        None => ("0", "", ""),
    };
    [
        value.remote.as_str(),
        head_flag,
        head,
        base_flag,
        short,
        oid,
    ]
    .join("\0")
}

fn decode_default_base(text: &str) -> Option<DefaultBase> {
    let fields: Vec<&str> = text.split('\0').collect();
    let [remote, head_flag, head, base_flag, short, oid] = fields.as_slice() else {
        return None;
    };
    let flagged = |flag: &str| match flag {
        "1" => Some(true),
        "0" => Some(false),
        _ => None,
    };
    Some(DefaultBase {
        remote: (*remote).to_string(),
        remote_head: flagged(head_flag)?.then(|| (*head).to_string()),
        base: flagged(base_flag)?.then(|| ((*short).to_string(), (*oid).to_string())),
        incomplete: None,
    })
}

/// The default base, answered through [`ref_cache::through_stamped`] with the
/// stamp [`default_base`] read once for the call: the same stamp
/// as every other ref listing, so a write anywhere under `refs/heads` or
/// `refs/remotes` is seen at once, a stamp younger than the racy window is not
/// trusted, and nothing is served past the cache's TTL. Never kept: an answer
/// computed while any lookup was refused (it reads a refusal as "not set").
fn default_base_cached(
    repo: &Path,
    stamp: Option<&ref_cache::Stamp>,
    config: Result<HashMap<String, String>, CommandError>,
) -> DefaultBase {
    let mut computed = None;
    let answered = ref_cache::through_stamped(repo, &[DEFAULT_BASE_KEY], stamp, || {
        let value = compute_default_base_from(repo, Reads::Cached, config);
        let keep = value.incomplete.is_none();
        let text = if keep {
            encode_default_base(&value)
        } else {
            String::new()
        };
        computed = Some(value);
        Ok((text, keep))
    });
    match (answered, computed) {
        (Err(reason), _) => DefaultBase {
            remote: "origin".to_string(),
            remote_head: None,
            base: None,
            incomplete: Some(reason),
        },
        (Ok(_), Some(value)) => value,
        (Ok(text), None) => decode_default_base(&text).unwrap_or_else(|| {
            debug_assert!(false, "an unreadable kept default base: {text:?}");
            compute_default_base_with(repo, Reads::Fresh)
        }),
    }
}

/// What a leader computed, kept only to hand to the callers that queued behind
/// it. Coalescing, not caching: [`ref_cache`] owns what is served later.
#[derive(Clone)]
struct SharedBase {
    generation: u64,
    stamp: ref_cache::Stamp,
    /// What `stamp` was read over, so a queued caller stamps the same files.
    namespaces: Vec<String>,
    value: DefaultBase,
}

/// One `hydrate` asks for the default base three times at once, and each
/// answer cost five git processes. The answer is a function of the ref store,
/// HEAD and config, so it is kept in [`ref_cache`] against the same stamp as
/// every ref listing. That stamp walks `refs/heads` and `refs/remotes`
/// recursively (a nested default branch is seen), refuses to trust a stamp
/// younger than the racy window, and expires after the cache's TTL, which
/// bounds the inputs no stamp sees (files pulled in by `include.path`).
///
/// Two bounds are deliberate. Files pulled in by `include.path` (and the
/// system config) are not stamped, so a change to one is seen within about
/// twice the 60 s TTL (the kept answer, then the kept `config --list` it is
/// recomputed from), not at once; a destructive caller reads
/// [`compute_default_base`] instead, which asks git directly. The dead-branch
/// clean's default-branch protection does. And a stamp whose newest mtime is within
/// the racy window is never trusted, so sequential callers in the 3 s after a
/// write each recompute (five processes): serving the last answer there is the
/// staleness this removes. Callers that arrive together still share one
/// computation below.
///
/// A repository with more loose refs than the stamp's bound has no stamp, so
/// every call computes (five processes), as `list_branches` already does.
///
/// Callers for one repository take turns and the stamp is re-read after the
/// wait, so a caller that queued behind a leader shares its answer, refused
/// or not, when nothing moved: the lookups would repeat the same refusal in
/// series otherwise. A caller that arrives after the answer was stored asks
/// the cache.
pub(crate) fn default_base(repo: &Path) -> DefaultBase {
    const MAX_MEMOIZED_REPOS: usize = 64;
    static LAST: OnceLock<Mutex<HashMap<std::path::PathBuf, SharedBase>>> = OnceLock::new();
    // Process-wide, so a cleared table can never hand out a generation a
    // waiting caller already saw.
    static GENERATIONS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    static TURNS: OnceLock<Mutex<HashMap<std::path::PathBuf, std::sync::Arc<Mutex<()>>>>> =
        OnceLock::new();
    let last = LAST.get_or_init(|| Mutex::new(HashMap::new()));
    // What had been computed when this caller arrived. Anything newer was
    // computed while it waited for its turn.
    let arrived = last
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .get(repo)
        .map_or(0, |entry| entry.generation);
    let turn = {
        let mut turns = TURNS
            .get_or_init(|| Mutex::new(HashMap::new()))
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if turns.len() >= MAX_MEMOIZED_REPOS {
            turns.retain(|_, turn| std::sync::Arc::strong_count(turn) > 1);
        }
        std::sync::Arc::clone(turns.entry(repo.to_path_buf()).or_default())
    };
    let _turn = turn.lock().unwrap_or_else(PoisonError::into_inner);
    // The namespaces are read before the stamp and again after it, as
    // `ref_cache::git_text_head` does for HEAD: if what they name moved in
    // between, the stamp may not cover what the lookup reads, so nothing is
    // kept under it.
    //
    // A caller that queued behind a leader first asks whether anything the
    // leader stamped moved, over the leader's own namespaces: deriving its own
    // could differ for a reason that is not a change (the leader's config read
    // was refused and it stamped the whole namespaces; the follower's was not).
    let led = last
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .get(repo)
        .filter(|entry| entry.generation > arrived)
        .cloned();
    if let Some(led) = led {
        let named: Vec<&str> = led.namespaces.iter().map(String::as_str).collect();
        if ref_cache::stamp(repo, &named).is_some_and(|stamp| stamp == led.stamp) {
            return led.value;
        }
    }
    //
    // The config is read once, to name the remotes, and handed to the lookup
    // so a repository whose config is too young to be kept does not pay for
    // the listing twice. Two stamps of the config files and HEAD alone bracket
    // that read: if either moved across it, the lookup's config is not the one
    // the stamp describes, and nothing is kept.
    let bracket = ref_cache::stamp(repo, &[]);
    let config = config_snapshot_with(repo, Reads::Cached);
    let known = config.as_ref().ok();
    let namespaces = default_base_namespaces(repo, known);
    let named: Vec<&str> = namespaces.iter().map(String::as_str).collect();
    let stamp = ref_cache::stamp(repo, &named);
    let steady = default_base_namespaces(repo, known) == namespaces
        && bracket
            .is_some_and(|before| ref_cache::stamp(repo, &[]).is_some_and(|after| after == before));
    let stamp = stamp.filter(|_| steady);
    // Stamped before the lookup: a write that races it leaves a stamp that no
    // longer matches, so a later caller does not take this answer.
    let value = default_base_cached(repo, stamp.as_ref(), config);
    if let Some(stamp) = stamp {
        let mut last = last.lock().unwrap_or_else(PoisonError::into_inner);
        if last.len() >= MAX_MEMOIZED_REPOS && !last.contains_key(repo) {
            last.clear();
        }
        last.insert(
            repo.to_path_buf(),
            SharedBase {
                generation: GENERATIONS.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1,
                stamp,
                namespaces,
                value: value.clone(),
            },
        );
    }
    value
}

/// The uncached default-base lookup behind [`default_base`]. A read that gave
/// no answer (a refused spawn, a deadline, an unreadable ref) sets
/// `incomplete`; it never reads as "no remote HEAD". Callers that guard a
/// destructive action use this directly, so a memoized answer from before the
/// read started failing cannot stand in for the state they are acting on.
///
/// Uncached all the way down: the config listing and HEAD are read from git
/// here too, not through [`ref_cache`], whose stamp cannot see an
/// `include.path` file.
pub fn compute_default_base(repo: &Path) -> DefaultBase {
    compute_default_base_with(repo, Reads::Fresh)
}

/// [`compute_default_base`] with the config and HEAD reads chosen by `reads`.
/// [`default_base`] computes with [`Reads::Cached`] because its own answer is
/// already bounded by the ref cache's stamp and TTL.
fn compute_default_base_with(repo: &Path, reads: Reads) -> DefaultBase {
    compute_default_base_from(repo, reads, config_snapshot_with(repo, reads))
}

/// [`compute_default_base_with`] over a config the caller already read. A
/// refused read arrives as its `Err`, so it still sets `incomplete`.
fn compute_default_base_from(
    repo: &Path,
    reads: Reads,
    config: Result<HashMap<String, String>, CommandError>,
) -> DefaultBase {
    let failures_before = process::process_failures();
    let (remote, mut unread) = default_remote_from(repo, reads, config);
    let head_ref = remote_head_ref(&remote);
    let remote_head = match symbolic_ref_target(repo, head_ref.as_str()) {
        Ok(target) => target,
        Err(error) => {
            unread.get_or_insert(error);
            None
        }
    };
    let base = resolve_default_base_on(repo, &remote, remote_head.as_deref());
    let incomplete =
        if process::process_failures() != failures_before {
            Some(process::last_process_failure().unwrap_or_else(|| {
                CommandError::from("a default-branch lookup produced no answer")
            }))
        } else {
            unread
        };
    DefaultBase {
        remote,
        remote_head,
        base,
        incomplete,
    }
}

/// Remote-tracking refname whose symref target marks the default branch.
pub(crate) fn remote_head_ref(remote: &str) -> String {
    format!("refs/remotes/{remote}/HEAD")
}

fn pick_default_branch(local_names: &[String], remote_head: Option<&str>, remote: &str) -> String {
    if let Some(head) = remote_head {
        let trimmed = head.trim();
        let full_prefix = format!("refs/remotes/{remote}/");
        let short = trimmed
            .strip_prefix(full_prefix.as_str())
            .or_else(|| trimmed.strip_prefix(format!("{remote}/").as_str()))
            .unwrap_or_else(|| trimmed.rsplit('/').next().unwrap_or(trimmed));
        if local_names.iter().any(|n| n == short) {
            return short.to_string();
        }
    }
    for candidate in ["main", "master", "trunk", "develop"] {
        if local_names.iter().any(|n| n == candidate) {
            return candidate.to_string();
        }
    }
    local_names
        .first()
        .cloned()
        .unwrap_or_else(|| "main".to_string())
}

/// for-each-ref format for the branch list: everything except churn. The
/// ahead-behind atom is appended dynamically only when a default base resolves.
///
/// Fields are NUL-separated (`%00` — for-each-ref only understands octal
/// escapes, unlike log's `%xNN`): author names and commit subjects may legally
/// contain any byte except NUL, so \x01 separators could be split by hostile
/// content while %00 cannot.
/// Tag listing fields. `%(*objectname)` is the commit an annotated tag peels
/// to and is empty for a lightweight tag, whose `%(objectname)` is already the
/// commit.
const TAG_LIST_FORMAT: &str =
    "%(refname:short)%00%(objectname)%00%(contents:subject)%00%(*objectname)";

/// Where the symbolic ref `refname` points, as the full ref name.
///
/// `--quiet` makes exit 1 git's answer "this is not a symbolic ref" (a
/// detached HEAD, an absent `origin/HEAD`): `Ok(None)`. Any other failure is a
/// read that did not happen (a refused spawn, a deadline, an unreadable ref
/// file) and is an `Err`, never "not set": callers that guard a destructive
/// action on the answer must not take an unreadable ref for an absent one.
pub(crate) fn symbolic_ref_target(
    repo: &Path,
    refname: &str,
) -> Result<Option<String>, CommandError> {
    if let crate::engine::gix_refs::GixRead::Ok(target) =
        crate::engine::gix_refs::symbolic_ref_target(repo, refname)?
    {
        return Ok(target);
    }
    let run = git_cli::git_captured(repo, &["symbolic-ref", "--quiet", refname])?;
    match run.status_code {
        0 => {
            let target = String::from_utf8_lossy(&run.stdout).trim().to_string();
            Ok((!target.is_empty()).then_some(target))
        }
        1 => Ok(None),
        code => Err(format!(
            "Could not read {refname} (git exited {code}): {}",
            String::from_utf8_lossy(&run.stderr).trim()
        )
        .into()),
    }
}

/// The local branch HEAD is on, as its short name; `None` when detached.
///
/// Asks for the full ref and strips `refs/heads/` itself: `--short` shortens
/// to the shortest *unambiguous* name, which is `heads/main` when a tag is
/// also called `main`. The canonical owner of the question: a failed read is
/// an `Err` (see [`symbolic_ref_target`]) and never "detached".
pub(crate) fn head_branch(repo: &Path) -> Result<Option<String>, CommandError> {
    let branch = head_branch_name(repo)?;
    if let Some(name) = &branch {
        validate_ref_name(name)?;
    }
    Ok(branch)
}

/// [`head_branch`] without the argv-safety check on the name, for readers that
/// only *show* the branch (the graph's HEAD chip, the remote lookup): a branch
/// the writers would refuse to name in a command, `fix(ui)` among them, is
/// still the one HEAD is on.
pub(crate) fn head_branch_name(repo: &Path) -> Result<Option<String>, CommandError> {
    symbolic_ref_target(repo, "HEAD")?
        .map(|target| branch_of_head_target(&target))
        .transpose()
}

/// [`head_branch_name`] answered through the ref cache, for the readers that
/// ask on every refresh. The cached read cannot tell a detached HEAD (exit 1,
/// an answer) from a refusal, so a failed cached read is asked again, uncached,
/// and that one decides.
pub(crate) fn head_branch_cached(repo: &Path) -> Result<Option<String>, CommandError> {
    if let crate::engine::gix_refs::GixRead::Ok(target) =
        crate::engine::gix_refs::symbolic_ref_target(repo, "HEAD")?
    {
        return target.map(|t| branch_of_head_target(&t)).transpose();
    }
    match ref_cache::git_text(repo, &["refs/heads"], &["symbolic-ref", "--quiet", "HEAD"]) {
        Ok(target) => branch_of_head_target(target.trim()).map(Some),
        Err(_) => head_branch_name(repo),
    }
}

fn branch_of_head_target(target: &str) -> Result<String, CommandError> {
    target
        .strip_prefix("refs/heads/")
        .map(str::to_string)
        .ok_or_else(|| format!("HEAD points at {target}, which is not a local branch").into())
}

/// What a branch listing over `refs/heads/` and `refs/remotes/` reads.
const BRANCH_NAMESPACES: &[&str] = &["refs/heads", "refs/remotes"];

const BRANCH_LIST_FORMAT: &str = "%(HEAD)%00%(refname)%00%(objectname)%00%(upstream:track)%00%(upstream:short)%00%(committerdate:unix)%00%(authorname)%00%(contents:subject)%00%(worktreepath)";

/// A ref listing that may measure every row against a base commit with
/// `%(ahead-behind:<base>)`: what to run, over which ref files it is a function
/// of, and which fields each row carries before the counts.
pub(crate) struct RefQuery<'a> {
    /// What the answer is a function of; the ref cache stamps exactly these.
    pub namespaces: &'a [&'a str],
    /// The words before the `--format` argument (`for-each-ref`, or `tag -l`).
    pub command: &'a [&'a str],
    /// The ref patterns after it; empty for a listing that names none.
    pub patterns: &'a [&'a str],
    /// `%00`-separated atoms, without the ahead-behind atom.
    pub fields: &'a str,
}

/// The branch and remote-tracking listing `list_branches` reads.
const BRANCH_QUERY: RefQuery<'static> = RefQuery {
    namespaces: BRANCH_NAMESPACES,
    command: &["for-each-ref"],
    patterns: &["refs/heads/", "refs/remotes/"],
    fields: BRANCH_LIST_FORMAT,
};

/// The same refs as [`BRANCH_QUERY`] with only the tip oid: what
/// `tip_counts_against` needs, without the upstream track, author and subject
/// that cost three times as much to produce on a cold listing.
const TIP_QUERY: RefQuery<'static> = RefQuery {
    fields: "%(objectname)",
    ..BRANCH_QUERY
};

/// Lightweight ref-only scan for [`GitReader::count_branches`]: skips commit
/// object reads, upstream tracking, author, subject, and ahead-behind atoms.
const BRANCH_COUNT_QUERY: RefQuery<'static> = RefQuery {
    fields: "%(refname)",
    ..BRANCH_QUERY
};

/// Substring or ordered subsequence match against an already-lowercased query
/// and branch name, mirroring the frontend's `matchFolded`.
fn branch_name_matches_folded(q: &str, folded_name: &str) -> bool {
    if q.is_empty() {
        return true;
    }
    if folded_name.contains(q) {
        return true;
    }
    let mut q_chars = q.chars().peekable();
    for ch in folded_name.chars() {
        if q_chars.peek() == Some(&ch) {
            q_chars.next();
            if q_chars.peek().is_none() {
                return true;
            }
        }
    }
    q_chars.peek().is_none()
}

fn parse_branch_row(
    row: &ListedRow<'_>,
    remote_names: &[String],
    default_short: Option<&String>,
) -> BranchInfo {
    let parts = &row.fields;
    let is_current = parts[0].trim() == "*";
    let refname = parts[1];
    let tip = parts[2].to_string();
    let track = parts.get(3).copied().unwrap_or("");
    let (ahead_count, behind_count) = git_cli::parse_ahead_behind(track);

    let (short, is_remote) = short_branch_name(refname);
    let (name, remote_name) = if is_remote {
        let remote =
            remotes::split_tracking_ref(remote_names, short).map(|(owner, _)| owner.to_string());
        (short.to_string(), remote)
    } else {
        (short.to_string(), None)
    };

    let upstream = parts
        .get(4)
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .map(String::from);
    let last_commit_timestamp = parts
        .get(5)
        .and_then(|s| s.trim().parse().ok())
        .unwrap_or(0);
    let last_author = parts.get(6).unwrap_or(&"").trim().to_string();
    let last_summary = parts.get(7).unwrap_or(&"").trim().to_string();
    let worktree_path = parts
        .get(8)
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .map(String::from);

    // Decided per row, like the tag listing: a field git did not fill
    // leaves this branch uncompared rather than zero-ahead. Unreachable
    // for branch refs (see `branch_refs_always_yield_two_counts`), and
    // that is exactly why it must not be the one case read as "merged".
    let measured = row.counts;
    let (commits_ahead_of_base, commits_behind_base) = measured.unwrap_or((0, 0));

    BranchInfo {
        name,
        is_current,
        is_remote,
        remote_name,
        tip_commit_id: tip,
        ahead_count,
        behind_count,
        upstream,
        is_default: false,
        is_gone: git_cli::upstream_is_gone(track),
        last_commit_timestamp,
        last_author,
        last_summary,
        commits_ahead_of_base,
        commits_behind_base,
        additions: 0,
        deletions: 0,
        files_changed: 0,
        compared_to: measured.and_then(|_| default_short.cloned()),
        worktree_path,
    }
}

const TAG_QUERY: RefQuery<'static> = RefQuery {
    namespaces: &["refs/tags"],
    command: &["tag", "-l", "--sort=-creatordate"],
    patterns: &[],
    fields: TAG_LIST_FORMAT,
};

/// The text of one [`RefQuery`], and whether git measured it against a base.
pub(crate) struct AheadBehindListing {
    text: String,
    fields: usize,
    measured: bool,
}

/// One row of an [`AheadBehindListing`].
pub(crate) struct ListedRow<'a> {
    /// The query's own fields, in order.
    pub fields: Vec<&'a str>,
    /// `Some` only when the listing was measured and git filled this row's
    /// counts with two numbers. Per row, never per listing: a row git could not
    /// compare is uncompared, not zero-ahead, and does not blind the others.
    pub counts: Option<(usize, usize)>,
}

/// Runs `query`, asking git to measure each row against `base_oid` when one is
/// given. The ref cache keeps the answer under the query's argv (the base is
/// part of it) and the stamp of its namespaces, so a moved base or a changed
/// ref is a miss.
///
/// Git older than 2.42 rejects the atom outright. With `retry`, the listing is
/// asked once more without it and every row is then uncompared; without it the
/// refusal is the error, for a caller whose only product is the counts.
pub(crate) fn list_against(
    repo: &Path,
    query: &RefQuery<'_>,
    base_oid: Option<&str>,
    retry: bool,
) -> Result<AheadBehindListing, CommandError> {
    let fields = query.fields.split("%00").count();
    let run = |format: &str, cached: bool| {
        let format_arg = format!("--format={format}");
        let mut args: Vec<&str> = query.command.to_vec();
        args.push(format_arg.as_str());
        args.extend_from_slice(query.patterns);
        if cached {
            ref_cache::git_text(repo, query.namespaces, &args)
        } else {
            git_text(repo, &args)
        }
    };
    let Some(base_oid) = base_oid else {
        let in_process = if query.command == BRANCH_QUERY.command
            && query.patterns == BRANCH_QUERY.patterns
            && query.fields == BRANCH_QUERY.fields
        {
            crate::engine::gix_refs::for_each_branch_list(repo)?
        } else if query.command == TIP_QUERY.command
            && query.patterns == TIP_QUERY.patterns
            && query.fields == TIP_QUERY.fields
        {
            crate::engine::gix_refs::for_each_tip_oids(repo, query.patterns)?
        } else if query.command == TAG_QUERY.command
            && query.patterns == TAG_QUERY.patterns
            && query.fields == TAG_QUERY.fields
        {
            crate::engine::gix_refs::for_each_tag_list(repo)?
        } else {
            crate::engine::gix_refs::GixRead::Fallback("unknown_query")
        };
        let text = match in_process {
            crate::engine::gix_refs::GixRead::Ok(text) => text,
            crate::engine::gix_refs::GixRead::Fallback(_) => run(query.fields, true)?,
        };
        return Ok(AheadBehindListing {
            text,
            fields,
            measured: false,
        });
    };
    match run(
        &format!("{}%00%(ahead-behind:{base_oid})", query.fields),
        true,
    ) {
        Ok(text) => Ok(AheadBehindListing {
            text,
            fields,
            measured: true,
        }),
        Err(err) if retry => run(query.fields, false)
            .map(|text| AheadBehindListing {
                text,
                fields,
                measured: false,
            })
            .map_err(|retry_err| {
                err.wrap(|err| {
                    format!(
                        "{err}; retry without ahead-behind also failed: {}",
                        retry_err.message()
                    )
                })
            }),
        Err(err) => Err(err),
    }
}

impl AheadBehindListing {
    /// False when no base was given or git refused the atom.
    pub(crate) fn measured(&self) -> bool {
        self.measured
    }

    /// Every row, split on NUL (refnames, subjects and author names cannot
    /// contain one). A row with any other number of fields is an error naming
    /// it: dropping it would turn a ref git did list into one that was never
    /// there.
    pub(crate) fn rows(&self) -> Result<Vec<ListedRow<'_>>, CommandError> {
        let expected = self.fields + usize::from(self.measured);
        self.text
            .lines()
            .map(|line| {
                let mut parts: Vec<&str> = line.split('\0').collect();
                if parts.len() != expected {
                    return Err(format!(
                        "ref listing row has {} fields, expected {expected}: {line:?}",
                        parts.len()
                    )
                    .into());
                }
                let counts = if self.measured {
                    parse_ahead_behind_pair(parts.pop().unwrap_or(""))
                } else {
                    None
                };
                Ok(ListedRow {
                    fields: parts,
                    counts,
                })
            })
            .collect()
    }
}

/// Resolves the default branch to (short name, commit oid) without needing
/// the local ref list, so callers can use it before listing refs.
///
/// Priority mirrors [`pick_default_branch`]: the primary remote's HEAD branch
/// first (local head preferred over the remote-tracking ref so remote-only
/// repos still resolve), then conventional main/master/trunk/develop heads.
/// None when no candidate resolves (empty or detached-only repository).
pub(crate) fn resolve_default_base_on(
    repo: &Path,
    remote: &str,
    remote_head: Option<&str>,
) -> Option<(String, String)> {
    // Ordered (short name, full ref). First hit wins; duplicates are skipped
    // so a remote HEAD that already is `main` does not probe twice.
    let mut ordered: Vec<(String, String)> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    let push = |ordered: &mut Vec<(String, String)>,
                seen: &mut HashSet<String>,
                short: &str,
                refname: String| {
        if seen.insert(refname.clone()) {
            ordered.push((short.to_string(), refname));
        }
    };

    if let Some(head) = remote_head.map(str::trim) {
        if let Some(short) = strip_remote_tracking(head, remote) {
            push(
                &mut ordered,
                &mut seen,
                short,
                format!("refs/heads/{short}"),
            );
            push(&mut ordered, &mut seen, short, head.to_string());
        }
    }
    for candidate in ["main", "master", "trunk", "develop"] {
        push(
            &mut ordered,
            &mut seen,
            candidate,
            format!("refs/heads/{candidate}"),
        );
    }
    if ordered.is_empty() {
        return None;
    }

    let refnames: Vec<&str> = ordered
        .iter()
        .map(|(_, refname)| refname.as_str())
        .collect();
    let stdout = match crate::engine::gix_refs::for_each_ref_exact_name_and_oid(repo, &refnames) {
        Ok(crate::engine::gix_refs::GixRead::Ok(text)) => text,
        Ok(crate::engine::gix_refs::GixRead::Fallback(_)) => {
            let mut arg_store = Vec::with_capacity(2 + ordered.len());
            arg_store.push("for-each-ref".to_string());
            arg_store.push("--format=%(refname)%00%(objectname)".to_string());
            arg_store.extend(ordered.iter().map(|(_, refname)| refname.clone()));
            let args: Vec<&str> = arg_store.iter().map(String::as_str).collect();
            git_text(repo, &args).ok()?
        }
        Err(_) => return None,
    };

    let mut found: HashMap<String, String> = HashMap::new();
    for line in stdout.lines() {
        let mut parts = line.split('\0');
        let Some(refname) = parts.next() else {
            continue;
        };
        let Some(oid) = parts.next().map(str::trim).filter(|s| !s.is_empty()) else {
            continue;
        };
        if validate_oid(oid).is_ok() {
            found.insert(refname.to_string(), oid.to_string());
        }
    }
    ordered
        .into_iter()
        .find_map(|(short, refname)| found.get(&refname).cloned().map(|oid| (short, oid)))
}

/// Strips `refs/remotes/{remote}/` from a remote HEAD symbolic ref.
fn strip_remote_tracking<'a>(head: &'a str, remote: &str) -> Option<&'a str> {
    let rest = head.strip_prefix("refs/remotes/")?;
    let (name, short) = rest.split_once('/')?;
    if name == remote && !short.is_empty() {
        Some(short)
    } else {
        None
    }
}

/// Branch name with the `remote/` prefix removed, without allocating a
/// `"{remote}/"` prefix string per call.
fn strip_remote_prefix<'a>(name: &'a str, remote: Option<&str>) -> &'a str {
    let Some(remote) = remote else {
        return name;
    };
    if name.len() > remote.len()
        && name.as_bytes().get(remote.len()) == Some(&b'/')
        && name.starts_with(remote)
    {
        &name[remote.len() + 1..]
    } else {
        name
    }
}

/// Parses `%(ahead-behind:<base>)` — `Some` only when the field really is
/// `<digits> <digits>`.
///
/// The single parser for this atom, strict on purpose, for both listings.
/// `git tag -l` prints an `error:` and leaves this field EMPTY for a tag that
/// does not peel to a commit (an annotated tag on a blob) — while still
/// exiting 0, so the listing succeeds. Folding that into `(0, 0)` would render
/// such a tag as "every commit is already in the base, safe to delete", which
/// is the one thing it must never say. `None` here keeps the row uncompared.
///
/// Branch refs are always commit-ish, so `list_branches` never takes that path
/// — pinned by `branch_refs_always_yield_two_counts` rather than assumed. It
/// shares this parser anyway: two spellings of one atom is how the lenient
/// side comes to mean "merged" for a branch nobody measured.
pub(crate) fn parse_ahead_behind_pair(raw: &str) -> Option<(usize, usize)> {
    let mut fields = raw.split_ascii_whitespace();
    let ahead = fields.next()?;
    let behind = fields.next()?;
    if fields.next().is_some() {
        return None;
    }
    Some((ahead.parse().ok()?, behind.parse().ok()?))
}

/// The listing name of a `for-each-ref` branch refname and whether it is a
/// remote-tracking one. The namespace is stripped exactly once: `git branch
/// refs/heads/x` creates the real ref `refs/heads/refs/heads/x`, whose name is
/// `refs/heads/x`, and a repeated strip would collapse it onto branch `x`. The
/// one owner both branch listings go through.
fn short_branch_name(refname: &str) -> (&str, bool) {
    match refname.strip_prefix("refs/remotes/") {
        Some(rest) => (rest, true),
        None => (refname.trim_prefix("refs/heads/"), false),
    }
}

/// One listed ref awaiting churn computation in [`GitReader::branch_stats`].
struct BranchStatTarget {
    name: String,
    tip_commit_id: String,
    is_remote: bool,
    remote_name: Option<String>,
}

/// Looks up the churn store in bulk, carries stored answers over a base that
/// moved when that is provable (see [`churn_store::Kept::carried`]), computes
/// the unique tips still unanswered (capped), keeps the results, and returns an
/// update per eligible branch we have a value for. The fifth tuple element
/// counts attempted walks that FAILED — branches which will be missing from
/// `updates` through error, not through capping.
#[allow(clippy::type_complexity)]
fn compute_eligible_churn(
    repo: &Path,
    base_oid: &str,
    eligible: Vec<BranchStatTarget>,
    budget: Duration,
) -> (Vec<BranchStatsUpdate>, usize, usize, bool, usize) {
    let inputs = churn_store::Inputs::read(repo, base_oid);
    let mut unique_tips: Vec<String> = Vec::new();
    let mut seen: HashSet<&str> = HashSet::new();
    for target in &eligible {
        if seen.insert(target.tip_commit_id.as_str()) {
            unique_tips.push(target.tip_commit_id.clone());
        }
    }
    let kept = churn_store::lookup(&inputs, &unique_tips);
    let mut cached_hits: HashMap<String, Churn> = kept
        .iter()
        .filter(|(_, answer)| answer.base == base_oid)
        .map(|(tip, answer)| (tip.clone(), answer.churn))
        .collect();

    // Every unanswered tip's ahead/behind in one listing, where each tip used
    // to cost its own `rev-list`; a tip the listing does not answer walks. The
    // same listing is what lets a stored answer survive a base that moved.
    let counts = if unique_tips.iter().all(|tip| cached_hits.contains_key(tip)) {
        HashMap::new()
    } else {
        tip_counts_against(repo, base_oid).unwrap_or_default()
    };
    let carried = carry_over_moved_base(repo, base_oid, &kept, &counts);
    cached_hits.extend(carried.iter().map(|(tip, churn)| (tip.clone(), *churn)));

    let mut unique_uncached: Vec<String> = unique_tips
        .into_iter()
        .filter(|tip| !cached_hits.contains_key(tip))
        .collect();

    let remaining_after = unique_uncached
        .len()
        .saturating_sub(MAX_BRANCH_STAT_TARGETS);
    let mut capped = remaining_after > 0;
    unique_uncached.truncate(MAX_BRANCH_STAT_TARGETS);

    // One tip at a time. `into_par_iter` started up to 96 tips at once, two
    // `git` processes each, and a concurrency cap of ~16 children that finish
    // in ~200 ms is still ~80 starts a second. It also ran them on rayon
    // workers, which do not inherit the caller's admission class. The gate's
    // rate cap is the backstop; this walk must not spend the burst in one tick.
    // A time budget on top of the target cap: the cap bounds how many tips a
    // call may start, not how long they take. The first tip always runs so a
    // call makes progress however small the budget; tips left unstarted are
    // not failures, they are `capped` and the next call takes them.
    let started = Instant::now();
    let mut attempted: usize = 0;
    let mut computed_map: HashMap<String, Churn> = HashMap::new();
    for tip in unique_uncached {
        if attempted > 0 && started.elapsed() >= budget {
            capped = true;
            break;
        }
        attempted += 1;
        let pin = inputs.pin(&tip);
        if let Some(churn) = compute_branch_churn(
            repo,
            base_oid,
            &tip,
            counts.get(&tip).copied(),
            pin.as_deref(),
        ) {
            computed_map.insert(tip, churn);
        }
    }
    let compute_failures = attempted.saturating_sub(computed_map.len());

    // Carried answers are kept against the new base, so the next call finds
    // them without asking again.
    let mut to_keep = carried;
    to_keep.extend(
        computed_map
            .iter()
            .map(|(tip, churn)| (tip.clone(), *churn)),
    );
    churn_store::keep(repo, &inputs, base_oid, &to_keep);

    let mut updates = Vec::with_capacity(eligible.len());
    let mut computed = 0;
    let mut cached = 0;
    for target in eligible {
        let churn = if let Some(churn) = computed_map.get(&target.tip_commit_id) {
            computed += 1;
            *churn
        } else if let Some(churn) = cached_hits.get(&target.tip_commit_id) {
            cached += 1;
            *churn
        } else {
            continue;
        };
        updates.push(BranchStatsUpdate {
            name: target.name,
            tip_commit_id: target.tip_commit_id,
            is_remote: target.is_remote,
            remote_name: target.remote_name,
            additions: churn.additions,
            deletions: churn.deletions,
            files_changed: churn.files_changed,
            commits_ahead_of_base: churn.commits_ahead,
            commits_behind_base: churn.commits_behind,
        });
    }

    (updates, computed, cached, capped, compute_failures)
}

/// The stored answers that still hold after the default branch moved from the
/// base they were measured against to `base_oid`, with their counts read fresh
/// from `counts`. An answer holds when its ahead count is unchanged (checked
/// first, as it costs nothing) and `base_oid` descends from the base it was
/// measured against: one `merge-base --is-ancestor` per distinct stored base,
/// at most [`MAX_CARRY_BASES`] of them. Whatever cannot be proved — a base
/// rewound, replaced or gone, a tip the listing did not count, a git that gave
/// no listing — is left out and is measured.
fn carry_over_moved_base(
    repo: &Path,
    base_oid: &str,
    kept: &HashMap<String, churn_store::Kept>,
    counts: &HashMap<String, (usize, usize)>,
) -> HashMap<String, Churn> {
    let mut descends: HashMap<&str, bool> = HashMap::new();
    let mut carried = HashMap::new();
    for (tip, answer) in kept.iter().filter(|(_, answer)| answer.base != base_oid) {
        let Some(churn) = counts.get(tip).and_then(|now| answer.carried(*now)) else {
            continue;
        };
        let old_base = answer.base.as_str();
        let holds = match descends.get(old_base) {
            Some(known) => *known,
            None if descends.len() >= MAX_CARRY_BASES => false,
            None => {
                let held = validate_oid(old_base).is_ok()
                    && crate::harness::review::contains(repo, base_oid, old_base).unwrap_or(false);
                descends.insert(old_base, held);
                held
            }
        };
        if holds {
            carried.insert(tip.clone(), churn);
        }
    }
    carried
}

/// Ahead/behind of every branch and remote-tracking tip against `base_oid`,
/// keyed by tip oid, from one `for-each-ref`. `None` when git cannot answer
/// (the atom needs 2.42), which leaves each tip to its own walk.
pub(crate) fn tip_counts_against(
    repo: &Path,
    base_oid: &str,
) -> Option<HashMap<String, (usize, usize)>> {
    validate_oid(base_oid).ok()?;
    // No retry: without the atom there are no counts to give.
    let listing = list_against(repo, &TIP_QUERY, Some(base_oid), false).ok()?;
    let rows = listing.rows().ok()?;
    Some(
        rows.into_iter()
            .filter_map(|row| Some((row.fields[0].to_string(), row.counts?)))
            .collect(),
    )
}

/// Computes diff churn between two validated ref names or full oids via
/// `<base>...<tip>`: one `diff --shortstat`, plus a `rev-list` for the commit
/// counts unless `counts` (ahead, behind) already carries them. `pin` is the
/// global option that reads attributes from the tip (see
/// [`churn_store`]). Returns None when either side fails validation or git
/// rejects the walk. Identical oids are mathematically zero — no subprocess is
/// spawned.
fn compute_branch_churn(
    repo: &Path,
    base: &str,
    branch: &str,
    counts: Option<(usize, usize)>,
    pin: Option<&str>,
) -> Option<Churn> {
    if validate_ref_name(base).is_err() || validate_ref_name(branch).is_err() {
        return None;
    }
    if base == branch {
        return Some(ZERO_CHURN);
    }
    let spec = format!("{}...{}", base, branch);
    let mut args: Vec<&str> = pin.into_iter().collect();
    args.extend(["diff", "--shortstat", spec.as_str()]);
    let shortstat = git_text(repo, &args).ok()?;
    let churn = DiffChurn::parse_shortstat(&shortstat);
    let (ahead, behind) = match counts {
        Some(known) => known,
        None => {
            let walked = git_text(repo, &["rev-list", "--left-right", "--count", &spec]).ok()?;
            let (behind, ahead) = git_cli::parse_left_right_count(&walked);
            (ahead, behind)
        }
    };
    Some(Churn {
        additions: churn.additions,
        deletions: churn.deletions,
        files_changed: churn.files_changed,
        commits_ahead: ahead,
        commits_behind: behind,
    })
}

/// Wraps a user-supplied path in `:(literal)` pathspec magic so glob
/// metacharacters in filenames (`*?[`) cannot widen the query beyond the
/// intended file. Applies to every path: a leading `:` would otherwise be
/// read as magic-pathspec syntax too.
fn literal_pathspec(path: &str) -> String {
    format!(":(literal){path}")
}

/// Git for Windows still treats `X:rest` as a drive-relative path after
/// `:(literal)` magic, so `ls-files` / `ls-tree` fail with this fatal instead
/// of returning an empty listing. The path already passed [`sandbox_join`].
fn git_pathspec_rejected_as_outside_repo(err: &str) -> bool {
    err.to_ascii_lowercase().contains("is outside repository")
}

/// Git for Windows still glob-expands `*?[` after `:(literal)`, and treats
/// `X:rest` as a drive. Those names must be matched in-process against the
/// listing rather than trusted to pathspec.
fn listing_must_match_path_exactly(path: &str) -> bool {
    path.bytes().any(|b| matches!(b, b':' | b'*' | b'?' | b'['))
}

fn file_not_found(path: &str) -> String {
    format!("File not found: {path}")
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct IndexStageEntry {
    mode: String,
    oid: String,
    stage: u8,
    path: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct TreeEntry {
    mode: String,
    kind: String,
    oid: String,
    path: String,
}

const MALFORMED_INDEX_RECORD: &str = "Malformed ls-files --stage record";
const MALFORMED_TREE_RECORD: &str = "Malformed ls-tree record";

/// Parses `git ls-files -z --stage` records: `<mode> SP <oid> SP <stage> TAB <path> NUL`.
fn parse_ls_files_stage_z(raw: &[u8]) -> Result<Vec<IndexStageEntry>, CommandError> {
    let mut entries = Vec::new();
    for record in raw.split(|&b| b == 0) {
        if record.is_empty() {
            continue;
        }
        let tab = record
            .iter()
            .position(|&b| b == b'\t')
            .ok_or(MALFORMED_INDEX_RECORD)?;
        let meta = std::str::from_utf8(&record[..tab]).map_err(|_| MALFORMED_INDEX_RECORD)?;
        let path = std::str::from_utf8(&record[tab + 1..]).map_err(|_| MALFORMED_INDEX_RECORD)?;
        if path.is_empty() {
            return Err(MALFORMED_INDEX_RECORD.into());
        }
        let mut parts = meta.split_whitespace();
        let mode = parts.next().ok_or(MALFORMED_INDEX_RECORD)?;
        let oid = parts.next().ok_or(MALFORMED_INDEX_RECORD)?;
        let stage_s = parts.next().ok_or(MALFORMED_INDEX_RECORD)?;
        if parts.next().is_some() {
            return Err(MALFORMED_INDEX_RECORD.into());
        }
        if mode.is_empty() || !mode.bytes().all(|b| b.is_ascii_digit()) {
            return Err(MALFORMED_INDEX_RECORD.into());
        }
        validate_oid(oid).map_err(|_| MALFORMED_INDEX_RECORD)?;
        let stage: u8 = stage_s.parse().map_err(|_| MALFORMED_INDEX_RECORD)?;
        if stage > 3 {
            return Err(MALFORMED_INDEX_RECORD.into());
        }
        entries.push(IndexStageEntry {
            mode: mode.to_string(),
            oid: oid.to_string(),
            stage,
            path: path.to_string(),
        });
    }
    Ok(entries)
}

/// Parses `git ls-tree -z --full-name` records: `<mode> SP <type> SP <oid> TAB <path> NUL`.
fn parse_ls_tree_z(raw: &[u8]) -> Result<Vec<TreeEntry>, CommandError> {
    let mut entries = Vec::new();
    for record in raw.split(|&b| b == 0) {
        if record.is_empty() {
            continue;
        }
        let tab = record
            .iter()
            .position(|&b| b == b'\t')
            .ok_or(MALFORMED_TREE_RECORD)?;
        let meta = std::str::from_utf8(&record[..tab]).map_err(|_| MALFORMED_TREE_RECORD)?;
        let path = std::str::from_utf8(&record[tab + 1..]).map_err(|_| MALFORMED_TREE_RECORD)?;
        if path.is_empty() {
            return Err(MALFORMED_TREE_RECORD.into());
        }
        let mut parts = meta.split_whitespace();
        let mode = parts.next().ok_or(MALFORMED_TREE_RECORD)?;
        let kind = parts.next().ok_or(MALFORMED_TREE_RECORD)?;
        let oid = parts.next().ok_or(MALFORMED_TREE_RECORD)?;
        if parts.next().is_some() {
            return Err(MALFORMED_TREE_RECORD.into());
        }
        if mode.is_empty() || !mode.bytes().all(|b| b.is_ascii_digit()) {
            return Err(MALFORMED_TREE_RECORD.into());
        }
        if kind.is_empty() || !kind.bytes().all(|b| b.is_ascii_lowercase()) {
            return Err(MALFORMED_TREE_RECORD.into());
        }
        validate_oid(oid).map_err(|_| MALFORMED_TREE_RECORD)?;
        entries.push(TreeEntry {
            mode: mode.to_string(),
            kind: kind.to_string(),
            oid: oid.to_string(),
            path: path.to_string(),
        });
    }
    Ok(entries)
}

fn reject_non_file_git_mode(mode: &str, path: &str) -> Result<(), CommandError> {
    if mode == "160000" {
        return Err(format!("Cannot display gitlink: {path}").into());
    }
    if mode == "040000" {
        return Err(file_not_found(path).into());
    }
    Ok(())
}

fn stage0_blob<'a>(
    entries: &'a [IndexStageEntry],
    file_path: &str,
) -> Result<&'a IndexStageEntry, CommandError> {
    if entries.iter().any(|entry| entry.path != file_path) {
        return Err("ls-files returned a path other than the requested file".into());
    }
    let stage0: Vec<_> = entries.iter().filter(|entry| entry.stage == 0).collect();
    if stage0.is_empty() {
        return Err(file_not_found(file_path).into());
    }
    if stage0.len() != 1 {
        return Err(format!("Ambiguous index entry for '{file_path}'").into());
    }
    let entry = stage0[0];
    reject_non_file_git_mode(&entry.mode, file_path)?;
    Ok(entry)
}

fn tree_file_blob<'a>(
    entries: &'a [TreeEntry],
    file_path: &str,
) -> Result<&'a TreeEntry, CommandError> {
    if entries.iter().any(|entry| entry.path != file_path) {
        return Err("ls-tree returned a path other than the requested file".into());
    }
    if entries.is_empty() {
        return Err(file_not_found(file_path).into());
    }
    if entries.len() != 1 {
        return Err(format!("Ambiguous tree entry for '{file_path}'").into());
    }
    let entry = &entries[0];
    reject_non_file_git_mode(&entry.mode, file_path)?;
    if entry.kind == "commit" {
        return Err(format!("Cannot display gitlink: {file_path}").into());
    }
    if entry.kind != "blob" {
        return Err(file_not_found(file_path).into());
    }
    Ok(entry)
}

/// Lists one index path. `:(literal)` is the common path; Git for Windows
/// still rejects `X:rest` as drive-relative, so that fatal retries against
/// the whole `ls-files --stage` listing and keeps only the requested path.
fn index_entries_named(raw: &[u8], file_path: &str) -> Result<Vec<IndexStageEntry>, CommandError> {
    Ok(parse_ls_files_stage_z(raw)?
        .into_iter()
        .filter(|entry| entry.path == file_path)
        .collect())
}

fn tree_entries_named(raw: &[u8], file_path: &str) -> Result<Vec<TreeEntry>, CommandError> {
    Ok(parse_ls_tree_z(raw)?
        .into_iter()
        .filter(|entry| entry.path == file_path)
        .collect())
}

fn ls_files_stage_records(
    repo: &Path,
    file_path: &str,
) -> Result<Vec<IndexStageEntry>, CommandError> {
    if listing_must_match_path_exactly(file_path) {
        let raw = git(repo, &["ls-files", "-z", "--stage"])?;
        return index_entries_named(&raw, file_path);
    }
    let spec = literal_pathspec(file_path);
    match git(repo, &["ls-files", "-z", "--stage", "--", spec.as_str()]) {
        Ok(raw) => parse_ls_files_stage_z(&raw),
        Err(err) if git_pathspec_rejected_as_outside_repo(err.message()) => {
            let raw = git(repo, &["ls-files", "-z", "--stage"])?;
            index_entries_named(&raw, file_path)
        }
        Err(err) => Err(err),
    }
}

/// Peels `rev` to a tree object so `ls-tree` never sees a symbolic name that
/// could collide with a blob named `HEAD` / `@`.
fn peel_revision_to_tree(repo: &Path, rev: &str) -> Result<String, CommandError> {
    let spec = format!("{rev}^{{tree}}");
    let oid = git_text(repo, &["rev-parse", "--verify", spec.as_str()])?;
    let oid = oid.trim();
    validate_oid(oid).map_err(|_| format!("Invalid tree for revision '{rev}'"))?;
    Ok(oid.to_string())
}

/// Full recursive listing. `--full-tree` is required: without it Git for
/// Windows treats `0:foo.py` as a drive-relative path and omits it from a
/// cwd-scoped listing even when the tree object contains that name.
fn ls_tree_full_z(repo: &Path, tree: &str) -> Result<Vec<u8>, CommandError> {
    git(
        repo,
        &["ls-tree", "-z", "--full-tree", "--full-name", "-r", tree],
    )
}

fn ls_tree_records(
    repo: &Path,
    rev: &str,
    file_path: &str,
) -> Result<Vec<TreeEntry>, CommandError> {
    let tree = peel_revision_to_tree(repo, rev)?;
    if listing_must_match_path_exactly(file_path) {
        return tree_entries_named(&ls_tree_full_z(repo, &tree)?, file_path);
    }
    let spec = literal_pathspec(file_path);
    match git(
        repo,
        &[
            "ls-tree",
            "-z",
            "--full-tree",
            "--full-name",
            tree.as_str(),
            "--",
            spec.as_str(),
        ],
    ) {
        Ok(raw) => parse_ls_tree_z(&raw),
        Err(err) if git_pathspec_rejected_as_outside_repo(err.message()) => {
            tree_entries_named(&ls_tree_full_z(repo, &tree)?, file_path)
        }
        Err(err) => Err(err),
    }
}

/// Index blob for a missing working-tree path. Never concatenates the path
/// into a `git show` object name (`:path` / `:0:path`): those DWIM globs and
/// revisions, and a missing glob exits 0 with empty stdout.
fn read_index_blob(repo: &Path, file_path: &str) -> Result<Vec<u8>, CommandError> {
    let entries = ls_files_stage_records(repo, file_path)?;
    let entry = stage0_blob(&entries, file_path)?;
    read_sized_blob(repo, &entry.oid)
}

/// Commit blob for `file_path` at `rev`. Uses `ls-tree` + `cat-file` rather
/// than `git show {rev}:{path}`, which treats `*?[` in the path as globs.
fn read_commit_blob(repo: &Path, rev: &str, file_path: &str) -> Result<Vec<u8>, CommandError> {
    let entries = ls_tree_records(repo, rev, file_path)?;
    let entry = tree_file_blob(&entries, file_path)?;
    read_sized_blob(repo, &entry.oid)
}

fn read_sized_blob(repo: &Path, oid: &str) -> Result<Vec<u8>, CommandError> {
    validate_oid(oid)?;
    let size: u64 = git_text(repo, &["cat-file", "-s", oid])?
        .trim()
        .parse()
        .map_err(|_| "Invalid Git object size".to_string())?;
    if size > MAX_WORKING_TREE_BYTES {
        return Err(format!(
            "file exceeds the {} MB working-tree size limit",
            MAX_WORKING_TREE_BYTES / (1024 * 1024)
        )
        .into());
    }
    let bytes = git(repo, &["cat-file", "blob", oid])?;
    if bytes.len() as u64 != size {
        return Err("Git object size did not match cat-file".into());
    }
    Ok(bytes)
}

/// What one [`GitReader::first_parent_pass`] saw: every commit it emitted and
/// that commit's first parent.
#[derive(Debug, Default)]
pub struct FirstParentPass {
    /// Emitted commit -> its first parent (`None` for a root commit).
    parents: HashMap<String, Option<String>>,
    /// The pass stopped at its commit cap, so a commit missing from
    /// `parents` may still exist below the cut.
    truncated: bool,
}

/// How one tip's first-parent chain ended inside a [`FirstParentPass`].
#[derive(Debug, PartialEq, Eq)]
pub enum FirstParentChain {
    /// Oldest-first ids from the first stop id met up to the tip, so
    /// consecutive pairs are first-parent edges.
    Reached(Vec<String>),
    /// The chain ended at a root commit without meeting a stop id: a settled
    /// "no discoverable base", never a fabricated root.
    Rooted,
    /// The pass ended (commit cap) before this chain did: unknown, not rooted.
    Unfinished,
}

impl FirstParentPass {
    /// True when the pass was cut by its commit cap.
    pub fn truncated(&self) -> bool {
        self.truncated
    }

    /// Follows `tip` down its first-parent chain, stopping at (and including)
    /// the first commit whose id is in `stop_at`.
    pub fn chain(&self, tip: &str, stop_at: &HashSet<String>) -> FirstParentChain {
        if stop_at.contains(tip) {
            // The tip itself is another branch's tip; there is nothing to walk.
            return FirstParentChain::Reached(vec![tip.to_string()]);
        }
        let mut walked = vec![tip.to_string()];
        let mut at = tip;
        // A chain cannot be longer than the commits the pass emitted.
        while walked.len() <= self.parents.len() {
            match self.parents.get(at) {
                None => return FirstParentChain::Unfinished,
                Some(None) => return FirstParentChain::Rooted,
                Some(Some(parent)) => {
                    walked.push(parent.clone());
                    if stop_at.contains(parent) {
                        walked.reverse();
                        return FirstParentChain::Reached(walked);
                    }
                    at = parent;
                }
            }
        }
        FirstParentChain::Unfinished
    }
}

/// What the chunks of one history window share while it is read.
struct ChunkRun<'a> {
    /// The ref stamp read once before the window's first walk.
    stamp: Option<&'a ref_cache::Stamp>,
    /// Chunks a single walk already produced for the ones after it, by start.
    stash: &'a std::cell::RefCell<HashMap<usize, String>>,
    chunk: usize,
    /// Start of the window's last chunk. A chunk at this start has nothing
    /// after it to read ahead for.
    last_start: usize,
    /// A read-ahead walk has been run for this window. Only one is: when it
    /// ended early (the output cap or the deadline) a later chunk reads its
    /// own rows, because a second walk to the same last chunk would be cut the
    /// same way and cost the same deadline again for every chunk after it.
    ahead_tried: std::cell::Cell<bool>,
}

/// The refs a history walk starts from, as a ref listing is stamped: a named
/// revision or `--all` may start anywhere in the ref store, every worktree's
/// HEAD included.
fn history_namespaces(revision: Option<&str>, scope: RefScope) -> &'static [&'static str] {
    if revision.is_some() || scope == RefScope::All {
        &[ref_cache::ALL_REFS]
    } else {
        &crate::graph::ref_scope::NAMED_REF_PATTERNS
    }
}

/// The `git log` argv for `count` rows after `skip`.
fn history_log_args(
    skip: usize,
    count: usize,
    revision: Option<&str>,
    spec: Option<&str>,
    filter: Option<&HistoryFilterSpec>,
    scope: RefScope,
) -> Result<Vec<String>, CommandError> {
    let mut args: Vec<String> = Vec::new();
    if spec.is_some() {
        // Path bytes reach us raw rather than octal-escaped, matching the
        // pathspec we hand back to git.
        args.extend(["-c", "core.quotepath=off"].map(String::from));
    }
    args.extend([
        "log".to_string(),
        format!("-n{count}"),
        format!("--skip={skip}"),
        "--topo-order".to_string(),
    ]);
    let has_predicates =
        spec.is_some() || filter.is_some_and(HistoryFilterSpec::has_git_predicates);
    if has_predicates {
        // Parent rewriting only. `--parents` prepends parent oids to the
        // DEFAULT log line; with a custom `--format` it adds no fields, so
        // the record layout below is untouched.
        args.push("--parents".to_string());
    }
    if let Some(f) = filter {
        if let Some(ref since) = f.since {
            if since.contains('\0') || since.trim_start().starts_with('-') {
                return Err(format!("invalid since filter value: '{since}'").into());
            }
            // `--since-as-filter`, not plain `--since`: plain `--since` ends
            // the walk at the first commit with an old committer date, so a
            // rebased or imported commit would hide every older in-window
            // one. The caller checks the git version first.
            args.push(format!("--since-as-filter={since}"));
        }
        if let Some(ref until) = f.until {
            if until.contains('\0') || until.trim_start().starts_with('-') {
                return Err(format!("invalid until filter value: '{until}'").into());
            }
            args.push(format!("--until={until}"));
        }
        if f.first_parent {
            args.push("--first-parent".to_string());
        }
        match f.merges {
            Some(MergeFilter::Only) => args.push("--merges".to_string()),
            Some(MergeFilter::No) => args.push("--no-merges".to_string()),
            None => {}
        }
        let has_pattern_flag = f.author.is_some() || !f.grep.is_empty();
        let has_any_text_matcher =
            has_pattern_flag || f.pickaxe.is_some() || f.diff_regex.is_some();
        if has_pattern_flag {
            args.push(if f.regex {
                "--extended-regexp".to_string()
            } else {
                "--fixed-strings".to_string()
            });
        }
        if has_any_text_matcher && !f.case_sensitive {
            args.push("--regexp-ignore-case".to_string());
        }
        if let Some(ref author) = f.author {
            if author.contains('\0') {
                return Err("invalid author filter: NUL byte is not allowed".into());
            }
            args.push(format!("--author={author}"));
        }
        if f.grep.len() > 1 {
            args.push("--all-match".to_string());
        }
        for pattern in &f.grep {
            if pattern.contains('\0') {
                return Err("invalid grep filter: NUL byte is not allowed".into());
            }
            args.push(format!("--grep={pattern}"));
        }
        if let Some(ref pickaxe) = f.pickaxe {
            if pickaxe.contains('\0') {
                return Err("invalid pickaxe filter: NUL byte is not allowed".into());
            }
            if f.regex {
                args.push("--pickaxe-regex".to_string());
            }
            args.push(format!("-S{pickaxe}"));
        }
        if let Some(ref diff_regex) = f.diff_regex {
            if diff_regex.contains('\0') {
                return Err("invalid diff-regex filter: NUL byte is not allowed".into());
            }
            args.push(format!("-G{diff_regex}"));
        }
    }
    // Subjects may legally contain any byte except NUL, so the RECORD
    // terminator is %x00 — a hostile subject can no longer split the
    // stream into bogus records. Fields use %x01, which a subject,
    // author name or email may legally contain too: the risky
    // variable-length fields therefore sit at the END of the record
    // and parsing works from the RIGHT (see [`parse_history_record`]),
    // so such a byte can only truncate the one field it landed in —
    // never shift id, parents or timestamp.
    args.push("--format=format:%H%x01%P%x01%ct%x01%s%x01%an%x01%ae%x00".to_string());
    if let Some(rev) = revision {
        validate_ref_name(rev)?;
        args.push(rev.to_string());
    } else {
        // NOT `--all`. `--all` walks every namespace under `refs/` —
        // including agent turn checkpoints, prefetch mirrors and CI pull
        // refs — while only heads/remotes/tags are ever labelled, so
        // those namespaces opened lanes nothing could name. One owner
        // decides the set for both sides; see crate::graph::ref_scope.
        args.extend(
            crate::graph::history_rev_args(scope)
                .iter()
                .map(|arg| (*arg).to_string()),
        );
    }
    if let Some(spec) = spec {
        args.push("--".to_string());
        args.push(spec.to_string());
    }
    Ok(args)
}

/// Cuts the stdout of one `git log --skip=from` walk into the stdout that a
/// walk of each aligned chunk alone would have printed: for the chunk starting
/// at `from + j * chunk`, its `wire` records beginning at record `j * chunk`.
/// Chunks run from `from` to `last_start`. Records end in NUL.
///
/// `complete` says the walk ran to its end. A cut walk only yields the chunks
/// it covers whole, so a chunk is never short because the output was.
fn slice_history_walk(
    text: &str,
    from: usize,
    chunk: usize,
    wire: usize,
    last_start: usize,
    complete: bool,
) -> Vec<(usize, String)> {
    let ends: Vec<usize> = text.match_indices('\0').map(|(at, _)| at + 1).collect();
    let records = ends.len();
    let mut pieces = Vec::new();
    let mut start = from;
    while start <= last_start {
        let first = start - from;
        let after = first.saturating_add(wire);
        if !complete && records < after {
            break;
        }
        if first >= records && !pieces.is_empty() {
            // History ended: the loop that reads the chunks stops before it.
            break;
        }
        let piece = if first >= records {
            ""
        } else {
            let begin = if first == 0 { 0 } else { ends[first - 1] };
            text[begin..ends[after.min(records) - 1]].trim_start_matches('\n')
        };
        pieces.push((start, piece.to_string()));
        start += chunk;
    }
    pieces
}

/// Commits per kept history chunk. See [`GitReader::read_commit_history_paged`].
const HISTORY_CHUNK: usize = 5_000;

#[cfg(not(test))]
fn history_chunk_size() -> usize {
    HISTORY_CHUNK
}

#[cfg(test)]
thread_local! {
    static CHUNK_OVERRIDE: std::cell::Cell<Option<usize>> = const { std::cell::Cell::new(None) };
}

#[cfg(test)]
fn history_chunk_size() -> usize {
    CHUNK_OVERRIDE
        .with(|cell| cell.get())
        .unwrap_or(HISTORY_CHUNK)
}

/// Runs `body` with a small history chunk, so a test can cross chunk
/// boundaries without a 5,000-commit fixture.
#[cfg(test)]
pub(crate) fn with_history_chunk<T>(size: usize, body: impl FnOnce() -> T) -> T {
    let _restore = std::mem::DropGuard::new(
        CHUNK_OVERRIDE.with(|cell| cell.replace(Some(size))),
        |prev| {
            CHUNK_OVERRIDE.with(|cell| cell.set(prev));
        },
    );
    body()
}

/// Output bytes one read-ahead walk of a history window may print before it is
/// cut: the engine's own backstop.
#[cfg(not(test))]
fn history_walk_cap() -> usize {
    process::MAX_OUTPUT_BYTES
}

#[cfg(test)]
thread_local! {
    static WALK_CAP_OVERRIDE: std::cell::Cell<Option<usize>> = const { std::cell::Cell::new(None) };
}

#[cfg(test)]
fn history_walk_cap() -> usize {
    WALK_CAP_OVERRIDE
        .with(|cell| cell.get())
        .unwrap_or(process::MAX_OUTPUT_BYTES)
}

/// Runs `body` with a small read-ahead cap, so a test can cut a window's walk
/// without printing 64 MiB.
#[cfg(test)]
fn with_history_walk_cap<T>(bytes: usize, body: impl FnOnce() -> T) -> T {
    let _restore = std::mem::DropGuard::new(
        WALK_CAP_OVERRIDE.with(|cell| cell.replace(Some(bytes))),
        |prev| {
            WALK_CAP_OVERRIDE.with(|cell| cell.set(prev));
        },
    );
    body()
}

/// The warning a status row carries when its path cannot be trusted to name
/// the file on disk. Git paths are bytes; the IPC carries UTF-8, so a Linux
/// path that is not valid UTF-8 arrives with U+FFFD in place of each bad byte
/// and any action sent back for it would name a file that does not exist. The
/// row says so instead of looking like any other file.
pub(crate) fn undecodable_path_warning(path: &str) -> Option<String> {
    path.contains('\u{FFFD}').then(|| {
        "This path is not valid UTF-8, so it is shown with replacement characters and \
         actions sent for it will not find the file. Use git on the command line for it."
            .to_string()
    })
}

/// Commits whose parents exist in the real history but not in this clone, from
/// the `shallow` file in the common git directory. Git prints no parents for
/// them (`%P` is empty), which the lane solver reads as a root; a root is a
/// commit that has no parents, not one whose parents were cut off.
///
/// `Ok(empty)` only when there is no such file. A file that exists and cannot
/// be read fails the page: its commits would be drawn as roots.
fn shallow_commits(repo: &Path) -> Result<HashSet<String>, CommandError> {
    let (_private, common) = crate::repository_trust::git_directories(repo)?;
    match std::fs::read_to_string(common.join("shallow")) {
        Ok(text) => Ok(text
            .lines()
            .map(str::trim)
            .filter(|line| !line.is_empty())
            .map(str::to_string)
            .collect()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(HashSet::new()),
        Err(error) => Err(format!("Could not read the shallow boundary: {error}").into()),
    }
}

/// Gives each shallow-boundary commit the unknown parent it is missing, so it
/// is drawn as a stub rather than as the root of the history.
fn mark_shallow_boundary(repo: &Path, commits: &mut [RawCommitNode]) -> Result<(), CommandError> {
    if !commits.iter().any(|commit| commit.parent_ids.is_empty()) {
        return Ok(());
    }
    let shallow = shallow_commits(repo)?;
    for commit in commits.iter_mut() {
        if commit.parent_ids.is_empty() && shallow.contains(&commit.id) {
            commit
                .parent_ids
                .push(crate::graph::UNKNOWN_PARENT.to_string());
        }
    }
    Ok(())
}

/// Decodes one `\x01`-separated history record laid out by
/// [`GitReader::read_commit_history_paged`] (`id, parents, timestamp,
/// subject, author name, author email`) into a commit node.
///
/// Parsing works from BOTH ends inward: `splitn(3)` pins the structurally
/// rigid prefix (hex id, whitespace parents, integer timestamp) and
/// `rsplitn(3)` peels the trailing author email and name, because \x01 is a
/// legal byte inside every variable-length field. Positional left-to-right
/// splitting let such a byte shift every later field — an email becoming a
/// fragment of a name, a timestamp collapsing to zero. Here a stray \x01 can
/// only degrade the field it landed in: one inside the subject rides in the
/// summary verbatim, and one inside the author name garbles at most that
/// name plus the summary text — never id, parents, timestamp or email.
///
/// Records whose id field is missing or blank are skipped (None) rather than
/// fabricated: an unidentifiable row would render as an unclickable ghost.
fn parse_history_record(record: &str) -> Option<RawCommitNode> {
    let mut head = record.splitn(3, '\x01');
    let id = head.next().map(str::trim).filter(|s| !s.is_empty())?;
    let parent_str = head.next().unwrap_or("");
    let parent_ids = if parent_str.is_empty() {
        Vec::new()
    } else {
        parent_str.split_whitespace().map(String::from).collect()
    };
    let core = head.next().unwrap_or("");
    // core = timestamp, then the subject, then author name, then email.
    let mut tail = core.rsplitn(3, '\x01');
    let author_email = tail.next().unwrap_or("").to_string();
    let author_name = tail.next().unwrap_or("").to_string();
    let mut stamp_and_summary = tail.next().unwrap_or("").splitn(2, '\x01');
    let timestamp = stamp_and_summary
        .next()
        .and_then(|s| s.parse().ok())
        .unwrap_or(0);
    let summary = stamp_and_summary.next().unwrap_or("").to_string();
    Some(RawCommitNode {
        id: id.to_string(),
        parent_ids,
        timestamp,
        author_name,
        author_email,
        summary,
    })
}

/// Returns a synthesized git-shaped new-file diff when `file_path` is
/// untracked (`??` in porcelain status), or `None` when git should answer via
/// its own machinery.
///
/// `git diff -- :(literal)<path>` outputs NOTHING for untracked paths, so
/// clicking a brand-new file used to render a blank pane. The worktree bytes
/// go through the same capped, sandbox-validated read as every other entry
/// point (`sandbox_join_canonical` + [`check_working_tree_size`] at
/// [`MAX_WORKING_TREE_BYTES`]), and text content is rendered exactly like
/// `git diff` would: header lines, `@@ -0,0 +1,N @@`, one `+{line}` per line,
/// and `\ No newline at end of file` when the last byte is not a newline.
fn untracked_new_file_diff(repo: &Path, file_path: &str) -> Result<Option<String>, CommandError> {
    let spec = literal_pathspec(file_path);
    let stdout = git_text(
        repo,
        &[
            "-c",
            "core.quotepath=off",
            "status",
            "--porcelain=v1",
            "-z",
            "--",
            spec.as_str(),
        ],
    )?;
    let untracked = parse_status_records(stdout.as_bytes())
        .iter()
        .any(|record| {
            record.index_status == '?' && record.work_status == '?' && record.path == file_path
        });
    if !untracked {
        return Ok(None);
    }

    let entry = sandbox_join_entry(repo, file_path)?;
    let meta =
        std::fs::symlink_metadata(&entry).map_err(|e| format!("Cannot inspect file entry: {e}"))?;
    let is_symlink = meta.file_type().is_symlink();
    let bytes = if is_symlink {
        let target = std::fs::read_link(&entry).map_err(|e| format!("Cannot read symlink: {e}"))?;
        target.as_os_str().as_encoded_bytes().to_vec()
    } else {
        let dest = sandbox_join_canonical(repo, file_path)?;
        read_working_tree_file(&dest, MAX_WORKING_TREE_BYTES)?
    };
    if !LanguageDetector::looks_binary(&bytes) && std::str::from_utf8(&bytes).is_err() {
        return Err("Cannot render a lossless text diff: file content is not valid UTF-8".into());
    }
    Ok(Some(if is_symlink {
        render_new_file_diff_mode(file_path, &bytes, "120000")
    } else {
        render_new_file_diff(file_path, &bytes)
    }))
}

/// Renders an untracked file as a unified new-file diff in git's output shape.
///
/// Binary payloads reuse the repository-wide heuristic
/// ([`LanguageDetector::looks_binary`]) and collapse to git's single-line
/// binary notice. An empty file keeps a zero-count hunk header and no body.
fn render_new_file_diff(path: &str, bytes: &[u8]) -> String {
    render_new_file_diff_mode(path, bytes, "100644")
}

fn render_new_file_diff_mode(path: &str, bytes: &[u8], mode: &str) -> String {
    let old_path = quote_diff_path(&format!("a/{path}"));
    let new_path = quote_diff_path(&format!("b/{path}"));
    let mut out = format!("diff --git {old_path} {new_path}\nnew file mode {mode}\n");
    if LanguageDetector::looks_binary(bytes) {
        out.push_str(&format!("Binary files /dev/null and {new_path} differ\n"));
        return out;
    }
    out.push_str("--- /dev/null\n");
    out.push_str(&format!("+++ {new_path}\n"));
    if bytes.is_empty() {
        out.push_str("@@ -0,0 +0,0 @@\n");
        return out;
    }
    // Split on '\n': a trailing terminator yields a final empty chunk that is
    // NOT a line; absence of a trailing terminator means the last chunk IS a
    // line but needs git's no-newline marker.
    let mut body = Vec::new();
    let mut chunks = bytes.split(|&b| b == b'\n').peekable();
    while let Some(chunk) = chunks.next() {
        if chunks.peek().is_none() && chunk.is_empty() {
            break;
        }
        body.push(format!("+{}", String::from_utf8_lossy(chunk)));
    }
    out.push_str(&format!("@@ -0,0 +1,{} @@\n", body.len()));
    for line in &body {
        out.push_str(line);
        out.push('\n');
    }
    if !bytes.ends_with(b"\n") {
        out.push_str("\\ No newline at end of file\n");
    }
    out
}

/// Git's C-quoted header paths. Raw UTF-8 follows core.quotepath=off;
/// structural bytes must be escaped or a filename can become patch syntax.
fn quote_diff_path(path: &str) -> String {
    if !path
        .bytes()
        .any(|b| b < 32 || b == 127 || b == b'"' || b == b'\\')
    {
        return path.to_owned();
    }
    let mut quoted = String::from("\"");
    for ch in path.chars() {
        match ch {
            '"' => quoted.push_str("\\\""),
            '\\' => quoted.push_str("\\\\"),
            '\n' => quoted.push_str("\\n"),
            '\r' => quoted.push_str("\\r"),
            '\t' => quoted.push_str("\\t"),
            ch if (ch as u32) < 32 || ch == '\u{7f}' => {
                quoted.push_str(&format!("\\{:03o}", ch as u32));
            }
            ch => quoted.push(ch),
        }
    }
    quoted.push('"');
    quoted
}

fn validate_oid(oid: &str) -> Result<(), CommandError> {
    if oid.is_empty() || oid.len() > 64 || !oid.chars().all(|c| c.is_ascii_hexdigit()) {
        return Err("Invalid commit id".into());
    }
    Ok(())
}

/// Validates a comparison endpoint: accepts either a commit OID or a branch/tag ref name.
fn validate_compare_ref(rev: &str) -> Result<(), CommandError> {
    if validate_oid(rev).is_ok() {
        return Ok(());
    }
    validate_ref_name(rev)
}

/// What one status refresh may spend counting the lines of untracked files.
///
/// `-u` lists every untracked file, so an unignored `out/` of 30k files would
/// otherwise be streamed whole on every watcher event. A row past either
/// limit is reported as not counted instead.
#[derive(Clone, Copy, Debug)]
struct UntrackedBudget {
    /// Files opened for reading.
    files: usize,
    /// Bytes read, summed over those files.
    bytes: u64,
}

impl UntrackedBudget {
    const SHIPPED: Self = Self {
        files: 2_000,
        bytes: 128 * 1024 * 1024,
    };
}

/// The largest single untracked file whose lines are counted.
const UNTRACKED_FILE_MAX_BYTES: u64 = 64 * 1024 * 1024;

/// Why an untracked row's line count is absent. Each is a `FileStatus`
/// warning, so the row's zero is not read as "no lines".
const UNTRACKED_BUDGET_SPENT: &str =
    "untracked file not line-counted: this refresh's scan budget was spent";
const UNTRACKED_TOO_LARGE: &str =
    "untracked file not line-counted: larger than the 64 MiB scan limit";
const UNTRACKED_UNREADABLE: &str = "untracked file not line-counted: it could not be read";
const UNTRACKED_SYMLINK: &str = "untracked file not line-counted: symbolic link";
#[cfg(unix)]
const UNTRACKED_FIFO: &str = "untracked file not line-counted: FIFO / named pipe";
#[cfg(unix)]
const UNTRACKED_SOCKET: &str = "untracked file not line-counted: socket";
#[cfg(unix)]
const UNTRACKED_DEVICE: &str = "untracked file not line-counted: device node";
const UNTRACKED_DIRECTORY: &str = "untracked file not line-counted: directory";
const UNTRACKED_NOT_REGULAR: &str = "untracked file not line-counted: not a regular file";

enum UntrackedLines {
    Counted(usize),
    NotCounted(&'static str),
}

/// Remembered line counts of untracked files, so a refresh reads only what
/// changed since the last one.
///
/// Keyed by path and checked against [`ScanIdentity`] (length, inode, mtime
/// and ctime), with the same racily-clean rule as [`lang_cache`]: a file
/// written within [`lang_cache::RACY_WINDOW`] is not remembered. Bounded by
/// `MAX_REPOS` repositories and `MAX_FILES_PER_REPO` files each; a miss is
/// always recomputed from the file.
mod untracked_cache {
    use super::{HashMap, Mutex, OnceLock, PoisonError, ScanIdentity};
    use std::path::PathBuf;

    const MAX_REPOS: usize = 8;
    pub(super) const MAX_FILES_PER_REPO: usize = 20_000;

    #[derive(Clone, Copy, Debug)]
    pub(super) struct Entry {
        pub identity: ScanIdentity,
        pub lines: usize,
    }

    pub(super) type RepoMap = HashMap<PathBuf, Entry>;

    #[derive(Default)]
    struct Store {
        /// Least recently scanned first.
        order: Vec<PathBuf>,
        repos: HashMap<PathBuf, RepoMap>,
    }

    fn store() -> &'static Mutex<Store> {
        static STORE: OnceLock<Mutex<Store>> = OnceLock::new();
        STORE.get_or_init(|| Mutex::new(Store::default()))
    }

    /// Takes `repo`'s map so the scan holds no lock while it reads files. A
    /// concurrent refresh of the same repository starts empty.
    pub(super) fn take(repo: &PathBuf) -> RepoMap {
        let mut store = store().lock().unwrap_or_else(PoisonError::into_inner);
        store.order.retain(|key| key != repo);
        store.repos.remove(repo).unwrap_or_default()
    }

    pub(super) fn put(repo: PathBuf, map: RepoMap) {
        if map.is_empty() {
            return;
        }
        let mut store = store().lock().unwrap_or_else(PoisonError::into_inner);
        store.order.retain(|key| *key != repo);
        store.order.push(repo.clone());
        store.repos.insert(repo, map);
        while store.order.len() > MAX_REPOS {
            let oldest = store.order.remove(0);
            store.repos.remove(&oldest);
        }
    }
}

/// What the untracked line counter did on this thread, and a seam between its
/// `lstat` and its `open` for the test that swaps a FIFO into that gap.
#[cfg(test)]
mod untracked_probe {
    use super::Path;
    use std::cell::{Cell, RefCell};

    type Hook = Box<dyn Fn(&Path)>;

    thread_local! {
        static READ: Cell<(usize, u64)> = const { Cell::new((0, 0)) };
        static BEFORE_OPEN: RefCell<Option<Hook>> = const { RefCell::new(None) };
    }

    pub(super) fn note_open() {
        READ.with(|c| c.set((c.get().0 + 1, c.get().1)));
    }

    pub(super) fn note_bytes(n: u64) {
        READ.with(|c| c.set((c.get().0, c.get().1 + n)));
    }

    /// Files opened and bytes read since the last call.
    pub(super) fn take() -> (usize, u64) {
        READ.with(|c| c.replace((0, 0)))
    }

    pub(super) fn before_open(path: &Path) {
        BEFORE_OPEN.with(|hook| {
            if let Some(hook) = hook.borrow().as_ref() {
                hook(path);
            }
        });
    }

    #[cfg(unix)]
    pub(super) fn set_before_open(hook: impl Fn(&Path) + 'static) {
        BEFORE_OPEN.with(|slot| *slot.borrow_mut() = Some(Box::new(hook)));
    }
}

/// Streaming line counter for the untracked files of one status refresh.
///
/// A file is `Counted` when its lines were read or remembered, including the
/// zero of an empty, binary, directory or vanished path. It is `NotCounted`
/// when the budget is spent, it exceeds [`UNTRACKED_FILE_MAX_BYTES`], or it
/// could not be opened: the row's zero is then not a count. A remembered
/// count costs one `lstat` and spends none of the budget. Reads use O(1)
/// buffer space (64 KB), never exceed the length measured by the `lstat`, and
/// go through [`open_working_tree_file`], so a FIFO swapped in after that
/// `lstat` cannot hang the refresh.
struct UntrackedScan {
    repo: PathBuf,
    budget: UntrackedBudget,
    files_read: usize,
    bytes_read: u64,
    previous: untracked_cache::RepoMap,
    next: untracked_cache::RepoMap,
}

impl UntrackedScan {
    fn new(repo: &Path, budget: UntrackedBudget) -> Self {
        let repo = repo.to_path_buf();
        let previous = untracked_cache::take(&repo);
        Self {
            repo,
            budget,
            files_read: 0,
            bytes_read: 0,
            previous,
            next: HashMap::new(),
        }
    }

    fn lines(&mut self, full_path: &Path) -> UntrackedLines {
        let meta = match std::fs::symlink_metadata(full_path) {
            Ok(m) => m,
            Err(_) => return UntrackedLines::NotCounted(UNTRACKED_UNREADABLE),
        };

        let file_type = meta.file_type();
        if file_type.is_symlink() {
            return UntrackedLines::NotCounted(UNTRACKED_SYMLINK);
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::FileTypeExt;
            if file_type.is_fifo() {
                return UntrackedLines::NotCounted(UNTRACKED_FIFO);
            }
            if file_type.is_socket() {
                return UntrackedLines::NotCounted(UNTRACKED_SOCKET);
            }
            if file_type.is_char_device() || file_type.is_block_device() {
                return UntrackedLines::NotCounted(UNTRACKED_DEVICE);
            }
        }
        if file_type.is_dir() {
            return UntrackedLines::NotCounted(UNTRACKED_DIRECTORY);
        }
        if !file_type.is_file() {
            return UntrackedLines::NotCounted(UNTRACKED_NOT_REGULAR);
        }

        // Legitimate empty regular file: exactly 0 lines, no warning.
        if meta.len() == 0 {
            return UntrackedLines::Counted(0);
        }

        let identity = ScanIdentity::of_path(full_path, &meta);
        // Only trust cache if identity has a valid, non-zero file identifier.
        if identity.inode != 0 {
            if let Some(known) = self.previous.get(full_path) {
                if known.identity == identity {
                    let lines = known.lines;
                    self.remember(full_path, identity, lines);
                    return UntrackedLines::Counted(lines);
                }
            }
        }

        if meta.len() > UNTRACKED_FILE_MAX_BYTES {
            return UntrackedLines::NotCounted(UNTRACKED_TOO_LARGE);
        }
        // Checked against the measured length BEFORE the open, so the bytes
        // read can never pass the budget.
        if self.files_read >= self.budget.files
            || self.bytes_read.saturating_add(meta.len()) > self.budget.bytes
        {
            return UntrackedLines::NotCounted(UNTRACKED_BUDGET_SPENT);
        }
        #[cfg(test)]
        untracked_probe::before_open(full_path);
        self.files_read += 1;
        #[cfg(test)]
        untracked_probe::note_open();
        let Ok(file) = open_working_tree_file(full_path) else {
            return UntrackedLines::NotCounted(UNTRACKED_UNREADABLE);
        };
        match file.metadata() {
            Ok(opened) => {
                #[cfg(windows)]
                let is_link = {
                    use std::os::windows::fs::MetadataExt;
                    opened.file_attributes() & 0x400 != 0
                };
                #[cfg(not(windows))]
                let is_link = false;

                if is_link || !opened.is_file() {
                    return UntrackedLines::NotCounted(UNTRACKED_NOT_REGULAR);
                }
            }
            Err(_) => return UntrackedLines::NotCounted(UNTRACKED_UNREADABLE),
        }
        match self.count_lines(file, meta.len()) {
            Some(lines) => {
                if identity.inode != 0 && lang_cache::settled(&identity) {
                    self.remember(full_path, identity, lines);
                }
                UntrackedLines::Counted(lines)
            }
            None => UntrackedLines::NotCounted(UNTRACKED_UNREADABLE),
        }
    }

    /// Lines in the first `len` bytes of `file`; 0 for a binary one. `None`
    /// when a read fails.
    fn count_lines(&mut self, file: std::fs::File, len: u64) -> Option<usize> {
        let mut reader = file.take(len);
        let mut line_count = 0usize;
        let mut last_byte: Option<u8> = None;
        let mut buffer = [0u8; 64 * 1024];
        loop {
            match reader.read(&mut buffer) {
                Ok(0) => break,
                Ok(n) => {
                    self.bytes_read += n as u64;
                    #[cfg(test)]
                    untracked_probe::note_bytes(n as u64);
                    let chunk = &buffer[..n];
                    if chunk.contains(&0) {
                        return Some(0);
                    }
                    line_count += chunk.iter().filter(|&&b| b == b'\n').count();
                    last_byte = Some(chunk[n - 1]);
                }
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
                Err(_) => return None,
            }
        }
        if last_byte.is_some_and(|last| last != b'\n') {
            line_count += 1;
        }
        Some(line_count)
    }

    fn remember(&mut self, path: &Path, identity: ScanIdentity, lines: usize) {
        if self.next.len() < untracked_cache::MAX_FILES_PER_REPO {
            self.next.insert(
                path.to_path_buf(),
                untracked_cache::Entry { identity, lines },
            );
        }
    }

    /// Keeps what this refresh learned, for the next one.
    fn finish(self) {
        untracked_cache::put(self.repo, self.next);
    }
}

/// Rejects files larger than `max_bytes` BEFORE their bytes are read.
///
/// Metadata-only check so an oversized file never enters memory at all.
fn check_working_tree_size(path: &Path, max_bytes: u64) -> Result<(), CommandError> {
    let len = std::fs::metadata(path)
        .map_err(|e| format!("Failed to stat '{}': {}", path.display(), e))?
        .len();
    if len > max_bytes {
        return Err(format!(
            "file exceeds the {} MB working-tree size limit",
            max_bytes / (1024 * 1024)
        )
        .into());
    }
    Ok(())
}

/// The one way a working-tree file is opened for reading: on Unix a final
/// symlink is refused (`O_NOFOLLOW`) and a FIFO swapped in after the caller's
/// `lstat` opens without waiting for a writer (`O_NONBLOCK`). The handle can
/// still be anything, so the caller rechecks it with `fstat` before reading.
fn open_working_tree_file(path: &Path) -> std::io::Result<std::fs::File> {
    let mut options = std::fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NONBLOCK | libc::O_NOFOLLOW);
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        // OPEN_REPARSE_POINT (0x0020_0000): Opens the reparse point without traversing it.
        // BACKUP_SEMANTICS (0x0200_0000): Allows inspecting directories and reparse points without access denial.
        options.custom_flags(0x0020_0000 | 0x0200_0000);
    }
    options.open(path)
}

/// Read a regular file with a hard allocation bound, including if it grows
/// after stat. Never open a FIFO in blocking mode on Unix, and recheck the
/// opened handle so replacing a file cannot bypass the metadata check.
pub(crate) fn read_working_tree_file(path: &Path, max_bytes: u64) -> Result<Vec<u8>, CommandError> {
    let meta = std::fs::symlink_metadata(path)
        .map_err(|e| format!("Cannot inspect '{}': {e}", path.display()))?;
    if !meta.is_file() {
        return Err("Expected a regular working-tree file".into());
    }
    check_working_tree_size(path, max_bytes)?;
    // Pinned: the checks above resolved the parent chain by name, so a
    // directory swapped for a link since then must not redirect this open.
    let file = crate::fs_entry::open_nofollow_pinned(path)
        .map_err(|e| format!("Cannot open file: {e}"))?;
    let file_meta = file
        .metadata()
        .map_err(|e| format!("Cannot inspect open file: {e}"))?;
    #[cfg(windows)]
    let is_link = {
        use std::os::windows::fs::MetadataExt;
        file_meta.file_attributes() & 0x400 != 0
    };
    #[cfg(not(windows))]
    let is_link = false;
    if is_link || !file_meta.is_file() {
        return Err("Expected a regular working-tree file".into());
    }
    let mut bytes = Vec::new();
    file.take(max_bytes.saturating_add(1))
        .read_to_end(&mut bytes)
        .map_err(|e| format!("Failed to read from disk: {e}"))?;
    if bytes.len() as u64 > max_bytes {
        return Err(format!(
            "file exceeds the {} MB working-tree size limit",
            max_bytes / (1024 * 1024)
        )
        .into());
    }
    Ok(bytes)
}

/// Returns true when `entry` (after trimming a trailing `/`) is a safe
/// repo-relative path with no empty, `.`, `..`, absolute, drive, or `.git`
/// metadata segments. Used by [`sanitize_repo_file_entries`] so traversal
/// escapes can never appear in the tree.
pub(crate) fn is_safe_repo_relative_path(raw: &str) -> bool {
    let repo_sentinel = Path::new(".");
    let entry = raw.trim_suffix('/');
    !(entry.is_empty()
        || entry
            .split('/')
            .any(|seg| seg.is_empty() || seg == "." || seg == "..")
        || !Path::new(entry)
            .components()
            .all(|c| matches!(c, std::path::Component::Normal(_)))
        || super::git_cli::sandbox_join(repo_sentinel, entry).is_err())
}

/// Pure parser for NUL-separated `ls-files -z` output.
///
/// Trims the trailing slash a submodule entry carries, drops empty records,
/// and fails closed per entry: anything equal to "." or "..", escaping via
/// "../" (leading or mid-path), or absolute-looking is skipped alone rather
/// than failing the whole listing — one suspicious record must not blank the
/// file explorer. Duplicates collapse through a set and the result is
/// byte-sorted so callers get deterministic order. No other normalization:
/// git always emits forward slashes, and entries cannot contain `\0` once
/// split on `\0`.
pub(crate) fn sanitize_repo_file_entries<'a>(
    entries: impl IntoIterator<Item = &'a str>,
) -> Vec<String> {
    let mut unique: HashSet<&str> = HashSet::new();
    for entry in entries {
        let entry = entry.trim_suffix('/');
        if !is_safe_repo_relative_path(entry) {
            continue;
        }
        unique.insert(entry);
    }
    let mut files: Vec<String> = unique.into_iter().map(String::from).collect();
    files.sort();
    files
}

fn parse_ls_files_entries(raw: &str) -> Vec<String> {
    sanitize_repo_file_entries(raw.split('\0'))
}

/// Discovers empty non-ignored directories in `repo` as trailing-slash markers
/// (e.g. `"src/empty/"`) so freshly created folders appear in the Explorer tree
/// without needing a `.gitkeep` file.
///
/// Directories that already contain a listed file are tracked in `non_empty_dirs`
/// and traversed directly; directories not in `non_empty_dirs` are checked in
/// batches via `git check-ignore -z --stdin` before descending so ignored trees
/// (`node_modules`, `target`, etc.) are pruned at the top level.
fn list_empty_non_ignored_dirs(
    repo: &Path,
    listed_files: &[String],
) -> Result<Vec<String>, CommandError> {
    let mut non_empty_dirs: HashSet<String> = HashSet::new();
    for file in listed_files {
        let mut idx = 0;
        while let Some(slash) = file[idx..].find('/') {
            let end = idx + slash;
            non_empty_dirs.insert(file[..end].to_string());
            idx = end + 1;
        }
    }

    let mut empty_dirs: Vec<String> = Vec::new();
    let mut current_level: Vec<(PathBuf, String)> = vec![(repo.to_path_buf(), String::new())];
    let mut visited_dirs: usize = 0;

    while !current_level.is_empty() && visited_dirs < MAX_REPO_FILES {
        let mut next_level: Vec<(PathBuf, String)> = Vec::new();
        let mut unknown_candidates: Vec<(PathBuf, String, String)> = Vec::new();
        let mut dirs_with_children: HashSet<String> = HashSet::new();
        let mut candidate_parents: Vec<String> = Vec::new();

        for (abs_dir, rel_dir) in current_level {
            visited_dirs += 1;
            if visited_dirs > MAX_REPO_FILES {
                break;
            }
            if !rel_dir.is_empty() && !non_empty_dirs.contains(&rel_dir) {
                candidate_parents.push(rel_dir.clone());
            }
            let Ok(entries) = std::fs::read_dir(&abs_dir) else {
                continue;
            };
            for entry in entries.flatten() {
                let Ok(file_type) = entry.file_type() else {
                    continue;
                };
                if !file_type.is_dir() || file_type.is_symlink() {
                    continue;
                }
                let Some(name) = entry.file_name().to_str().map(String::from) else {
                    continue;
                };
                if name == ".git" || name.is_empty() || name == "." || name == ".." {
                    continue;
                }
                let child_rel = if rel_dir.is_empty() {
                    name
                } else {
                    format!("{rel_dir}/{name}")
                };
                if non_empty_dirs.contains(&child_rel) {
                    if !rel_dir.is_empty() {
                        dirs_with_children.insert(rel_dir.clone());
                    }
                    next_level.push((entry.path(), child_rel));
                } else {
                    unknown_candidates.push((entry.path(), child_rel, rel_dir.clone()));
                }
            }
        }

        if !unknown_candidates.is_empty() {
            let probe_paths: Vec<String> = unknown_candidates
                .iter()
                .map(|(_, rel, _)| rel.clone())
                .collect();
            let ignored = super::git_cli::git_check_ignored(repo, &probe_paths)?;
            for (abs_path, child_rel, parent_rel) in unknown_candidates {
                if ignored.contains(&child_rel) {
                    continue;
                }
                if !parent_rel.is_empty() {
                    dirs_with_children.insert(parent_rel);
                }
                next_level.push((abs_path, child_rel));
            }
        }

        for rel_dir in candidate_parents {
            if !dirs_with_children.contains(&rel_dir) {
                empty_dirs.push(format!("{rel_dir}/"));
            }
        }

        current_level = next_level;
    }

    Ok(empty_dirs)
}

/// One `git status --porcelain=v1 -z` record decoded into typed fields.
#[derive(Debug)]
struct RawStatusRecord {
    index_status: char,
    work_status: char,
    /// Post-image path; for rename/copy records this is the NEW name.
    path: String,
    /// Pre-image path, present only for rename/copy records.
    old_path: Option<String>,
}

/// Reads one NUL-terminated field starting at `*cursor`, advancing the cursor
/// past the terminator. `None` marks a truncated stream.
fn read_nul_field(bytes: &[u8], cursor: &mut usize) -> Option<String> {
    let start = *cursor;
    let len = bytes[start..].iter().position(|&b| b == 0)?;
    *cursor = start + len + 1;
    Some(String::from_utf8_lossy(&bytes[start..start + len]).into_owned())
}

/// Parses `git status --porcelain=v1 -z` output.
///
/// Every record is `XY <path>\0`. Rename (`R`) AND copy (`C`) records carry
/// their pre-image as a SECOND NUL-terminated field laid out `<new>\0<old>\0`
/// — post-image first (verified empirically via `git mv` and staged-copy
/// status) — and both must be consumed exactly like worktree's
/// `count_status_entries` does, or every later record desyncs. `-z` never
/// renders the non-z `old -> new` arrow, so a tracked file literally named
/// "a -> b" cannot be misread as a rename. Records truncated mid-stream are
/// dropped whole rather than half-decoded.
fn parse_status_records(bytes: &[u8]) -> Vec<RawStatusRecord> {
    let mut records = Vec::new();
    let mut i = 0usize;
    while i + 3 <= bytes.len() {
        let index_status = bytes[i] as char;
        let work_status = bytes[i + 1] as char;
        i += 3; // XY plus separator
        let Some(path) = read_nul_field(bytes, &mut i) else {
            break;
        };
        if path.is_empty() {
            continue;
        }
        let mut old_path = None;
        if matches!(
            (index_status, work_status),
            ('R', _) | (_, 'R') | ('C', _) | (_, 'C')
        ) {
            match read_nul_field(bytes, &mut i) {
                Some(origin) => old_path = (!origin.is_empty()).then_some(origin),
                None => break,
            }
        }
        records.push(RawStatusRecord {
            index_status,
            work_status,
            path,
            old_path,
        });
    }
    records
}

/// [`GitReader::get_file_blame`] at a revision: peel to a commit oid, then
/// blame the path as recorded in that commit.
fn blame_at_revision(
    repo: &Path,
    file_path: &str,
    revision: &str,
    options: Option<&crate::engine::investigation::BlameOptions>,
) -> Result<Vec<BlameLine>, CommandError> {
    crate::engine::git_writer::validate_oid_or_revision(revision)?;
    // Lexical containment only: the path is read from a tree object, never
    // from disk, so a symlinked directory in the checkout cannot redirect it.
    sandbox_join(repo, file_path)?;
    let spec = format!("{revision}^{{commit}}");
    let oid = git_text(repo, &["rev-parse", "--verify", "--quiet", spec.as_str()])
        .map_err(|_| format!("Blame unavailable: '{revision}' does not name a commit"))?;
    let oid = oid.trim();
    validate_oid(oid)
        .map_err(|_| format!("Blame unavailable: '{revision}' does not name a commit"))?;
    // Same literal-path note as the working-tree form: `git blame` takes a
    // path, not a pathspec, and rejects `:(literal)` magic.
    let owned_args =
        crate::engine::investigation::build_blame_args(repo, file_path, Some(oid), options)?;
    let arg_refs: Vec<&str> = owned_args.iter().map(String::as_str).collect();
    let (stdout, incomplete) = git_text_capped(repo, &arg_refs, budget::MAX_BLAME_BYTES)?;
    if let Some(reason) = incomplete {
        return Err(format!("Blame unavailable: {}", reason.describe()).into());
    }
    bound_blame_payload(parse_blame_porcelain_for_path(
        &stdout,
        false,
        Some(file_path),
    )?)
}

/// A new file has content but no committed author. Preserve every line while
/// using the same zero-OID convention as Git's uncommitted porcelain records.
fn uncommitted_file_blame(repo: &Path, path: &Path) -> Result<Vec<BlameLine>, CommandError> {
    use std::io::Read;
    // Refuses leaf replacement with a symlink and never blocks on a FIFO
    // substituted between the initial stat and this open.
    let file = open_working_tree_file(path).map_err(|e| format!("Blame unavailable: {e}"))?;
    let metadata = file
        .metadata()
        .map_err(|e| format!("Blame unavailable: {e}"))?;
    if !metadata.is_file() {
        return Err("Blame unavailable: selected path is not a regular file".into());
    }
    let mut bytes = Vec::new();
    file.take(MAX_WORKING_TREE_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|e| format!("Blame unavailable: {e}"))?;
    if bytes.len() as u64 > MAX_WORKING_TREE_BYTES {
        return Err("Blame unavailable: file exceeded the working-tree size limit".into());
    }
    if bytes.contains(&0) {
        return Err("Blame unavailable: file is binary".into());
    }
    let text = std::str::from_utf8(&bytes)
        .map_err(|_| "Blame unavailable: file is not UTF-8 text".to_string())?;
    let format = git_text(repo, &["rev-parse", "--show-object-format"])?;
    let oid_len = match format.trim() {
        "sha1" => 40,
        "sha256" => 64,
        _ => return Err("Blame unavailable: unsupported repository object format".into()),
    };
    let mut lines = Vec::new();
    let mut payload_bytes = 2;
    for (index, content) in text.lines().enumerate() {
        let line = BlameLine {
            line_no: index + 1,
            commit_id: "0".repeat(oid_len),
            author_name: "Not Committed Yet".into(),
            author_email: String::new(),
            timestamp: 0,
            content: content.into(),
            previous_commit: None,
            previous_path: None,
            origin_path: None,
            ignored: false,
        };
        payload_bytes += blame_wire_bytes(&line)?;
        if payload_bytes > budget::MAX_BLAME_BYTES {
            return Err("Blame unavailable: uncommitted lines exceeded the output budget".into());
        }
        lines.push(line);
    }
    Ok(lines)
}

/// Bytes `line` costs on the IPC wire as JSON, with the comma after it.
fn blame_wire_bytes(line: &BlameLine) -> Result<usize, CommandError> {
    struct Count(usize);
    impl std::io::Write for Count {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            self.0 += buf.len();
            Ok(buf.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    let mut count = Count(0);
    serde_json::to_writer(&mut count, line)
        .map_err(|e| format!("Blame unavailable: cannot encode line: {e}"))?;
    Ok(count.0 + 1)
}

/// Refuses a blame whose JSON would outgrow [`budget::MAX_BLAME_BYTES`].
///
/// The git read is capped on what git PRINTS, which `--porcelain` made a small
/// fraction of what each line costs once it is a `BlameLine` (a 40-byte oid, the
/// author's name and email and the key names are repeated per line): a file of
/// short lines could print 13 MB and send 44. The budget is the one the
/// uncommitted-file path already spends, counted in the same unit, on what
/// crosses IPC. Over it is an error by name, never a prefix.
fn bound_blame_payload(lines: Vec<BlameLine>) -> Result<Vec<BlameLine>, CommandError> {
    let mut bytes = 2;
    for line in &lines {
        bytes += blame_wire_bytes(line)?;
        if bytes > budget::MAX_BLAME_BYTES {
            return Err(format!(
                "Blame unavailable: exceeded {} MB of blame payload",
                budget::MAX_BLAME_BYTES / (1024 * 1024)
            )
            .into());
        }
    }
    Ok(lines)
}

/// Returns the commit oid when `line` opens a `--porcelain` header.
///
/// Oid length depends on the repository hash (SHA-1: 40, SHA-256: 64), so any
/// 32–64 character hex token qualifies; once a first header pins the expected
/// length, only tokens of exactly that length count, keeping unrelated hex
/// text from hijacking blame state.
fn blame_header_oid(line: &str, expected_len: Option<usize>) -> Option<&str> {
    let token = line.split_whitespace().next()?;
    let len = token.len();
    if !(32..=64).contains(&len) || !token.chars().all(|c| c.is_ascii_hexdigit()) {
        return None;
    }
    match expected_len {
        Some(expected) if expected != len => None,
        _ => Some(token),
    }
}

/// What `git blame --porcelain` states once per commit, at its first group.
#[derive(Default)]
struct BlameCommit {
    author: Option<String>,
    email: Option<String>,
    time: Option<i64>,
    /// `previous` as the commit's first `filename` block gave it.
    previous: Option<(String, String)>,
    /// `filename` as the commit's first `filename` block gave it.
    filename: Option<String>,
    /// A `filename` line has been seen for this commit.
    pathed: bool,
}

/// The group a header opened: `left` more content lines are owed to it.
struct BlameGroup {
    oid: String,
    left: usize,
    /// `previous` for every line of the group: the commit's own, or the one
    /// the group's `filename` block restated (a commit that touched more than
    /// one path restates `previous` and `filename` per group).
    previous: Option<(String, String)>,
    /// `filename` for every line of the group (may differ from the blamed file
    /// under `-C` copy detection or across renames).
    filename: Option<String>,
    /// Whether porcelain marked this group `ignored` or `unblamable`.
    ignored: bool,
}

fn malformed_blame(why: &str) -> CommandError {
    format!("Blame unavailable: git printed a blame this reader cannot trust ({why})").into()
}

fn parse_blame_porcelain(stdout: &str, cut_short: bool) -> Result<Vec<BlameLine>, CommandError> {
    parse_blame_porcelain_for_path(stdout, cut_short, None)
}

/// Parses `git blame --porcelain` output. See [`blame_header_oid`] for how the
/// commit oid is recognised across hash algorithms.
///
/// `--porcelain` states a commit's author fields once, at its first group, and
/// later groups of the same commit carry only `<oid> <orig> <final> [<count>]`,
/// so the commit's fields are remembered. A header's `<count>` opens a group
/// of exactly that many content lines; a header without one continues it.
///
/// Fails closed, never returns a partial blame as complete: a content line
/// before any header, a group continued by a different commit or left open, a
/// line number that skips, a commit used before its author was stated, a
/// header with no content line, and output that stops mid-line are all errors.
///
/// `cut_short` is for output the caller already knows was cut at a cap or a
/// deadline: the unfinished tail is dropped and the complete lines before it
/// are returned (the caller marks its own result as a lower bound).
///
/// When `target_path` is provided, `origin_path` is populated only when the
/// porcelain `filename` differs from `target_path` (avoiding redundant per-line
/// wire bloat for normal uncopied lines).
fn parse_blame_porcelain_for_path(
    stdout: &str,
    cut_short: bool,
    target_path: Option<&str>,
) -> Result<Vec<BlameLine>, CommandError> {
    let text = if cut_short {
        stdout.rfind('\n').map_or("", |end| &stdout[..=end])
    } else if stdout.is_empty() || stdout.ends_with('\n') {
        stdout
    } else {
        return Err(malformed_blame("the output stops inside a line"));
    };
    let mut commits: HashMap<String, BlameCommit> = HashMap::new();
    let mut blame_lines: Vec<BlameLine> = Vec::new();
    let mut group: Option<BlameGroup> = None;
    let mut awaiting_content = false;
    let mut block_previous: Option<(String, String)> = None;
    let mut oid_len: Option<usize> = None;

    for line in text.lines() {
        if let Some(content) = line.strip_prefix('\t') {
            if !awaiting_content {
                return Err(malformed_blame("a content line has no header"));
            }
            awaiting_content = false;
            let open = group
                .as_mut()
                .ok_or_else(|| malformed_blame("a content line has no group"))?;
            let commit = &commits[&open.oid];
            let (Some(author), Some(email), Some(time)) =
                (&commit.author, &commit.email, commit.time)
            else {
                return Err(malformed_blame(
                    "a commit is used before its author is stated",
                ));
            };
            let (previous_commit, previous_path) = match &open.previous {
                Some((oid, path)) => (Some(oid.clone()), Some(path.clone())),
                None => (None, None),
            };
            let origin_path = open
                .filename
                .as_ref()
                .filter(|name| target_path.is_some_and(|target| name.as_str() != target))
                .cloned();
            blame_lines.push(BlameLine {
                line_no: blame_lines.len() + 1,
                commit_id: open.oid.clone(),
                author_name: author.clone(),
                author_email: email.clone(),
                timestamp: time,
                content: content.to_string(),
                previous_commit,
                previous_path,
                origin_path,
                ignored: open.ignored,
            });
            open.left -= 1;
        } else if let Some(oid) = blame_header_oid(line, oid_len) {
            if awaiting_content {
                return Err(malformed_blame("a header follows a header with no line"));
            }
            let number = |field: Option<&str>| field.and_then(|f| f.parse::<usize>().ok());
            let mut fields = line.split_whitespace().skip(1);
            let (Some(_original), Some(final_line)) =
                (number(fields.next()), number(fields.next()))
            else {
                return Err(malformed_blame("a header has no line numbers"));
            };
            let count = fields.next();
            if fields.next().is_some() || count.is_some_and(|c| number(Some(c)).is_none()) {
                return Err(malformed_blame("a header has extra fields"));
            }
            if final_line != blame_lines.len() + 1 {
                return Err(malformed_blame("a line number is skipped or repeated"));
            }
            oid_len = Some(oid.len());
            match number(count) {
                Some(0) => return Err(malformed_blame("a group of no lines")),
                Some(lines) => {
                    if group.as_ref().is_some_and(|open| open.left > 0) {
                        return Err(malformed_blame("a group ends before its last line"));
                    }
                    let commit = commits.entry(oid.to_string()).or_default();
                    group = Some(BlameGroup {
                        oid: oid.to_string(),
                        left: lines,
                        previous: commit.previous.clone(),
                        filename: commit.filename.clone(),
                        ignored: false,
                    });
                    block_previous = None;
                }
                None => {
                    if !group
                        .as_ref()
                        .is_some_and(|open| open.left > 0 && open.oid == oid)
                    {
                        return Err(malformed_blame("a line belongs to no open group"));
                    }
                }
            }
            awaiting_content = true;
        } else {
            if !awaiting_content {
                return Err(malformed_blame("commit fields appear outside a header"));
            }
            let Some(open) = group.as_mut() else {
                return Err(malformed_blame("commit fields have no group"));
            };
            let commit = commits.entry(open.oid.clone()).or_default();
            if let Some(author) = line.strip_prefix("author ") {
                commit.author = Some(author.to_string());
            } else if let Some(mail) = line.strip_prefix("author-mail ") {
                commit.email = Some(mail.trim_matches(|c| c == '<' || c == '>').to_string());
            } else if let Some(time) = line.strip_prefix("author-time ") {
                commit.time = Some(time.parse().unwrap_or(0));
            } else if let Some(rest) = line.strip_prefix("previous ") {
                block_previous = parse_blame_previous(rest, oid_len);
            } else if let Some(rest) = line.strip_prefix("filename ") {
                let parsed_name = parse_blame_filename(rest);
                // `previous` precedes `filename` in a block, and a block that
                // names a path restates it for this group even when absent.
                if !commit.pathed {
                    commit.pathed = true;
                    commit.previous = block_previous.clone();
                    commit.filename = parsed_name.clone();
                }
                open.previous = block_previous.take();
                open.filename = parsed_name;
            } else if line == "ignored" || line == "unblamable" {
                open.ignored = true;
            }
            // committer*, summary, boundary: not carried.
        }
    }
    if !cut_short && (awaiting_content || group.is_some_and(|open| open.left > 0)) {
        return Err(malformed_blame("the output ends inside a group"));
    }
    Ok(blame_lines)
}

fn parse_blame_filename(rest: &str) -> Option<String> {
    let path = if rest.starts_with('"') {
        unquote_c_style(rest)?
    } else {
        rest.to_string()
    };
    if path.is_empty() {
        return None;
    }
    Some(path)
}

/// Parses the `<oid> <path>` tail of a porcelain `previous` line. The oid must
/// match the stream's pinned length; the path is C-quoted by git when it holds
/// a quote, backslash or control character (even under `core.quotepath=off`).
fn parse_blame_previous(rest: &str, oid_len: Option<usize>) -> Option<(String, String)> {
    let (oid, path) = rest.split_once(' ')?;
    if oid_len.is_some_and(|len| len != oid.len())
        || !(32..=64).contains(&oid.len())
        || !oid.chars().all(|c| c.is_ascii_hexdigit())
    {
        return None;
    }
    let path = if path.starts_with('"') {
        unquote_c_style(path)?
    } else {
        path.to_string()
    };
    if path.is_empty() {
        return None;
    }
    Some((oid.to_string(), path))
}

/// Reverses git's `quote_c_style`: a double-quoted string with `\a \b \t \n
/// \v \f \r \" \\` escapes and `\ooo` octal bytes. `None` for anything that is
/// not a well-formed quoted name, so a malformed path never becomes a target.
fn unquote_c_style(quoted: &str) -> Option<String> {
    let inner = quoted.strip_prefix('"')?.strip_suffix('"')?;
    let bytes = inner.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        let byte = bytes[i];
        if byte != b'\\' {
            out.push(byte);
            i += 1;
            continue;
        }
        let escape = *bytes.get(i + 1)?;
        let decoded = match escape {
            b'a' => 0x07,
            b'b' => 0x08,
            b't' => b'\t',
            b'n' => b'\n',
            b'v' => 0x0b,
            b'f' => 0x0c,
            b'r' => b'\r',
            b'"' => b'"',
            b'\\' => b'\\',
            b'0'..=b'3' => {
                let digits = bytes.get(i + 1..i + 4)?;
                if !digits.iter().all(|d| (b'0'..=b'7').contains(d)) {
                    return None;
                }
                let value = digits
                    .iter()
                    .fold(0u16, |acc, d| acc * 8 + u16::from(d - b'0'));
                i += 4;
                out.push(u8::try_from(value).ok()?);
                continue;
            }
            _ => return None,
        };
        out.push(decoded);
        i += 2;
    }
    String::from_utf8(out).ok()
}

/// True when `token` is a `git diff --numstat -z` header (`add\tdel\tpath`
/// or `add\tdel\t` with an empty path that introduces a rename pair).
fn is_numstat_header(token: &str) -> bool {
    let mut parts = token.splitn(3, '\t');
    let add = parts.next().unwrap_or("");
    let del = parts.next().unwrap_or("");
    (add.parse::<usize>().is_ok() || add == "-")
        && (del.parse::<usize>().is_ok() || del == "-")
        && parts.next().is_some()
}

/// Parses `git diff --numstat -z` output into a path → (add, del) map.
///
/// Records are NUL-terminated and paths are never C-quoted, so names
/// containing tabs, arrows or unicode survive intact. A rename emits
/// `add\tdel\t\0<old>\0<new>\0`: the empty path field signals that the
/// pre-image and post-image follow as complete NUL fields, pre-image first
/// (verified against git's actual output). Both names are keyed so lookups
/// by either side of the rename succeed.
#[cfg(test)]
fn parse_numstat(stdout: &str) -> HashMap<String, (usize, usize)> {
    parse_numstat_with_issues(stdout).churn
}

/// One `git diff --numstat -z` decode: churn keyed by path plus the records
/// whose numbers could not be trusted. Mirrors the coverage scanner's
/// skip/skip-reason pattern: a row that would silently read as 0±0 carries
/// the reason instead of laundering a broken diff into fact.
#[derive(Default)]
struct NumstatParse {
    churn: HashMap<String, (usize, usize)>,
    /// (path, reason) for every record whose add/del fields were not usable.
    /// Unattributable garbage (no recoverable path) cannot ride on any row
    /// and is dropped here — documented limitation, not hidden data.
    issues: Vec<(String, String)>,
}

/// How one porcelain row reads, decided once for both the numstat choice and
/// the row itself so the two cannot disagree.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct StatusKind {
    conflicted: bool,
    staged: bool,
    untracked: bool,
    /// A working-tree change, whose churn `git diff --numstat` measures. An
    /// untracked row's `?` is not one: its lines are counted from the file.
    work_changed: bool,
}

fn status_kind(index_status: char, work_status: char) -> StatusKind {
    let conflicted = index_status == 'U'
        || work_status == 'U'
        || (index_status == 'A' && work_status == 'A')
        || (index_status == 'D' && work_status == 'D');
    StatusKind {
        conflicted,
        staged: !conflicted && index_status != ' ' && index_status != '?',
        untracked: index_status == '?' && work_status == '?',
        work_changed: work_status != ' ' && work_status != '?',
    }
}

/// How far a status's numstat reads.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum NumstatReach {
    /// Only the paths the status reported, whenever they fit the bound.
    ChangedPaths,
    /// Every index entry, as before the limit existed.
    WholeTree,
}

/// Most paths, and bytes of them, one numstat's pathspec list may carry. They
/// ride on the command line (`git diff` takes no `--pathspec-from-file`), whose
/// limit is smallest on Windows (about 32 KiB for the whole line). Past either
/// bound the whole tree is read, which is slower but cannot be wrong.
///
/// The count is where limiting stops paying in wall time, measured on
/// 2026-11-10 by the `repo_read` bench (`numstat_paired`, rows
/// `get_status <N> dirty`): 50k tracked files in 500 directories, 24-line files,
/// n=21 counterbalanced pairs per count, host load 9-15 on 18 cores, null check
/// passed (the 2000-dirty arms run the same code and agreed). Limited minus
/// whole, median wall: 1 dirty -29 ms, 50 -23, 100 -10 (smaller in 17/21
/// rounds, min 139 vs 154), 200 +16 (5/21, min 194 vs 172), 300 +31 (2/21), 500
/// +57 (1/21). The same-code null pair at 2000 reads +16 (7/21), so +16 is the
/// noise floor and 200 is not distinguishable from it; the rule took the largest
/// count whose median AND min are not worse than whole-tree, erring low: 100.
/// Child CPU is lower at every count up to 500 (about -47% at 1, -41% at 100,
/// -24% at 500), so the cap is set by wall time. Unmeasured: path depth and
/// length (the byte bound below caps total argument size regardless).
const MAX_NUMSTAT_PATHSPECS: usize = 100;
const MAX_NUMSTAT_PATHSPEC_BYTES: usize = 16 * 1024;

/// The literal pathspecs for the paths of `rows` (both sides of a rename or
/// copy: the status row looks its churn up under either), or `None` to read the
/// whole tree. `None` is also the answer when
/// - `reach` asks for it;
/// - there are more paths than [`MAX_NUMSTAT_PATHSPECS`] or more bytes of them
///   than [`MAX_NUMSTAT_PATHSPEC_BYTES`]. Rename detection is bounded by
///   `diff.renameLimit` on the candidates a pathspec leaves, so a long list
///   could pair what the status did not; the count bound keeps the two apart;
/// - a path is not valid UTF-8: it was decoded with replacement characters, and
///   a pathspec built from those names a file that does not exist, which would
///   read as zero churn;
/// - `windows` and a path is one [`listing_must_match_path_exactly`] names
///   (`*?[` or `:`): Git for Windows glob-expands `*?[` after `:(literal)` and
///   reads `X:rest` as a drive ("is outside repository"), which would fail the
///   whole report. Git on macOS and Linux names those paths exactly (a
///   SvelteKit `src/routes/[id]/+page.svelte` included), so there they keep
///   the limited read. `windows` is a parameter, not a `cfg!`, so both
///   answers are tested on any host; production passes `cfg!(windows)`.
fn numstat_pathspecs<'a>(
    rows: impl Iterator<Item = &'a RawStatusRecord>,
    reach: NumstatReach,
    windows: bool,
) -> Option<Vec<String>> {
    if reach == NumstatReach::WholeTree {
        return None;
    }
    let mut paths = std::collections::BTreeSet::new();
    for row in rows {
        for path in std::iter::once(&row.path).chain(row.old_path.as_ref()) {
            if undecodable_path_warning(path).is_some()
                || (windows && listing_must_match_path_exactly(path))
            {
                return None;
            }
            paths.insert(path.as_str());
        }
    }
    let bytes: usize = paths.iter().map(|path| path.len()).sum();
    if paths.len() > MAX_NUMSTAT_PATHSPECS || bytes > MAX_NUMSTAT_PATHSPEC_BYTES {
        return None;
    }
    Some(paths.into_iter().map(literal_pathspec).collect())
}

/// `git diff --numstat -z`, over `pathspecs` when given and the whole tree
/// otherwise. A failed read is an error either way: it never reads as zero
/// churn.
fn read_numstat(
    repo: &Path,
    base: &[&str],
    pathspecs: Option<Vec<String>>,
) -> Result<NumstatParse, CommandError> {
    let mut args = base.to_vec();
    if let Some(pathspecs) = &pathspecs {
        args.push("--");
        args.extend(pathspecs.iter().map(String::as_str));
    }
    Ok(parse_numstat_with_issues(&git_text_shared(repo, &args)?))
}

fn parse_numstat_with_issues(stdout: &str) -> NumstatParse {
    let mut out = NumstatParse {
        churn: HashMap::new(),
        issues: Vec::new(),
    };
    let mut tokens = stdout.split('\0').peekable();
    while let Some(head) = tokens.next() {
        if head.is_empty() {
            continue;
        }
        let mut fields = head.splitn(3, '\t');
        let add_raw = fields.next().unwrap_or("");
        let del_raw = fields.next();
        let path_field = fields.next().unwrap_or("");

        let mut target_paths = Vec::new();
        if path_field.is_empty() {
            if let Some(first_path) = tokens.next().filter(|s| !s.is_empty()) {
                let is_rename = tokens
                    .peek()
                    .is_some_and(|next| !next.is_empty() && !is_numstat_header(next));
                target_paths.push(first_path.to_string());
                if is_rename {
                    if let Some(second_path) = tokens.next().filter(|s| !s.is_empty()) {
                        target_paths.push(second_path.to_string());
                    }
                }
            }
        } else {
            target_paths.push(path_field.to_string());
        }

        // "-" is git's binary marker and legitimately decodes to 0±0; only
        // values that are neither a number nor "-" are untrustworthy.
        let trust = |raw: &str| raw == "-" || raw.parse::<usize>().is_ok();
        let add_ok = trust(add_raw);
        let del_ok = del_raw.map(trust).unwrap_or(false);
        if !del_ok {
            for p in &target_paths {
                out.issues.push((
                    p.clone(),
                    format!(
                        "numstat record had unparseable change counts ({}, {})",
                        add_raw,
                        del_raw.unwrap_or("<missing>")
                    ),
                ));
            }
            if del_raw.is_none() && target_paths.is_empty() {
                continue;
            }
        }
        if !add_ok {
            for p in &target_paths {
                out.issues.push((
                    p.clone(),
                    format!("numstat record had unparseable change count {:?}", add_raw),
                ));
            }
        }
        let add: usize = add_raw.parse().unwrap_or(0);
        let del: usize = del_raw.and_then(|d| d.parse().ok()).unwrap_or(0);
        for p in target_paths {
            out.churn.insert(p, (add, del));
        }
    }
    out
}

/// Same wire format as [`parse_numstat`], but every record becomes a
/// [`CommitFileChange`]; renames are reported once under their post-image
/// path with status "R", binary files keep status "B".
fn parse_numstat_files(stdout: &str) -> Vec<CommitFileChange> {
    parse_numstat_records(stdout)
        .records
        .into_iter()
        .map(|record| CommitFileChange {
            status_code: match (&record.old_path, record.binary) {
                (Some(_), _) => "R",
                (None, true) => "B",
                (None, false) => "M",
            }
            .to_string(),
            path: record.path,
            additions: record.additions,
            deletions: record.deletions,
        })
        .collect()
}

/// One record of a `git log --numstat -z` or `git show --numstat -z` stream.
struct NumstatRecord {
    /// 1-based commit this record belongs to when the stream carries
    /// [`NUMSTAT_COMMIT_MARK`] records; 0 when it carries none.
    commit: usize,
    /// The pre-image path of a rename, absent for anything else.
    old_path: Option<String>,
    path: String,
    binary: bool,
    additions: usize,
    deletions: usize,
}

/// A record a caller's `--format=%x01` puts before each commit's numstat.
const NUMSTAT_COMMIT_MARK: &str = "\u{1}";

/// Reads a `-z` numstat stream by its structure, not by what its paths look
/// like. A record is `add TAB del TAB path NUL`; with an empty `path` the next
/// two NUL-separated fields are the rename's old and new names, whatever they
/// contain (a name that looks like a header is still a name). A commit's first
/// header carries the newline `--format` leaves behind, which is not part of
/// the count. A stream cut inside a rename keeps the half it has as a plain
/// change.
fn parse_numstat_records(stdout: &str) -> NumstatStream {
    let mut records = Vec::new();
    let mut commit = 0;
    let mut tokens = stdout.split('\0');
    while let Some(head) = tokens.next() {
        if head == NUMSTAT_COMMIT_MARK {
            commit += 1;
            continue;
        }
        let head = head.trim_start_matches('\n');
        let mut fields = head.splitn(3, '\t');
        let add_s = fields.next().unwrap_or("");
        let Some(del_s) = fields.next() else {
            continue;
        };
        let binary = add_s == "-" && del_s == "-";
        let (additions, deletions) = (add_s.parse().unwrap_or(0), del_s.parse().unwrap_or(0));
        let path_field = fields.next().unwrap_or("");
        let (old_path, path) = if path_field.is_empty() {
            match (tokens.next(), tokens.next()) {
                (Some(old), Some(new)) if !old.is_empty() && !new.is_empty() => {
                    (Some(old.to_string()), new.to_string())
                }
                (Some(only), _) if !only.is_empty() => (None, only.to_string()),
                _ => continue,
            }
        } else {
            (None, path_field.to_string())
        };
        records.push(NumstatRecord {
            commit,
            old_path,
            path,
            binary,
            additions,
            deletions,
        });
    }
    NumstatStream {
        records,
        commits: commit,
    }
}

/// What [`parse_numstat_records`] read: the records, and how many
/// [`NUMSTAT_COMMIT_MARK`] records preceded them (commits with no numstat
/// lines, an empty commit say, still count).
struct NumstatStream {
    records: Vec<NumstatRecord>,
    commits: usize,
}

/// Most source paths a one-path read puts on the command line, and the most
/// bytes they may take together, so a renamed directory of thousands of files
/// cannot overrun the argument limit (macOS 1 MiB, Windows 32 KiB).
const MAX_PAIRED_SOURCES: usize = 256;
const MAX_PAIRED_SOURCE_BYTES: usize = 16 * 1024;

/// The old paths of the renames and copies in `git show --name-status
/// --diff-filter=RC -z` output, whose records are all `R100\0old\0new\0` or
/// `C75\0src\0copy\0`, for the entries whose new path is `path` or under it.
/// A trailing record cut by the byte cap is ignored.
fn parse_paired_sources(stdout: &str, path: &str) -> Vec<String> {
    let under = format!("{}/", path.trim_end_matches('/'));
    let mut sources: Vec<String> = Vec::new();
    let mut tokens = stdout.split('\0');
    while let (Some(_status), Some(old), Some(new)) = (tokens.next(), tokens.next(), tokens.next())
    {
        if (new == path || new.starts_with(&under)) && !sources.iter().any(|s| s == old) {
            sources.push(old.to_string());
        }
    }
    sources
}

/// Reads `git log --format=%H%x00<field>%x1e` (a note `%N`, a body `%b`) into
/// (full id, field) pairs. Git ends the field with a newline of its own and
/// `--format` puts one between records; both are layout, not text. A blank
/// field is none.
fn parse_log_fields(stdout: &str) -> Vec<(String, Option<String>)> {
    stdout
        .split('\u{1e}')
        .filter_map(|record| {
            let record = record.trim_start_matches('\n');
            let (id, note) = record.split_once('\0')?;
            let id = id.trim();
            if id.is_empty() {
                return None;
            }
            let note = note.trim_end_matches('\n');
            Some((
                id.to_string(),
                (!note.trim().is_empty()).then(|| note.to_string()),
            ))
        })
        .collect()
}

/// Whether a patch has a section that adds a whole file, the only section a
/// rename or copy can re-pair. Header lines never begin like content lines
/// (`+`, `-`, space), so a line-start match is exact.
fn has_new_file_section(patch: &str) -> bool {
    patch.lines().any(|line| line.starts_with("new file mode "))
}

/// A path as a patch header prints it: raw, or C-quoted when git had to.
fn header_path(raw: &str) -> Option<String> {
    if raw.starts_with('"') {
        unquote_c_style(raw)
    } else {
        Some(raw.to_string())
    }
}

/// The post-image path of one patch section (`diff --git` through its last
/// line), read from the lines that name it unambiguously: `rename to` /
/// `copy to`, then `+++ b/` (or `--- a/` for a deletion), and last a
/// `diff --git` header whose two paths are equal, which is all a binary,
/// empty or mode-only section has. Each of those may be C-quoted. `None` when
/// the name is not readable, which the caller treats as "keep".
fn section_post_path(section: &str) -> Option<String> {
    let header: Vec<&str> = section
        .lines()
        .take_while(|line| !line.starts_with("@@"))
        .collect();
    let value = |prefix: &str| header.iter().find_map(|line| line.strip_prefix(prefix));
    let side = |marker: &str, prefix: &str| {
        let raw = value(marker)?.trim_end_matches('\t');
        header_path(raw)?.strip_prefix(prefix).map(str::to_string)
    };
    if let Some(raw) = value("rename to ").or_else(|| value("copy to ")) {
        return header_path(raw);
    }
    if value("+++ /dev/null").is_some() {
        return side("--- ", "a/");
    }
    if value("+++ ").is_some() {
        return side("+++ ", "b/");
    }
    let rest = header.first()?.strip_prefix("diff --git ")?;
    if rest.ends_with('"') {
        let at = rest.rfind(" \"b/")?;
        return header_path(&rest[at + 1..])?
            .strip_prefix("b/")
            .map(str::to_string);
    }
    let rest = rest.strip_prefix("a/")?;
    let each = rest.len().checked_sub(3)? / 2;
    if rest.len() != each * 2 + 3 || !rest.is_char_boundary(each) {
        return None;
    }
    let (old, new) = (&rest[..each], rest[each..].strip_prefix(" b/")?);
    (old == new).then(|| new.to_string())
}

/// `patch` cut at each `diff --git` line: one slice per file section.
fn patch_sections(patch: &str) -> Vec<&str> {
    let mut starts: Vec<usize> = Vec::new();
    let mut offset = 0;
    for line in patch.split_inclusive('\n') {
        if line.starts_with("diff --git ") {
            starts.push(offset);
        }
        offset += line.len();
    }
    starts
        .iter()
        .enumerate()
        .map(|(i, &start)| &patch[start..starts.get(i + 1).copied().unwrap_or(patch.len())])
        .collect()
}

/// Whether a section's post-image path is `path` or under the directory
/// `dir` (`path` plus a slash). A section whose path cannot be read is kept:
/// showing one extra file is safer than hiding the requested one.
fn section_is_under(section: &str, path: &str, dir: &str) -> bool {
    section_post_path(section).is_none_or(|post| post == path || post.starts_with(dir))
}

/// Whether some section of `patch` is the file `path` itself.
fn has_section_at(patch: &str, path: &str) -> bool {
    patch_sections(patch)
        .into_iter()
        .any(|section| section_post_path(section).is_some_and(|post| post == path))
}

/// A diff read wider than the request, reduced to the request. `None` when
/// nothing of the request is in it, which for a cut read means the cut fell
/// before the request, so the caller must not present the empty text as the
/// answer. A cut read stays cut unless the request is a file whose own
/// section was read: the output is path-ordered, so a file's section that
/// precedes the cut is whole, while a directory's later files may be past it.
fn keep_payload_under(raw: DiffPayload, path: &str) -> Option<DiffPayload> {
    let dir = format!("{}/", path.trim_end_matches('/'));
    let sections = patch_sections(&raw.text);
    if sections.is_empty() {
        return Some(raw);
    }
    let kept: Vec<&str> = sections
        .iter()
        .copied()
        .filter(|section| section_is_under(section, path, &dir))
        .collect();
    if kept.is_empty() {
        return None;
    }
    let tail_kept = sections
        .last()
        .is_some_and(|section| section_is_under(section, path, &dir));
    let text = kept.concat();
    let truncated = raw.truncated && (tail_kept || !has_section_at(&text, path));
    let (secret_findings, secret_findings_total) = scan_diff_secrets(&text);
    Some(DiffPayload {
        text,
        truncated,
        truncation_reason: if truncated {
            raw.truncation_reason
        } else {
            None
        },
        secret_findings,
        secret_findings_total,
    })
}

/// The metadata `git show` prints before a commit's numstat, NUL-separated.
/// The body is last and free text, but git cannot put a NUL in a message, so
/// the Nth NUL is always the end of field N.
const COMMIT_SHOW_FORMAT: &str =
    "--format=%H%x00%P%x00%an%x00%ae%x00%ad%x00%cn%x00%ce%x00%cd%x00%s%x00%b";

/// Fields in [`COMMIT_SHOW_FORMAT`].
const COMMIT_SHOW_FIELDS: usize = 10;

/// Splits `git show --numstat -z` output, metadata then records, into the
/// commit payload.
///
/// `cut` is why git's output stopped short, if it did. The record being
/// written when it stopped is dropped (it may be a rename missing its second
/// path, or a count missing a digit), and everything derived from the records
/// is then a lower bound that the payload says is one.
fn parse_commit_show(
    stdout: &str,
    cut: Option<&Incomplete>,
) -> Result<CommitDetails, CommandError> {
    let mut parts = stdout.splitn(COMMIT_SHOW_FIELDS + 1, '\0');
    let fields: Vec<&str> = parts.by_ref().take(COMMIT_SHOW_FIELDS).collect();
    if fields.len() < COMMIT_SHOW_FIELDS {
        return Err(match cut {
            Some(why) => format!(
                "Commit metadata was cut short: git output {}",
                why.describe()
            )
            .into(),
            None => "Failed to parse commit metadata format".into(),
        });
    }
    // The terminator after the body is followed by the newline that separates
    // the message from the diff; it belongs to neither.
    let records = parts.next().unwrap_or("");
    let records = records.trim_prefix('\n');
    let records = if cut.is_some() {
        drop_partial_numstat_tail(records)
    } else {
        records
    };
    let body = fields[9].trim().to_string();
    let mut changed_files = parse_numstat_files(records);
    // Summed over the full list, before the cap below cuts it: summing the
    // truncated slice would understate a huge commit's churn silently.
    let total_additions = changed_files.iter().map(|f| f.additions).sum();
    let total_deletions = changed_files.iter().map(|f| f.deletions).sum();
    let files_total = changed_files.len();
    let over_file_cap = files_total > MAX_COMMIT_FILES;
    if over_file_cap {
        changed_files.truncate(MAX_COMMIT_FILES);
    }
    Ok(CommitDetails {
        id: fields[0].to_string(),
        parent_ids: if fields[1].is_empty() {
            Vec::new()
        } else {
            fields[1].split_whitespace().map(String::from).collect()
        },
        author_name: fields[2].to_string(),
        author_email: fields[3].to_string(),
        author_date: fields[4].to_string(),
        committer_name: fields[5].to_string(),
        committer_email: fields[6].to_string(),
        committer_date: fields[7].to_string(),
        summary: fields[8].to_string(),
        co_authors: parse_co_authors(&body),
        body,
        changed_files,
        total_additions,
        total_deletions,
        // A count taken from a cut stream would be a floor presented as the
        // commit's size, so it is only offered when git was read to the end.
        files_total_count: (over_file_cap && cut.is_none()).then_some(files_total),
        files_list_truncated: over_file_cap || cut.is_some(),
        numstat_truncation_reason: cut.map(|why| format!("git output {}", why.describe())),
    })
}

/// `records` up to, not including, the last numstat record: the one a cut
/// stream may have ended inside. Nothing at all when no record began.
fn drop_partial_numstat_tail(records: &str) -> &str {
    let mut offset = 0;
    let mut last_header = None;
    for token in records.split('\0') {
        if is_numstat_header(token) {
            last_header = Some(offset);
        }
        offset += token.len() + 1;
    }
    last_header.map_or("", |start| &records[..start])
}

fn parse_co_authors(body: &str) -> Vec<String> {
    const PREFIX: &str = "co-authored-by:";
    let mut authors = Vec::new();
    for line in body.lines() {
        let trimmed = line.trim();
        // Split on a checked boundary: commit bodies are arbitrary UTF-8, and
        // indexing a &str at PREFIX.len() panics whenever that byte lands
        // inside a multi-byte character (an em dash near column 14, say).
        // A short line and a mid-character split both yield None here.
        let Some((head, value)) = trimmed.split_at_checked(PREFIX.len()) else {
            continue;
        };
        if !head.eq_ignore_ascii_case(PREFIX) {
            continue;
        }
        let value = value.trim();
        if !value.is_empty() {
            authors.push(value.to_string());
        }
    }
    authors
}

fn record_lang(
    lang_counts: &mut HashMap<&'static str, (usize, usize, &'static str, &'static str)>,
    lang_info: LanguageInfo,
    code_lines: usize,
) {
    let entry = lang_counts.entry(lang_info.name).or_insert((
        0,
        0,
        lang_info.color_hex,
        lang_info.category,
    ));
    entry.0 += code_lines;
    entry.1 += 1;
}

/// The files a language scan counts: tracked and untracked-not-ignored, minus
/// vendored, generated and non-text kinds.
///
/// Vendored and generated are decided by the path's `linguist-vendored` and
/// `linguist-generated` attributes where the repository sets them, and by the
/// built-in directory and file-name rules where it does not, as Linguist does.
/// Git can list one conflicted path in several index stages; the listing is
/// deduplicated, and each path keeps its exact bytes for disk access, since
/// normalization is only for classification.
fn language_candidates(repo: &Path) -> Result<Vec<(String, LanguageInfo)>, CommandError> {
    let stdout = git_text(
        repo,
        &[
            "ls-files",
            "-z",
            "--cached",
            "--others",
            "--exclude-standard",
        ],
    )?;
    let paths = parse_ls_files_entries(&stdout);
    let attrs = linguist_attributes(repo, &paths)?;
    let mut candidates = Vec::with_capacity(paths.len());
    for rel_path in paths {
        let path_attrs = attrs.get(&rel_path).copied().unwrap_or_default();
        let lang_info = LanguageDetector::detect_from_path(&rel_path);
        if LanguageDetector::should_count_for_stats_with(&rel_path, &lang_info, path_attrs) {
            candidates.push((rel_path, lang_info));
        }
    }
    Ok(candidates)
}

/// Every path's Linguist attributes from one `git check-attr --stdin` run;
/// paths with neither attribute specified are left out.
///
/// A failure here fails the scan rather than counting without the
/// attributes: a total that silently includes trees the repository marked as
/// vendored is a wrong number presented as a right one.
fn linguist_attributes(
    repo: &Path,
    paths: &[String],
) -> Result<HashMap<String, crate::analyzer::LinguistAttrs>, CommandError> {
    let mut attrs: HashMap<String, crate::analyzer::LinguistAttrs> = HashMap::new();
    if paths.is_empty() {
        return Ok(attrs);
    }
    let mut input = Vec::with_capacity(paths.iter().map(|p| p.len() + 1).sum());
    for path in paths {
        input.extend_from_slice(path.as_bytes());
        input.push(0);
    }
    let output = git_cli::git_with_stdin(
        repo,
        &[
            "check-attr",
            "-z",
            "--stdin",
            "linguist-vendored",
            "linguist-generated",
        ],
        &input,
    )?;
    // `-z` output is `<path> NUL <attribute> NUL <value> NUL`, per attribute.
    let mut fields = output.split(|&b| b == 0);
    while let (Some(path), Some(attribute), Some(value)) =
        (fields.next(), fields.next(), fields.next())
    {
        let Some(value) =
            crate::analyzer::LinguistAttrs::parse_value(&String::from_utf8_lossy(value))
        else {
            continue;
        };
        let entry = attrs
            .entry(String::from_utf8_lossy(path).into_owned())
            .or_default();
        match attribute {
            b"linguist-vendored" => entry.vendored = Some(value),
            b"linguist-generated" => entry.generated = Some(value),
            _ => {}
        }
    }
    Ok(attrs)
}

/// What one scanned file adds to the language report.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum FileTally {
    /// Read, and not counted: binary, or classified out of the statistics.
    Skipped,
    Counted {
        lang: LanguageInfo,
        code_lines: usize,
    },
}

/// One candidate's fate in a scan.
enum ScanOutcome {
    /// Unchanged since the last scan; its remembered tally, unread.
    Remembered(FileTally),
    /// Read now. `remember` is set when the file has been still long enough
    /// that a later change must change its identity.
    Read {
        tally: FileTally,
        remember: Option<lang_cache::Entry>,
    },
    /// Could not be read safely: escapes the repository, vanished, is not a
    /// regular file, or is text past the size cap. The report is incomplete.
    Unreadable,
}

/// A file's identity for the language cache: what a write must change.
///
/// The ctime is what makes this hold against tools that restore an mtime
/// (`cp -p`, `rsync -t`, `touch -r`): no user-level call can set it, and any
/// write, chmod or rename moves it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct ScanIdentity {
    len: u64,
    inode: u64,
    modified: Option<SystemTime>,
    changed: Option<SystemTime>,
}

impl ScanIdentity {
    fn of(meta: &std::fs::Metadata) -> Self {
        #[cfg(unix)]
        let (inode, changed) = {
            use std::os::unix::fs::MetadataExt;
            let changed = u64::try_from(meta.ctime())
                .ok()
                .and_then(|secs| u32::try_from(meta.ctime_nsec()).ok().map(|ns| (secs, ns)))
                .map(|(secs, ns)| UNIX_EPOCH + Duration::new(secs, ns));
            (meta.ino(), changed)
        };
        // Windows' creation time is a nonzero stand-in here; a write does not
        // move it, so it is not a change stamp. [`ScanIdentity::of_path`]
        // replaces it with NTFS's `ChangeTime`.
        #[cfg(windows)]
        let (inode, changed) = {
            use std::os::windows::fs::MetadataExt;
            (meta.creation_time(), None)
        };
        #[cfg(all(not(unix), not(windows)))]
        let (inode, changed) = (0, None);
        Self {
            len: meta.len(),
            inode,
            modified: meta.modified().ok(),
            changed,
        }
    }

    /// [`Self::of`] for a file at `path`. Windows has no ctime in `Metadata`, so
    /// the change stamp is read from the file; when it cannot be, the identity
    /// is zero and the file is never remembered, because an mtime and a size
    /// alone do not show a same-size rewrite that put the old mtime back.
    fn of_path(path: &Path, meta: &std::fs::Metadata) -> Self {
        #[cfg(windows)]
        {
            use std::os::windows::fs::OpenOptionsExt;
            let mut identity = Self::of(meta);
            // FILE_READ_ATTRIBUTES, shared with every other handle, and no
            // reparse point followed.
            let changed = std::fs::OpenOptions::new()
                .access_mode(0x80)
                .share_mode(7)
                .custom_flags(0x0020_0000)
                .open(path)
                .and_then(|file| crate::fs_entry::windows_change_time(&file));
            match changed {
                Ok(changed) => identity.changed = Some(changed),
                Err(_) => identity.inode = 0,
            }
            identity
        }
        #[cfg(not(windows))]
        {
            let _ = path;
            Self::of(meta)
        }
    }

    /// The later of the mtime and the ctime; `None` when the mtime is
    /// unknown, which never lets the file be remembered.
    fn newest(&self) -> Option<SystemTime> {
        let modified = self.modified?;
        Some(
            self.changed
                .map_or(modified, |changed| changed.max(modified)),
        )
    }
}

/// Resolves each directory a scan reads from once, through
/// [`sandbox_join_canonical`], instead of re-resolving every component of
/// every file's path: one `lstat` + `realpath` per directory per scan, not
/// per file. A file is then opened as `<resolved dir>/<name>` with
/// `O_NOFOLLOW`, so the only component left unresolved cannot be a link.
struct ScanSandbox<'a> {
    repo: &'a Path,
    dirs: Mutex<HashMap<String, Option<std::sync::Arc<Path>>>>,
}

impl<'a> ScanSandbox<'a> {
    fn new(repo: &'a Path) -> Self {
        Self {
            repo,
            dirs: Mutex::new(HashMap::new()),
        }
    }

    /// `rel_dir` resolved inside the repository, or `None` when it escapes
    /// it through a link or cannot be resolved. `""` is the root.
    fn dir(&self, rel_dir: &str) -> Option<std::sync::Arc<Path>> {
        if let Some(known) = self
            .dirs
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(rel_dir)
        {
            return known.clone();
        }
        // Resolved outside the lock: two workers may both resolve one
        // directory, and they reach the same answer.
        let resolved = if rel_dir.is_empty() {
            self.repo.canonicalize().ok()
        } else {
            sandbox_join_canonical(self.repo, rel_dir).ok()
        }
        .map(std::sync::Arc::<Path>::from);
        self.dirs
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(rel_dir.to_string(), resolved.clone());
        resolved
    }
}

/// Scans `selected` on up to [`LANG_SCAN_WORKERS`] threads. The result is in
/// `selected`'s order; `None` marks a file the deadline stopped the scan
/// before reaching.
fn scan_language_files(
    repo: &Path,
    selected: &[(String, LanguageInfo)],
    previous: &lang_cache::RepoMap,
    started: Instant,
    deadline: Option<Duration>,
) -> Vec<Option<ScanOutcome>> {
    use std::sync::atomic::{AtomicUsize, Ordering};
    let sandbox = ScanSandbox::new(repo);
    let next = AtomicUsize::new(0);
    let work = || {
        let mut done = Vec::new();
        while !deadline.is_some_and(|limit| started.elapsed() >= limit) {
            let index = next.fetch_add(1, Ordering::Relaxed);
            let Some((rel_path, path_info)) = selected.get(index) else {
                break;
            };
            done.push((index, scan_one(&sandbox, rel_path, *path_info, previous)));
        }
        done
    };
    let workers = std::thread::available_parallelism()
        .map_or(1, std::num::NonZeroUsize::get)
        .min(LANG_SCAN_WORKERS)
        .min(selected.len());
    let batches: Vec<Vec<(usize, ScanOutcome)>> = std::thread::scope(|scope| {
        // The caller is one of the workers. A helper the host refuses to
        // start only means fewer of them: the shared counter hands its share
        // to the threads that did start.
        let helpers: Vec<_> = (1..workers)
            .filter_map(|_| {
                std::thread::Builder::new()
                    .name("gitpulse-lang-scan".into())
                    .spawn_scoped(scope, work)
                    .ok()
            })
            .collect();
        let mut batches = vec![work()];
        for helper in helpers {
            batches.push(
                helper
                    .join()
                    .unwrap_or_else(|panic| std::panic::resume_unwind(panic)),
            );
        }
        batches
    });
    let mut outcomes: Vec<Option<ScanOutcome>> = std::iter::repeat_with(|| None)
        .take(selected.len())
        .collect();
    for (index, outcome) in batches.into_iter().flatten() {
        outcomes[index] = Some(outcome);
    }
    outcomes
}

/// One candidate: answered from `previous` when its identity is unchanged,
/// read otherwise.
fn scan_one(
    sandbox: &ScanSandbox<'_>,
    rel_path: &str,
    path_info: LanguageInfo,
    previous: &lang_cache::RepoMap,
) -> ScanOutcome {
    // Lexical validation (absolute, `..`, NUL) is owned by sandbox_join.
    if sandbox_join(sandbox.repo, rel_path).is_err() {
        return ScanOutcome::Unreadable;
    }
    let (rel_dir, name) = rel_path.rsplit_once('/').unwrap_or(("", rel_path));
    let Some(dir) = sandbox.dir(rel_dir) else {
        return ScanOutcome::Unreadable;
    };
    let path = dir.join(name);
    let Ok(meta) = std::fs::symlink_metadata(&path) else {
        return ScanOutcome::Unreadable;
    };
    if meta.file_type().is_symlink() {
        // A link resolves whole, and one that leaves the repository is
        // refused. It is never remembered: its target can change while the
        // link itself does not.
        let Ok(target) = sandbox_join_canonical(sandbox.repo, rel_path) else {
            return ScanOutcome::Unreadable;
        };
        let Ok(target_meta) = std::fs::symlink_metadata(&target) else {
            return ScanOutcome::Unreadable;
        };
        if !target_meta.is_file() {
            return ScanOutcome::Unreadable;
        }
        #[cfg(test)]
        lang_probe::note_read(sandbox.repo);
        return match tally_file(&target, target_meta.len(), rel_path, path_info) {
            Some(tally) => ScanOutcome::Read {
                tally,
                remember: None,
            },
            None => ScanOutcome::Unreadable,
        };
    }
    // Checked before opening: a FIFO, socket or device is never opened.
    if !meta.is_file() {
        return ScanOutcome::Unreadable;
    }
    let identity = ScanIdentity::of_path(&path, &meta);
    if let Some(entry) = previous.get(rel_path) {
        if entry.identity == identity && entry.path_info == path_info {
            return ScanOutcome::Remembered(entry.tally);
        }
    }
    #[cfg(test)]
    lang_probe::note_read(sandbox.repo);
    match tally_file(&path, meta.len(), rel_path, path_info) {
        Some(tally) => ScanOutcome::Read {
            tally,
            remember: lang_cache::settled(&identity).then_some(lang_cache::Entry {
                identity,
                path_info,
                tally,
            }),
        },
        None => ScanOutcome::Unreadable,
    }
}

/// Reads and classifies one regular file `len` bytes long. `None` when it
/// cannot be read, or is text past [`LANG_MAX_FILE_BYTES`] and so cannot be
/// counted.
///
/// A file past the cap is read only as far as [`LanguageDetector::looks_binary`]
/// looks: a binary one is skipped exactly as a whole read would skip it.
fn tally_file(path: &Path, len: u64, rel_path: &str, path_info: LanguageInfo) -> Option<FileTally> {
    let oversized = len > LANG_MAX_FILE_BYTES;
    let limit = if oversized {
        LanguageDetector::BINARY_PROBE_BYTES as u64
    } else {
        LANG_MAX_FILE_BYTES + 1
    };
    let bytes = read_file_prefix(path, limit, len).ok()?;
    if LanguageDetector::looks_binary(&bytes) && !path_info.is_programming() {
        return Some(FileTally::Skipped);
    }
    // Grown past the cap since it was measured, or past it all along.
    if oversized || bytes.len() as u64 > LANG_MAX_FILE_BYTES {
        return None;
    }
    let lang_info = LanguageDetector::detect_from_bytes(rel_path, &bytes);
    // The path rules already admitted this file; only its kind, which the
    // bytes can change (a PNG named `.txt`), is left to decide.
    if !LanguageDetector::is_countable_kind(&lang_info) {
        return Some(FileTally::Skipped);
    }
    let content = String::from_utf8_lossy(&bytes);
    // Language-aware: block comments, docstrings and string literals all
    // change what counts as code, and this sum IS the repository's headline
    // LOC number.
    let loc = LocCounter::count_for_language(&content, lang_info.name);
    Some(FileTally::Counted {
        lang: lang_info,
        code_lines: loc.code_lines,
    })
}

/// Up to `limit` bytes of the regular file at `path`, which measured `len`
/// bytes. Opened without following a link at any component (the parent chain
/// is pinned, so a directory swapped for a link after the caller resolved the
/// path is refused) and without blocking (a FIFO
/// swapped in after the caller's `lstat` cannot hang the read), and refused
/// unless the open handle is a regular file. The buffer is sized from `len`
/// so an unchanged file takes one read and one end-of-file read: `open`,
/// `fstat`, two `read`s and `close`.
fn read_file_prefix(path: &Path, limit: u64, len: u64) -> std::io::Result<Vec<u8>> {
    let mut file = crate::fs_entry::open_nofollow_pinned(path)?;
    if !file.metadata()?.is_file() {
        return Err(std::io::Error::other("not a regular file"));
    }
    let limit = usize::try_from(limit).unwrap_or(usize::MAX);
    let first = usize::try_from(len.saturating_add(1))
        .unwrap_or(usize::MAX)
        .clamp(1, limit.max(1));
    let mut bytes = vec![0u8; first];
    let mut filled = 0;
    loop {
        if filled == bytes.len() {
            if bytes.len() >= limit {
                break;
            }
            bytes.resize(bytes.len().saturating_mul(2).min(limit), 0);
        }
        match file.read(&mut bytes[filled..]) {
            Ok(0) => break,
            Ok(n) => filled += n,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
            Err(e) => return Err(e),
        }
    }
    bytes.truncate(filled);
    Ok(bytes)
}

/// Per-file results of the language scan, so a rescan reads only what
/// changed.
///
/// Keyed by path and checked against [`ScanIdentity`] rather than keyed by
/// blob id: an identity answers for tracked, modified and untracked files
/// alike from one `lstat`, where a blob id needs git to vouch, per scan, that
/// the working-tree file still matches the index, and a content-keyed entry
/// poisoned by a write racing the read would be served to every worktree.
///
/// Bounded twice over: a repository's map holds at most the files one scan
/// can select (it is pruned to them after every complete pass, and refused
/// whole if it ever outgrows twice that), and at most `MAX_REPOS`
/// repositories are remembered, the least recently scanned going first.
/// Nothing here is a source of truth: a miss is always recomputed from the
/// file.
mod lang_cache {
    use super::{
        FileTally, HashMap, LanguageInfo, Mutex, OnceLock, PoisonError, ScanIdentity,
        LANG_STATS_MAX_FILES,
    };
    use std::path::PathBuf;
    use std::time::{Duration, SystemTime};

    pub(super) const MAX_REPOS: usize = 8;
    const MAX_FILES_PER_REPO: usize = 2 * LANG_STATS_MAX_FILES;
    /// A file changed this recently is not remembered: a second write inside
    /// one timestamp tick (a second on HFS+, two on FAT) would leave its
    /// identity unchanged. Git applies the same "racily clean" rule to its
    /// own index.
    pub(super) const RACY_WINDOW: Duration = Duration::from_secs(2);

    #[derive(Clone, Debug)]
    pub(super) struct Entry {
        pub identity: ScanIdentity,
        /// The path-based classification the tally was computed under.
        pub path_info: LanguageInfo,
        pub tally: FileTally,
    }

    pub(super) type RepoMap = HashMap<String, Entry>;

    #[derive(Default)]
    struct Store {
        /// Least recently scanned first.
        order: Vec<PathBuf>,
        repos: HashMap<PathBuf, RepoMap>,
    }

    fn store() -> &'static Mutex<Store> {
        static STORE: OnceLock<Mutex<Store>> = OnceLock::new();
        STORE.get_or_init(|| Mutex::new(Store::default()))
    }

    /// Whether `identity` is old enough that a later write must change it.
    pub(super) fn settled(identity: &ScanIdentity) -> bool {
        identity.inode != 0
            && identity.newest().is_some_and(|newest| {
                SystemTime::now()
                    .duration_since(newest)
                    .is_ok_and(|age| age >= RACY_WINDOW)
            })
    }

    /// Takes `repo`'s map out of the store so the scan holds no lock while it
    /// reads files. A concurrent scan of the same repository starts empty.
    pub(super) fn take(repo: &PathBuf) -> RepoMap {
        let mut store = store().lock().unwrap_or_else(PoisonError::into_inner);
        store.order.retain(|key| key != repo);
        store.repos.remove(repo).unwrap_or_default()
    }

    pub(super) fn put(repo: PathBuf, map: RepoMap) {
        if map.is_empty() || map.len() > MAX_FILES_PER_REPO {
            return;
        }
        let mut store = store().lock().unwrap_or_else(PoisonError::into_inner);
        store.order.retain(|key| *key != repo);
        store.order.push(repo.clone());
        store.repos.insert(repo, map);
        while store.order.len() > MAX_REPOS {
            let oldest = store.order.remove(0);
            store.repos.remove(&oldest);
        }
    }

    /// Forgets one repository, as a restart would.
    #[cfg(test)]
    pub(super) fn forget(repo: &std::path::Path) {
        let key = repo.canonicalize().unwrap_or_else(|_| repo.to_path_buf());
        take(&key);
    }

    #[cfg(test)]
    pub(super) fn tracked_repos() -> usize {
        store()
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .repos
            .len()
    }
}

/// What the language scan did, per repository, for the tests that count it.
/// Keyed by repository rather than by thread because the scan reads on worker
/// threads and the test harness runs tests side by side in one process.
#[cfg(test)]
mod lang_probe {
    use super::{HashMap, Mutex, Path, PoisonError};
    use std::path::PathBuf;

    #[derive(Default)]
    struct Counts {
        scans: usize,
        reads: usize,
    }

    static COUNTS: Mutex<Option<HashMap<PathBuf, Counts>>> = Mutex::new(None);

    fn key(repo: &Path) -> PathBuf {
        repo.canonicalize().unwrap_or_else(|_| repo.to_path_buf())
    }

    fn with(repo: &Path, f: impl FnOnce(&mut Counts)) {
        let mut guard = COUNTS.lock().unwrap_or_else(PoisonError::into_inner);
        f(guard
            .get_or_insert_with(HashMap::new)
            .entry(key(repo))
            .or_default());
    }

    pub(super) fn note_scan(repo: &Path) {
        with(repo, |c| c.scans += 1);
    }

    pub(super) fn note_read(repo: &Path) {
        with(repo, |c| c.reads += 1);
    }

    /// Scans started on `repo` so far.
    pub(super) fn scans_of(repo: &Path) -> usize {
        let mut n = 0;
        with(repo, |c| n = c.scans);
        n
    }

    /// Files the scan has opened and read in `repo` so far.
    pub(super) fn reads_of(repo: &Path) -> usize {
        let mut n = 0;
        with(repo, |c| n = c.reads);
        n
    }
}

/// Constructs a [`FileBlob`] from raw file bytes using the same language,
/// image/SVG, binary, UTF-8, and line-ending classification shared by
/// repository and plain-folder file reads.
pub(crate) fn build_file_blob(
    file_path: &str,
    bytes: &[u8],
    disk_base: Option<String>,
) -> FileBlob {
    let lang = LanguageDetector::detect_from_bytes(file_path, bytes);
    let has_nul = bytes.contains(&0);
    let is_image_lang = lang.name == "Image";
    let mime = if is_image_lang {
        mime_from_path(file_path)
    } else {
        "application/octet-stream".into()
    };
    let is_svg = mime == "image/svg+xml";
    let is_image = if is_svg { !has_nul } else { is_image_lang };
    let is_binary = if is_svg {
        has_nul
    } else {
        is_image_lang || has_nul
    };

    FileBlob {
        path: file_path.to_string(),
        is_binary,
        is_image,
        mime,
        text: if is_binary {
            None
        } else {
            Some(String::from_utf8_lossy(bytes).into_owned())
        },
        base64: if is_binary {
            Some(b64_encode(bytes))
        } else {
            None
        },
        invalid_utf8_bytes: if is_binary {
            0
        } else {
            text_shape::invalid_utf8_bytes(bytes)
        },
        eol: (!is_binary).then(|| text_shape::line_ending(bytes)),
        disk_base,
    }
}

fn mime_from_path(path: &str) -> String {
    match Path::new(path)
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_lowercase()
        .as_str()
    {
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "svg" => "image/svg+xml",
        "bmp" => "image/bmp",
        _ => "application/octet-stream",
    }
    .to_string()
}

fn b64_encode(bytes: &[u8]) -> String {
    const TABLE: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let capacity = 4 * bytes.len().div_ceil(3);
    let mut out = String::with_capacity(capacity);
    let mut i = 0;
    while i < bytes.len() {
        let b0 = bytes[i];
        let b1 = if i + 1 < bytes.len() { bytes[i + 1] } else { 0 };
        let b2 = if i + 2 < bytes.len() { bytes[i + 2] } else { 0 };
        let triple = ((b0 as u32) << 16) | ((b1 as u32) << 8) | b2 as u32;
        out.push(TABLE[((triple >> 18) & 63) as usize] as char);
        out.push(TABLE[((triple >> 12) & 63) as usize] as char);
        if i + 1 < bytes.len() {
            out.push(TABLE[((triple >> 6) & 63) as usize] as char);
        } else {
            out.push('=');
        }
        if i + 2 < bytes.len() {
            out.push(TABLE[(triple & 63) as usize] as char);
        } else {
            out.push('=');
        }
        i += 3;
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::procguard::LockedSpawn;

    /// [`ref_cache::eager`] for a test that counts on an answer being kept,
    /// with the ownership deadline lifted so a loaded machine cannot cut a
    /// report short and make it unkeepable (see [`UNHURRIED`]).
    fn eager_unhurried<T>(body: impl FnOnce() -> T) -> T {
        ref_cache::eager(|| unhurried(body))
    }

    /// `body` with every wall-clock bound on this thread lifted (see
    /// [`UNHURRIED`]): for a test whose claim is about the answer a complete
    /// call gives, not about how fast the machine made it. A test of a bound
    /// itself sets that one with [`with_deadline`] instead.
    ///
    /// It also holds the environment lock for `body`. A kept or carried answer
    /// is stamped with the git config and home it was measured under, so a
    /// neighbour that rebinds `HOME` or `GIT_CONFIG_GLOBAL` (the user-level
    /// mailmap test) between two calls makes the second miss the first's answer,
    /// or reads a mailmap the test never wrote. Holding the lock keeps every
    /// such neighbour out until `body` is done. Take `retention()` before this,
    /// never after.
    fn unhurried<T>(body: impl FnOnce() -> T) -> T {
        let _stable_env = crate::test_support::env::env_serial();
        unbounded(body)
    }

    /// [`unhurried`] without the environment lock, for a body that runs on
    /// several threads at once: the lock would serialize them, and the test is
    /// about what they do concurrently.
    fn unbounded<T>(body: impl FnOnce() -> T) -> T {
        with_deadline(Bound::Ownership, UNHURRIED, || {
            with_deadline(Bound::BranchStats, UNHURRIED, || {
                with_deadline(Bound::LangStats, UNHURRIED, body)
            })
        })
    }

    /// Each wall-clock bound is one shipped constant that a test replaces on
    /// its own thread through [`with_deadline`], and that nothing else touches:
    /// the replacement reaches the public entry point, ends with the closure,
    /// and never leaks to another bound.
    #[test]
    fn a_test_replaces_each_wall_clock_bound_on_its_own_thread_only() {
        // The whole test reads git config through the process environment: a
        // neighbour that binds `HOME` writes its `.gitconfig` under this lock,
        // and a call outside it can read the file half written ("bad config
        // line 1") or the answer it kept under another home. Reentrant, so
        // `unhurried` and `capped_then_rest` below take it again.
        let _stable_env = crate::test_support::env::env_serial();
        // The shipped values, as literals: changing one is a product decision,
        // not a test edit, and comparing a constant with itself would pass.
        assert_eq!(LANG_STATS_DEADLINE, Duration::from_secs(10));
        assert_eq!(OWNERSHIP_DEADLINE, Duration::from_secs(10));
        assert_eq!(BRANCH_STATS_CALL_BUDGET, Duration::from_secs(5));
        assert_eq!(lang_stats_deadline(), Duration::from_secs(10));
        assert_eq!(ownership_deadline(), Duration::from_secs(10));
        assert_eq!(
            deadline_for(Bound::BranchStats, BRANCH_STATS_CALL_BUDGET),
            Duration::from_secs(5)
        );

        let dir = tempfile::TempDir::new().unwrap();
        init_stats_repo(dir.path());
        let path = dir.path().to_str().unwrap();
        let cut = with_deadline(Bound::LangStats, Duration::ZERO, || {
            assert_eq!(lang_stats_deadline(), Duration::ZERO);
            assert_eq!(
                ownership_deadline(),
                OWNERSHIP_DEADLINE,
                "other bounds stay"
            );
            let elsewhere = std::thread::spawn(lang_stats_deadline).join().unwrap();
            assert_eq!(elsewhere, LANG_STATS_DEADLINE, "another thread keeps it");
            GitReader::get_repo_language_stats(path).expect("cut")
        });
        assert!(cut.truncated, "a spent bound reaches the scan: {cut:?}");
        assert_eq!(lang_stats_deadline(), LANG_STATS_DEADLINE, "restored");
        let whole = unhurried(|| GitReader::get_repo_language_stats(path).expect("whole"));
        assert!(!whole.truncated, "{whole:?}");

        let repo = init_repo_with_remotes(&[], "main");
        let root = repo.path().canonicalize().unwrap();
        for n in 0..2 {
            git_in(
                &root,
                &["checkout", "-q", "-b", &format!("topic-{n}"), "main"],
            );
            git_in(
                &root,
                &["commit", "-q", "--allow-empty", "-m", &format!("t{n}")],
            );
        }
        git_in(&root, &["checkout", "-q", "main"]);
        let path = root.to_str().unwrap();
        let (capped, rest) = capped_then_rest(path, || {});
        assert_eq!(
            (capped.computed, capped.capped),
            (1, true),
            "a spent bound reaches branch_stats, which still makes progress"
        );
        assert_eq!((rest.computed, rest.cached, rest.capped), (1, 1, false));
    }

    /// `branch_stats` once with its time bound spent (it still measures the
    /// first branch and keeps that answer), then once without a bound, which
    /// must find the kept answer. `between` runs after the first call.
    ///
    /// Both calls run under one hold of the environment lock: a kept answer is
    /// stamped with the git config and home it was measured under, and the
    /// capped call reads that stamp before and after measuring. A neighbour
    /// that rebinds `HOME` or `XDG_CONFIG_HOME` during the capped call makes
    /// the two reads differ, `keep` correctly stores nothing, and the second
    /// call measures again.
    fn capped_then_rest(
        path: &str,
        between: impl FnOnce(),
    ) -> (BranchStatsReport, BranchStatsReport) {
        let _stable_env = crate::test_support::env::env_serial();
        let capped = with_deadline(Bound::BranchStats, Duration::ZERO, || {
            GitReader::branch_stats(path).expect("capped")
        });
        between();
        let rest = unhurried(|| GitReader::branch_stats(path).expect("rest"));
        (capped, rest)
    }

    /// A neighbour that rebinds `HOME` and `XDG_CONFIG_HOME` to a directory
    /// holding a real global attributes file (the inputs the churn fingerprint
    /// reads from the process environment; the config itself is read through
    /// a cache and does not move at once), at the moment the capped call is between measuring and
    /// keeping, cannot do it: the call holds the environment lock, so the
    /// neighbour waits and the kept answer is found. Without the lock the
    /// rebind lands in that window, `keep` stores nothing, and `rest` measures
    /// the branch again.
    #[test]
    fn a_neighbour_rebinding_the_home_cannot_unkeep_the_capped_calls_answer() {
        use crate::test_support::env::{bind_env, env_serial};
        use std::sync::mpsc;

        let repo = init_repo_with_remotes(&[], "main");
        let root = repo.path().canonicalize().unwrap();
        for n in 0..2 {
            git_in(
                &root,
                &["checkout", "-q", "-b", &format!("topic-{n}"), "main"],
            );
            git_in(
                &root,
                &["commit", "-q", "--allow-empty", "-m", &format!("t{n}")],
            );
        }
        git_in(&root, &["checkout", "-q", "main"]);
        let path = root.to_str().unwrap();

        let rebound = tempfile::TempDir::new().unwrap();
        std::fs::create_dir_all(rebound.path().join("git")).unwrap();
        std::fs::write(rebound.path().join("git").join("attributes"), "* -diff\n").unwrap();
        let xdg = rebound.path().to_path_buf();

        let (go_tx, go_rx) = mpsc::channel::<()>();
        let (rebound_tx, rebound_rx) = mpsc::channel::<()>();
        let (release_tx, release_rx) = mpsc::channel::<()>();
        let neighbour = std::thread::spawn(move || {
            go_rx.recv().unwrap();
            let serial = env_serial();
            let _binding = bind_env(&serial)
                .set("XDG_CONFIG_HOME", &xdg)
                .set("HOME", &xdg);
            let _ = rebound_tx.send(());
            let _ = release_rx.recv();
        });

        let mut fired = false;
        let (capped, rest) = churn_store::with_before_keep(
            move || {
                // Only the capped call's `keep` is the window under test.
                if std::mem::replace(&mut fired, true) {
                    return;
                }
                go_tx.send(()).unwrap();
                // Returns at once when the neighbour got in; with the lock held
                // it never does, so this wait only ends by running out. It
                // bounds how long the test waits for a neighbour that cannot
                // move; it is not a claim about how fast anything is.
                let _ = rebound_rx.recv_timeout(Duration::from_millis(1500));
            },
            || {
                capped_then_rest(path, || {
                    let _ = release_tx.send(());
                })
            },
        );
        neighbour.join().unwrap();
        assert_eq!((capped.computed, capped.capped), (1, true));
        assert_eq!(
            (rest.computed, rest.cached, rest.capped),
            (1, 1, false),
            "the capped call's answer was not kept: its inputs moved under it"
        );
    }

    #[test]
    fn pinned_git_config_disables_fsmonitor() {
        assert!(
            crate::engine::git_cli::PINNED_GIT_CONFIG.contains(&"core.fsmonitor=false"),
            "PINNED_GIT_CONFIG must pin core.fsmonitor=false: {:?}",
            crate::engine::git_cli::PINNED_GIT_CONFIG
        );
    }

    /// A prefix must carry a reason, and the reason must be the shared one.
    ///
    /// Every surface that tells a user their diff is incomplete — the viewer's
    /// banner, the AI explanation's warning — renders this string. If the two
    /// truncation paths (cut in-process at the budget, cut by the engine) ever
    /// phrase it themselves, one of them will describe a cause it does not
    /// know, which is the defect this field exists to close.
    #[test]
    fn a_truncated_diff_carries_the_shared_reason_and_a_whole_one_carries_none() {
        let whole = GitReader::diff_payload("diff --git a/a b/a\n+x\n".to_string());
        assert!(!whole.truncated);
        assert_eq!(
            whole.truncation_reason, None,
            "a complete diff must not offer an explanation for being cut"
        );

        let huge = "x".repeat(budget::MAX_DIFF_BYTES + 4096);
        let cut = GitReader::diff_payload(huge);
        assert!(cut.truncated, "past the budget the text is a prefix");
        assert_eq!(
            cut.truncation_reason,
            Some(Incomplete::OverCap(budget::MAX_DIFF_BYTES).describe()),
            "the in-process cut must speak with the engine's own vocabulary"
        );
        let reason = cut.truncation_reason.expect("just asserted");
        assert!(
            reason.contains("exceeded"),
            "an over-budget diff says so: {reason}"
        );
        assert!(
            !reason.contains("could not be read"),
            "and must not claim the read failed: {reason}"
        );
    }

    fn init_stats_repo(dir: &std::path::Path) {
        let output = std::process::Command::new("git")
            .args(["init", "-b", "main"])
            .current_dir(dir)
            .output_locked()
            .expect("git init");
        assert!(output.status.success());
        let rs = dir.join("app.rs");
        std::fs::write(&rs, "fn main() {}\n").expect("write file");
        let output = std::process::Command::new("git")
            .args(["add", "."])
            .current_dir(dir)
            .output_locked()
            .expect("git add");
        assert!(output.status.success());
        crate::test_support::trust_repo(dir);
    }

    /// The language scan must report honestly when it stopped early: a
    /// zero deadline reads nothing, and the report must say truncated
    /// rather than presenting an empty scan as complete coverage.
    #[test]
    fn language_stats_report_truncates_honestly_under_a_zero_deadline() {
        let dir = tempfile::TempDir::new().unwrap();
        init_stats_repo(dir.path());
        let report = GitReader::get_repo_language_stats_bounded(
            dir.path().to_str().unwrap(),
            Some(Duration::ZERO),
        )
        .expect("report");
        assert_eq!(report.scanned_files, 0);
        assert!(
            report.candidate_files >= 1,
            "the seeded .rs file is a candidate"
        );
        assert!(report.truncated, "a scan that read nothing is truncated");
    }

    /// Longer than the window inside which a just-changed file is not
    /// remembered, so a fixture written before it is eligible for the cache.
    const SETTLE: Duration = Duration::from_millis(2_200);

    fn run_git_in(dir: &std::path::Path, args: &[&str]) {
        let output = std::process::Command::new("git")
            .args(args)
            .current_dir(dir)
            .output_locked()
            .expect("git");
        assert!(output.status.success(), "git {args:?}: {output:?}");
    }

    /// A repository of `files` source files in nested directories, a few
    /// untracked, binary and markdown ones among them.
    fn churn_repo(dir: &std::path::Path, files: usize) {
        init_stats_repo(dir);
        for i in 0..files {
            let (name, body) = match i % 5 {
                0 => (
                    format!("f{i}.py"),
                    format!("# c\ndef f{i}():\n    return {i}\n"),
                ),
                1 => (format!("f{i}.md"), format!("# title {i}\n\ntext\n")),
                2 => (format!("f{i}.bin"), "\u{0}\u{1}\u{2}".repeat(10)),
                _ => (
                    format!("f{i}.rs"),
                    format!("/* b */\nfn f{i}() {{\n    let x = {i};\n}}\n"),
                ),
            };
            let path = churn_path(dir, &name, i);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, body).unwrap();
        }
        run_git_in(dir, &["add", "."]);
        // Untracked, and so counted by the scan's `--others`.
        std::fs::write(dir.join("untracked.rs"), "fn u() {}\n").unwrap();
    }

    fn churn_path(dir: &std::path::Path, name: &str, i: usize) -> std::path::PathBuf {
        dir.join(format!("pkg{}", i % 40))
            .join(format!("mod{}", i % 7))
            .join(name)
    }

    fn churn_rs(dir: &std::path::Path, i: usize) -> std::path::PathBuf {
        assert!(i % 5 >= 3, "index {i} is not a .rs file in the fixture");
        churn_path(dir, &format!("f{i}.rs"), i)
    }

    /// A rescan reads only the files that changed: none for an unchanged
    /// tree, exactly the edited one after a one-file edit. The old scan read
    /// every candidate on every call.
    #[test]
    fn language_stats_rescan_reads_only_what_changed() {
        let dir = tempfile::TempDir::new().unwrap();
        churn_repo(dir.path(), 3000);
        std::thread::sleep(SETTLE);
        let root = dir.path();
        let repo = root.to_str().unwrap();

        let before = lang_probe::reads_of(root);
        let first = GitReader::get_repo_language_stats_bounded(repo, None).unwrap();
        assert_eq!(
            lang_probe::reads_of(root) - before,
            first.candidate_files,
            "a cold scan reads every candidate"
        );
        assert!(!first.truncated);

        let before = lang_probe::reads_of(root);
        let second = GitReader::get_repo_language_stats_bounded(repo, None).unwrap();
        assert_eq!(
            lang_probe::reads_of(root) - before,
            0,
            "an unchanged tree must not be read again"
        );
        assert_eq!(
            serde_json::to_string(&first).unwrap(),
            serde_json::to_string(&second).unwrap()
        );

        std::fs::write(churn_rs(root, 3), "fn changed() {}\nfn again() {}\n").unwrap();
        std::thread::sleep(SETTLE);
        let before = lang_probe::reads_of(root);
        let third = GitReader::get_repo_language_stats_bounded(repo, None).unwrap();
        assert_eq!(
            lang_probe::reads_of(root) - before,
            1,
            "a one-file edit reads that file and nothing else"
        );
        assert_ne!(
            serde_json::to_string(&second).unwrap(),
            serde_json::to_string(&third).unwrap(),
            "the edit is reflected"
        );
    }

    /// Callers arriving while a scan runs share it instead of each starting
    /// their own read of the whole tree.
    #[test]
    fn concurrent_language_stats_calls_share_one_scan() {
        // The test thread holds the locks across spawn and join; the callers
        // must not take the environment lock themselves, or they would run one
        // after another and share nothing.
        let _kept = ref_cache::retention();
        let _stable_env = crate::test_support::env::env_serial();
        let dir = tempfile::TempDir::new().unwrap();
        churn_repo(dir.path(), 3000);
        let root = dir.path().to_path_buf();
        let started = lang_probe::scans_of(&root);
        let barrier = std::sync::Arc::new(std::sync::Barrier::new(8));
        let handles: Vec<_> = (0..8)
            .map(|_| {
                let (barrier, root) = (barrier.clone(), root.clone());
                std::thread::spawn(move || {
                    barrier.wait();
                    // Whichever caller leads runs the scan, so each lifts the
                    // bound: a scan the host cut short would be a different
                    // report from the one a second, uncut scan gives.
                    unbounded(|| {
                        GitReader::get_repo_language_stats(root.to_str().unwrap()).unwrap()
                    })
                })
            })
            .collect();
        let reports: Vec<String> = handles
            .into_iter()
            .map(|h| serde_json::to_string(&h.join().unwrap()).unwrap())
            .collect();
        let scans = lang_probe::scans_of(&root) - started;
        assert!(reports.windows(2).all(|pair| pair[0] == pair[1]));
        assert!(scans <= 2, "8 simultaneous callers started {scans} scans");
    }

    /// Vendored trees count for nothing, whether a directory name or a
    /// `.gitattributes` rule says so; `linguist-generated` is honoured; and an
    /// explicit `-linguist-vendored` brings a tree back.
    #[test]
    fn vendored_trees_and_linguist_attributes_contribute_no_lines() {
        let dir = tempfile::TempDir::new().unwrap();
        let root = dir.path();
        init_stats_repo(root); // app.rs: 1 line
        let files = [
            ("vendored/dep/src/lib.rs", "fn v() {}\n".repeat(50)),
            ("third_party/zlib/inflate.c", "int x;\n".repeat(50)),
            (
                "src-tauri/framework/tao/src/lib.rs",
                "fn t() {}\n".repeat(50),
            ),
            ("deps/big/lib.rs", "fn d() {}\n".repeat(50)),
            ("src/schema.rs", "fn g() {}\n".repeat(50)),
            ("vendor/ours/keep.rs", "fn k() {}\nfn k2() {}\n".to_string()),
            ("crates/framework/src/lib.rs", "fn f() {}\n".to_string()),
        ];
        for (path, body) in &files {
            let path = root.join(path);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, body).unwrap();
        }
        std::fs::write(
            root.join(".gitattributes"),
            "src-tauri/framework/** linguist-vendored\n\
             deps/** linguist-vendored\n\
             src/schema.rs linguist-generated\n\
             vendor/ours/** -linguist-vendored\n",
        )
        .unwrap();
        run_git_in(root, &["add", "."]);
        let report =
            GitReader::get_repo_language_stats_bounded(root.to_str().unwrap(), None).unwrap();
        let rust: usize = report
            .stats
            .iter()
            .filter(|s| s.language == "Rust")
            .map(|s| s.code_lines)
            .sum();
        assert_eq!(
            rust,
            1 + 2 + 1,
            "app.rs, vendor/ours/keep.rs, crates/framework"
        );
        assert!(
            report.stats.iter().all(|s| s.language != "C"),
            "third_party/ is vendored: {:?}",
            report.stats
        );
        assert!(!report.truncated);
    }

    /// The scan with nothing remembered: what every call used to be.
    fn fresh_language_stats(repo: &std::path::Path) -> String {
        lang_cache::forget(repo);
        let report = GitReader::get_repo_language_stats_bounded(repo.to_str().unwrap(), None)
            .expect("fresh");
        serde_json::to_string(&report).unwrap()
    }

    fn warm_language_stats(repo: &std::path::Path) -> String {
        let report =
            GitReader::get_repo_language_stats_bounded(repo.to_str().unwrap(), None).expect("warm");
        serde_json::to_string(&report).unwrap()
    }

    /// The remembered answer must be the fresh answer after every kind of
    /// churn: edits that change size, deletions, additions of tracked and
    /// untracked files, a source file turned binary, a regular file replaced
    /// by a symlink out of the repository, a rename, and a same-size rewrite
    /// that puts the old mtime back.
    #[test]
    fn language_stats_rescan_equals_a_fresh_scan_under_churn() {
        let dir = tempfile::TempDir::new().unwrap();
        churn_repo(dir.path(), 400);
        let root = dir.path();
        std::thread::sleep(SETTLE);
        assert_eq!(warm_language_stats(root), fresh_language_stats(root));
        assert_eq!(warm_language_stats(root), fresh_language_stats(root));

        let step = |label: &str, mutate: &dyn Fn()| {
            warm_language_stats(root);
            mutate();
            std::thread::sleep(SETTLE);
            assert_eq!(
                warm_language_stats(root),
                fresh_language_stats(root),
                "{label}"
            );
            // And the next warm pass off the rebuilt cache agrees too.
            assert_eq!(
                warm_language_stats(root),
                fresh_language_stats(root),
                "{label} (again)"
            );
        };
        step("grow a file", &|| {
            std::fs::write(churn_rs(root, 3), "fn a() {}\nfn b() {}\nfn c() {}\n").unwrap();
        });
        step("shrink a file", &|| {
            std::fs::write(churn_rs(root, 8), "").unwrap()
        });
        step("delete a file", &|| {
            std::fs::remove_file(churn_rs(root, 13)).unwrap()
        });
        step("add untracked files", &|| {
            std::fs::write(root.join("new1.rs"), "fn n1() {}\n").unwrap();
            std::fs::write(root.join("new2.py"), "x = 1\ny = 2\n").unwrap();
        });
        step("turn a source file binary", &|| {
            std::fs::write(churn_rs(root, 18), vec![0u8; 64]).unwrap();
        });
        let outside = tempfile::TempDir::new().unwrap();
        std::fs::write(outside.path().join("o.rs"), "fn outside() {}\n".repeat(50)).unwrap();
        #[cfg(unix)]
        step("replace a file with an outside symlink", &|| {
            let target = churn_rs(root, 23);
            std::fs::remove_file(&target).unwrap();
            std::os::unix::fs::symlink(outside.path().join("o.rs"), &target).unwrap();
        });
        step("rename a file", &|| {
            std::fs::rename(churn_rs(root, 28), root.join("renamed.rs")).unwrap();
        });
        step("same-size rewrite with the old mtime put back", &|| {
            let path = churn_rs(root, 33);
            let old = std::fs::metadata(&path).unwrap().modified().unwrap();
            let body = std::fs::read_to_string(&path).unwrap();
            // A comment line becomes a code line, in the same number of bytes.
            let same_size = body.replacen("/* b */", "fn b();", 1);
            assert_ne!(same_size, body);
            assert_eq!(same_size.len(), body.len());
            std::fs::write(&path, same_size).unwrap();
            std::fs::File::options()
                .write(true)
                .open(&path)
                .unwrap()
                .set_modified(old)
                .unwrap();
        });
    }

    /// A file written inside the racy window is never remembered, so a second
    /// write in the same clock tick cannot be served stale.
    #[test]
    fn language_stats_do_not_remember_a_file_written_just_now() {
        let dir = tempfile::TempDir::new().unwrap();
        init_stats_repo(dir.path());
        let root = dir.path();
        let repo = root.to_str().unwrap();
        let file = root.join("app.rs");
        let (mut last_lines, mut reads) = (0, 0);
        for round in 1..=3usize {
            std::fs::write(&file, "fn x() {}\n".repeat(round)).unwrap();
            let before = lang_probe::reads_of(root);
            let report = GitReader::get_repo_language_stats_bounded(repo, None).unwrap();
            reads += lang_probe::reads_of(root) - before;
            last_lines = report.stats[0].code_lines;
        }
        assert_eq!(last_lines, 3, "the newest write is what is counted");
        assert_eq!(reads, 3, "a just-written file is read on every pass");
    }

    /// The remembered repositories are bounded and the oldest goes first.
    #[test]
    fn language_stats_cache_remembers_a_bounded_number_of_repositories() {
        let meta = std::fs::metadata(env!("CARGO_MANIFEST_DIR")).unwrap();
        let entry = || {
            let mut map = HashMap::new();
            map.insert(
                "a.rs".to_string(),
                lang_cache::Entry {
                    identity: ScanIdentity::of(&meta),
                    path_info: LanguageDetector::detect_from_path("a.rs"),
                    tally: FileTally::Skipped,
                },
            );
            map
        };
        let keys: Vec<std::path::PathBuf> = (0..lang_cache::MAX_REPOS + 4)
            .map(|i| std::path::PathBuf::from(format!("/bounded-cache-probe/{i}")))
            .collect();
        for key in &keys {
            lang_cache::put(key.clone(), entry());
        }
        assert!(lang_cache::tracked_repos() <= lang_cache::MAX_REPOS);
        assert!(
            lang_cache::take(&keys[0]).is_empty(),
            "the least recently scanned repository is forgotten first"
        );
    }

    /// Directories are resolved once per scan rather than per file, and that
    /// must not open a way out: a tracked file whose directory has been
    /// replaced by a link out of the repository is refused, not read.
    #[cfg(unix)]
    #[test]
    fn language_stats_refuse_a_directory_linked_out_of_the_repository() {
        let dir = tempfile::TempDir::new().unwrap();
        let root = dir.path();
        init_stats_repo(root);
        std::fs::create_dir(root.join("pkg")).unwrap();
        std::fs::write(root.join("pkg/inner.py"), "x = 1\n").unwrap();
        run_git_in(root, &["add", "."]);
        let outside = tempfile::TempDir::new().unwrap();
        std::fs::write(outside.path().join("inner.py"), "y = 2\n".repeat(40)).unwrap();
        std::fs::remove_dir_all(root.join("pkg")).unwrap();
        std::os::unix::fs::symlink(outside.path(), root.join("pkg")).unwrap();
        let report =
            GitReader::get_repo_language_stats_bounded(root.to_str().unwrap(), None).unwrap();
        assert!(
            report
                .stats
                .iter()
                .filter(|s| s.language == "Python")
                .all(|s| s.code_lines == 0),
            "{report:?}"
        );
        assert!(report.truncated, "a refused candidate is a hole");
    }

    /// A file over the read cap whose first bytes are binary is not source:
    /// a full read would have skipped it on the same 8 KiB sniff, so it is
    /// skipped, not reported as a hole in the scan. This repository's
    /// `src-tauri/icons/icon.icns` (1.3 MB, an extension no table names) made
    /// every scan of it report `truncated`. Oversized text is still a hole.
    #[test]
    fn an_oversized_binary_is_skipped_but_oversized_text_truncates() {
        let dir = tempfile::TempDir::new().unwrap();
        let root = dir.path();
        init_stats_repo(root);
        let mut icon = b"icns\0\0\0\x01".to_vec();
        icon.resize(1_300_000, 7);
        std::fs::write(root.join("icon.icns"), icon).unwrap();
        run_git_in(root, &["add", "."]);
        let repo = root.to_str().unwrap();
        let report = GitReader::get_repo_language_stats_bounded(repo, None).unwrap();
        assert!(!report.truncated, "{report:?}");
        assert_eq!(report.scanned_files, report.candidate_files);

        std::fs::write(root.join("huge.txt"), "line\n".repeat(300_000)).unwrap();
        let report = GitReader::get_repo_language_stats_bounded(repo, None).unwrap();
        assert!(report.truncated, "uncounted text is a hole: {report:?}");
    }

    #[test]
    fn language_stats_report_is_complete_on_a_small_repo() {
        let dir = tempfile::TempDir::new().unwrap();
        init_stats_repo(dir.path());
        let report = GitReader::get_repo_language_stats_bounded(
            dir.path().to_str().unwrap(),
            Some(Duration::from_secs(30)),
        )
        .expect("report");
        assert!(!report.truncated);
        assert_eq!(report.scanned_files, 1);
        assert_eq!(report.candidate_files, 1);
        assert_eq!(report.stats.len(), 1);
        assert_eq!(report.stats[0].language, "Rust");
    }

    /// `PROFILE_REPO=<repo> cargo test --lib language_stats_profile -- --ignored --nocapture`
    #[test]
    #[ignore = "benchmark: prints timings over PROFILE_REPO"]
    fn language_stats_profile() {
        // A relative PROFILE_REPO is taken from the checkout root, not from
        // the `src-tauri` directory cargo runs the test in.
        let root = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("..")
            .join(std::env::var("PROFILE_REPO").expect("PROFILE_REPO"))
            .canonicalize()
            .expect("PROFILE_REPO exists");
        let root = root.to_str().expect("UTF-8 path").to_string();
        crate::test_support::trust_repo(Path::new(&root));
        let (mut cold, mut warm) = (u128::MAX, u128::MAX);
        let (mut cold_max, mut warm_max) = (0, 0);
        for round in 0..5 {
            // Cold: nothing remembered, as after a restart.
            lang_cache::forget(Path::new(&root));
            let reads = lang_probe::reads_of(Path::new(&root));
            let t = Instant::now();
            let a = GitReader::get_repo_language_stats(&root).expect("cold");
            let ms = t.elapsed().as_millis();
            (cold, cold_max) = (cold.min(ms), cold_max.max(ms));
            let cold_reads = lang_probe::reads_of(Path::new(&root)) - reads;
            let reads = lang_probe::reads_of(Path::new(&root));
            let t = Instant::now();
            let b = GitReader::get_repo_language_stats(&root).expect("warm");
            let ms = t.elapsed().as_millis();
            (warm, warm_max) = (warm.min(ms), warm_max.max(ms));
            let warm_reads = lang_probe::reads_of(Path::new(&root)) - reads;
            eprintln!(
                "round {round}: truncated {}/{} scanned {}/{} candidates {} reads {cold_reads}/{warm_reads}",
                a.truncated, b.truncated, a.scanned_files, b.scanned_files, a.candidate_files
            );
            assert!(!a.truncated && !b.truncated, "{a:?}");
            assert_eq!(a.scanned_files, a.candidate_files);
        }
        eprintln!(
            "language stats over {root}: cold min {cold} ms (max {cold_max}), warm min {warm} ms (max {warm_max})"
        );
    }

    /// No file under this repository's `src-tauri/vendored/` or
    /// `src-tauri/framework/` is a candidate: the first by its directory
    /// name, the second by `.gitattributes`.
    #[test]
    fn this_repository_counts_no_vendored_or_framework_file() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .expect("checkout root")
            .canonicalize()
            .unwrap();
        crate::test_support::trust_repo(&root);
        let candidates = language_candidates(&root).expect("candidates");
        assert!(
            candidates
                .iter()
                .any(|(path, _)| path.starts_with("src-tauri/src/")),
            "the listing is this repository's"
        );
        let leaked: Vec<&String> = candidates
            .iter()
            .map(|(path, _)| path)
            .filter(|path| {
                path.starts_with("src-tauri/vendored/") || path.starts_with("src-tauri/framework/")
            })
            .collect();
        assert!(leaked.is_empty(), "{} leaked: {leaked:?}", leaked.len());
    }

    #[test]
    fn test_parse_co_authors() {
        let body = "Implements login.\n\nCo-authored-by: Bob <bob@example.com>\nco-authored-by: Cara <cara@example.com>\nNot-a-trailer: Dan <d@x>\n";
        assert_eq!(
            parse_co_authors(body),
            vec![
                "Bob <bob@example.com>".to_string(),
                "Cara <cara@example.com>".to_string()
            ]
        );
        assert!(parse_co_authors("no trailers here").is_empty());
    }

    /// Commit bodies are arbitrary UTF-8, so the trailer scan must not index
    /// the line at a fixed byte offset. Sliding a multi-byte character across
    /// every offset the prefix check touches covers each position where such
    /// an index lands mid-character — the panic seen on a subject line whose
    /// em dash straddled byte 15.
    #[test]
    fn parse_co_authors_reads_bodies_with_multibyte_text_at_any_offset() {
        const PREFIX_LEN: usize = "co-authored-by:".len();
        let expected = vec!["Zoë Q <zoe@example.com>".to_string()];
        for offset in 0..=PREFIX_LEN + 2 {
            for filler in ["—", "é", "🚀"] {
                let subject = format!("{}{filler}{}", "x".repeat(offset), "y".repeat(PREFIX_LEN));
                let body =
                    format!("{subject}\n\n{subject}\nCo-authored-by: Zoë Q <zoe@example.com>\n");
                assert_eq!(
                    parse_co_authors(&body),
                    expected,
                    "offset {offset} with {filler:?}"
                );
            }
        }
    }

    /// A trailer whose own prefix region is multi-byte is not a trailer, and
    /// saying so must not cost a panic.
    #[test]
    fn parse_co_authors_rejects_a_lookalike_prefix_split_by_a_multibyte_char() {
        assert!(parse_co_authors("co—authored-by: Nobody <n@x>").is_empty());
        assert!(parse_co_authors("——————————————————: Nobody <n@x>").is_empty());
    }

    /// A clean record round-trips every field positionally.
    #[test]
    fn parse_history_record_parses_a_clean_record() {
        // Field order per the format string: id, parents, timestamp,
        // subject, author name, author email.
        let node = parse_history_record(
            "abc123\x01p1 p2\x011700000000\x01feat: thing\x01Ada\x01ada@example.com",
        )
        .expect("clean record");
        assert_eq!(node.id, "abc123");
        assert_eq!(node.parent_ids, vec!["p1".to_string(), "p2".to_string()]);
        assert_eq!(node.timestamp, 1700000000);
        assert_eq!(node.author_name, "Ada");
        assert_eq!(node.author_email, "ada@example.com");
        assert_eq!(node.summary, "feat: thing");

        let root = parse_history_record("def456\x01\x01\x01\x01\x01").expect("empty-fields record");
        assert_eq!(root.parent_ids, Vec::<String>::new());
        assert_eq!(root.timestamp, 0);
        assert!(root.author_name.is_empty() && root.author_email.is_empty());
    }

    /// Records without an identifiable id are skipped whole, never fabricated.
    #[test]
    fn parse_history_record_rejects_records_without_an_id() {
        assert!(parse_history_record("").is_none());
        assert!(parse_history_record("   \x01p1\x011\x01a\x01b\x01c").is_none());
    }

    /// Regression (\x01-safe field framing): \x01 is legal inside an author
    /// name, so the risky variable-length fields sit at the END of the record
    /// and are parsed from the RIGHT. Id, parents and timestamp are then
    /// structurally immune, and the email — the final field — always wins;
    /// a stray \x01 can only truncate the single field it landed in.
    #[test]
    fn parse_history_record_survives_0x01_inside_author_name() {
        let record = "abc123\x01p1 p2\x011700000000\x01feat: thing\x01Ev\x01il\x01n@e.com";
        let node = parse_history_record(record).expect("hostile-author record");
        assert_eq!(node.id, "abc123");
        assert_eq!(node.parent_ids, vec!["p1".to_string(), "p2".to_string()]);
        assert_eq!(
            node.timestamp, 1700000000,
            "timestamp must be structurally immune to later-field corruption"
        );
        assert_eq!(
            node.author_email, "n@e.com",
            "the email is the record's last field and must not shift"
        );
    }

    /// A \x01 inside the subject rides INSIDE the summary verbatim (an
    /// improvement over the old positional parse, which truncated it);
    /// the name and email parsed from the right must stay intact.
    #[test]
    fn parse_history_record_keeps_hostile_summary_intact() {
        let record = "abc124\x01\x011700000001\x01feat: half\x01 embedded\x01Full Name\x01n@e.com";
        let node = parse_history_record(record).expect("hostile-subject record");
        assert_eq!(node.timestamp, 1700000001);
        assert_eq!(node.author_name, "Full Name");
        assert_eq!(node.author_email, "n@e.com");
        assert_eq!(node.summary, "feat: half\x01 embedded");
    }

    #[test]
    fn history_log_args_pushes_git_native_filter_flags() {
        let plain = history_log_args(0, 50, None, None, None, RefScope::Named).unwrap();
        assert!(!plain.iter().any(|a| a == "--parents"));
        assert!(plain
            .iter()
            .any(|a| a == "--format=format:%H%x01%P%x01%ct%x01%s%x01%an%x01%ae%x00"));

        let filter = HistoryFilterSpec {
            path: Some("docs/Release Notes.md".to_string()),
            author: Some("Jane Doe".to_string()),
            since: Some("2026-11-01T00:00:00-08:00".to_string()),
            until: Some("2026-11-30T23:59:59-08:00".to_string()),
            first_parent: true,
            merges: Some(MergeFilter::No),
            grep: vec!["issue-42".to_string(), "root cause".to_string()],
            pickaxe: Some("parse_token".to_string()),
            diff_regex: Some(r"fn\s+parse".to_string()),
            regex: true,
            case_sensitive: false,
        };
        let args = history_log_args(
            0,
            50,
            Some("main"),
            Some(":(literal)docs/Release Notes.md"),
            Some(&filter),
            RefScope::Named,
        )
        .unwrap();
        assert!(args.iter().any(|a| a == "--parents"));
        assert!(args
            .iter()
            .any(|a| a == "--since-as-filter=2026-11-01T00:00:00-08:00"));
        assert!(args
            .iter()
            .any(|a| a == "--until=2026-11-30T23:59:59-08:00"));
        assert!(args.iter().any(|a| a == "--first-parent"));
        assert!(args.iter().any(|a| a == "--no-merges"));
        assert!(args.iter().any(|a| a == "--extended-regexp"));
        assert!(args.iter().any(|a| a == "--regexp-ignore-case"));
        assert!(args.iter().any(|a| a == "--author=Jane Doe"));
        assert!(args.iter().any(|a| a == "--all-match"));
        assert!(args.iter().any(|a| a == "--grep=issue-42"));
        assert!(args.iter().any(|a| a == "--grep=root cause"));
        assert!(args.iter().any(|a| a == "--pickaxe-regex"));
        assert!(args.iter().any(|a| a == "-Sparse_token"));
        assert!(args.iter().any(|a| a == r"-Gfn\s+parse"));
        // The walk never runs the signature verifier (see
        // `no_format_string_outside_the_one_commit_verify_runs_the_verifier`).
        assert!(args
            .iter()
            .any(|a| a == "--format=format:%H%x01%P%x01%ct%x01%s%x01%an%x01%ae%x00"));
        let sep = args
            .iter()
            .position(|a| a == "--")
            .expect("pathspec separator");
        assert_eq!(args[sep + 1], ":(literal)docs/Release Notes.md");
    }

    #[test]
    fn history_log_args_rejects_leading_dash_in_since_and_until() {
        let bad_since = HistoryFilterSpec {
            since: Some("--exec=evil".to_string()),
            ..Default::default()
        };
        assert!(history_log_args(0, 10, None, None, Some(&bad_since), RefScope::Named).is_err());

        let bad_until = HistoryFilterSpec {
            until: Some("-n1".to_string()),
            ..Default::default()
        };
        assert!(history_log_args(0, 10, None, None, Some(&bad_until), RefScope::Named).is_err());
    }

    /// Regression (probe at the ceiling): the `-n` bound must admit MAX+1 so
    /// cmd_get_commit_graph's has_more probe row survives the clamp — the
    /// probe arrives as exactly MAX_HISTORY_COMMITS+1 when the user's cap is
    /// the ceiling, and a clamp back down to MAX swallowed it, making such
    /// repositories report has_more=false forever while silently truncating.
    #[test]
    fn page_count_limit_admits_the_has_more_probe_row_at_the_ceiling() {
        let max = GitReader::MAX_HISTORY_COMMITS;
        // An ordinary ceiling-sized request is unchanged...
        assert_eq!(GitReader::page_count_limit(max), max);
        // ...but the probe row arrives as MAX+1 and must survive the clamp,
        // while larger overshoots still collapse onto that bound.
        assert_eq!(
            GitReader::page_count_limit(max + 1),
            max + 1,
            "the probe row must survive the clamp at exactly the ceiling"
        );
        assert_eq!(GitReader::page_count_limit(max + 50), max + 1);
        assert_eq!(GitReader::page_count_limit(0), 1);
    }

    /// Audit C2: every extension the frontend's image path list accepts must
    /// map to a proper image/* MIME type, including .bmp.
    #[test]
    fn mime_from_path_maps_known_image_extensions() {
        let cases = [
            ("a.png", "image/png"),
            ("a.jpg", "image/jpeg"),
            ("a.jpeg", "image/jpeg"),
            ("a.gif", "image/gif"),
            ("a.webp", "image/webp"),
            ("a.svg", "image/svg+xml"),
            ("a.bmp", "image/bmp"),
        ];
        for (path, want) in cases {
            assert_eq!(mime_from_path(path), want, "{path}");
        }
    }

    /// Audit C2: extension case must not change the mapping (uppercase and
    /// mixed-case names are common from cameras and Windows exports).
    #[test]
    fn mime_from_path_is_case_insensitive() {
        let cases = [
            ("photo.PNG", "image/png"),
            ("IMG.JPG", "image/jpeg"),
            ("scan.BMP", "image/bmp"),
            ("icon.WebP", "image/webp"),
            ("art.SVG", "image/svg+xml"),
        ];
        for (path, want) in cases {
            assert_eq!(mime_from_path(path), want, "{path}");
        }
    }

    /// Unknown or missing extensions stay generic binary.
    #[test]
    fn mime_from_path_unknown_falls_back_to_octet_stream() {
        for path in ["a.exe", "notes.txt", "noext", "archive.tar.gz2"] {
            assert_eq!(mime_from_path(path), "application/octet-stream", "{path}");
        }
    }

    #[test]
    fn test_validate_oid_rejects_injection() {
        assert!(validate_oid("abc123").is_ok());
        assert!(validate_oid("--output=/tmp/x").is_err());
        assert!(validate_oid("HEAD;rm").is_err());
    }

    #[test]
    fn test_pick_default_branch() {
        let names = vec!["develop".into(), "main".into(), "feat/a".into()];
        assert_eq!(
            pick_default_branch(&names, Some("refs/remotes/origin/main"), "origin"),
            "main"
        );
        assert_eq!(
            pick_default_branch(&names, Some("refs/remotes/upstream/develop"), "upstream"),
            "develop"
        );
        let master_only = vec!["master".into(), "hotfix".into()];
        assert_eq!(pick_default_branch(&master_only, None, "origin"), "master");
        let other = vec!["trunk".into()];
        assert_eq!(pick_default_branch(&other, None, "gitlab"), "trunk");
    }

    #[test]
    fn test_remote_head_ref_assembly() {
        assert_eq!(remote_head_ref("origin"), "refs/remotes/origin/HEAD");
        assert_eq!(remote_head_ref("company"), "refs/remotes/company/HEAD");
    }

    fn git_in(dir: &Path, args: &[&str]) {
        let output = git_output(dir, args);
        assert!(
            output.status.success(),
            "git {args:?} failed: stdout={} stderr={}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        if args.first() == Some(&"init") {
            crate::test_support::trust_repo(dir);
        }
    }

    /// A fixture command reads the pinned hermetic config and home, not what
    /// the process holds at the moment (`test_support::pin_git`): other tests
    /// rebind those to a directory they delete when they finish, and one test
    /// rewrites the shared `$HOME/.gitconfig`; a git that opens a config file
    /// another thread has just removed dies with "unknown error occurred while
    /// reading the configuration files", which is how `git add` failed in an
    /// unrelated test. Only the product call under test should see a rebound
    /// environment.
    fn git_output(dir: &Path, args: &[&str]) -> std::process::Output {
        let mut command = std::process::Command::new("git");
        crate::test_support::pin_git(&mut command);
        command
            .args(
                args.iter()
                    .map(|arg| crate::test_support::plain_git_arg(arg)),
            )
            .current_dir(dir)
            .env("GIT_AUTHOR_NAME", "Test User")
            .env("GIT_AUTHOR_EMAIL", "test@example.com")
            .env("GIT_COMMITTER_NAME", "Test User")
            .env("GIT_COMMITTER_EMAIL", "test@example.com")
            .output_locked()
            .expect("spawn git")
    }

    fn git_stdout(dir: &Path, args: &[&str]) -> String {
        let output = git_output(dir, args);
        assert!(
            output.status.success(),
            "git {args:?} failed: stdout={} stderr={}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8(output.stdout).unwrap().trim().to_string()
    }

    /// `git commit` checks the tree out; Win32 cannot store glob/colon names.
    /// commit-tree + update-ref records HEAD without touching the working tree.
    /// `core.protectNTFS=false` is required: Git for Windows otherwise omits
    /// ADS-shaped names (`foo:bar.py`) from the tree even when they are in the index.
    fn commit_index_without_checkout(dir: &Path, message: &str) {
        commit_index_union_mktree(dir, &[], message);
    }

    /// Write the current index to a tree, then `mktree` any extra blobs that
    /// Git for Windows cannot stage (`0:foo.py`) into the same commit. Never
    /// `read-tree` those extras: that command still dies with `invalid path`
    /// even when `core.protectNTFS=false` is set in the repo and on the
    /// command line. Measured on windows-latest (Git 2.55).
    fn commit_index_union_mktree(dir: &Path, extras: &[(&str, Vec<u8>)], message: &str) {
        let tree = if extras.is_empty() {
            git_stdout(
                dir,
                &[
                    "-c",
                    "core.protectNTFS=false",
                    "-c",
                    "core.protectHFS=false",
                    "write-tree",
                ],
            )
        } else {
            let base = git_output(
                dir,
                &[
                    "-c",
                    "core.protectNTFS=false",
                    "-c",
                    "core.protectHFS=false",
                    "write-tree",
                ],
            );
            let mut records = if base.status.success() {
                let base_oid = String::from_utf8_lossy(&base.stdout).trim().to_string();
                let listed = git_output(dir, &["ls-tree", "-z", "--full-tree", base_oid.as_str()]);
                assert!(
                    listed.status.success(),
                    "ls-tree base failed: {}",
                    String::from_utf8_lossy(&listed.stderr)
                );
                listed.stdout
            } else {
                Vec::new()
            };
            for (path, body) in extras {
                let oid = hash_blob_oid(dir, body);
                let mut rec = format!("100644 blob {oid}\t{path}").into_bytes();
                rec.push(0);
                records.extend(rec);
            }
            mktree_z(dir, &records)
        };
        let mut args = vec!["commit-tree", tree.as_str(), "-m", message];
        let parent = git_output(dir, &["rev-parse", "--verify", "-q", "HEAD"]);
        let parent_oid = parent
            .status
            .success()
            .then(|| String::from_utf8(parent.stdout).unwrap().trim().to_string())
            .filter(|oid| !oid.is_empty());
        if let Some(ref oid) = parent_oid {
            args.extend_from_slice(&["-p", oid.as_str()]);
        }
        let commit = git_stdout(dir, &args);
        git_in(dir, &["update-ref", "HEAD", commit.as_str()]);
    }

    fn init_git_repo() -> tempfile::TempDir {
        let dir = tempfile::TempDir::new().unwrap();
        git_in(dir.path(), &["init", "-q", "-b", "main"]);
        git_in(dir.path(), &["config", "core.autocrlf", "false"]);
        git_in(dir.path(), &["config", "core.protectNTFS", "false"]);
        git_in(dir.path(), &["config", "core.protectHFS", "false"]);
        dir
    }

    /// Win32 rejects `*?:"<>|` in filenames, and `foo:bar` is an alternate
    /// data stream rather than a path component. Those names still exist in
    /// Git via `update-index --index-info`, which is how the blob tests seed
    /// them without asking the filesystem to store them.
    fn path_must_enter_index_directly(rel: &str) -> bool {
        rel.bytes()
            .any(|b| matches!(b, b'*' | b'?' | b'"' | b':' | b'<' | b'>' | b'|'))
    }

    /// Git for Windows treats `X:rest` as a drive-shaped / ADS name when the
    /// colon is the second byte, even for a digit. `update-index --index-info`
    /// drops it with exit 0; `read-tree` dies with `invalid path`.
    fn path_is_dos_drive_shaped(rel: &str) -> bool {
        let bytes = rel.as_bytes();
        bytes.len() >= 2 && bytes[1] == b':' && bytes[0].is_ascii_alphanumeric()
    }

    /// Git for Windows cannot hold these names in the index at all. Product
    /// lookup of a commit blob uses `ls-tree` + `cat-file` and does not need
    /// the index; tests must seed those names with `mktree`, never `read-tree`.
    fn index_can_store_path(rel: &str) -> bool {
        !(cfg!(windows) && path_is_dos_drive_shaped(rel))
    }

    fn hash_blob_oid(dir: &Path, body: &[u8]) -> String {
        use std::io::Write;
        let mut hash = std::process::Command::new("git")
            .args(["hash-object", "-w", "--stdin"])
            .current_dir(dir)
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn_locked()
            .expect("spawn git hash-object");
        hash.stdin
            .take()
            .expect("hash-object stdin")
            .write_all(body)
            .unwrap();
        let hashed = hash.wait_with_output().expect("hash-object wait");
        assert!(
            hashed.status.success(),
            "git hash-object failed: {}",
            String::from_utf8_lossy(&hashed.stderr)
        );
        String::from_utf8(hashed.stdout).unwrap().trim().to_string()
    }

    fn mktree_z(dir: &Path, records: &[u8]) -> String {
        use std::io::Write;
        let mut tree = std::process::Command::new("git")
            .args([
                "-c",
                "core.protectNTFS=false",
                "-c",
                "core.protectHFS=false",
                "mktree",
                "-z",
            ])
            .current_dir(dir)
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn_locked()
            .expect("spawn git mktree");
        tree.stdin
            .take()
            .expect("mktree stdin")
            .write_all(records)
            .unwrap();
        let treed = tree.wait_with_output().expect("mktree wait");
        assert!(
            treed.status.success(),
            "git mktree failed: {}",
            String::from_utf8_lossy(&treed.stderr)
        );
        String::from_utf8(treed.stdout).unwrap().trim().to_string()
    }

    fn add_blob_via_index(dir: &Path, rel: &str, body: &[u8]) {
        use std::io::Write;
        assert!(
            index_can_store_path(rel),
            "Git for Windows cannot store {rel:?} in the index; seed the commit with mktree"
        );
        let oid = hash_blob_oid(dir, body);
        let mut index = std::process::Command::new("git")
            .args([
                "-c",
                "core.protectNTFS=false",
                "-c",
                "core.protectHFS=false",
                "update-index",
                "--add",
                "--index-info",
            ])
            .current_dir(dir)
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn_locked()
            .expect("spawn git update-index");
        writeln!(
            index.stdin.take().expect("update-index stdin"),
            "100644 {oid}\t{rel}"
        )
        .unwrap();
        let indexed = index.wait_with_output().expect("update-index wait");
        assert!(
            indexed.status.success(),
            "git update-index --index-info {rel:?} failed: {}",
            String::from_utf8_lossy(&indexed.stderr)
        );
    }

    fn write_and_add_literal(dir: &Path, rel: &str, body: &[u8]) {
        if path_must_enter_index_directly(rel) {
            add_blob_via_index(dir, rel, body);
            return;
        }
        let dest = dir.join(rel);
        if let Some(parent) = dest.parent() {
            std::fs::create_dir_all(parent).unwrap();
        }
        std::fs::write(&dest, body).unwrap();
        let spec = format!(":(literal){rel}");
        git_in(dir, &["add", "--", spec.as_str()]);
    }

    fn z_split_strings(raw: &[u8]) -> Vec<String> {
        raw.split(|&b| b == 0)
            .filter(|s| !s.is_empty())
            .map(|s| String::from_utf8_lossy(s).into_owned())
            .collect()
    }

    fn staged_paths(dir: &Path) -> Vec<String> {
        let out = git_output(dir, &["ls-files", "-z"]);
        assert!(
            out.status.success(),
            "ls-files failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        z_split_strings(&out.stdout)
    }

    fn head_tree_paths(dir: &Path) -> Vec<String> {
        let out = git_output(
            dir,
            &["ls-tree", "-z", "--full-tree", "--name-only", "-r", "HEAD"],
        );
        assert!(
            out.status.success(),
            "ls-tree failed: stdout={} stderr={}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        z_split_strings(&out.stdout)
    }

    /// `mktree` writes the path into a tree object without `write-tree`, so
    /// ADS-shaped names cannot be dropped by NTFS path verification.
    fn commit_root_blob_via_mktree(dir: &Path, path: &str, body: &[u8]) {
        let oid = hash_blob_oid(dir, body);
        let mut records = format!("100644 blob {oid}\t{path}").into_bytes();
        records.push(0);
        let tree_oid = mktree_z(dir, &records);
        let commit = git_stdout(dir, &["commit-tree", tree_oid.as_str(), "-m", "mktree"]);
        git_in(dir, &["update-ref", "HEAD", commit.as_str()]);
    }

    #[test]
    fn adversarial_blob_names_that_win32_cannot_store_are_classified() {
        assert!(path_must_enter_index_directly("0:foo.py"));
        assert!(path_must_enter_index_directly("foo*.py"));
        assert!(path_must_enter_index_directly(":colon.py"));
        assert!(path_must_enter_index_directly("foo:bar.py"));
        assert!(path_is_dos_drive_shaped("0:foo.py"));
        assert!(path_is_dos_drive_shaped("C:foo.py"));
        assert!(!path_is_dos_drive_shaped("foo:bar.py"));
        assert!(!path_is_dos_drive_shaped(":colon.py"));
        assert!(!path_must_enter_index_directly("keep.txt"));
        assert!(!path_must_enter_index_directly("pkg/__main__.py"));
        assert!(!path_must_enter_index_directly("__main__.py"));
        assert_eq!(index_can_store_path("0:foo.py"), !cfg!(windows));
        assert_eq!(index_can_store_path("C:foo.py"), !cfg!(windows));
        assert!(index_can_store_path("foo:bar.py"));
        assert!(index_can_store_path(":colon.py"));
        assert!(index_can_store_path("foo*.py"));
    }

    fn unlink_if_present(dir: &Path, rel: &str) {
        let dest = dir.join(rel);
        if dest.exists() {
            std::fs::remove_file(&dest).unwrap();
        }
    }

    fn seed_commit(dir: &Path) {
        write_and_add_literal(dir, "keep.txt", b"keep\n");
        git_in(dir, &["commit", "-q", "-m", "seed"]);
    }

    /// Names that git's `rev:path` / `:0:path` object grammar treats as globs
    /// or DWIM revisions rather than a single literal path.
    const BLOB_DWIM_PATHS: &[&str] = &[
        "__main__.py",
        "foo*.py",
        "*",
        "foo?.py",
        "foo[ab].py",
        ":colon.py",
        "0:foo.py",
        "HEAD",
        "@",
        "--",
        "-n.py",
        ".hidden.py",
        "weird name.py",
        "pkg/__main__.py",
        "foo:bar.py",
    ];

    fn assert_blob_missing(repo: &Path, path: &str, commit: Option<&str>) {
        let repo_s = repo.to_string_lossy();
        match GitReader::get_file_blob(&repo_s, path, commit) {
            Ok(blob) => panic!(
                "missing path {path:?} (commit={commit:?}) must not succeed; text={:?} binary={}",
                blob.text, blob.is_binary
            ),
            Err(err) => {
                assert!(
                    !err.contains("ambiguous argument"),
                    "{path}: git DWIM leaked: {err}",
                    err = err.message()
                );
                assert!(
                    !err.contains("unknown revision or path"),
                    "{path}: git DWIM leaked: {err}",
                    err = err.message()
                );
                assert!(
                    !err.message()
                        .to_lowercase()
                        .contains("does not have any commits"),
                    "{path}: empty-repo HEAD fatal leaked: {err}",
                    err = err.message()
                );
                assert!(
                    err.contains(&format!("File not found: {path}")),
                    "{path}: expected File not found, got: {err}",
                    err = err.message()
                );
            }
        }
    }

    fn rev_parse(dir: &Path, rev: &str) -> String {
        let out = std::process::Command::new("git")
            .args(["rev-parse", rev])
            .current_dir(dir)
            .output_locked()
            .expect("spawn git rev-parse");
        assert!(out.status.success(), "git rev-parse {rev} failed");
        String::from_utf8(out.stdout).unwrap().trim().to_string()
    }

    fn tag_named<'a>(listed: &'a TagList, name: &str) -> &'a TagInfo {
        listed
            .tags
            .iter()
            .find(|t| t.name == name)
            .unwrap_or_else(|| panic!("tag {name} missing from the listing"))
    }

    fn init_repo_with_remotes(remotes: &[&str], default_branch_name: &str) -> tempfile::TempDir {
        let dir = tempfile::TempDir::new().unwrap();
        git_in(dir.path(), &["init", "-b", default_branch_name]);
        git_in(dir.path(), &["config", "user.email", "t@example.com"]);
        git_in(dir.path(), &["config", "user.name", "T"]);
        git_in(dir.path(), &["commit", "--allow-empty", "-m", "seed"]);
        for remote in remotes {
            git_in(
                dir.path(),
                &[
                    "remote",
                    "add",
                    remote,
                    &format!("https://example.com/{remote}.git"),
                ],
            );
        }
        dir
    }

    /// `git branch refs/heads/x` succeeds and creates the ref
    /// `refs/heads/refs/heads/x`. The listings strip the namespace once, so it
    /// is shown as `refs/heads/x` rather than collapsing onto the real `x`.
    fn repo_with_doubled_prefix_branch() -> tempfile::TempDir {
        let dir = init_repo_with_remotes(&[], "main");
        git_in(dir.path(), &["switch", "-c", "x"]);
        git_in(dir.path(), &["commit", "--allow-empty", "-m", "on x"]);
        git_in(dir.path(), &["switch", "main"]);
        git_in(dir.path(), &["switch", "-c", "other"]);
        git_in(dir.path(), &["commit", "--allow-empty", "-m", "on odd"]);
        git_in(dir.path(), &["branch", "refs/heads/x"]);
        git_in(dir.path(), &["switch", "main"]);
        dir
    }

    #[test]
    fn list_branches_keeps_a_doubled_refs_heads_name_distinct() {
        let dir = repo_with_doubled_prefix_branch();
        let listed = GitReader::list_branches(dir.path().to_str().unwrap()).unwrap();
        let names: Vec<&str> = listed.iter().map(|b| b.name.as_str()).collect();
        assert_eq!(
            names.iter().filter(|n| **n == "x").count(),
            1,
            "the real branch x is listed once: {names:?}"
        );
        assert!(
            names.contains(&"refs/heads/x"),
            "refs/heads/refs/heads/x is stripped once: {names:?}"
        );
    }

    #[test]
    fn branch_stats_keeps_a_doubled_refs_heads_name_distinct() {
        let dir = repo_with_doubled_prefix_branch();
        let report = GitReader::branch_stats(dir.path().to_str().unwrap()).unwrap();
        let names: Vec<&str> = report.updates.iter().map(|u| u.name.as_str()).collect();
        assert_eq!(
            names.iter().filter(|n| **n == "x").count(),
            1,
            "the real branch x is reported once: {names:?}"
        );
        assert!(
            names.contains(&"refs/heads/x"),
            "refs/heads/refs/heads/x is stripped once: {names:?}"
        );
    }

    #[test]
    fn short_branch_name_strips_each_namespace_exactly_once() {
        assert_eq!(short_branch_name("refs/heads/x"), ("x", false));
        assert_eq!(
            short_branch_name("refs/heads/refs/heads/x"),
            ("refs/heads/x", false)
        );
        assert_eq!(
            short_branch_name("refs/remotes/origin/x"),
            ("origin/x", true)
        );
        assert_eq!(
            short_branch_name("refs/remotes/refs/remotes/o/x"),
            ("refs/remotes/o/x", true)
        );
    }

    #[test]
    fn resolve_default_remote_prefers_checkout_config() {
        let dir = init_repo_with_remotes(&["alpha", "beta"], "release");
        git_in(dir.path(), &["config", "checkout.defaultRemote", "beta"]);
        assert_eq!(resolve_default_remote(dir.path()), "beta");
    }

    #[test]
    fn resolve_default_remote_falls_back_to_current_branch_upstream() {
        let dir = init_repo_with_remotes(&["alpha", "beta"], "release");
        git_in(dir.path(), &["config", "branch.release.remote", "beta"]);
        assert_eq!(resolve_default_remote(dir.path()), "beta");
    }

    #[test]
    fn resolve_default_remote_uses_lone_remote_without_config() {
        let dir = init_repo_with_remotes(&["company"], "release");
        assert_eq!(resolve_default_remote(dir.path()), "company");
    }

    #[test]
    fn resolve_default_remote_defaults_to_origin_when_ambiguous() {
        let dir = init_repo_with_remotes(&["alpha", "beta"], "release");
        assert_eq!(resolve_default_remote(dir.path()), "origin");

        let empty = init_repo_with_remotes(&[], "release");
        assert_eq!(resolve_default_remote(empty.path()), "origin");
    }

    /// The one process every default-base computation starts and no cache can
    /// answer: the primary remote's HEAD symref. The config reads before it go
    /// through the ref cache, so counting them would count cache misses, not
    /// computations.
    const DEFAULT_BASE_MARKER: &str = "refs/remotes/origin/HEAD";

    /// One `hydrate` asks `list_branches`, `list_tags` and `branch_stats` in
    /// parallel, and each resolved the default base itself: five git processes
    /// apiece, measured at ~3x per refresh. Unchanged repository state must be
    /// resolved once; a changed config or a moved default branch must not be
    /// served from the memo.
    #[test]
    fn unchanged_state_resolves_the_default_base_once_per_change() {
        // The ref cache does not trust a stamp younger than its racy window,
        // and this repository was written a moment ago: run with no window.
        let _kept = ref_cache::retention();
        eager_unhurried(unchanged_state_resolves_once_per_change_body);
    }

    fn unchanged_state_resolves_once_per_change_body() {
        let dir = init_repo_with_remotes(&["origin"], "main");
        let repo = dir.path().canonicalize().unwrap();
        let path = repo.to_string_lossy().into_owned();
        let lookups = || {
            crate::engine::process::spawn_log::spawns_in(&repo)
                .iter()
                .filter(|argv| argv.iter().any(|arg| arg == DEFAULT_BASE_MARKER))
                .count()
                + crate::engine::gix_refs::read_log::count_in(&repo, DEFAULT_BASE_MARKER)
        };
        let before = lookups();
        GitReader::list_branches(&path).expect("branches");
        GitReader::list_tags(&path).expect("tags");
        GitReader::branch_stats(&path).expect("stats");
        assert_eq!(
            lookups() - before,
            1,
            "one refresh, one default-base lookup"
        );

        git_in(&repo, &["config", "checkout.defaultRemote", "origin"]);
        GitReader::list_branches(&path).expect("branches after config change");
        assert_eq!(lookups() - before, 2, "a config write must be seen");

        git_in(&repo, &["commit", "--allow-empty", "-m", "moves main"]);
        let head = String::from_utf8_lossy(&git_output(&repo, &["rev-parse", "HEAD"]).stdout)
            .trim()
            .to_string();
        let branches = GitReader::list_branches(&path).expect("branches after commit");
        assert_eq!(lookups() - before, 3, "a moved default branch must be seen");
        let main = branches
            .iter()
            .find(|b| b.name == "main")
            .expect("main listed");
        assert_eq!(main.tip_commit_id, head);
        assert_eq!(
            GitReader::default_branch_name(&path).unwrap().as_deref(),
            Some("main")
        );
    }

    /// Every git child started in `repo`, whatever it asked: a default-base
    /// lookup is five of them, and none of them may run for an unchanged
    /// repository.
    fn children_in(repo: &Path) -> usize {
        crate::engine::process::spawn_log::spawns_in(repo).len()
    }

    /// Gives `repo` an `origin/HEAD` the way a clone leaves it.
    fn point_origin_head_at_main(repo: &Path) {
        git_in(repo, &["update-ref", "refs/remotes/origin/main", "HEAD"]);
        git_in(
            repo,
            &[
                "symbolic-ref",
                "refs/remotes/origin/HEAD",
                "refs/remotes/origin/main",
            ],
        );
    }

    /// Asks for the default base once, lets the cache's write window pass, and
    /// asks again over the same unchanged repository. Returns the two answers
    /// and the children the second ask started. The window is waited out on a
    /// manual clock, as the catch-up pass waits it out in production: the
    /// first answer was computed inside it and is rightly not kept, so what
    /// is measured is whether the answer is kept once the stamp has settled.
    fn second_ask_over_unchanged_repo(ask: &Path) -> (DefaultBase, DefaultBase, usize) {
        let clock = ref_cache::ManualClock::install();
        let first = default_base(ask);
        clock.advance(std::time::Duration::from_secs(4));
        let settling = default_base(ask);
        let before = children_in(ask);
        let second = default_base(ask);
        let spawned = children_in(ask) - before;
        assert_eq!(
            settling, second,
            "an unchanged repository changed its answer"
        );
        (first, second, spawned)
    }

    #[test]
    fn an_unchanged_repository_answers_the_default_base_without_a_child() {
        let _kept = ref_cache::retention();
        unhurried(|| {
            let plain = init_repo_with_remotes(&["origin"], "main");
            let repo = plain.path().canonicalize().unwrap();
            point_origin_head_at_main(&repo);
            let (_, second, spawned) = second_ask_over_unchanged_repo(&repo);
            assert_eq!(second.incomplete, None);
            assert_eq!(second.base.as_ref().map(|(n, _)| n.as_str()), Some("main"));
            assert_eq!(spawned, 0, "plain repository with origin/HEAD");

            let bare = init_repo_with_remotes(&[], "main");
            let repo = bare.path().canonicalize().unwrap();
            let (_, second, spawned) = second_ask_over_unchanged_repo(&repo);
            assert_eq!(second.incomplete, None);
            assert_eq!(spawned, 0, "repository with no remote");

            let no_head = init_repo_with_remotes(&["origin"], "main");
            let repo = no_head.path().canonicalize().unwrap();
            let (_, second, spawned) = second_ask_over_unchanged_repo(&repo);
            assert_eq!(second.incomplete, None);
            assert_eq!(second.remote_head, None);
            assert_eq!(spawned, 0, "origin without an origin/HEAD");
        });
    }

    #[test]
    fn a_linked_worktree_and_a_symlinked_spelling_answer_without_a_child() {
        let _kept = ref_cache::retention();
        unhurried(|| {
            let main = init_repo_with_remotes(&["origin"], "main");
            let main_path = main.path().canonicalize().unwrap();
            point_origin_head_at_main(&main_path);
            let linked = tempfile::TempDir::new().unwrap();
            let linked_path = linked.path().canonicalize().unwrap().join("wt");
            git_in(
                &main_path,
                &[
                    "worktree",
                    "add",
                    "-b",
                    "lane",
                    linked_path.to_str().unwrap(),
                ],
            );
            crate::test_support::trust_repo(&linked_path);
            let (_, _, spawned) = second_ask_over_unchanged_repo(&linked_path);
            assert_eq!(spawned, 0, "linked worktree");

            // A directory symlink needs a Unix call (Windows gates it behind
            // developer mode), so the second spelling is checked there only.
            #[cfg(unix)]
            {
                let spelling = tempfile::TempDir::new().unwrap();
                let link = spelling.path().join("via-link");
                std::os::unix::fs::symlink(&main_path, &link).unwrap();
                crate::test_support::trust_repo(&link);
                let (_, _, spawned) = second_ask_over_unchanged_repo(&link);
                assert_eq!(spawned, 0, "symlinked spelling of the repository");
            }
        });
    }

    /// What an agent fleet does to a repository all day: commits on its own
    /// branches in other worktrees and fetches of remote branches the default
    /// base never reads. None of it changes the answer, so none of it may cost
    /// a recompute once the stamp has settled.
    #[test]
    fn refs_the_default_base_does_not_read_do_not_cause_a_recompute() {
        let _kept = ref_cache::retention();
        unhurried(|| {
            let dir = init_repo_with_remotes(&["origin"], "main");
            let repo = dir.path().canonicalize().unwrap();
            point_origin_head_at_main(&repo);
            let lane_parent = tempfile::TempDir::new().unwrap();
            let lane = lane_parent.path().canonicalize().unwrap().join("lane");
            let clock = ref_cache::ManualClock::install();
            let _ = default_base(&repo);
            clock.advance(std::time::Duration::from_secs(4));
            let answer = default_base(&repo);
            let children = || children_in(&repo);

            let quiet = |what: &str, change: &dyn Fn()| {
                change();
                clock.advance(std::time::Duration::from_secs(4));
                let before = children();
                let seen = default_base(&repo);
                // The first look after a change that did not move the stamp's
                // inputs is a cache hit; a stamp that saw it recomputes (five
                // children) and the next look hits.
                assert_eq!(children() - before, 0, "{what} caused a recompute");
                assert_eq!(seen, answer, "{what} changed the answer");
            };

            quiet("a new branch", &|| {
                git_in(&repo, &["branch", "feature-x"]);
            });
            quiet("a commit in another worktree", &|| {
                git_in(
                    &repo,
                    &[
                        "worktree",
                        "add",
                        "-q",
                        "-b",
                        "feature-y",
                        lane.to_str().unwrap(),
                    ],
                );
                git_in(&lane, &["commit", "--allow-empty", "-m", "elsewhere"]);
            });
            quiet("a fetch of an unrelated remote branch", &|| {
                git_in(
                    &repo,
                    &["update-ref", "refs/remotes/origin/feature-x", "HEAD"],
                );
            });
            quiet("a fetch from an unrelated remote", &|| {
                git_in(
                    &repo,
                    &["update-ref", "refs/remotes/fork/feature-x", "HEAD"],
                );
            });
        });
    }

    /// The stamp names the candidate branches and each remote's HEAD, and falls
    /// back to the whole ref namespaces for the inputs it cannot name exactly:
    /// a candidate that is a symref moves with a ref the stamp would not see.
    #[test]
    fn the_default_base_stamp_is_narrow_and_falls_back_when_it_cannot_name_its_inputs() {
        let _kept = ref_cache::retention();
        unhurried(|| {
            let dir = init_repo_with_remotes(&["origin"], "main");
            let repo = dir.path().canonicalize().unwrap();
            point_origin_head_at_main(&repo);
            let config = config_snapshot_with(&repo, Reads::Cached).ok();
            let narrow =
                narrow_default_base_namespaces(&repo, config.as_ref()).expect("a plain repository");
            for named in [
                "refs/heads/main",
                "refs/remotes/origin/main",
                "refs/remotes/origin/HEAD",
            ] {
                assert!(
                    narrow.iter().any(|path| path == named),
                    "{named}: {narrow:?}"
                );
            }
            assert!(
                !narrow
                    .iter()
                    .any(|path| path == "refs/heads" || path == "refs/remotes"),
                "{narrow:?}"
            );

            git_in(
                &repo,
                &["symbolic-ref", "refs/heads/master", "refs/heads/main"],
            );
            assert_eq!(narrow_default_base_namespaces(&repo, config.as_ref()), None);
            let whole = default_base_namespaces(&repo, config.as_ref());
            assert_eq!(whole, ["refs/heads", "refs/remotes"]);
        });
    }

    #[test]
    fn a_change_to_what_the_default_base_reads_is_recomputed_exactly_once() {
        let _kept = ref_cache::retention();
        unhurried(|| {
            let dir = init_repo_with_remotes(&["origin"], "main");
            let repo = dir.path().canonicalize().unwrap();
            point_origin_head_at_main(&repo);
            let clock = ref_cache::ManualClock::install();
            let settle = |clock: &ref_cache::ManualClock| {
                clock.advance(std::time::Duration::from_secs(4));
                default_base(&repo)
            };
            let first = default_base(&repo);
            assert_eq!(first.remote, "origin");
            let _ = settle(&clock);
            // The one child every computation starts whichever remote it
            // settles on (the HEAD symref's name follows the remote).
            let marker = |repo: &Path| {
                crate::engine::process::spawn_log::spawns_in(repo)
                    .iter()
                    .filter(|argv| argv.iter().any(|arg| arg == "for-each-ref"))
                    .count()
                    + crate::engine::gix_refs::read_log::count_in(repo, "for-each-ref")
            };
            let recomputes = |after: &dyn Fn()| {
                let before = marker(&repo);
                after();
                let answer = settle(&clock);
                let once = marker(&repo) - before;
                let again_before = marker(&repo);
                let steady = default_base(&repo);
                assert_eq!(steady, answer);
                assert_eq!(marker(&repo), again_before, "the new answer was not kept");
                (answer, once)
            };

            let (answer, once) = recomputes(&|| {
                git_in(&repo, &["branch", "release"]);
                git_in(
                    &repo,
                    &["update-ref", "refs/remotes/origin/release", "HEAD"],
                );
                git_in(
                    &repo,
                    &[
                        "symbolic-ref",
                        "refs/remotes/origin/HEAD",
                        "refs/remotes/origin/release",
                    ],
                );
            });
            assert_eq!(once, 1, "origin/HEAD moved");
            assert_eq!(
                answer.remote_head.as_deref(),
                Some("refs/remotes/origin/release")
            );
            assert_eq!(answer.base.map(|(n, _)| n).as_deref(), Some("release"));

            let (answer, once) = recomputes(&|| {
                git_in(
                    &repo,
                    &["remote", "add", "second", "https://example.com/second.git"],
                );
            });
            assert_eq!(once, 1, "remote added");
            assert_eq!(answer.remote, "origin", "two remotes fall back to origin");

            let (answer, once) = recomputes(&|| {
                git_in(&repo, &["config", "checkout.defaultRemote", "second"]);
            });
            assert_eq!(once, 1, "config edited");
            assert_eq!(answer.remote, "second");

            let (answer, once) = recomputes(&|| {
                git_in(&repo, &["config", "--unset", "checkout.defaultRemote"]);
            });
            assert_eq!(once, 1, "config unset");
            assert_eq!(answer.remote, "origin");

            let (answer, once) = recomputes(&|| {
                git_in(&repo, &["config", "branch.lane.remote", "second"]);
                git_in(&repo, &["switch", "-c", "lane"]);
            });
            assert_eq!(once, 1, "branch switched");
            assert_eq!(answer.remote, "second");
        });
    }

    /// The lookups read a failed spawn as "not set", so under load a refusal
    /// produced "origin" and no base. A memo must not keep that: the next ask
    /// after load falls has to see the repository, with nothing changed on
    /// disk to invalidate the stamp.
    #[test]
    fn a_default_base_computed_while_spawns_failed_is_not_memoized() {
        // No racy window, as above: a written-a-moment-ago repository is
        // otherwise never kept, and "a clean answer is memoized" is the claim.
        let _kept = ref_cache::retention();
        eager_unhurried(a_refused_default_base_is_not_memoized_body);
    }

    fn a_refused_default_base_is_not_memoized_body() {
        let dir = init_repo_with_remotes(&["origin"], "main");
        let repo = dir.path().canonicalize().unwrap();
        let lookups = || {
            crate::engine::process::spawn_log::spawns_in(&repo)
                .iter()
                .filter(|argv| argv.iter().any(|arg| arg == DEFAULT_BASE_MARKER))
                .count()
                + crate::engine::gix_refs::read_log::count_in(&repo, DEFAULT_BASE_MARKER)
        };
        let refused = crate::engine::process::with_forced_spawn_failure(|| default_base(&repo));
        assert_eq!(
            refused.base, None,
            "every spawn failed, so nothing resolved"
        );
        let reason = refused
            .incomplete
            .clone()
            .expect("the guess says it is one");
        assert!(
            reason.contains("forced by test"),
            "{reason}",
            reason = reason.message()
        );
        assert_eq!(refused.clone().checked(), Err(reason));
        let before = lookups();
        let seen = default_base(&repo);
        assert_eq!(
            lookups() - before,
            1,
            "the refused answer was served from the memo"
        );
        let (name, oid) = seen
            .base
            .clone()
            .expect("the repository's own default base");
        assert_eq!(name, "main");
        let head = String::from_utf8_lossy(&git_output(&repo, &["rev-parse", "HEAD"]).stdout)
            .trim()
            .to_string();
        assert_eq!(oid, head);
        let again = default_base(&repo);
        assert_eq!(lookups() - before, 1, "a clean answer is memoized");
        assert_eq!(again, seen);
        assert_eq!(seen.incomplete, None);
    }

    /// The graph's default-branch label used to read a refused lookup as "this
    /// repository has no default branch".
    #[test]
    fn a_default_branch_read_through_a_refusal_is_an_error_not_none() {
        let dir = init_repo_with_remotes(&["origin"], "main");
        let path = dir.path().to_str().unwrap().to_string();
        let refused = crate::engine::process::with_forced_spawn_failure(|| {
            GitReader::default_branch_name(&path)
        });
        let error = refused.expect_err("a refusal is not an absent default branch");
        assert!(
            error.contains("forced by test"),
            "{error}",
            error = error.message()
        );
        assert_eq!(
            GitReader::default_branch_name(&path).unwrap().as_deref(),
            Some("main")
        );
    }

    /// Under load the leader's lookup is refused, and is rightly not memoized.
    /// The two callers queued behind it then each ran the whole lookup again,
    /// one after the other: three deferrals of ~2 s served in series. Callers
    /// that arrived while it ran share its answer, refused or not, as long as
    /// nothing stamped moved.
    #[test]
    fn callers_queued_behind_a_refused_lookup_share_its_answer() {
        let dir = init_repo_with_remotes(&["origin"], "main");
        let repo = dir.path().canonicalize().unwrap();
        let lookups = {
            let repo = repo.clone();
            move || {
                crate::engine::process::spawn_log::spawns_in(&repo)
                    .iter()
                    .filter(|argv| argv.iter().any(|arg| arg == DEFAULT_BASE_MARKER))
                    .count()
                    + crate::engine::gix_refs::read_log::count_in(&repo, DEFAULT_BASE_MARKER)
            }
        };
        let (entered_tx, entered_rx) = std::sync::mpsc::channel::<()>();
        let leader = {
            let repo = repo.clone();
            std::thread::spawn(move || {
                crate::engine::process::with_forced_spawn_failure_then(
                    move || {
                        let _ = entered_tx.send(());
                        std::thread::sleep(std::time::Duration::from_millis(150));
                    },
                    || default_base(&repo),
                )
            })
        };
        entered_rx
            .recv_timeout(std::time::Duration::from_secs(10))
            .expect("the leader never started its lookup");
        let before = lookups();
        let followers: Vec<_> = (0..2)
            .map(|_| {
                let repo = repo.clone();
                std::thread::spawn(move || default_base(&repo))
            })
            .collect();
        let refused = leader.join().unwrap();
        assert_eq!(refused.base, None);
        for follower in followers {
            assert_eq!(
                follower.join().unwrap(),
                refused,
                "a queued caller ran its own lookup"
            );
        }
        assert_eq!(
            lookups() - before,
            0,
            "queued callers repeated the refused lookup in series"
        );

        let fresh = default_base(&repo);
        assert_eq!(lookups() - before, 1, "a later caller must look again");
        assert_eq!(fresh.base.map(|(name, _)| name).as_deref(), Some("main"));
    }

    /// Readers hammer the memo while a writer moves every input it stamps.
    /// After each change settles, the memo must agree with an uncached
    /// lookup: a reader that stamped before a write must never leave its
    /// answer standing for the writer's state.
    #[test]
    fn the_default_base_tracks_concurrent_ref_and_config_churn() {
        use std::sync::atomic::{AtomicBool, Ordering};
        let dir = init_repo_with_remotes(&["origin", "upstream"], "main");
        let repo = dir.path().canonicalize().unwrap();
        let uncached = compute_default_base;
        let stop = std::sync::Arc::new(AtomicBool::new(false));
        let readers: Vec<_> = (0..3)
            .map(|_| {
                let (repo, stop) = (repo.clone(), std::sync::Arc::clone(&stop));
                std::thread::spawn(move || {
                    while !stop.load(Ordering::Relaxed) {
                        let _ = default_base(&repo);
                    }
                })
            })
            .collect();
        let steps: [&[&str]; 10] = [
            &["commit", "--allow-empty", "-m", "a"],
            &["config", "checkout.defaultRemote", "upstream"],
            &["branch", "master"],
            &["update-ref", "refs/remotes/upstream/trunk", "HEAD"],
            &[
                "symbolic-ref",
                "refs/remotes/upstream/HEAD",
                "refs/remotes/upstream/trunk",
            ],
            &["commit", "--allow-empty", "-m", "b"],
            &["update-ref", "refs/remotes/upstream/trunk", "HEAD"],
            &["config", "--unset", "checkout.defaultRemote"],
            &["branch", "-D", "master"],
            &["pack-refs", "--all"],
        ];
        for (n, step) in steps.iter().enumerate() {
            git_in(&repo, step);
            assert_eq!(
                default_base(&repo),
                uncached(&repo),
                "diverged after step {n}: {step:?}"
            );
        }
        stop.store(true, Ordering::Relaxed);
        for reader in readers {
            reader.join().unwrap();
        }
        assert_eq!(default_base(&repo), uncached(&repo));
    }

    /// The default branch can be nested (`release/main`). Moving it rewrites a
    /// file two directories below `refs/heads`, and only that subdirectory's
    /// mtime moves, so a stamp over the `refs/heads` directory alone served the
    /// old oid until something else changed. The commit is made with
    /// `commit-tree` so no top-level ref moves and the nested write is the only
    /// change the stamp can see.
    #[test]
    fn a_nested_default_branch_that_moves_is_seen_at_once() {
        let dir = init_repo_with_remotes(&["origin"], "main");
        let repo = dir.path().canonicalize().unwrap();
        git_in(
            &repo,
            &["update-ref", "refs/remotes/origin/release/main", "HEAD"],
        );
        git_in(
            &repo,
            &[
                "symbolic-ref",
                "refs/remotes/origin/HEAD",
                "refs/remotes/origin/release/main",
            ],
        );
        git_in(&repo, &["update-ref", "refs/heads/release/main", "HEAD"]);
        eager_unhurried(|| {
            let warm = default_base(&repo);
            assert_eq!(
                warm.base.as_ref().map(|(name, _)| name.as_str()),
                Some("release/main")
            );
            let moved = git_stdout(
                &repo,
                &["commit-tree", "HEAD^{tree}", "-p", "HEAD", "-m", "moves"],
            )
            .trim()
            .to_string();
            git_in(&repo, &["update-ref", "refs/heads/release/main", &moved]);
            assert_eq!(
                default_base(&repo).base.map(|(_, oid)| oid),
                Some(moved),
                "the memo served the oid from before the nested ref moved"
            );
            git_in(&repo, &["branch", "-D", "release/main"]);
            assert_eq!(default_base(&repo), compute_default_base(&repo));
        });
    }

    /// What `hydrate` actually does: the three readers at the same instant on a
    /// repository nobody has asked about yet.
    #[test]
    fn concurrent_first_asks_resolve_the_default_base_once() {
        let dir = init_repo_with_remotes(&["origin"], "main");
        let repo = dir.path().canonicalize().unwrap();
        let path = repo.to_string_lossy().into_owned();
        let barrier = std::sync::Arc::new(std::sync::Barrier::new(3));
        let callers: Vec<std::thread::JoinHandle<()>> = (0..3)
            .map(|which| {
                let path = path.clone();
                let barrier = std::sync::Arc::clone(&barrier);
                std::thread::spawn(move || {
                    barrier.wait();
                    match which {
                        0 => drop(GitReader::list_branches(&path).expect("branches")),
                        1 => drop(GitReader::list_tags(&path).expect("tags")),
                        _ => drop(GitReader::branch_stats(&path).expect("stats")),
                    }
                })
            })
            .collect();
        for caller in callers {
            caller.join().unwrap();
        }
        let lookups = crate::engine::process::spawn_log::spawns_in(&repo)
            .iter()
            .filter(|argv| argv.iter().any(|arg| arg == DEFAULT_BASE_MARKER))
            .count()
            + crate::engine::gix_refs::read_log::count_in(&repo, DEFAULT_BASE_MARKER);
        assert_eq!(lookups, 1);
    }

    #[test]
    fn resolve_default_remote_skips_branch_upstream_when_detached() {
        let dir = init_repo_with_remotes(&["alpha", "beta"], "release");
        git_in(dir.path(), &["config", "branch.release.remote", "beta"]);
        git_in(dir.path(), &["checkout", "--detach"]);
        // Detached HEAD cannot name a branch upstream; ambiguity falls back.
        assert_eq!(resolve_default_remote(dir.path()), "origin");
    }

    fn init_repo_with_533_remote_branches() -> tempfile::TempDir {
        let dir = init_repo_with_remotes(&["origin"], "main");
        let head = git_stdout(dir.path(), &["rev-parse", "HEAD"])
            .trim()
            .to_string();
        let mut updates = String::new();
        for i in 1..=533 {
            updates.push_str(&format!(
                "create refs/remotes/origin/branch-{i:03} {head}\n"
            ));
        }
        let mut child = std::process::Command::new("git")
            .args(["update-ref", "--stdin"])
            .current_dir(dir.path())
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::piped())
            .spawn_locked()
            .expect("spawn git update-ref --stdin");
        {
            use std::io::Write as _;
            child
                .stdin
                .as_mut()
                .expect("stdin")
                .write_all(updates.as_bytes())
                .expect("write updates");
        }
        let out = child.wait_with_output().expect("wait git update-ref");
        assert!(
            out.status.success(),
            "update-ref failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        // Add a remote HEAD symref that must be excluded from counts and listings.
        git_in(
            dir.path(),
            &[
                "symbolic-ref",
                "refs/remotes/origin/HEAD",
                "refs/remotes/origin/branch-001",
            ],
        );
        dir
    }

    #[test]
    fn count_branches_reports_all_533_remote_branches_and_skips_remote_head() {
        let dir = init_repo_with_533_remote_branches();
        let path = dir.path().to_str().unwrap();

        let counts = GitReader::count_branches(path).expect("count_branches");
        assert_eq!(counts.local_total, 1);
        assert_eq!(counts.remote_total, 533);
        assert_eq!(counts.remote_totals_by_remote.get("origin"), Some(&533));
    }

    #[test]
    fn list_branches_page_paginates_533_remote_branches_without_duplicates() {
        let dir = init_repo_with_533_remote_branches();
        let path = dir.path().to_str().unwrap();

        let first = GitReader::list_branches_page(
            path,
            BranchListQuery {
                scope: BranchListScope::Remote,
                remote: Some("origin".to_string()),
                offset: 0,
                limit: Some(50),
                query: None,
            },
        )
        .expect("first page");
        assert_eq!(first.branches.len(), 50);
        assert_eq!(first.total, 533);
        assert!(first.has_more);
        assert_eq!(first.next_offset, Some(50));

        let mut seen: HashSet<String> = first.branches.into_iter().map(|b| b.name).collect();
        let mut cursor = first.next_offset;
        while let Some(offset) = cursor {
            let page = GitReader::list_branches_page(
                path,
                BranchListQuery {
                    scope: BranchListScope::Remote,
                    remote: Some("origin".to_string()),
                    offset,
                    limit: Some(50),
                    query: None,
                },
            )
            .expect("subsequent page");
            assert_eq!(page.total, 533);
            for b in page.branches {
                assert!(
                    seen.insert(b.name.clone()),
                    "duplicate branch across pages: {}",
                    b.name
                );
            }
            if page.has_more {
                assert!(page.next_offset.is_some());
            } else {
                assert_eq!(page.next_offset, None);
            }
            cursor = page.next_offset;
        }
        assert_eq!(seen.len(), 533);
        assert!(seen.contains("origin/branch-001"));
        assert!(seen.contains("origin/branch-533"));
    }

    #[test]
    fn list_branches_page_query_finds_unloaded_remote_branch_533() {
        let dir = init_repo_with_533_remote_branches();
        let path = dir.path().to_str().unwrap();

        let result = GitReader::list_branches_page(
            path,
            BranchListQuery {
                scope: BranchListScope::Remote,
                remote: None,
                offset: 0,
                limit: Some(50),
                query: Some("branch-533".to_string()),
            },
        )
        .expect("query search");
        assert_eq!(result.total, 1);
        assert!(!result.has_more);
        assert_eq!(result.next_offset, None);
        assert_eq!(result.branches.len(), 1);
        assert_eq!(result.branches[0].name, "origin/branch-533");
        assert_eq!(result.branches[0].remote_name.as_deref(), Some("origin"));
    }

    /// Wire format verified against real git: a `-z` numstat rename record is
    /// `add\tdel\t\0<old>\0<new>\0` — the empty path field announces that the
    /// pre-image and post-image follow as complete NUL fields.
    #[test]
    fn parse_numstat_keys_rename_by_both_paths() {
        let raw = "3\t1\t\0src/old.rs\0src/new.rs\0-\t-\tbin.dat\0";
        let map = parse_numstat(raw);
        assert_eq!(map.get("src/new.rs"), Some(&(3, 1)));
        assert_eq!(map.get("src/old.rs"), Some(&(3, 1)));
        assert_eq!(map.get("bin.dat"), Some(&(0, 0)));
        assert_eq!(map.len(), 3);
    }

    #[test]
    fn parse_numstat_plain_records_and_empty_input() {
        assert!(parse_numstat("").is_empty());
        let map = parse_numstat("12\t4\ta.txt\x005\t5\tb.txt\0");
        assert_eq!(map.get("a.txt"), Some(&(12, 4)));
        assert_eq!(map.get("b.txt"), Some(&(5, 5)));
    }

    #[test]
    fn parse_numstat_files_reports_renames_under_new_path_only() {
        let files = parse_numstat_files("2\t0\t\0old.txt\0new.txt\0-\t-\timg.png\0");
        assert_eq!(files.len(), 2);
        assert_eq!(files[0].path, "new.txt");
        assert_eq!(files[0].status_code, "R");
        assert_eq!((files[0].additions, files[0].deletions), (2, 0));
        assert_eq!(files[1].path, "img.png");
        assert_eq!(files[1].status_code, "B");
    }

    #[test]
    fn parse_paired_sources_matches_the_new_path_or_a_directory_and_drops_a_cut_record() {
        let out = "R100\0Report.txt\0C.txt\0C75\0src.txt\0pkg/copy.txt\0R90\0a\0pkg/b\0R50\0cut\0";
        assert_eq!(parse_paired_sources(out, "C.txt"), ["Report.txt"]);
        assert_eq!(parse_paired_sources(out, "pkg"), ["src.txt", "a"]);
        assert!(parse_paired_sources(out, "cut").is_empty());
        assert!(parse_paired_sources("", "x").is_empty());
    }

    #[test]
    fn keep_sections_under_reads_the_post_image_path_not_the_ambiguous_header() {
        let patch = "diff --git a/a b/x b/y z.txt\nsimilarity index 90%\nrename from a b/x\nrename to y z.txt\n@@ -1 +1 @@\n-1\n+2\n\
diff --git a/other.txt b/other.txt\nnew file mode 100644\n--- /dev/null\n+++ b/other.txt\t\n@@ -0,0 +1 @@\n+x\n\
diff --git a/pkg/in.bin b/pkg/in.bin\nnew file mode 100644\nBinary files /dev/null and b/pkg/in.bin differ\n\
diff --git a/gone.txt b/gone.txt\ndeleted file mode 100644\n--- a/gone.txt\n+++ /dev/null\n@@ -1 +0,0 @@\n-x\n\
diff --git a/mode.sh b/mode.sh\nold mode 100644\nnew mode 100755\n";
        let only = |path: &str| keep_sections_under(patch, path);
        assert!(only("y z.txt").starts_with("diff --git a/a b/x b/y z.txt"));
        assert_eq!(only("y z.txt").matches("diff --git").count(), 1);
        assert_eq!(only("other.txt").matches("diff --git").count(), 1);
        assert!(only("pkg").contains("pkg/in.bin"));
        assert_eq!(only("pkg").matches("diff --git").count(), 1);
        assert!(only("gone.txt").contains("deleted file mode"));
        assert!(only("mode.sh").contains("new mode 100755"));
        assert!(only("nothing.txt").is_empty());
        assert_eq!(
            only("pk").matches("diff --git").count(),
            0,
            "prefix is not a directory"
        );
    }

    #[test]
    fn list_tags_caps_payload_at_tag_list_cap() {
        use std::io::Write;
        let dir = init_repo_with_remotes(&[], "main");
        git_in(dir.path(), &["commit", "--allow-empty", "-m", "second"]);
        let head = String::from_utf8(
            std::process::Command::new("git")
                .args(["rev-parse", "HEAD"])
                .current_dir(dir.path())
                .output_locked()
                .unwrap()
                .stdout,
        )
        .unwrap();
        let head = head.trim().to_string();
        // Batch-create more than the cap in one process; lightweight tags are
        // plain refs so update-ref is equivalent to `git tag` here.
        let mut stdin_cmd = std::process::Command::new("git")
            .args(["update-ref", "--stdin"])
            .current_dir(dir.path())
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn_locked()
            .expect("spawn update-ref");
        {
            let stdin = stdin_cmd.stdin.as_mut().expect("stdin pipe");
            for i in 0..TAG_LIST_CAP + 7 {
                writeln!(stdin, "create refs/tags/bulk-{i:04} {head}").unwrap();
            }
        }
        assert!(stdin_cmd.wait().unwrap().success());
        drop(stdin_cmd);

        let repo_path = dir.path().to_string_lossy().to_string();
        let listed = GitReader::list_tags(&repo_path).expect("tags");
        assert_eq!(listed.tags.len(), TAG_LIST_CAP, "payload must be capped");
        assert_eq!(
            listed.total_count,
            TAG_LIST_CAP + 7,
            "total_count must expose the true tag count before truncation"
        );
        assert!(
            listed.truncated,
            "a cap that hid older tags must say so, not look like the whole history"
        );
        assert!(listed.tags.iter().all(|t| t.name.starts_with("bulk-")));

        // Page 2 picks up the remaining 7 tags with no overlap and truncated=false.
        let page2 = GitReader::list_tags_page(&repo_path, TAG_LIST_CAP, Some(TAG_LIST_CAP))
            .expect("second page");
        assert_eq!(page2.tags.len(), 7);
        assert_eq!(page2.total_count, TAG_LIST_CAP + 7);
        assert!(!page2.truncated);
        let first_names: std::collections::HashSet<&str> =
            listed.tags.iter().map(|t| t.name.as_str()).collect();
        assert!(page2
            .tags
            .iter()
            .all(|t| !first_names.contains(t.name.as_str())));

        // Unbounded limit (None) returns all tags from offset 0.
        let all = GitReader::list_tags_page(&repo_path, 0, None).expect("all tags");
        assert_eq!(all.tags.len(), TAG_LIST_CAP + 7);
        assert_eq!(all.total_count, TAG_LIST_CAP + 7);
        assert!(!all.truncated);

        // Offset past total_count clamps cleanly to an empty page.
        let past_end = GitReader::list_tags_page(&repo_path, TAG_LIST_CAP + 100, Some(50))
            .expect("past end page");
        assert!(past_end.tags.is_empty());
        assert_eq!(past_end.total_count, TAG_LIST_CAP + 7);
        assert!(!past_end.truncated);
    }

    #[test]
    fn list_tags_measures_each_tag_against_the_default_base() {
        let dir = init_repo_with_remotes(&[], "main");
        git_in(dir.path(), &["tag", "on-main"]);
        git_in(dir.path(), &["switch", "-c", "side"]);
        git_in(dir.path(), &["commit", "--allow-empty", "-m", "side one"]);
        git_in(dir.path(), &["commit", "--allow-empty", "-m", "side two"]);
        git_in(dir.path(), &["tag", "off-main"]);
        git_in(dir.path(), &["switch", "main"]);
        git_in(
            dir.path(),
            &["commit", "--allow-empty", "-m", "main moves on"],
        );

        let listed = GitReader::list_tags(&dir.path().to_string_lossy()).expect("tags");

        // Work preserved on a tag and never merged. `git branch --contains`
        // says nothing about this commit, which is the whole reason the field
        // exists.
        let off = tag_named(&listed, "off-main");
        assert_eq!(off.commits_ahead_of_base, 2);
        assert_eq!(off.commits_behind_base, 1);
        assert_eq!(off.compared_to.as_deref(), Some("main"));

        // Contained in the base. Zero ahead WITH a base named is what lets a
        // caller say "merged"; being behind is not evidence either way.
        let on = tag_named(&listed, "on-main");
        assert_eq!(on.commits_ahead_of_base, 0);
        assert_eq!(on.commits_behind_base, 1);
        assert_eq!(on.compared_to.as_deref(), Some("main"));
    }

    #[test]
    fn list_tags_reports_the_commit_an_annotated_tag_peels_to() {
        let dir = init_repo_with_remotes(&[], "main");
        git_in(dir.path(), &["tag", "-a", "release", "-m", "annotated"]);
        git_in(dir.path(), &["tag", "lightweight"]);
        let head = rev_parse(dir.path(), "HEAD");
        assert_ne!(
            rev_parse(dir.path(), "release"),
            head,
            "an annotated tag must have its own object for this test to mean anything"
        );

        let listed = GitReader::list_tags(&dir.path().to_string_lossy()).expect("tags");

        // The tag object's id is not on the graph: matching it against a
        // commit finds nothing.
        assert_eq!(tag_named(&listed, "release").commit_id, head);
        assert_eq!(tag_named(&listed, "lightweight").commit_id, head);
    }

    #[test]
    fn list_tags_names_no_base_for_a_tag_git_could_not_compare() {
        let dir = init_repo_with_remotes(&[], "main");
        std::fs::write(dir.path().join("payload.txt"), b"contents").expect("write payload");
        git_in(dir.path(), &["add", "payload.txt"]);
        git_in(dir.path(), &["commit", "-m", "add payload"]);
        let blob = rev_parse(dir.path(), "HEAD:payload.txt");
        git_in(
            dir.path(),
            &["tag", "-a", "blobbed", "-m", "tag on a blob", &blob],
        );
        git_in(dir.path(), &["tag", "ordinary"]);

        let listed = GitReader::list_tags(&dir.path().to_string_lossy()).expect("tags");

        // `git tag -l` prints an error for this row and still exits 0, leaving
        // the field empty. Zeros with a base named would render as "already
        // merged, safe to delete" for a tag that is not even a commit.
        let blobbed = tag_named(&listed, "blobbed");
        assert_eq!(blobbed.compared_to, None);
        assert_eq!(blobbed.commits_ahead_of_base, 0);
        assert_eq!(blobbed.commits_behind_base, 0);

        // One uncomparable row must not blind the others.
        assert_eq!(
            tag_named(&listed, "ordinary").compared_to.as_deref(),
            Some("main")
        );
    }

    /// (name, is_remote, remote_name, ahead, behind, compared_to)
    type BranchRow = (String, bool, Option<String>, usize, usize, Option<String>);
    /// (name, commit_id, message, ahead, behind, compared_to)
    type TagRow = (String, String, Option<String>, usize, usize, Option<String>);

    /// A repository whose refs stress every listing that measures against the
    /// default base: a slashed branch, a branch named with unicode and `@`,
    /// a diverged `main`, a remote-tracking ref, the remote's `HEAD` symref,
    /// and lightweight and annotated tags. Returns the oids by name.
    fn ahead_behind_fixture() -> (tempfile::TempDir, HashMap<&'static str, String>) {
        let dir = init_repo_with_remotes(&["origin"], "main");
        let path = dir.path();
        let seed = rev_parse(path, "main");
        git_in(path, &["switch", "-c", "feature/a"]);
        git_in(path, &["commit", "--allow-empty", "-m", "a1"]);
        git_in(path, &["commit", "--allow-empty", "-m", "a2"]);
        git_in(path, &["switch", "main"]);
        git_in(path, &["switch", "-c", "\u{fc}n\u{ef}/\u{e7}@x"]);
        git_in(path, &["commit", "--allow-empty", "-m", "odd work"]);
        git_in(path, &["switch", "main"]);
        git_in(path, &["commit", "--allow-empty", "-m", "main moves"]);
        let main = rev_parse(path, "main");
        let feature = rev_parse(path, "feature/a");
        let odd = rev_parse(path, "\u{fc}n\u{ef}/\u{e7}@x");
        git_in(path, &["update-ref", "refs/remotes/origin/side", &feature]);
        git_in(path, &["update-ref", "refs/remotes/origin/main", &main]);
        git_in(
            path,
            &[
                "symbolic-ref",
                "refs/remotes/origin/HEAD",
                "refs/remotes/origin/main",
            ],
        );
        git_in(path, &["tag", "v0", &seed]);
        git_in(path, &["tag", "v1", &feature]);
        git_in(path, &["tag", "-a", "v2", "-m", "release two", &odd]);
        let oids = HashMap::from([
            ("seed", seed),
            ("main", main),
            ("feature", feature),
            ("odd", odd),
        ]);
        (dir, oids)
    }

    /// Pins what `list_branches` reports against the base, row by row, on the
    /// fixture above: the contract the shared ahead-behind listing keeps.
    #[test]
    fn list_branches_pins_the_base_counts_of_every_row() {
        let (dir, oids) = ahead_behind_fixture();
        let listed = GitReader::list_branches(dir.path().to_str().unwrap()).unwrap();
        let rows: Vec<BranchRow> = listed
            .iter()
            .map(|b| {
                (
                    b.name.clone(),
                    b.is_remote,
                    b.remote_name.clone(),
                    b.commits_ahead_of_base,
                    b.commits_behind_base,
                    b.compared_to.clone(),
                )
            })
            .collect();
        let base = Some("main".to_string());
        let remote = Some("origin".to_string());
        let mut expected = vec![
            ("feature/a".to_string(), false, None, 2, 1, base.clone()),
            (
                "\u{fc}n\u{ef}/\u{e7}@x".to_string(),
                false,
                None,
                1,
                1,
                base.clone(),
            ),
            ("main".to_string(), false, None, 0, 0, base.clone()),
            (
                "origin/main".to_string(),
                true,
                remote.clone(),
                0,
                0,
                base.clone(),
            ),
            (
                "origin/side".to_string(),
                true,
                remote.clone(),
                2,
                1,
                base.clone(),
            ),
        ];
        let mut rows = rows;
        rows.sort();
        expected.sort();
        assert_eq!(rows, expected, "origin/HEAD is a symref and is not listed");
        let tips: HashMap<&str, &str> = listed
            .iter()
            .map(|b| (b.name.as_str(), b.tip_commit_id.as_str()))
            .collect();
        assert_eq!(tips["feature/a"], oids["feature"]);
        assert_eq!(tips["\u{fc}n\u{ef}/\u{e7}@x"], oids["odd"]);
        assert!(listed.iter().find(|b| b.name == "main").unwrap().is_default);
    }

    #[test]
    fn list_tags_pins_the_base_counts_of_every_row() {
        let (dir, oids) = ahead_behind_fixture();
        let listed = GitReader::list_tags(dir.path().to_str().unwrap()).unwrap();
        assert!(!listed.truncated);
        let mut rows: Vec<TagRow> = listed
            .tags
            .iter()
            .map(|t| {
                (
                    t.name.clone(),
                    t.commit_id.clone(),
                    t.message.clone(),
                    t.commits_ahead_of_base,
                    t.commits_behind_base,
                    t.compared_to.clone(),
                )
            })
            .collect();
        rows.sort();
        let base = Some("main".to_string());
        let mut expected = vec![
            (
                "v0".to_string(),
                oids["seed"].clone(),
                Some("seed".to_string()),
                0,
                1,
                base.clone(),
            ),
            (
                "v1".to_string(),
                oids["feature"].clone(),
                Some("a2".to_string()),
                2,
                1,
                base.clone(),
            ),
            (
                "v2".to_string(),
                oids["odd"].clone(),
                Some("release two".to_string()),
                1,
                1,
                base.clone(),
            ),
        ];
        expected.sort();
        assert_eq!(rows, expected);
    }

    #[test]
    fn tip_counts_pin_every_branch_and_remote_tracking_tip() {
        let (dir, oids) = ahead_behind_fixture();
        let counts = tip_counts_against(dir.path(), &oids["main"]).expect("a listing");
        let expected = HashMap::from([
            (oids["main"].clone(), (0, 0)),
            (oids["feature"].clone(), (2, 1)),
            (oids["odd"].clone(), (1, 1)),
        ]);
        assert_eq!(
            counts, expected,
            "tags are not read, a shared tip is one key"
        );
    }

    /// The tip counts are their own narrow listing (the branch list's extra
    /// fields tripled their cold cost), kept under the same stamp: a repeat is
    /// served kept, and a ref written after it is a miss that reads the new
    /// tip, never the kept answer.
    #[test]
    fn tip_counts_reuse_the_branch_list_and_see_a_ref_written_after_it() {
        let _held = ref_cache::retention();
        let (dir, oids) = ahead_behind_fixture();
        let path = dir.path().to_str().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let listings = || {
            process::spawn_log::spawns_in(&root)
                .iter()
                .filter(|argv| argv.iter().any(|a| a.contains("%(ahead-behind:")))
                .count()
        };
        eager_unhurried(|| {
            let before = listings();
            GitReader::list_branches(path).unwrap();
            let counts = tip_counts_against(&root, &oids["main"]).unwrap();
            assert_eq!(counts.len(), 3);
            assert_eq!(listings() - before, 2, "the narrow tip query is its own");
            tip_counts_against(&root, &oids["main"]).unwrap();
            assert_eq!(listings() - before, 2, "a repeat is the kept answer");

            git_in(dir.path(), &["branch", "fresh", &oids["feature"]]);
            git_in(dir.path(), &["branch", "newer", &oids["seed"]]);
            let counts = tip_counts_against(&root, &oids["main"]).unwrap();
            assert_eq!(counts.len(), 4, "the seed tip is new to the listing");
            assert_eq!(counts[&oids["seed"]], (0, 1));
            assert_eq!(listings() - before, 3, "the new refs were a miss");
        });
    }

    #[test]
    fn a_listing_row_with_the_wrong_field_count_is_an_error_not_a_dropped_ref() {
        let two = |text: &str, measured: bool| AheadBehindListing {
            text: text.to_string(),
            fields: 2,
            measured,
        };
        let listing = two("a\0b\nc\0d\n", false);
        let rows = listing.rows().unwrap();
        assert_eq!(rows[1].fields, vec!["c", "d"]);
        assert_eq!(rows[1].counts, None);
        let listing = two("a\0b\0 3 4 \n", true);
        let rows = listing.rows().unwrap();
        assert_eq!((rows[0].fields.len(), rows[0].counts), (2, Some((3, 4))));
        let listing = two("a\0b\0junk\n", true);
        let rows = listing.rows().unwrap();
        assert_eq!(rows[0].counts, None, "an unparsed count is uncompared");
        for bad in ["a\n", "a\0b\0c\n", "a\0b\nc\n"] {
            let err = two(bad, false).rows().map(|_| ()).unwrap_err();
            assert!(
                err.contains("expected 2"),
                "{bad:?}: {err}",
                err = err.message()
            );
        }
        assert!(two("a\0b\n", true).rows().is_err());
    }

    #[test]
    fn tip_counts_answer_none_for_a_base_git_cannot_measure() {
        let (dir, _) = ahead_behind_fixture();
        assert_eq!(tip_counts_against(dir.path(), "not-an-oid"), None);
        let missing = "0123456789abcdef0123456789abcdef01234567";
        assert_eq!(tip_counts_against(dir.path(), missing), None);
    }

    /// A git that rejects the ahead-behind atom: one retry without it, the
    /// rows still listed, every one uncompared rather than zero-ahead.
    #[test]
    fn listings_degrade_to_uncompared_rows_when_git_rejects_the_atom() {
        let (dir, oids) = ahead_behind_fixture();
        let path = dir.path().to_str().unwrap();
        let atom = format!("%00%(ahead-behind:{})", oids["main"]);
        let listing_spawns = |name: &str| {
            process::spawn_log::spawns_in(&dir.path().canonicalize().unwrap())
                .iter()
                .filter(|argv| argv.iter().any(|a| a == name))
                .count()
        };

        let branch_arg = format!("--format={BRANCH_LIST_FORMAT}{atom}");
        let before = listing_spawns("for-each-ref");
        let branches =
            process::with_forced_spawn_failure_of(&branch_arg, || GitReader::list_branches(path))
                .unwrap();
        assert_eq!(branches.len(), 5);
        assert!(branches
            .iter()
            .all(|b| b.compared_to.is_none() && b.commits_ahead_of_base == 0));
        assert_eq!(
            listing_spawns("for-each-ref") - before,
            2,
            "the refused listing and one retry, never a third"
        );

        let tag_arg = format!("--format={TAG_LIST_FORMAT}{atom}");
        let tags =
            process::with_forced_spawn_failure_of(&tag_arg, || GitReader::list_tags(path)).unwrap();
        assert_eq!(tags.tags.len(), 3);
        assert!(tags
            .tags
            .iter()
            .all(|t| t.compared_to.is_none() && t.commits_behind_base == 0));
    }

    #[test]
    fn listings_of_an_unborn_repository_name_no_base_and_fail_nothing() {
        let dir = tempfile::TempDir::new().unwrap();
        git_in(dir.path(), &["init", "-b", "main"]);
        let path = dir.path().to_str().unwrap();
        assert!(GitReader::list_branches(path).unwrap().is_empty());
        let tags = GitReader::list_tags(path).unwrap();
        assert!(tags.tags.is_empty() && !tags.truncated);
    }

    #[test]
    fn list_branches_populates_worktree_path_without_extra_subprocess() {
        let dir = init_repo_with_remotes(&[], "main");
        git_in(dir.path(), &["branch", "idle-branch"]);
        let wt_parent = tempfile::TempDir::new().unwrap();
        let wt_path = wt_parent.path().join("linked-wt");
        git_in(
            dir.path(),
            &[
                "worktree",
                "add",
                "-b",
                "linked-branch",
                wt_path.to_str().unwrap(),
            ],
        );
        let repo_canon = dir.path().canonicalize().unwrap();
        let wt_canon = wt_path.canonicalize().unwrap();

        let before = process::spawn_log::spawns_in(&repo_canon)
            .iter()
            .filter(|argv| argv.iter().any(|a| a == "worktree"))
            .count();

        let branches = GitReader::list_branches(dir.path().to_str().unwrap()).unwrap();

        let after = process::spawn_log::spawns_in(&repo_canon)
            .iter()
            .filter(|argv| argv.iter().any(|a| a == "worktree"))
            .count();
        assert_eq!(
            after - before,
            0,
            "list_branches must not spawn git worktree"
        );

        let main = branches
            .iter()
            .find(|b| !b.is_remote && b.name == "main")
            .unwrap();
        assert!(main.is_current);
        assert_eq!(
            main.worktree_path
                .as_deref()
                .map(|p| std::path::Path::new(p).canonicalize().unwrap()),
            Some(repo_canon)
        );

        let linked = branches
            .iter()
            .find(|b| !b.is_remote && b.name == "linked-branch")
            .unwrap();
        assert!(!linked.is_current);
        assert_eq!(
            linked
                .worktree_path
                .as_deref()
                .map(|p| std::path::Path::new(p).canonicalize().unwrap()),
            Some(wt_canon)
        );

        let idle = branches
            .iter()
            .find(|b| !b.is_remote && b.name == "idle-branch")
            .unwrap();
        assert!(!idle.is_current);
        assert!(idle.worktree_path.is_none());
    }

    #[test]
    fn branch_refs_always_yield_two_counts() {
        // The assumption that lets the BRANCH listing keep the lenient parser:
        // every ref it reads is commit-ish, so git always emits "<n> <m>". The
        // strict tag parser is the oracle — if any branch row stops parsing,
        // `list_branches` would start reporting unmeasured branches as merged.
        let dir = init_repo_with_remotes(&["origin"], "main");
        git_in(dir.path(), &["switch", "-c", "side"]);
        git_in(dir.path(), &["commit", "--allow-empty", "-m", "side work"]);
        git_in(dir.path(), &["switch", "main"]);
        git_in(dir.path(), &["commit", "--allow-empty", "-m", "main work"]);
        let main_oid = rev_parse(dir.path(), "main");
        let side_oid = rev_parse(dir.path(), "side");
        // A remote-tracking ref, which `list_branches` reads alongside heads.
        git_in(
            dir.path(),
            &["update-ref", "refs/remotes/origin/side", &side_oid],
        );

        let format = format!("--format=%(refname)%00%(ahead-behind:{main_oid})");
        let listed = git_text(
            dir.path(),
            &[
                "for-each-ref",
                format.as_str(),
                "refs/heads/",
                "refs/remotes/",
            ],
        )
        .expect("listing");

        let mut rows = 0;
        for line in listed.lines() {
            let (refname, field) = line.split_once('\x00').expect("two fields");
            assert!(
                parse_ahead_behind_pair(field).is_some(),
                "{refname} produced {field:?}, which the lenient parser would read as (0, 0)"
            );
            rows += 1;
        }
        assert_eq!(rows, 3, "two heads and one remote-tracking ref");
    }

    #[test]
    fn parse_ahead_behind_pair_rejects_everything_that_is_not_two_counts() {
        assert_eq!(parse_ahead_behind_pair("2 1"), Some((2, 1)));
        assert_eq!(parse_ahead_behind_pair("3 12"), Some((3, 12)));
        assert_eq!(parse_ahead_behind_pair("  0   0  "), Some((0, 0)));
        assert_eq!(parse_ahead_behind_pair(" 4   9 "), Some((4, 9)));
        // Inherited from the retired lenient parser's cases: it read these as
        // (7, 0) and (0, 0), i.e. "measured, and nothing ahead".
        assert_eq!(parse_ahead_behind_pair("junk data"), None);
        // The empty field git leaves behind for a tag it refused to compare.
        assert_eq!(parse_ahead_behind_pair(""), None);
        assert_eq!(parse_ahead_behind_pair("   "), None);
        assert_eq!(parse_ahead_behind_pair("2"), None);
        assert_eq!(parse_ahead_behind_pair("2 1 0"), None);
        assert_eq!(parse_ahead_behind_pair("a b"), None);
        assert_eq!(parse_ahead_behind_pair("-1 2"), None);
    }

    #[test]
    fn test_strip_remote_prefix_and_tracking() {
        assert_eq!(
            strip_remote_prefix("origin/feat/a", Some("origin")),
            "feat/a"
        );
        assert_eq!(strip_remote_prefix("origin/feat/a", None), "origin/feat/a");
        assert_eq!(strip_remote_prefix("main", Some("origin")), "main");
        assert_eq!(
            strip_remote_prefix("originate/x", Some("origin")),
            "originate/x"
        );
        assert_eq!(
            strip_remote_tracking("refs/remotes/origin/main", "origin"),
            Some("main")
        );
        assert_eq!(
            strip_remote_tracking("refs/remotes/origin/feat/a", "origin"),
            Some("feat/a")
        );
        assert_eq!(
            strip_remote_tracking("refs/remotes/upstream/main", "origin"),
            None
        );
    }

    /// `patch` reduced to the sections under `path`, as one whole read.
    fn keep_sections_under(patch: &str, path: &str) -> String {
        let whole = DiffPayload {
            text: patch.to_string(),
            truncated: false,
            truncation_reason: None,
            secret_findings: Vec::new(),
            secret_findings_total: 0,
        };
        keep_payload_under(whole, path).map_or_else(String::new, |kept| kept.text)
    }

    fn rev_parse_at(dir: &Path, rev: &str) -> String {
        let out = std::process::Command::new("git")
            .args(["rev-parse", rev])
            .current_dir(dir)
            .output_locked()
            .unwrap();
        assert!(out.status.success());
        String::from_utf8(out.stdout).unwrap().trim().to_string()
    }

    #[test]
    fn resolve_default_base_on_uses_one_for_each_ref() {
        let dir = init_repo_with_remotes(&[], "main");
        let resolved = resolve_default_base_on(dir.path(), "origin", None);
        assert_eq!(resolved.as_ref().map(|(n, _)| n.as_str()), Some("main"));
        assert_eq!(resolved.unwrap().1, rev_parse_at(dir.path(), "HEAD"));
    }

    #[test]
    fn identical_tips_share_compute_and_base_equals_tip_is_zero() {
        unhurried(|| {
            use std::io::Write;
            let dir = init_repo_with_remotes(&[], "main");
            std::fs::write(dir.path().join("base.txt"), "one\n").unwrap();
            git_in(dir.path(), &["add", "base.txt"]);
            git_in(dir.path(), &["commit", "-m", "base"]);
            let main_oid = rev_parse_at(dir.path(), "HEAD");

            git_in(dir.path(), &["checkout", "-q", "-b", "topic"]);
            std::fs::write(dir.path().join("feat.txt"), "a\nb\nc\n").unwrap();
            git_in(dir.path(), &["add", "feat.txt"]);
            git_in(dir.path(), &["commit", "-m", "topic"]);
            let topic_oid = rev_parse_at(dir.path(), "HEAD");
            git_in(dir.path(), &["checkout", "-q", "main"]);

            let mut stdin_cmd = std::process::Command::new("git")
                .args(["update-ref", "--stdin"])
                .current_dir(dir.path())
                .stdin(std::process::Stdio::piped())
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .spawn_locked()
                .expect("spawn update-ref");
            {
                let mut stdin = stdin_cmd.stdin.take().expect("stdin");
                for i in 0..16 {
                    writeln!(stdin, "create refs/heads/shared-{i:02} {topic_oid}").unwrap();
                }
                for i in 0..8 {
                    writeln!(stdin, "create refs/heads/pointer-{i:02} {main_oid}").unwrap();
                }
            }
            assert!(stdin_cmd.wait().unwrap().success());

            let path = dir.path().to_str().unwrap();
            let first = GitReader::branch_stats(path).expect("stats 1");
            assert!(!first.capped);
            assert_eq!(first.updates.len(), 16 + 8 + 1); // shared + pointer + topic
            assert_eq!(first.computed, first.updates.len());
            assert_eq!(first.cached, 0);
            let topic_churn = first
                .updates
                .iter()
                .find(|u| u.name == "topic")
                .expect("topic");
            assert_eq!(topic_churn.files_changed, 1);
            assert!(topic_churn.additions > 0);
            for i in 0..16 {
                let u = first
                    .updates
                    .iter()
                    .find(|u| u.name == format!("shared-{i:02}"))
                    .unwrap_or_else(|| panic!("shared-{i:02}"));
                assert_eq!(u.tip_commit_id, topic_oid);
                assert_eq!(u.additions, topic_churn.additions);
                assert_eq!(u.files_changed, 1);
            }
            for i in 0..8 {
                let u = first
                    .updates
                    .iter()
                    .find(|u| u.name == format!("pointer-{i:02}"))
                    .unwrap_or_else(|| panic!("pointer-{i:02}"));
                assert_eq!(u.tip_commit_id, main_oid);
                assert_eq!(
                    (u.additions, u.deletions, u.commits_ahead_of_base),
                    (0, 0, 0)
                );
            }

            let second = GitReader::branch_stats(path).expect("stats 2");
            assert_eq!(second.computed, 0);
            assert_eq!(second.cached, first.updates.len());
            assert_eq!(
                serde_json::to_string(&first.updates).unwrap(),
                serde_json::to_string(&second.updates).unwrap()
            );
        });
    }

    #[test]
    fn test_b64_encode_padding() {
        assert_eq!(b64_encode(b"Man"), "TWFu");
        assert_eq!(b64_encode(b"Ma"), "TWE=");
        assert_eq!(b64_encode(b"M"), "TQ==");
    }

    #[test]
    fn test_working_tree_size_check_rejects_oversize() {
        let dir = tempfile::TempDir::new().unwrap();
        let small = dir.path().join("small.txt");
        std::fs::write(&small, b"ok").unwrap();
        assert!(check_working_tree_size(&small, 4).is_ok());
        assert_eq!(
            check_working_tree_size(&small, 1).unwrap_err(),
            "file exceeds the 0 MB working-tree size limit"
        );

        // Sparse file: metadata reports the oversized length without the
        // bytes ever existing on disk, so this stays cheap.
        let sparse = dir.path().join("sparse.bin");
        std::fs::File::create(&sparse)
            .unwrap()
            .set_len(MAX_WORKING_TREE_BYTES + 1)
            .unwrap();
        let err = check_working_tree_size(&sparse, MAX_WORKING_TREE_BYTES).unwrap_err();
        assert!(
            err.contains("working-tree size limit"),
            "got: {err}",
            err = err.message()
        );
    }

    #[test]
    fn test_get_file_blob_refuses_oversize_working_tree_file() {
        let dir = tempfile::TempDir::new().unwrap();
        let output = std::process::Command::new("git")
            .arg("init")
            .current_dir(dir.path())
            .output_locked()
            .expect("spawn git init");
        assert!(output.status.success());
        crate::test_support::trust_repo(dir.path());

        // Sparse 64 MiB+1 file: get_file_blob must reject on metadata before
        // attempting the (never-materialized) read.
        let big = dir.path().join("big.bin");
        std::fs::File::create(&big)
            .unwrap()
            .set_len(MAX_WORKING_TREE_BYTES + 1)
            .unwrap();
        let err = GitReader::get_file_blob(&dir.path().to_string_lossy(), "big.bin", None)
            .expect_err("oversized working-tree file");
        assert!(
            err.contains("working-tree size limit"),
            "got: {err}",
            err = err.message()
        );
    }

    /// Coverage.py reports `SF:__main__.py` for `python -m` runs. That path is
    /// often absent from both the working tree and the index. The index fallback
    /// used to call `git show :__main__.py`, which git parses as an ambiguous
    /// revision/pathspec rather than "not in the index", and CoverageViewer
    /// logged that fatal as a panel warning.
    #[test]
    fn get_file_blob_missing_dunder_main_is_not_an_ambiguous_revision() {
        let dir = tempfile::TempDir::new().unwrap();
        let output = std::process::Command::new("git")
            .arg("init")
            .current_dir(dir.path())
            .output_locked()
            .expect("spawn git init");
        assert!(output.status.success());
        crate::test_support::trust_repo(dir.path());

        let err = GitReader::get_file_blob(&dir.path().to_string_lossy(), "__main__.py", None)
            .expect_err("synthetic coverage.py path is not in this repo");
        assert!(
            !err.contains("ambiguous argument"),
            "index fallback must not pass :__main__.py to git show; got: {err}",
            err = err.message()
        );
        assert!(
            !err.contains("unknown revision or path"),
            "git DWIM fatals must not leak as file-content errors; got: {err}",
            err = err.message()
        );
        assert!(
            err.contains("File not found: __main__.py"),
            "missing index blob must be a stable not-found error; got: {err}",
            err = err.message()
        );
    }

    #[test]
    fn get_file_blob_reads_indexed_dunder_main_after_working_tree_delete() {
        let dir = tempfile::TempDir::new().unwrap();
        let output = std::process::Command::new("git")
            .arg("init")
            .current_dir(dir.path())
            .output_locked()
            .expect("spawn git init");
        assert!(output.status.success());
        crate::test_support::trust_repo(dir.path());
        std::fs::write(dir.path().join("__main__.py"), "print(1)\n").unwrap();
        let add = std::process::Command::new("git")
            .args(["add", "--", "__main__.py"])
            .current_dir(dir.path())
            .output_locked()
            .expect("spawn git add");
        assert!(
            add.status.success(),
            "{}",
            String::from_utf8_lossy(&add.stderr)
        );
        std::fs::remove_file(dir.path().join("__main__.py")).unwrap();

        let blob = GitReader::get_file_blob(&dir.path().to_string_lossy(), "__main__.py", None)
            .expect("index still holds the blob");
        assert_eq!(blob.text.as_deref(), Some("print(1)\n"));
    }

    /// `git show :0:foo*.py` (and `HEAD:foo*.py`) on a missing path exits 0
    /// with empty stdout once the repo has commits. Coverage would then show
    /// a blank file instead of the empty-state. The index/commit readers must
    /// not concatenate user paths into git object names.
    #[test]
    fn get_file_blob_missing_glob_names_are_not_empty_success() {
        let dir = init_git_repo();
        seed_commit(dir.path());
        let repo = dir.path();
        for path in ["foo*.py", "*", "foo?.py", "foo[ab].py"] {
            assert_blob_missing(repo, path, None);
            assert_blob_missing(repo, path, Some("HEAD"));
        }
    }

    #[test]
    fn get_file_blob_empty_repo_missing_glob_is_not_a_head_fatal() {
        let dir = init_git_repo();
        assert_blob_missing(dir.path(), "foo*.py", None);
        assert_blob_missing(dir.path(), "*", None);
        assert_blob_missing(dir.path(), "__main__.py", None);
    }

    #[test]
    fn get_file_blob_missing_commit_path_is_file_not_found() {
        let dir = init_git_repo();
        seed_commit(dir.path());
        assert_blob_missing(dir.path(), "__main__.py", Some("HEAD"));
        assert_blob_missing(dir.path(), "foo*.py", Some("HEAD"));
    }

    #[test]
    fn get_file_blob_missing_adversarial_names_never_use_object_dwim() {
        let dir = init_git_repo();
        seed_commit(dir.path());
        for path in BLOB_DWIM_PATHS {
            assert_blob_missing(dir.path(), path, None);
            assert_blob_missing(dir.path(), path, Some("HEAD"));
        }
        let empty = init_git_repo();
        for path in BLOB_DWIM_PATHS {
            assert_blob_missing(empty.path(), path, None);
        }
    }

    #[test]
    fn get_file_blob_reads_indexed_glob_and_colon_names_after_worktree_delete() {
        let dir = init_git_repo();
        write_and_add_literal(dir.path(), "foo*.py", b"glob-body\n");
        write_and_add_literal(dir.path(), ":colon.py", b"colon-body\n");
        write_and_add_literal(dir.path(), "pkg/__main__.py", b"nested-main\n");
        unlink_if_present(dir.path(), "foo*.py");
        unlink_if_present(dir.path(), ":colon.py");
        unlink_if_present(dir.path(), "pkg/__main__.py");
        let repo = dir.path().to_string_lossy();
        assert_eq!(
            GitReader::get_file_blob(&repo, "foo*.py", None)
                .expect("literal glob name")
                .text
                .as_deref(),
            Some("glob-body\n")
        );
        assert_eq!(
            GitReader::get_file_blob(&repo, ":colon.py", None)
                .expect("leading-colon name")
                .text
                .as_deref(),
            Some("colon-body\n")
        );
        assert_eq!(
            GitReader::get_file_blob(&repo, "pkg/__main__.py", None)
                .expect("nested coverage.py name")
                .text
                .as_deref(),
            Some("nested-main\n")
        );
    }

    #[test]
    fn get_file_blob_roundtrips_every_adversarial_name_through_index_and_head() {
        let dir = init_git_repo();
        let mut extras: Vec<(&str, Vec<u8>)> = Vec::new();
        for (i, path) in BLOB_DWIM_PATHS.iter().enumerate() {
            let body = format!("body-{i}\n").into_bytes();
            if index_can_store_path(path) {
                write_and_add_literal(dir.path(), path, &body);
            } else {
                extras.push((*path, body));
            }
        }
        let staged = staged_paths(dir.path());
        for path in BLOB_DWIM_PATHS {
            if index_can_store_path(path) {
                assert!(
                    staged.iter().any(|p| p == path),
                    "index missing {path}: {staged:?}"
                );
            } else {
                assert!(
                    staged.iter().all(|p| p != path),
                    "Git for Windows must not hold drive-shaped {path} in the index: {staged:?}"
                );
            }
        }
        commit_index_union_mktree(dir.path(), &extras, "all names");
        let trees = head_tree_paths(dir.path());
        for path in BLOB_DWIM_PATHS {
            assert!(
                trees.iter().any(|p| p == path),
                "tree missing {path}: {trees:?}"
            );
        }
        let repo = dir.path().to_string_lossy();
        for (i, path) in BLOB_DWIM_PATHS.iter().enumerate() {
            let want = format!("body-{i}\n");
            assert_eq!(
                GitReader::get_file_blob(&repo, path, Some("HEAD"))
                    .unwrap_or_else(|e| panic!("HEAD {path}: {e}; tree={trees:?}", e = e.message()))
                    .text
                    .as_deref(),
                Some(want.as_str()),
                "HEAD {path}"
            );
            if index_can_store_path(path) {
                unlink_if_present(dir.path(), path);
                assert_eq!(
                    GitReader::get_file_blob(&repo, path, None)
                        .unwrap_or_else(|e| panic!("index {path}: {e}", e = e.message()))
                        .text
                        .as_deref(),
                    Some(want.as_str()),
                    "index {path}"
                );
            } else {
                assert_blob_missing(dir.path(), path, None);
            }
        }
    }

    #[test]
    fn get_file_blob_reads_ads_shaped_commit_path_from_mktree() {
        let dir = init_git_repo();
        commit_root_blob_via_mktree(dir.path(), "0:foo.py", b"ads-head\n");
        let repo = dir.path().to_string_lossy();
        assert_eq!(
            GitReader::get_file_blob(&repo, "0:foo.py", Some("HEAD"))
                .expect("mktree ADS name")
                .text
                .as_deref(),
            Some("ads-head\n")
        );
        let installed = git_output(
            dir.path(),
            &[
                "-c",
                "core.protectNTFS=false",
                "-c",
                "core.protectHFS=false",
                "read-tree",
                "HEAD",
            ],
        );
        if cfg!(windows) {
            assert!(
                !installed.status.success(),
                "Git for Windows must still refuse to install 0:foo.py into the index; stderr={}",
                String::from_utf8_lossy(&installed.stderr)
            );
            let stderr = String::from_utf8_lossy(&installed.stderr);
            assert!(
                stderr.to_ascii_lowercase().contains("invalid path"),
                "expected invalid path from read-tree, got: {stderr}"
            );
            assert_eq!(
                GitReader::get_file_blob(&repo, "0:foo.py", Some("HEAD"))
                    .expect("commit lookup must not depend on read-tree")
                    .text
                    .as_deref(),
                Some("ads-head\n")
            );
            assert_blob_missing(dir.path(), "0:foo.py", None);
        } else {
            assert!(
                installed.status.success(),
                "read-tree HEAD failed: stdout={} stderr={}",
                String::from_utf8_lossy(&installed.stdout),
                String::from_utf8_lossy(&installed.stderr)
            );
            assert_eq!(
                GitReader::get_file_blob(&repo, "0:foo.py", None)
                    .expect("read-tree ADS name")
                    .text
                    .as_deref(),
                Some("ads-head\n")
            );
        }
        commit_root_blob_via_mktree(dir.path(), "foo:bar.py", b"stream-head\n");
        assert_eq!(
            GitReader::get_file_blob(&repo, "foo:bar.py", Some("HEAD"))
                .expect("mktree stream name")
                .text
                .as_deref(),
            Some("stream-head\n")
        );
    }

    #[test]
    fn get_file_content_missing_glob_is_file_not_found() {
        let dir = init_git_repo();
        seed_commit(dir.path());
        let err = GitReader::get_file_content(&dir.path().to_string_lossy(), "foo*.py", None)
            .expect_err("Coverage reads missing globs via get_file_content");
        assert!(
            err.contains("File not found: foo*.py"),
            "got: {err}",
            err = err.message()
        );
    }

    #[test]
    fn get_file_content_from_index_returns_staged_blob_not_working_tree() {
        let dir = init_git_repo();
        seed_commit(dir.path());
        write_and_add_literal(dir.path(), "staged.txt", b"staged-line-1\nstaged-line-2\n");
        std::fs::write(
            dir.path().join("staged.txt"),
            b"working-tree-line-1\nworking-tree-line-2\n",
        )
        .unwrap();
        let repo = dir.path().to_string_lossy();

        let index_text = GitReader::get_file_content_with_options(&repo, "staged.txt", None, true)
            .expect("staged index content");
        assert_eq!(index_text, "staged-line-1\nstaged-line-2\n");

        let worktree_text =
            GitReader::get_file_content_with_options(&repo, "staged.txt", None, false)
                .expect("working tree content");
        assert_eq!(worktree_text, "working-tree-line-1\nworking-tree-line-2\n");
    }

    #[test]
    fn get_file_blob_reads_committed_glob_and_colon_names() {
        let dir = init_git_repo();
        write_and_add_literal(dir.path(), "foo*.py", b"glob-head\n");
        write_and_add_literal(dir.path(), ":colon.py", b"colon-head\n");
        commit_index_without_checkout(dir.path(), "named");
        let repo = dir.path().to_string_lossy();
        assert_eq!(
            GitReader::get_file_blob(&repo, "foo*.py", Some("HEAD"))
                .expect("commit glob name")
                .text
                .as_deref(),
            Some("glob-head\n")
        );
        assert_eq!(
            GitReader::get_file_blob(&repo, ":colon.py", Some("HEAD"))
                .expect("commit colon name")
                .text
                .as_deref(),
            Some("colon-head\n")
        );
    }

    #[test]
    fn get_file_blob_empty_indexed_file_is_not_confused_with_a_missing_glob() {
        let dir = init_git_repo();
        seed_commit(dir.path());
        write_and_add_literal(dir.path(), "empty.txt", b"");
        std::fs::remove_file(dir.path().join("empty.txt")).unwrap();
        let repo = dir.path().to_string_lossy();
        let blob = GitReader::get_file_blob(&repo, "empty.txt", None).expect("empty blob");
        assert_eq!(blob.text.as_deref(), Some(""));
        assert_blob_missing(dir.path(), "foo*.py", None);
    }

    #[test]
    fn get_file_blob_refuses_oversize_index_and_commit_blobs() {
        let dir = init_git_repo();
        let oversized = vec![0u8; (MAX_WORKING_TREE_BYTES as usize) + 1];
        write_and_add_literal(dir.path(), "big.bin", &oversized);
        std::fs::remove_file(dir.path().join("big.bin")).unwrap();
        let repo = dir.path().to_string_lossy();
        let index_err =
            GitReader::get_file_blob(&repo, "big.bin", None).expect_err("oversized index blob");
        assert!(
            index_err.contains("working-tree size limit"),
            "got: {index_err}",
            index_err = index_err.message()
        );

        write_and_add_literal(dir.path(), "big.bin", &oversized);
        git_in(dir.path(), &["commit", "-q", "-m", "huge"]);
        let commit_err = GitReader::get_file_blob(&repo, "big.bin", Some("HEAD"))
            .expect_err("oversized commit blob");
        assert!(
            commit_err.contains("working-tree size limit"),
            "got: {commit_err}",
            commit_err = commit_err.message()
        );
    }

    #[test]
    fn get_file_blob_refuses_index_gitlink() {
        let dir = init_git_repo();
        seed_commit(dir.path());
        let oid = rev_parse(dir.path(), "HEAD");
        git_in(
            dir.path(),
            &[
                "update-index",
                "--add",
                "--cacheinfo",
                &format!("160000,{oid},vendor"),
            ],
        );
        let err = GitReader::get_file_blob(&dir.path().to_string_lossy(), "vendor", None)
            .expect_err("gitlink is not a file blob");
        assert!(
            err.contains("gitlink"),
            "gitlink must not be displayed as an empty file; got: {err}",
            err = err.message()
        );
        assert!(
            !err.contains("ambiguous argument"),
            "got: {err}",
            err = err.message()
        );
    }

    #[cfg(unix)]
    #[test]
    fn get_file_blob_reads_indexed_symlink_text_after_worktree_delete() {
        let dir = init_git_repo();
        std::os::unix::fs::symlink("target.py", dir.path().join("link.py")).unwrap();
        git_in(dir.path(), &["add", "--", "link.py"]);
        std::fs::remove_file(dir.path().join("link.py")).unwrap();
        let blob = GitReader::get_file_blob(&dir.path().to_string_lossy(), "link.py", None)
            .expect("symlink blob");
        assert_eq!(blob.text.as_deref(), Some("target.py"));
    }

    #[cfg(unix)]
    #[test]
    fn get_file_blob_returns_outbound_symlink_text_not_the_target() {
        let dir = tempfile::TempDir::new().unwrap();
        let output = std::process::Command::new("git")
            .arg("init")
            .current_dir(dir.path())
            .output_locked()
            .expect("spawn git init");
        assert!(output.status.success());
        crate::test_support::trust_repo(dir.path());

        let outside = tempfile::TempDir::new().unwrap();
        std::fs::write(outside.path().join("secret.txt"), "top secret").unwrap();
        let target = outside.path().join("secret.txt");
        std::os::unix::fs::symlink(&target, dir.path().join("leak.rs")).unwrap();

        let blob = GitReader::get_file_blob(&dir.path().to_string_lossy(), "leak.rs", None)
            .expect("outbound symlink is readable as the link text");
        let text = blob.text.expect("link text is not binary");
        assert!(
            !text.contains("top secret"),
            "must not follow the symlink; got {text:?}"
        );
        assert!(
            text.contains("secret.txt") || text == target.to_string_lossy(),
            "expected the link target path, got {text:?}"
        );
        assert!(
            GitReader::get_file_blob(&dir.path().to_string_lossy(), "../outside", None).is_err(),
            "lexical escapes stay errors"
        );
    }

    /// Regression (M1+M11): porcelain v1 `-z` lays rename/copy records out as
    /// `XY <new>\0<old>\0` — post-image FIRST — and the paired field must be
    /// consumed for both letters or the parse cursor desyncs.
    #[test]
    fn test_parse_status_records_orders_rename_and_copy_fields() {
        let raw = b"M  kept.txt\0\
                     ?? draft.txt\0\
                     R  renamed-new.txt\0renamed-old.txt\0\
                     C  copy-new.txt\0copy-old.txt\0";
        let records = parse_status_records(raw);
        assert_eq!(records.len(), 4, "every record must decode: {records:?}");

        assert_eq!(records[2].index_status, 'R');
        assert_eq!(records[2].path, "renamed-new.txt");
        assert_eq!(records[2].old_path.as_deref(), Some("renamed-old.txt"));

        assert_eq!(records[3].index_status, 'C');
        assert_eq!(records[3].path, "copy-new.txt");
        assert_eq!(records[3].old_path.as_deref(), Some("copy-old.txt"));
    }

    #[test]
    fn test_parse_status_records_survives_arrow_in_filename() {
        // "-z" never emits the " -> " arrow; a tracked file literally named
        // "a -> b" is an ordinary modify, not a rename record.
        let records = parse_status_records(b"M  a -> b\0M  after.txt\0");
        assert_eq!(records.len(), 2);
        assert_eq!(records[0].path, "a -> b");
        assert_eq!(records[0].old_path, None);
        assert_eq!(records[1].path, "after.txt");
    }

    #[test]
    fn test_parse_status_records_drops_truncated_tail() {
        // Rename missing its second NUL field: dropped whole, earlier
        // records intact, no bogus entry synthesized from garbage.
        let records = parse_status_records(b"M  ok.txt\0R  new-only\0");
        assert_eq!(records.len(), 1);
        assert_eq!(records[0].path, "ok.txt");

        assert!(parse_status_records(b"").is_empty());
        assert!(parse_status_records(b"M ").is_empty());
    }

    /// Property tests for [`parse_status_records`]. The examples above pin
    /// known wire shapes; these hold for every stream Git can emit and every
    /// byte prefix of one, which is what a pipe cut at an output budget
    /// produces. Run locally with `cargo test parse_status_records_prop`;
    /// `PROPTEST_CASES=100000` widens the search.
    mod parse_status_records_prop {
        use super::super::parse_status_records;
        use proptest::prelude::*;

        /// `XY` pairs `git status --porcelain=v1` emits, including the
        /// worktree-side rename/copy forms that carry a second field.
        const CODES: &[&str] = &[
            "M ", " M", "MM", "T ", " T", "A ", "AM", "AD", "D ", " D", "R ", "RM", "RD", " R",
            "C ", "CM", " C", "UU", "AA", "DD", "AU", "UA", "DU", "UD", "??", "!!",
        ];

        #[derive(Debug, Clone)]
        struct Record {
            code: &'static str,
            path: String,
            old_path: Option<String>,
        }

        fn is_paired(code: &str) -> bool {
            code.contains('R') || code.contains('C')
        }

        fn record() -> impl Strategy<Value = Record> {
            // Any non-empty NUL-free UTF-8 path: spaces, arrows, newlines and
            // non-ASCII are all legal file names under `-z`.
            let path = "[^\u{0}]{1,24}";
            (prop::sample::select(CODES), path, path).prop_map(|(code, path, old)| Record {
                code,
                path,
                old_path: is_paired(code).then_some(old),
            })
        }

        /// Encodes records exactly as Git does, returning the stream and the
        /// byte offset at which each record ends.
        fn encode(records: &[Record]) -> (Vec<u8>, Vec<usize>) {
            let mut bytes = Vec::new();
            let mut ends = Vec::new();
            for record in records {
                bytes.extend_from_slice(record.code.as_bytes());
                bytes.push(b' ');
                bytes.extend_from_slice(record.path.as_bytes());
                bytes.push(0);
                if let Some(old) = &record.old_path {
                    bytes.extend_from_slice(old.as_bytes());
                    bytes.push(0);
                }
                ends.push(bytes.len());
            }
            (bytes, ends)
        }

        fn assert_decodes(parsed: &[super::super::RawStatusRecord], expected: &[Record]) {
            assert_eq!(parsed.len(), expected.len(), "{parsed:?}");
            for (got, want) in parsed.iter().zip(expected) {
                let mut code = want.code.chars();
                assert_eq!(got.index_status, code.next().unwrap());
                assert_eq!(got.work_status, code.next().unwrap());
                assert_eq!(got.path, want.path);
                assert_eq!(got.old_path, want.old_path);
            }
        }

        proptest! {
            #[test]
            fn round_trips_every_record(records in prop::collection::vec(record(), 0..12)) {
                let (bytes, _) = encode(&records);
                assert_decodes(&parse_status_records(&bytes), &records);
            }

            /// A stream cut anywhere yields exactly the records that ended
            /// before the cut: a truncated tail is dropped whole and never
            /// shifts or corrupts an earlier record.
            #[test]
            fn any_prefix_yields_only_complete_records(
                records in prop::collection::vec(record(), 1..10),
                cut in any::<prop::sample::Index>(),
            ) {
                let (bytes, ends) = encode(&records);
                let cut = cut.index(bytes.len() + 1);
                let complete = ends.iter().take_while(|&&end| end <= cut).count();
                assert_decodes(&parse_status_records(&bytes[..cut]), &records[..complete]);
            }

            /// Arbitrary bytes never panic, and every decoded record keeps the
            /// invariants callers rely on.
            #[test]
            fn arbitrary_bytes_decode_to_well_formed_records(
                bytes in prop::collection::vec(any::<u8>(), 0..256),
            ) {
                for record in parse_status_records(&bytes) {
                    prop_assert!(!record.path.is_empty());
                    prop_assert!(!record.path.contains('\0'));
                    if let Some(old) = &record.old_path {
                        prop_assert!(!old.is_empty() && !old.contains('\0'));
                        let code: String = [record.index_status, record.work_status].iter().collect();
                        prop_assert!(is_paired(&code), "{code:?} carried a pre-image");
                    }
                }
            }
        }
    }

    #[test]
    fn test_parse_numstat_keys_rename_on_post_image() {
        // Verified wire shapes: `add\tdel\t<path>\0` and, for renames,
        // `add\tdel\t\0<old>\0<new>\0`.
        let map = parse_numstat("3\t1\tplain.txt\0");
        assert_eq!(map.get("plain.txt"), Some(&(3, 1)));

        let map = parse_numstat("1\t0\t\0src/old-name.txt\0src/new-name.txt\0");
        assert_eq!(
            map.get("src/new-name.txt"),
            Some(&(1, 0)),
            "post-image path must be keyed"
        );
        assert_eq!(map.get("src/old-name.txt"), Some(&(1, 0)));

        let map = parse_numstat("-\t-\tbin.dat\0");
        assert_eq!(map.get("bin.dat"), Some(&(0, 0)));
    }

    #[test]
    fn test_parse_numstat_files_reports_renames_under_new_name() {
        let files =
            parse_numstat_files("1\t0\t\0src/old.rs\0src/new.rs\0-\t-\timg.png\x002\t1\tkept.rs\0");
        assert_eq!(files.len(), 3);
        assert_eq!(files[0].path, "src/new.rs");
        assert_eq!(files[0].status_code, "R");
        assert_eq!(files[1].status_code, "B");
        assert_eq!(files[2].path, "kept.rs");
        assert_eq!(files[2].status_code, "M");
    }

    /// Regression (silent-failure surfacing): a numstat record whose change
    /// counts are not numbers used to decode into an unremarkable 0±0 row.
    /// The zeros still render (the row exists), but the path must now carry
    /// the reason so the UI can stop presenting fabricated churn as fact.
    #[test]
    fn parse_numstat_flags_unparseable_counts_instead_of_silent_zeros() {
        let parsed =
            parse_numstat_with_issues(concat!("junk\t5\tweird.txt\0", "3\tNaN\tother.txt\0"));
        // Old behavior preserved: zeros for the broken fields.
        assert_eq!(parsed.churn.get("weird.txt"), Some(&(0, 5)));
        assert_eq!(parsed.churn.get("other.txt"), Some(&(3, 0)));
        // New: both rows are flagged with the offending input named.
        let flagged: Vec<&str> = parsed.issues.iter().map(|(p, _)| p.as_str()).collect();
        assert_eq!(flagged.len(), 2, "both bad records must be flagged");
        assert!(flagged.contains(&"weird.txt"));
        assert!(flagged.contains(&"other.txt"));

        let (_, reason) = parsed
            .issues
            .iter()
            .find(|(p, _)| p == "other.txt")
            .expect("issue recorded");
        assert!(
            reason.contains("unparseable"),
            "warning must say why, got: {reason}"
        );
    }

    /// Binary ("-") markers and healthy records must NOT be flagged: the
    /// warning exists to catch corruption, not to cry wolf on legal output.
    #[test]
    fn parse_numstat_does_not_flag_binary_or_healthy_records() {
        let parsed = parse_numstat_with_issues(concat!(
            "-\t-\tbin.dat\0",
            "7\t2\tclean.txt\0",
            "1\t0\t\0a\0b\0",
        ));
        assert!(parsed.issues.is_empty(), "got: {:?}", parsed.issues);
        assert_eq!(parsed.churn.len(), 4);
    }

    #[test]
    fn parse_numstat_rename_with_unparseable_count_keeps_stream_synchronized() {
        let parsed = parse_numstat_with_issues(concat!(
            "junk\t0\t\0old.txt\0new.txt\0",
            "7\t2\tsubsequent.txt\0"
        ));
        assert_eq!(parsed.churn.get("old.txt"), Some(&(0, 0)));
        assert_eq!(parsed.churn.get("new.txt"), Some(&(0, 0)));
        assert_eq!(parsed.churn.get("subsequent.txt"), Some(&(7, 2)));

        let flagged: Vec<&str> = parsed.issues.iter().map(|(p, _)| p.as_str()).collect();
        assert!(
            flagged.contains(&"old.txt"),
            "old.txt should be flagged: {:?}",
            flagged
        );
        assert!(
            flagged.contains(&"new.txt"),
            "new.txt should be flagged: {:?}",
            flagged
        );
    }

    /// The additive FileStatus warnings field must be invisible in JSON while
    /// empty (existing JS consumers see the exact old shape) and present when
    /// populated.
    #[test]
    fn file_status_warnings_are_absent_from_json_while_empty() {
        let clean = FileStatus {
            path: "a.txt".into(),
            old_path: None,
            status_code: "M ".into(),
            is_staged: true,
            is_conflicted: false,
            additions: 1,
            deletions: 2,
            staged_additions: Some(1),
            staged_deletions: Some(2),
            unstaged_additions: Some(0),
            unstaged_deletions: Some(0),
            warnings: Vec::new(),
        };
        let value = serde_json::to_value(&clean).unwrap();
        assert!(
            value.get("warnings").is_none(),
            "empty warnings must not appear on the wire: {value}"
        );

        let warned = FileStatus {
            warnings: vec!["numstat record had unparseable counts".into()],
            ..clean
        };
        let value = serde_json::to_value(&warned).unwrap();
        assert_eq!(
            value["warnings"],
            serde_json::json!(["numstat record had unparseable counts"])
        );
        // And it round-trips through deserialization (serde default) so older
        // persisted payloads still load.
        let back: FileStatus = serde_json::from_value(serde_json::json!({
            "path": "b.txt", "old_path": null, "status_code": "??",
            "is_staged": false, "is_conflicted": false,
            "additions": 0, "deletions": 0
        }))
        .unwrap();
        assert!(back.warnings.is_empty());
        assert!(back.staged_additions.is_none());
        assert!(back.unstaged_additions.is_none());
        assert!(serde_json::to_value(&back)
            .unwrap()
            .get("staged_additions")
            .is_none());
    }

    /// One complete group of one line, the way `--line-porcelain` states it.
    fn blame_block(oid: &str, line: usize, content: &str) -> String {
        format!(
            "{oid} {line} {line} 1\n\
             author T\n\
             author-mail <t@example.com>\n\
             author-time 1700000000\n\
             author-tz +0000\n\
             committer T\n\
             committer-mail <t@example.com>\n\
             committer-time 1700000000\n\
             committer-tz +0000\n\
             summary s\n\
             filename f.txt\n\
             \t{content}\n"
        )
    }

    /// Regression (m2): header detection hardcoded SHA-1's 40-char oid and
    /// broke SHA-256 repositories. Length must be learned from the stream.
    #[test]
    fn test_blame_porcelain_accepts_sha256_oid_length() {
        let oid64 = "b".repeat(64);
        let lines = parse_blame_porcelain(
            &format!(
                "{}{}",
                blame_block(&oid64, 1, "alpha"),
                blame_block(&oid64, 2, "beta")
            ),
            false,
        )
        .unwrap();
        assert_eq!(lines.len(), 2);
        assert!(lines.iter().all(|l| l.commit_id.len() == 64));
        assert_eq!(lines[0].line_no, 1);
        assert_eq!(lines[0].content, "alpha");
        assert_eq!(lines[0].author_email, "t@example.com");

        let oid40 = "a".repeat(40);
        let lines = parse_blame_porcelain(&blame_block(&oid40, 1, "gamma"), false).unwrap();
        assert_eq!(lines[0].commit_id.len(), 40);
    }

    /// `previous` belongs to the block it sits in. A block that restates the
    /// commit's `filename` without a `previous` (a root commit's path) must not
    /// inherit an earlier group's parent.
    #[test]
    fn test_blame_porcelain_previous_is_per_header_and_unquoted() {
        let a = "a".repeat(40);
        let p = "1".repeat(40);
        let with_previous = blame_block(&a, 1, "child").replace(
            "filename f.txt",
            &format!("previous {p} \"dir/sp\\303\\251c \\\"x\\\".txt\"\nfilename f.txt"),
        );
        let lines = parse_blame_porcelain(
            &format!("{with_previous}{}", blame_block(&a, 2, "root")),
            false,
        )
        .unwrap();
        assert_eq!(lines[0].previous_commit.as_deref(), Some(p.as_str()));
        assert_eq!(
            lines[0].previous_path.as_deref(),
            Some("dir/spéc \"x\".txt")
        );
        assert_eq!(lines[1].previous_commit, None);
        assert_eq!(lines[1].previous_path, None);

        // A wrong-length oid or a malformed quoted name never becomes a target.
        let bad = blame_block(&a, 1, "x").replace(
            "filename f.txt",
            &format!("previous {} f.txt\nfilename f.txt", "1".repeat(64)),
        );
        assert_eq!(
            parse_blame_porcelain(&bad, false).unwrap()[0].previous_commit,
            None
        );
        assert_eq!(unquote_c_style("\"bad\\q\""), None);
        assert_eq!(unquote_c_style("\"trailing\\\""), None);
        assert_eq!(
            unquote_c_style("\"tab\\there\"").as_deref(),
            Some("tab\there")
        );
    }

    #[test]
    fn test_blame_porcelain_pins_oid_length_after_first_header() {
        let oid64 = "b".repeat(64);
        let mut stream = blame_block(&oid64, 1, "real");
        // A 40-char token arriving after the length was pinned to 64 must not
        // hijack blame attribution for later lines: it is not a header, so
        // the line after it has none, and the stream is refused whole rather
        // than attributed to the commit before it (the old parser's answer).
        stream.push_str(&format!("{} 2 2 1\n", "c".repeat(40)));
        stream.push_str("\thijack probe\n");
        assert!(
            parse_blame_porcelain(&stream, false).is_err(),
            "pinned length must reject mismatched oids"
        );
    }

    /// The `--line-porcelain` parser this module shipped before blame moved to
    /// `--porcelain`, kept only as the oracle the parity tests compare against.
    #[cfg(unix)]
    fn oracle_line_porcelain(stdout: &str, target_path: Option<&str>) -> Vec<BlameLine> {
        let mut blame_lines = Vec::new();
        let mut current_sha = String::new();
        let mut current_author = String::new();
        let mut current_email = String::new();
        let mut current_time: i64 = 0;
        let mut line_no = 0usize;
        let mut oid_len: Option<usize> = None;
        let mut current_previous: Option<(String, String)> = None;
        let mut current_filename: Option<String> = None;
        let mut current_ignored = false;
        for line in stdout.lines() {
            if let Some(content) = line.strip_prefix('\t') {
                line_no += 1;
                let (previous_commit, previous_path) = match &current_previous {
                    Some((oid, path)) => (Some(oid.clone()), Some(path.clone())),
                    None => (None, None),
                };
                let origin_path = current_filename
                    .as_ref()
                    .filter(|name| target_path.is_some_and(|target| name.as_str() != target))
                    .cloned();
                blame_lines.push(BlameLine {
                    line_no,
                    commit_id: current_sha.clone(),
                    author_name: current_author.clone(),
                    author_email: current_email.clone(),
                    timestamp: current_time,
                    content: content.to_string(),
                    previous_commit,
                    previous_path,
                    origin_path,
                    ignored: current_ignored,
                });
            } else if let Some(author) = line.strip_prefix("author ") {
                current_author = author.to_string();
            } else if let Some(mail) = line.strip_prefix("author-mail ") {
                current_email = mail.trim_matches(|c| c == '<' || c == '>').to_string();
            } else if let Some(time) = line.strip_prefix("author-time ") {
                current_time = time.parse().unwrap_or(0);
            } else if let Some(rest) = line.strip_prefix("previous ") {
                current_previous = parse_blame_previous(rest, oid_len);
            } else if let Some(rest) = line.strip_prefix("filename ") {
                current_filename = parse_blame_filename(rest);
            } else if line == "ignored" || line == "unblamable" {
                current_ignored = true;
            } else if let Some(oid) = blame_header_oid(line, oid_len) {
                oid_len = Some(oid.len());
                current_sha = oid.to_string();
                current_previous = None;
                current_filename = None;
                current_ignored = false;
            }
        }
        blame_lines
    }

    /// The IPC JSON of `lines`. Git stamps an uncommitted line with the moment
    /// it ran, which differs between two runs, so that one value is zeroed.
    fn blame_json(lines: &[BlameLine]) -> String {
        let steady: Vec<BlameLine> = lines
            .iter()
            .cloned()
            .map(|mut line| {
                if line.commit_id.bytes().all(|b| b == b'0') {
                    line.timestamp = 0;
                }
                line
            })
            .collect();
        serde_json::to_string(&steady).unwrap()
    }

    /// `git blame <args>` read both ways: the oracle over `--line-porcelain`
    /// and the shipped parser over `--porcelain`.
    #[cfg(unix)]
    fn blame_both_ways(repo: &Path, args: &[&str]) -> (Vec<BlameLine>, Vec<BlameLine>) {
        let run = |format: &str| {
            let mut argv = vec!["blame", format];
            argv.extend_from_slice(args);
            git_text_capped(repo, &argv, 32 * 1024 * 1024).unwrap().0
        };
        let target = args.last().copied();
        let old = oracle_line_porcelain(&run("--line-porcelain"), target);
        let new = parse_blame_porcelain_for_path(&run("--porcelain"), false, target).unwrap();
        (old, new)
    }

    /// Commits `message` as `name <email>`; `name` is raw bytes so an author
    /// that is not UTF-8 can be recorded.
    #[cfg(unix)]
    fn commit_as(dir: &Path, name: &[u8], email: &str, message: &str) {
        use std::os::unix::ffi::OsStrExt;
        let mut command = std::process::Command::new("git");
        crate::test_support::pin_git(&mut command);
        let output = command
            .args(["commit", "-q", "-m", message])
            .current_dir(dir)
            .env("GIT_AUTHOR_NAME", std::ffi::OsStr::from_bytes(name))
            .env("GIT_AUTHOR_EMAIL", email)
            .env("GIT_COMMITTER_NAME", "Committer")
            .env("GIT_COMMITTER_EMAIL", "c@example.com")
            .output_locked()
            .expect("spawn git");
        assert!(
            output.status.success(),
            "commit failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    }

    /// Every shape a blame has to attribute: three authors editing one file,
    /// a rename edited in place (the file's lines come from two paths), the
    /// root commit's boundary lines, CRLF text, a last line with no newline,
    /// an empty file, an author that is not UTF-8, and uncommitted lines.
    #[cfg(unix)]
    fn blame_parity_repo() -> tempfile::TempDir {
        // No seed commit: Ann's commit is the root, so its lines are boundary.
        let dir = tempfile::TempDir::new().unwrap();
        git_in(dir.path(), &["init", "-b", "main"]);
        let root = dir.path();
        let write = |name: &str, text: &[u8]| std::fs::write(root.join(name), text).unwrap();
        let story = |tag: &str| -> Vec<u8> {
            (1..=6)
                .map(|n| format!("{tag} line {n}\n"))
                .collect::<String>()
                .into_bytes()
        };
        write("story.txt", &story("a"));
        // Long enough for git to see the rename (it needs similar content).
        let old: String = (1..=20).map(|n| format!("original line {n}\n")).collect();
        write("old.txt", old.as_bytes());
        write("crlf.txt", b"one\r\ntwo\r\nthree\r\n");
        write("nonl.txt", b"first\nlast without newline");
        write("empty.txt", b"");
        write("dirty.txt", b"d1\nd2\nd3\n");
        git_in(root, &["add", "."]);
        commit_as(root, b"Ann", "ann@example.com", "one");

        let edit = |name: &str, from: &str, to: &str| {
            let text = std::fs::read_to_string(root.join(name)).unwrap();
            std::fs::write(root.join(name), text.replacen(from, to, 1)).unwrap();
        };
        edit("story.txt", "a line 2", "b line 2");
        edit("story.txt", "a line 5", "b line 5");
        git_in(root, &["mv", "old.txt", "moved.txt"]);
        edit("moved.txt", "original line 7\n", "line 7 by bob\n");
        git_in(root, &["add", "."]);
        commit_as(root, b"Bob", "bob@example.com", "two");

        edit("story.txt", "a line 4", "c line 4");
        let mut story_text = std::fs::read_to_string(root.join("story.txt")).unwrap();
        story_text.push_str("c line 7\nc line 8\n");
        std::fs::write(root.join("story.txt"), story_text).unwrap();
        edit("dirty.txt", "d2", "d2 by cy");
        edit("crlf.txt", "two", "two edited");
        git_in(root, &["add", "."]);
        commit_as(root, b"Cy", "cy@example.com", "three");

        write("latin.txt", b"l1\nl2\n");
        git_in(root, &["add", "latin.txt"]);
        commit_as(root, b"Ren\xe9 Latin", "rene@example.com", "four");

        // Uncommitted: an edit in the middle and a new last line.
        edit("dirty.txt", "d1", "d1 uncommitted");
        let mut dirty = std::fs::read_to_string(root.join("dirty.txt")).unwrap();
        dirty.push_str("d4 uncommitted\n");
        std::fs::write(root.join("dirty.txt"), dirty).unwrap();
        dir
    }

    /// The parser that reads `--porcelain` gives, line for line and byte for
    /// byte of the IPC JSON, what the `--line-porcelain` parser gave on the
    /// same repository, in the working tree and at a revision, and the shipped
    /// `get_file_blame` answers the same. No call site passes `-M` or `-C`.
    #[cfg(unix)]
    #[test]
    fn porcelain_blame_equals_line_porcelain_blame_on_every_shape() {
        let dir = blame_parity_repo();
        let repo = dir.path().canonicalize().unwrap();
        let path = repo.to_str().unwrap();
        let mut compared = 0;
        let mut zero_oid_lines = 0;
        let mut restated_paths = 0;
        for file in [
            "story.txt",
            "moved.txt",
            "crlf.txt",
            "nonl.txt",
            "empty.txt",
            "dirty.txt",
            "latin.txt",
        ] {
            for revision in [None, Some("HEAD"), Some("HEAD~1")] {
                if file == "dirty.txt" && revision.is_none() {
                    // Uncommitted lines only exist in the working tree.
                } else if revision.is_some() && file == "latin.txt" && revision == Some("HEAD~1") {
                    continue; // the file does not exist there
                }
                let mut args: Vec<&str> = Vec::new();
                if let Some(revision) = revision {
                    args.push(revision);
                }
                args.extend(["--", file]);
                let (old, new) = blame_both_ways(&repo, &args);
                assert_eq!(
                    blame_json(&old),
                    blame_json(&new),
                    "{file} at {revision:?}: --porcelain differs from --line-porcelain"
                );
                let shipped = GitReader::get_file_blame(path, file, revision, None).unwrap();
                assert_eq!(
                    blame_json(&shipped),
                    blame_json(&old),
                    "{file} {revision:?}"
                );
                zero_oid_lines += new
                    .iter()
                    .filter(|l| l.commit_id.starts_with("0000"))
                    .count();
                restated_paths += new.iter().filter(|l| l.previous_path.is_some()).count();
                compared += new.len();
            }
        }
        // The comparison was not vacuous.
        let raw = git_text_capped(&repo, &["blame", "--porcelain", "--", "story.txt"], 1 << 20)
            .unwrap()
            .0;
        assert!(
            raw.contains("\nboundary\n"),
            "root-commit lines are boundary"
        );
        assert!(compared > 60, "{compared} lines compared");
        assert!(zero_oid_lines >= 2, "uncommitted lines were compared");
        assert!(restated_paths >= 1, "a `previous` header was compared");
        // The renamed file's lines come from two paths: git names the older
        // one in a `filename` line of its own.
        let moved = git_text_capped(&repo, &["blame", "--porcelain", "--", "moved.txt"], 1 << 20)
            .unwrap()
            .0;
        assert!(
            moved.contains("\nfilename old.txt\n") && moved.contains("\nfilename moved.txt\n"),
            "the filename changes inside one file's blame: {moved}"
        );
        let story = GitReader::get_file_blame(path, "story.txt", None, None).unwrap();
        let authors: HashSet<&str> = story.iter().map(|l| l.author_name.as_str()).collect();
        assert_eq!(authors, HashSet::from(["Ann", "Bob", "Cy"]));
        let latin = GitReader::get_file_blame(path, "latin.txt", None, None).unwrap();
        // Git re-encodes the byte on its way out, so this names the author
        // whole; the lossy decode of a truly invalid name is the same call
        // for both parsers (they read the same `&str`).
        assert!(latin[0].author_name.starts_with("Ren"), "{:?}", latin[0]);
        let crlf = GitReader::get_file_blame(path, "crlf.txt", None, None).unwrap();
        assert_eq!(crlf[0].content, "one", "CRLF is stripped as it always was");
        let nonl = GitReader::get_file_blame(path, "nonl.txt", None, None).unwrap();
        assert_eq!(nonl[1].content, "last without newline");
        assert!(GitReader::get_file_blame(path, "empty.txt", None, None)
            .unwrap()
            .is_empty());
    }

    /// Output cut at ANY byte is an error or a prefix made of whole lines that
    /// equal the full parse's: never a short line, never a line attributed to
    /// another commit. With `cut_short` (the caller knows the output was cut)
    /// it is always the complete lines before the cut.
    #[cfg(unix)]
    #[test]
    fn a_blame_cut_at_any_byte_fails_closed_or_is_a_whole_prefix() {
        let dir = blame_parity_repo();
        let repo = dir.path().canonicalize().unwrap();
        let full_text =
            git_text_capped(&repo, &["blame", "--porcelain", "--", "story.txt"], 1 << 20)
                .unwrap()
                .0;
        assert!(full_text.is_ascii());
        let full = parse_blame_porcelain(&full_text, false).unwrap();
        assert_eq!(full.len(), 8);
        let groups = full_text
            .lines()
            .filter(|l| blame_header_oid(l, None).is_some() && l.split_whitespace().count() == 4)
            .count();
        let mut whole_prefixes = 0;
        for cut in 0..full_text.len() {
            let prefix = &full_text[..cut];
            match parse_blame_porcelain(prefix, false) {
                Ok(lines) => {
                    whole_prefixes += 1;
                    assert_eq!(
                        blame_json(&lines),
                        blame_json(&full[..lines.len()]),
                        "cut {cut} returned a different blame"
                    );
                }
                Err(error) => assert!(
                    error.message().contains("Blame unavailable"),
                    "{}",
                    error.message()
                ),
            }
            let lines = parse_blame_porcelain(prefix, true).unwrap();
            assert_eq!(
                blame_json(&lines),
                blame_json(&full[..lines.len()]),
                "cut_short {cut}"
            );
        }
        // Only the cuts that land exactly between groups read as a smaller,
        // whole blame (the caller's cap flag is what tells that apart).
        assert!(
            whole_prefixes <= groups,
            "{whole_prefixes} prefixes parsed, {groups} groups"
        );
        assert!(parse_blame_porcelain(&full_text[..full_text.len() - 1], false).is_err());
    }

    #[test]
    fn a_blame_that_names_a_commit_it_never_described_is_refused() {
        let (a, b) = ("a".repeat(40), "b".repeat(40));
        let described = blame_block(&a, 1, "x");
        let refused = |text: String, why: &str| {
            let error = parse_blame_porcelain(&text, false)
                .expect_err(why)
                .message()
                .to_string();
            assert!(error.contains("Blame unavailable"), "{why}: {error}");
        };
        // A header and its line, but no author block ever.
        refused(format!("{a} 1 1 1\n\tx\n"), "never described");
        // A continuation line for a commit that is not the open group.
        refused(
            format!("{described}{b} 2 2\n\ty\n"),
            "a bare header for an unknown commit",
        );
        // A bare header after a group that is already full.
        refused(
            format!("{described}{a} 2 2\n\ty\n"),
            "a bare header with no open group",
        );
        // A new group for a commit whose fields were never stated.
        refused(
            format!("{described}{b} 2 2 1\n\ty\n"),
            "a second commit with no fields",
        );
        refused("\tstray\n".to_string(), "content with no header");
        refused("author T\n".to_string(), "fields with no header");
        refused(
            format!("{described}{a} 3 3 1\nauthor T\n\tz\n"),
            "a skipped line number",
        );
        refused(
            format!("{a} 1 1 2\nauthor T\n{a} 2 2 1\n\tx\n"),
            "a header where the first line should be",
        );
        refused(
            blame_block(&a, 1, "x").replacen("1 1 1", "1 1 2", 1),
            "a group of two that stops at one",
        );
        refused(format!("{a} 1 1 0\n"), "a group of no lines");
        refused(format!("{a} one 1 1\n"), "a header with no numbers");
        refused(
            described.trim_end_matches('\n').to_string(),
            "output that stops inside a line",
        );
        // The same cut is a lower bound when the caller knows it was cut.
        assert!(
            parse_blame_porcelain(described.trim_end_matches('\n'), true)
                .unwrap()
                .is_empty()
        );
        // ...but a cut never excuses a line that is wrong, only one missing.
        assert!(parse_blame_porcelain(&format!("{a} 1 1 2\nauthor T\n\tx\n"), true).is_err());
        let short_group = blame_block(&a, 1, "x").replacen("1 1 1", "1 1 2", 1);
        assert_eq!(parse_blame_porcelain(&short_group, true).unwrap().len(), 1);
    }

    /// A repository holding one commit by `author` with message `summary` that
    /// adds `lines` lines of `width` bytes (`width + 1` with the newline) to
    /// `big.txt`.
    fn one_commit_big_file(
        lines: usize,
        width: usize,
        author: &str,
        summary: &str,
    ) -> tempfile::TempDir {
        let dir = init_repo_with_remotes(&[], "main");
        let body: String = (0..lines)
            .map(|n| format!("{n:06} {}\n", "x".repeat(width - 7)))
            .collect();
        std::fs::write(dir.path().join("big.txt"), body).unwrap();
        git_in(dir.path(), &["add", "big.txt"]);
        let author = format!("{author} <a@example.com>");
        git_in(
            dir.path(),
            &["commit", "-q", "--author", &author, "-m", summary],
        );
        dir
    }

    /// `--line-porcelain` repeated a commit's metadata for EVERY line: with an
    /// 80-byte author and a 300-byte summary, 40,000 lines print ~26 MB and
    /// were refused at the 16 MiB cap ("exceeded 16 MB"). `--porcelain` states
    /// the metadata once, so the same file is a header per line and blames
    /// whole, and its IPC JSON (~12 MB here) is inside the same bound.
    #[test]
    fn blame_past_the_old_line_porcelain_ceiling_is_complete() {
        let (author, summary) = ("a".repeat(80), "s".repeat(300));
        let dir = one_commit_big_file(40_000, 20, &author, &summary);
        let path = dir.path().to_str().unwrap();
        let old = git_text_capped(
            dir.path(),
            &["blame", "--line-porcelain", "HEAD", "--", "big.txt"],
            32 * 1024 * 1024,
        )
        .unwrap();
        assert!(
            old.1.is_none() && old.0.len() > budget::MAX_BLAME_BYTES,
            "the old format is past the cap for this file: {} bytes",
            old.0.len()
        );
        let lines = GitReader::get_file_blame(path, "big.txt", Some("HEAD"), None)
            .expect("a 40,000-line one-commit file is under the bound");
        assert_eq!(lines.len(), 40_000);
        assert_eq!(lines[0].line_no, 1);
        assert_eq!(lines[39_999].line_no, 40_000);
        assert!(lines[39_999].content.starts_with("039999 "));
        assert!(lines.iter().all(|l| l.commit_id == lines[0].commit_id));
        assert!(blame_json(&lines).len() < budget::MAX_BLAME_BYTES);
    }

    /// What is SENT is bounded, not only what git prints: `--porcelain` is ~66
    /// bytes a line here, but each line crosses IPC as ~220 bytes of JSON plus
    /// its text. 200,000 short lines are 13 MB of git output (under the read
    /// cap) and ~44 MB of JSON (over [`budget::MAX_BLAME_BYTES`]): refused by
    /// name on both single-file paths, never truncated, never whole.
    #[test]
    fn a_blame_whose_json_outgrows_the_ipc_budget_is_refused() {
        let dir = one_commit_big_file(200_000, 10, "Test User", "big");
        let path = dir.path().to_str().unwrap();
        for revision in [Some("HEAD"), None] {
            let error = GitReader::get_file_blame(path, "big.txt", revision, None)
                .expect_err("a blame over the IPC budget must not be returned");
            let message = error.message();
            assert!(
                message.contains("Blame unavailable") && message.contains("exceeded"),
                "{revision:?}: the refusal must name the size limit: {message}"
            );
        }
        // The same payload is accepted below the bound.
        let small = one_commit_big_file(50_000, 10, "Test User", "big");
        let lines =
            GitReader::get_file_blame(small.path().to_str().unwrap(), "big.txt", None, None)
                .unwrap();
        assert_eq!(lines.len(), 50_000);
        assert!(blame_json(&lines).len() < budget::MAX_BLAME_BYTES);
    }

    /// The cap itself still holds: a file whose porcelain exceeds
    /// [`budget::MAX_BLAME_BYTES`] is refused for its size by name, never
    /// returned as an empty or partial blame.
    #[test]
    fn blame_over_the_porcelain_cap_is_refused_for_size_never_partial() {
        let dir = one_commit_big_file(120_000, 100, "Test User", "big");
        let path = dir.path().to_str().unwrap();
        let error = GitReader::get_file_blame(path, "big.txt", Some("HEAD"), None)
            .expect_err("a blame over the cap must not be returned");
        let message = error.message();
        assert!(
            message.contains("Blame unavailable") && message.contains("exceeded"),
            "the refusal must name the size limit: {message}"
        );
    }

    #[test]
    fn blame_options_support_w_m_c_and_ignore_revs_and_reject_traversal() {
        let dir = tempfile::TempDir::new().unwrap();
        let root = dir.path();
        git_in(root, &["init", "-b", "main"]);
        git_in(root, &["config", "user.name", "Ann"]);
        git_in(root, &["config", "user.email", "ann@example.com"]);
        let base_lines = (1..=10)
            .map(|i| format!("shared block line {i} with enough tokens\n"))
            .collect::<String>();
        std::fs::write(root.join("src.txt"), &base_lines).unwrap();
        git_in(root, &["add", "."]);
        git_in(root, &["commit", "-m", "initial"]);
        let c1 = git_text(root, &["rev-parse", "HEAD"])
            .unwrap()
            .trim()
            .to_string();

        // Whitespace-only edit by Bob
        git_in(root, &["config", "user.name", "Bob"]);
        git_in(root, &["config", "user.email", "bob@example.com"]);
        let reformatted = base_lines.replace("shared block line 2", "  shared block line 2  ");
        std::fs::write(root.join("src.txt"), &reformatted).unwrap();
        git_in(root, &["add", "."]);
        git_in(root, &["commit", "-m", "reformat"]);
        let c2 = git_text(root, &["rev-parse", "HEAD"])
            .unwrap()
            .trim()
            .to_string();

        // Copy lines from src.txt into copy.txt + create .git-blame-ignore-revs
        std::fs::write(root.join("copy.txt"), &reformatted).unwrap();
        std::fs::write(root.join(".git-blame-ignore-revs"), format!("{c2}\n")).unwrap();
        git_in(root, &["add", "."]);
        git_in(root, &["commit", "-m", "copy and ignore revs"]);

        let repo_str = root.to_str().unwrap();

        // Without -w, line 2 belongs to c2 (Bob).
        let plain = GitReader::get_file_blame(repo_str, "src.txt", None, None).unwrap();
        assert_eq!(plain[1].commit_id, c2);
        assert!(!plain[1].ignored);

        // With -w, line 2 attributes back to c1 (Ann).
        let ws = GitReader::get_file_blame(
            repo_str,
            "src.txt",
            None,
            Some(&crate::engine::investigation::BlameOptions {
                ignore_whitespace: true,
                ..Default::default()
            }),
        )
        .unwrap();
        assert_eq!(ws[1].commit_id, c1);

        // With --ignore-revs-file, line 2 attributes back to c1 and is marked ignored.
        let ignored = GitReader::get_file_blame(
            repo_str,
            "src.txt",
            Some("HEAD"),
            Some(&crate::engine::investigation::BlameOptions {
                ignore_revs_file: Some(".git-blame-ignore-revs".to_string()),
                ..Default::default()
            }),
        )
        .unwrap();
        assert_eq!(ignored[1].commit_id, c1);
        assert!(ignored[1].ignored);

        // With -C on copy.txt, lines report origin_path = Some("src.txt").
        let copied = GitReader::get_file_blame(
            repo_str,
            "copy.txt",
            None,
            Some(&crate::engine::investigation::BlameOptions {
                detect_copied: true,
                ..Default::default()
            }),
        )
        .unwrap();
        assert_eq!(copied[0].origin_path.as_deref(), Some("src.txt"));

        // Path traversal in ignore_revs_file is rejected.
        assert!(GitReader::get_file_blame(
            repo_str,
            "src.txt",
            None,
            Some(&crate::engine::investigation::BlameOptions {
                ignore_revs_file: Some("../outside".to_string()),
                ..Default::default()
            }),
        )
        .is_err());
    }

    #[test]
    fn test_literal_pathspec_always_prefixes_magic() {
        assert_eq!(literal_pathspec("weird*.txt"), ":(literal)weird*.txt");
        assert_eq!(literal_pathspec(":3:lockfile"), ":(literal):3:lockfile");
        assert_eq!(literal_pathspec("plain.txt"), ":(literal)plain.txt");
        assert_eq!(literal_pathspec("0:foo.py"), ":(literal)0:foo.py");
    }

    /// Kept as a stated source contract: the failure is Windows-only (a Git for
    /// Windows index refuses `0:foo.py`), so no test on another host can
    /// observe it. The fixtures that must not be reintroduced are the two
    /// `read-tree` call shapes below.
    #[test]
    fn tests_do_not_seed_drive_shaped_names_through_read_tree() {
        let src = include_str!("git_reader.rs");
        let forbidden_cwd = ["git_in(dir, &[\"", "read-tree"].concat();
        let forbidden_path = ["git_in(dir.path(), &[\"", "read-tree"].concat();
        assert!(
            !src.contains(&forbidden_cwd),
            "read-tree cannot install 0:foo.py into a Git for Windows index; use mktree for the commit and git_output if the refusal itself is the assertion"
        );
        assert!(!src.contains(&forbidden_path));
    }

    #[test]
    fn listing_must_match_glob_and_colon_names_exactly() {
        assert!(listing_must_match_path_exactly("foo*.py"));
        assert!(listing_must_match_path_exactly("*"));
        assert!(listing_must_match_path_exactly("foo?.py"));
        assert!(listing_must_match_path_exactly("foo[ab].py"));
        assert!(listing_must_match_path_exactly("0:foo.py"));
        assert!(listing_must_match_path_exactly(":colon.py"));
        assert!(!listing_must_match_path_exactly("keep.txt"));
        assert!(!listing_must_match_path_exactly("__main__.py"));
        assert!(!listing_must_match_path_exactly("pkg/__main__.py"));
    }

    #[test]
    fn git_pathspec_rejected_as_outside_repo_matches_git_for_windows_drive_fatal() {
        assert!(git_pathspec_rejected_as_outside_repo(
            "fatal: :(literal)0:foo.py: '0:foo.py' is outside repository at 'C:/Users/runneradmin/AppData/Local/Temp/.tmpqll1ZA'"
        ));
        assert!(git_pathspec_rejected_as_outside_repo(
            "fatal: :(literal)foo:bar.py: 'foo:bar.py' is outside repository at 'D:/a/GitPulse/GitPulse'"
        ));
        assert!(!git_pathspec_rejected_as_outside_repo(
            "File not found: 0:foo.py"
        ));
        assert!(!git_pathspec_rejected_as_outside_repo(
            "error: pathspec '0:foo.py' did not match any file(s) known to git"
        ));
        assert!(!git_pathspec_rejected_as_outside_repo(
            "ambiguous argument '0:foo.py'"
        ));
    }

    #[test]
    fn stage0_blob_from_full_listing_keeps_only_the_requested_colon_name() {
        let keep = format!("100644 {STAGE_OID} 0\tkeep.txt\0");
        let colon = format!("100644 {STAGE_OID} 0\t0:foo.py\0");
        let raw = [keep.as_bytes(), colon.as_bytes()].concat();
        let filtered: Vec<_> = parse_ls_files_stage_z(&raw)
            .expect("listing")
            .into_iter()
            .filter(|entry| entry.path == "0:foo.py")
            .collect();
        let entry = stage0_blob(&filtered, "0:foo.py").expect("colon name in mixed listing");
        assert_eq!(entry.path, "0:foo.py");
        assert!(stage0_blob(&filtered, "keep.txt").is_err());
    }

    const STAGE_OID: &str = "0123456789abcdef0123456789abcdef01234567";
    const STAGE_OID_SHA256: &str =
        "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

    #[test]
    fn parse_ls_files_stage_z_accepts_stage_zero_and_sha256() {
        let raw = format!("100644 {STAGE_OID} 0\t__main__.py\0").into_bytes();
        let entries = parse_ls_files_stage_z(&raw).expect("stage record");
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].mode, "100644");
        assert_eq!(entries[0].oid, STAGE_OID);
        assert_eq!(entries[0].stage, 0);
        assert_eq!(entries[0].path, "__main__.py");

        let sha = format!("100644 {STAGE_OID_SHA256} 0\tfoo.py\0").into_bytes();
        let hashed = parse_ls_files_stage_z(&sha).expect("sha256 oid");
        assert_eq!(hashed[0].oid, STAGE_OID_SHA256);
    }

    #[test]
    fn parse_ls_files_stage_z_refuses_malformed_records() {
        assert_eq!(
            parse_ls_files_stage_z(b"100644 oidonly\0").unwrap_err(),
            MALFORMED_INDEX_RECORD
        );
        assert_eq!(
            parse_ls_files_stage_z(format!("100644 {STAGE_OID} 0 extra\tfoo.py\0").as_bytes())
                .unwrap_err(),
            MALFORMED_INDEX_RECORD
        );
        assert_eq!(
            parse_ls_files_stage_z(format!("100644 {STAGE_OID} 9\tfoo.py\0").as_bytes())
                .unwrap_err(),
            MALFORMED_INDEX_RECORD
        );
        assert_eq!(
            parse_ls_files_stage_z(format!("100644 {STAGE_OID} 0\t\0").as_bytes()).unwrap_err(),
            MALFORMED_INDEX_RECORD
        );
        assert_eq!(
            parse_ls_files_stage_z(
                format!("100644 {STAGE_OID} 0\tfoo.py\0garbage-no-tab").as_bytes()
            )
            .unwrap_err(),
            MALFORMED_INDEX_RECORD
        );
        assert!(parse_ls_files_stage_z(b"").unwrap().is_empty());
        assert!(parse_ls_files_stage_z(b"\0\0").unwrap().is_empty());
    }

    #[test]
    fn stage0_blob_requires_exact_path_and_rejects_gitlink() {
        let blob = IndexStageEntry {
            mode: "100644".into(),
            oid: STAGE_OID.into(),
            stage: 0,
            path: "foo.py".into(),
        };
        assert_eq!(
            stage0_blob(std::slice::from_ref(&blob), "foo.py")
                .unwrap()
                .oid,
            STAGE_OID
        );
        assert!(stage0_blob(std::slice::from_ref(&blob), "other.py")
            .unwrap_err()
            .contains("path other than the requested file"));
        assert_eq!(
            stage0_blob(&[], "foo.py").unwrap_err(),
            "File not found: foo.py"
        );
        let unmerged = IndexStageEntry {
            mode: "100644".into(),
            oid: STAGE_OID.into(),
            stage: 2,
            path: "foo.py".into(),
        };
        assert_eq!(
            stage0_blob(&[unmerged], "foo.py").unwrap_err(),
            "File not found: foo.py"
        );
        let link = IndexStageEntry {
            mode: "160000".into(),
            oid: STAGE_OID.into(),
            stage: 0,
            path: "vendor".into(),
        };
        assert!(stage0_blob(&[link], "vendor")
            .unwrap_err()
            .contains("gitlink"));
        let symlink = IndexStageEntry {
            mode: "120000".into(),
            oid: STAGE_OID.into(),
            stage: 0,
            path: "link.py".into(),
        };
        assert_eq!(stage0_blob(&[symlink], "link.py").unwrap().mode, "120000");
        let dup = [
            IndexStageEntry {
                mode: "100644".into(),
                oid: STAGE_OID.into(),
                stage: 0,
                path: "foo.py".into(),
            },
            IndexStageEntry {
                mode: "100755".into(),
                oid: STAGE_OID.into(),
                stage: 0,
                path: "foo.py".into(),
            },
        ];
        assert!(stage0_blob(&dup, "foo.py")
            .unwrap_err()
            .contains("Ambiguous index entry"));
    }

    #[test]
    fn parse_ls_tree_z_and_tree_file_blob_select_blobs_only() {
        let raw = format!("100644 blob {STAGE_OID}\tfoo*.py\0").into_bytes();
        let entries = parse_ls_tree_z(&raw).expect("tree record");
        assert_eq!(tree_file_blob(&entries, "foo*.py").unwrap().oid, STAGE_OID);
        assert_eq!(
            tree_file_blob(&entries, "other.py").unwrap_err(),
            "ls-tree returned a path other than the requested file"
        );
        assert_eq!(
            tree_file_blob(&[], "__main__.py").unwrap_err(),
            "File not found: __main__.py"
        );

        let gitlink = parse_ls_tree_z(format!("160000 commit {STAGE_OID}\tvendor\0").as_bytes())
            .expect("gitlink record");
        assert!(tree_file_blob(&gitlink, "vendor")
            .unwrap_err()
            .contains("gitlink"));
        let tree = parse_ls_tree_z(format!("040000 tree {STAGE_OID}\tsrc\0").as_bytes())
            .expect("tree record");
        assert_eq!(
            tree_file_blob(&tree, "src").unwrap_err(),
            "File not found: src"
        );
        assert_eq!(
            parse_ls_tree_z(b"100644 blob\tfoo.py\0").unwrap_err(),
            MALFORMED_TREE_RECORD
        );
        let symlink = parse_ls_tree_z(format!("120000 blob {STAGE_OID}\tlink.py\0").as_bytes())
            .expect("symlink record");
        assert_eq!(tree_file_blob(&symlink, "link.py").unwrap().kind, "blob");
    }

    // -------------------------------------------------------------------------
    // Untracked-file diff synthesis (audit B)
    // -------------------------------------------------------------------------

    #[test]
    fn render_new_file_diff_matches_git_shape_for_text() {
        let rendered = render_new_file_diff("src/new.rs", b"fn a() {}\nfn b() {}\n");
        assert_eq!(
            rendered,
            concat!(
                "diff --git a/src/new.rs b/src/new.rs\n",
                "new file mode 100644\n",
                "--- /dev/null\n",
                "+++ b/src/new.rs\n",
                "@@ -0,0 +1,2 @@\n",
                "+fn a() {}\n",
                "+fn b() {}\n",
            )
        );
    }

    #[test]
    fn render_new_file_diff_marks_missing_trailing_newline() {
        let rendered = render_new_file_diff("note.txt", b"alpha\nbeta");
        assert!(rendered.contains("+beta\n\\ No newline at end of file\n"));
        let lines: Vec<&str> = rendered.lines().collect();
        assert_eq!(
            lines.last().copied(),
            Some("\\ No newline at end of file"),
            "marker must be the final line"
        );
        assert_eq!(
            lines
                .iter()
                .filter(|l| l.starts_with('+') && !l.starts_with("+++"))
                .count(),
            2,
            "one + line per content line"
        );
    }

    #[test]
    fn render_new_file_diff_empty_file_keeps_zero_count_hunk() {
        assert_eq!(
            render_new_file_diff("empty.txt", b""),
            concat!(
                "diff --git a/empty.txt b/empty.txt\n",
                "new file mode 100644\n",
                "--- /dev/null\n",
                "+++ b/empty.txt\n",
                "@@ -0,0 +0,0 @@\n",
            )
        );
    }

    #[test]
    fn render_new_file_diff_binary_uses_single_line_notice() {
        let rendered = render_new_file_diff("img.bin", &[0x89, 0x50, 0x4E, 0x47, 0x00, 0xFF]);
        assert_eq!(
            rendered,
            concat!(
                "diff --git a/img.bin b/img.bin\n",
                "new file mode 100644\n",
                "Binary files /dev/null and b/img.bin differ\n",
            )
        );
        assert!(!rendered.contains("@@"), "binary notice carries no hunks");
    }

    /// Regression (audit B): clicking an untracked file used to return empty
    /// output because `git diff` ignores untracked paths. Text, no-trailing-
    /// newline, binary and empty variants must each synthesize; tracked
    /// files must keep going through real git.
    #[test]
    fn get_file_diff_synthesizes_untracked_new_file() {
        use std::fs;
        let dir = init_repo_with_remotes(&[], "main");
        fs::write(dir.path().join("tracked.txt"), "old\n").unwrap();
        git_in(dir.path(), &["add", "."]);
        git_in(dir.path(), &["commit", "-m", "seed"]);

        // Untracked text WITH trailing newline.
        fs::write(dir.path().join("fresh.txt"), "line one\nline two\n").unwrap();
        let diff =
            GitReader::get_file_diff(dir.path().to_str().unwrap(), "fresh.txt", false, false)
                .expect("untracked text diff")
                .text;
        assert!(
            diff.starts_with("diff --git a/fresh.txt b/fresh.txt\n"),
            "{diff}"
        );
        assert!(diff.contains("new file mode 100644"));
        assert!(diff.contains("--- /dev/null"));
        assert!(diff.contains("+++ b/fresh.txt"));
        assert!(diff.contains("@@ -0,0 +1,2 @@"));
        assert!(diff.contains("+line one\n+line two\n"));
        assert!(!diff.contains("No newline"), "{diff}");

        // Untracked text WITHOUT trailing newline gains git's marker.
        fs::write(dir.path().join("partial.txt"), "no trailing").unwrap();
        let diff =
            GitReader::get_file_diff(dir.path().to_str().unwrap(), "partial.txt", false, false)
                .expect("untracked partial diff")
                .text;
        assert!(diff.contains("+no trailing\n\\ No newline at end of file"));

        // Untracked BINARY collapses to git's notice shape.
        fs::write(dir.path().join("blob.bin"), [0x00, 0x01, 0x02]).unwrap();
        let diff = GitReader::get_file_diff(dir.path().to_str().unwrap(), "blob.bin", false, false)
            .expect("untracked binary diff")
            .text;
        assert!(
            diff.contains("Binary files /dev/null and b/blob.bin differ"),
            "{diff}"
        );

        // Untracked EMPTY file keeps a zero-count hunk and no body.
        fs::write(dir.path().join("hollow.txt"), "").unwrap();
        let diff =
            GitReader::get_file_diff(dir.path().to_str().unwrap(), "hollow.txt", false, false)
                .expect("untracked empty diff")
                .text;
        assert!(diff.contains("@@ -0,0 +0,0 @@"), "{diff}");
        assert!(
            !diff
                .lines()
                .any(|l| l.starts_with('+') && !l.starts_with("+++")),
            "{diff}"
        );

        // Tracked-but-modified files keep REAL git output (deletions present,
        // which synthesis never emits).
        fs::write(dir.path().join("tracked.txt"), "new\n").unwrap();
        let diff =
            GitReader::get_file_diff(dir.path().to_str().unwrap(), "tracked.txt", false, false)
                .expect("tracked diff")
                .text;
        assert!(diff.contains("-old\n+new"), "{diff}");

        // A nonexistent never-tracked path keeps today's behavior: empty Ok.
        let diff =
            GitReader::get_file_diff(dir.path().to_str().unwrap(), "ghost.txt", false, false)
                .expect("missing path stays non-fatal")
                .text;
        assert!(diff.is_empty());
    }

    /// Audit D: merges previously rendered as combined `--cc` diffs whose @@@
    /// headers cannot be numbered by the frontend. Both a clean merge (which
    /// plain `git show` renders as NOTHING) and a conflicted one must come
    /// back as standard hunks against the first parent.
    #[test]
    fn merge_commit_renders_standard_hunks_against_first_parent() {
        let dir = init_repo_with_remotes(&[], "main");
        let path = dir.path().to_str().unwrap();

        // Clean merge: side adds a file while main moves on.
        git_in(dir.path(), &["checkout", "-q", "-b", "side"]);
        std::fs::write(dir.path().join("side.txt"), "from side\n").unwrap();
        git_in(dir.path(), &["add", "."]);
        git_in(dir.path(), &["commit", "-m", "side work"]);
        git_in(dir.path(), &["checkout", "-q", "main"]);
        std::fs::write(dir.path().join("main.txt"), "on main\n").unwrap();
        git_in(dir.path(), &["add", "."]);
        git_in(dir.path(), &["commit", "-m", "main work"]);
        git_in(
            dir.path(),
            &["merge", "--no-ff", "-q", "side", "-m", "merge"],
        );

        let merge_oid = rev_parse_at(dir.path(), "HEAD");
        let diff = GitReader::get_commit_diff(path, &merge_oid)
            .expect("clean merge diff")
            .text;
        assert!(
            diff.contains("diff --git a/side.txt b/side.txt"),
            "first-parent diff must include the merged file: {diff}"
        );
        assert!(diff.contains("@@ -0,0 +1"), "{diff}");
        assert!(diff.contains("+from side"), "{diff}");

        // The per-file read of the same merge must agree with the whole-commit
        // read: a clean merge's file diff used to render as nothing.
        let file_diff = GitReader::get_commit_file_diff(path, &merge_oid, "side.txt")
            .expect("clean merge file diff")
            .text;
        assert!(!file_diff.is_empty(), "clean merge file diff is empty");
        assert!(file_diff.contains("@@ -0,0 +1"), "{file_diff}");
        assert!(file_diff.contains("+from side"), "{file_diff}");
        assert!(!file_diff.contains("diff --cc"), "{file_diff}");
        assert!(!file_diff.contains("@@@"), "{file_diff}");

        // Conflicted merge resolved by hand: raw `show` renders this as
        // `diff --cc` with @@@ hunk headers; first-parent mode must not.
        git_in(dir.path(), &["checkout", "-q", "-b", "clash", "main"]);
        std::fs::write(dir.path().join("main.txt"), "clash version\n").unwrap();
        git_in(dir.path(), &["add", "."]);
        git_in(dir.path(), &["commit", "-m", "clash base"]);
        git_in(dir.path(), &["checkout", "-q", "side"]);
        std::fs::write(dir.path().join("main.txt"), "side clash\n").unwrap();
        git_in(dir.path(), &["add", "."]);
        git_in(dir.path(), &["commit", "-m", "side clash"]);
        git_in(dir.path(), &["checkout", "-q", "clash"]);
        let merged = std::process::Command::new("git")
            .args(["merge", "--no-ff", "side", "-m", "clash merge"])
            .current_dir(dir.path())
            .env("GIT_AUTHOR_NAME", "Test User")
            .env("GIT_AUTHOR_EMAIL", "test@example.com")
            .env("GIT_COMMITTER_NAME", "Test User")
            .env("GIT_COMMITTER_EMAIL", "test@example.com")
            .output_locked()
            .expect("spawn merge");
        assert!(!merged.status.success(), "fixture needs a real conflict");
        std::fs::write(dir.path().join("main.txt"), "resolved\n").unwrap();
        git_in(dir.path(), &["add", "."]);
        git_in(dir.path(), &["commit", "-m", "resolve clash"]);

        let merge_oid = rev_parse_at(dir.path(), "HEAD");
        let parents = merge_parents(dir.path(), &merge_oid);
        assert_eq!(parents.len(), 2, "fixture must be a merge");
        let diff = GitReader::get_commit_diff(path, &merge_oid)
            .expect("conflicted merge diff")
            .text;
        assert!(!diff.contains("diff --cc"), "{diff}");
        assert!(!diff.contains("@@@"), "{diff}");
        assert!(diff.contains("diff --git a/main.txt b/main.txt"), "{diff}");
        assert!(diff.contains("@@"), "{diff}");

        let file_diff = GitReader::get_commit_file_diff(path, &merge_oid, "main.txt")
            .expect("conflicted merge file diff")
            .text;
        assert!(!file_diff.contains("diff --cc"), "{file_diff}");
        assert!(!file_diff.contains("@@@"), "{file_diff}");
        assert!(file_diff.contains("\n@@ -1 +1 @@"), "{file_diff}");
        assert!(file_diff.contains("-clash version"), "{file_diff}");
        assert!(file_diff.contains("+resolved"), "{file_diff}");
    }

    /// The per-file read must agree with the whole-commit read for every merge
    /// shape: an octopus merge (three parents) and a file that only the second
    /// parent touched both render as first-parent hunks, and a hostile path
    /// (spaces, unicode, leading dash) neither widens nor breaks the pathspec.
    #[test]
    fn merge_file_diff_agrees_with_commit_diff_for_unusual_merges() {
        let dir = init_repo_with_remotes(&[], "main");
        let path = dir.path().to_str().unwrap();
        for (branch, file) in [("b1", "-dash file.txt"), ("b2", "caf\u{e9} two.txt")] {
            git_in(dir.path(), &["checkout", "-q", "-b", branch, "main"]);
            std::fs::write(dir.path().join(file), format!("from {branch}\n")).unwrap();
            git_in(dir.path(), &["add", "."]);
            git_in(dir.path(), &["commit", "-m", branch]);
        }
        git_in(dir.path(), &["checkout", "-q", "main"]);
        std::fs::write(dir.path().join("only-main.txt"), "m\n").unwrap();
        git_in(dir.path(), &["add", "."]);
        git_in(dir.path(), &["commit", "-m", "main moves"]);
        git_in(
            dir.path(),
            &["merge", "--no-ff", "-q", "b1", "b2", "-m", "octopus"],
        );
        let oid = rev_parse_at(dir.path(), "HEAD");
        assert_eq!(merge_parents(dir.path(), &oid).len(), 3, "octopus fixture");

        let whole = GitReader::get_commit_diff(path, &oid)
            .expect("octopus")
            .text;
        assert!(
            !whole.contains("@@@") && !whole.contains("diff --cc"),
            "{whole}"
        );
        for (file, body) in [
            ("-dash file.txt", "+from b1"),
            ("caf\u{e9} two.txt", "+from b2"),
        ] {
            let one = GitReader::get_commit_file_diff(path, &oid, file)
                .expect("octopus file diff")
                .text;
            assert!(one.contains(body), "{file}: {one}");
            assert!(!one.contains("@@@") && !one.contains("diff --cc"), "{one}");
            let header = format!("diff --git a/{file} b/{file}");
            assert!(whole.contains(&header), "{whole}");
            assert!(one.contains(&header), "{one}");
        }
        // A path the merge did not change against its first parent (only main
        // touched it) is absent from the whole-commit view, so the per-file
        // view is empty too: the two agree.
        assert!(!whole.contains("only-main.txt"), "{whole}");
        let none = GitReader::get_commit_file_diff(path, &oid, "only-main.txt")
            .expect("unchanged path")
            .text;
        assert!(none.is_empty(), "{none}");
    }

    /// A root commit has no parent, so the flag must not blank its per-file
    /// diff; a rename carried through a merge renders against the first parent.
    #[test]
    fn commit_file_diff_handles_root_commits_and_renames_through_merges() {
        let dir = init_repo_with_remotes(&[], "main");
        let path = dir.path().to_str().unwrap();
        git_in(dir.path(), &["checkout", "-q", "--orphan", "rooted"]);
        std::fs::write(dir.path().join("root.txt"), "r\n").unwrap();
        git_in(dir.path(), &["add", "root.txt"]);
        git_in(dir.path(), &["commit", "-m", "orphan root"]);
        let root = rev_parse_at(dir.path(), "HEAD");
        assert!(merge_parents(dir.path(), &root).is_empty(), "root commit");
        let d = GitReader::get_commit_file_diff(path, &root, "root.txt").expect("root file diff");
        assert!(d.text.contains("@@ -0,0 +1"), "{}", d.text);
        assert!(d.text.contains("+r"), "{}", d.text);

        git_in(dir.path(), &["checkout", "-q", "main"]);
        std::fs::write(dir.path().join("old.txt"), "l1\nl2\nl3\nl4\nl5\n").unwrap();
        git_in(dir.path(), &["add", "."]);
        git_in(dir.path(), &["commit", "-m", "old"]);
        git_in(dir.path(), &["checkout", "-q", "-b", "ren"]);
        git_in(dir.path(), &["mv", "old.txt", "new name.txt"]);
        git_in(dir.path(), &["commit", "-m", "rename"]);
        git_in(dir.path(), &["checkout", "-q", "main"]);
        std::fs::write(dir.path().join("other.txt"), "o\n").unwrap();
        git_in(dir.path(), &["add", "."]);
        git_in(dir.path(), &["commit", "-m", "other"]);
        git_in(
            dir.path(),
            &["merge", "--no-ff", "-q", "ren", "-m", "merge rename"],
        );
        let oid = rev_parse_at(dir.path(), "HEAD");
        let one = GitReader::get_commit_file_diff(path, &oid, "new name.txt")
            .expect("renamed file diff")
            .text;
        assert!(!one.contains("@@@") && !one.contains("diff --cc"), "{one}");
        assert!(one.contains("new name.txt"), "{one}");
    }

    /// Two commits on diverged branches: the compare read is the direct
    /// two-dot change (both sides' edits), where the range read is the
    /// merge-base one (only the `to` side's). The two must not converge.
    #[test]
    fn compare_diff_is_the_direct_change_not_the_merge_base_one() {
        let dir = init_repo_with_remotes(&[], "main");
        let path = dir.path().to_str().unwrap();
        std::fs::write(dir.path().join("shared.txt"), "base\n").unwrap();
        git_in(dir.path(), &["add", "."]);
        git_in(dir.path(), &["commit", "-m", "base"]);
        git_in(dir.path(), &["checkout", "-q", "-b", "side"]);
        std::fs::write(dir.path().join("side.txt"), "side\n").unwrap();
        git_in(dir.path(), &["add", "."]);
        git_in(dir.path(), &["commit", "-m", "side work"]);
        let side = rev_parse_at(dir.path(), "HEAD");
        git_in(dir.path(), &["checkout", "-q", "main"]);
        std::fs::write(dir.path().join("shared.txt"), "main edit\n").unwrap();
        git_in(dir.path(), &["add", "."]);
        git_in(dir.path(), &["commit", "-m", "main work"]);
        let main = rev_parse_at(dir.path(), "HEAD");

        let direct = GitReader::get_compare_diff(path, &side, &main, CompareMode::TwoDot)
            .expect("compare two_dot")
            .text;
        assert!(
            direct.contains("diff --git a/side.txt"),
            "side's file leaves: {direct}"
        );
        assert!(
            direct.contains("+main edit"),
            "main's edit arrives: {direct}"
        );

        let merge_base = GitReader::get_compare_diff(path, &side, &main, CompareMode::ThreeDot)
            .expect("compare three_dot")
            .text;
        assert!(!merge_base.contains("side.txt"), "{merge_base}");
        assert!(merge_base.contains("+main edit"), "{merge_base}");

        // Branch refs also work in both modes.
        let branch_three_dot =
            GitReader::get_compare_diff(path, "side", "main", CompareMode::ThreeDot)
                .expect("branch three_dot")
                .text;
        assert!(!branch_three_dot.contains("side.txt"), "{branch_three_dot}");
        assert!(
            branch_three_dot.contains("+main edit"),
            "{branch_three_dot}"
        );

        let files =
            GitReader::get_compare_files(path, &side, &main, CompareMode::TwoDot).expect("files");
        let mut names: Vec<&str> = files.files.iter().map(|f| f.path.as_str()).collect();
        names.sort_unstable();
        assert_eq!(names, ["shared.txt", "side.txt"]);
        assert!(!files.truncated && files.truncation_reason.is_none());
        let shared = files.files.iter().find(|f| f.path == "shared.txt").unwrap();
        assert_eq!((shared.additions, shared.deletions), (1, 1));

        let files_three_dot =
            GitReader::get_compare_files(path, "side", "main", CompareMode::ThreeDot)
                .expect("three_dot files");
        let three_dot_names: Vec<&str> = files_three_dot
            .files
            .iter()
            .map(|f| f.path.as_str())
            .collect();
        assert_eq!(three_dot_names, ["shared.txt"]);

        let one =
            GitReader::get_compare_file_diff(path, &side, &main, "shared.txt", CompareMode::TwoDot)
                .expect("one file")
                .text;
        assert!(
            one.contains("+main edit") && !one.contains("side.txt"),
            "{one}"
        );

        let one_three_dot = GitReader::get_compare_file_diff(
            path,
            "side",
            "main",
            "shared.txt",
            CompareMode::ThreeDot,
        )
        .expect("one file three_dot")
        .text;
        assert!(
            one_three_dot.contains("+main edit") && !one_three_dot.contains("side.txt"),
            "{one_three_dot}"
        );
    }

    /// A file renamed between the two commits reads as the rename it is, not
    /// as a new file, through the same pairing a commit's file uses.
    #[test]
    fn compare_file_diff_pairs_a_rename_with_its_source() {
        let dir = init_repo_with_remotes(&[], "main");
        let path = dir.path().to_str().unwrap();
        std::fs::write(dir.path().join("old.txt"), "l1\nl2\nl3\nl4\nl5\n").unwrap();
        git_in(dir.path(), &["add", "."]);
        git_in(dir.path(), &["commit", "-m", "old"]);
        let before = rev_parse_at(dir.path(), "HEAD");
        git_in(dir.path(), &["mv", "old.txt", "new name.txt"]);
        git_in(dir.path(), &["commit", "-m", "rename"]);
        std::fs::write(dir.path().join("other.txt"), "o\n").unwrap();
        git_in(dir.path(), &["add", "."]);
        git_in(dir.path(), &["commit", "-m", "other"]);
        let after = rev_parse_at(dir.path(), "HEAD");

        let one = GitReader::get_compare_file_diff(
            path,
            &before,
            &after,
            "new name.txt",
            CompareMode::TwoDot,
        )
        .expect("renamed file")
        .text;
        assert!(one.contains("rename from old.txt"), "{one}");
        assert!(!one.contains("new file mode"), "{one}");
        assert!(!one.contains("other.txt"), "{one}");

        let one_three_dot = GitReader::get_compare_file_diff(
            path,
            &before,
            &after,
            "new name.txt",
            CompareMode::ThreeDot,
        )
        .expect("renamed file three_dot")
        .text;
        assert!(
            one_three_dot.contains("rename from old.txt"),
            "{one_three_dot}"
        );
        assert!(!one_three_dot.contains("new file mode"), "{one_three_dot}");

        let files = GitReader::get_compare_files(path, &before, &after, CompareMode::TwoDot)
            .expect("files");
        let renamed = files
            .files
            .iter()
            .find(|f| f.path == "new name.txt")
            .expect("listed");
        assert_eq!(renamed.status_code, "R");
    }

    /// The compare reads accept valid commit ids and ref names, while refusing
    /// option-shaped arguments, range expressions, whitespace, or empty values
    /// before git runs.
    #[test]
    fn compare_reads_refuse_invalid_refs_and_options() {
        let dir = init_repo_with_remotes(&[], "main");
        let path = dir.path().to_str().unwrap();
        std::fs::write(dir.path().join("a.txt"), "a\n").unwrap();
        git_in(dir.path(), &["add", "."]);
        git_in(dir.path(), &["commit", "-m", "a"]);
        let head = rev_parse_at(dir.path(), "HEAD");
        assert!(GitReader::get_compare_diff(path, "main", &head, CompareMode::TwoDot).is_ok());
        assert!(GitReader::get_compare_diff(path, "main", &head, CompareMode::ThreeDot).is_ok());
        for mode in [CompareMode::TwoDot, CompareMode::ThreeDot] {
            for bad in ["--output=x", "a..b", "a...b", "", "bad ref"] {
                assert!(
                    GitReader::get_compare_diff(path, bad, &head, mode).is_err(),
                    "{mode:?} {bad:?}"
                );
                assert!(
                    GitReader::get_compare_diff(path, &head, bad, mode).is_err(),
                    "{mode:?} {bad:?}"
                );
                assert!(
                    GitReader::get_compare_files(path, bad, &head, mode).is_err(),
                    "{mode:?} {bad:?}"
                );
                assert!(
                    GitReader::get_compare_file_diff(path, &head, bad, "a.txt", mode).is_err(),
                    "{mode:?} {bad:?}"
                );
            }
            assert!(
                GitReader::get_compare_file_diff(path, &head, &head, "../escape", mode).is_err()
            );
        }
    }

    /// Notes come back in input order, one row per id, `None` where a commit
    /// carries none; an abbreviated id finds its commit's note.
    #[test]
    fn commit_notes_answer_each_id_in_order() {
        let dir = init_repo_with_remotes(&[], "main");
        let path = dir.path().to_str().unwrap();
        std::fs::write(dir.path().join("a.txt"), "a\n").unwrap();
        git_in(dir.path(), &["add", "."]);
        git_in(dir.path(), &["commit", "-m", "first"]);
        let first = rev_parse_at(dir.path(), "HEAD");
        std::fs::write(dir.path().join("a.txt"), "b\n").unwrap();
        git_in(dir.path(), &["add", "."]);
        git_in(dir.path(), &["commit", "-m", "second"]);
        let second = rev_parse_at(dir.path(), "HEAD");
        git_in(
            dir.path(),
            &[
                "notes",
                "add",
                "-m",
                "reviewed by Ana\n\nsecond line",
                &first,
            ],
        );

        let notes = GitReader::get_commit_notes(path, &[second.clone(), first[..12].to_string()])
            .expect("notes");
        assert_eq!(
            notes,
            vec![
                CommitNote {
                    commit_id: second.clone(),
                    note: None
                },
                CommitNote {
                    commit_id: first[..12].to_string(),
                    note: Some("reviewed by Ana\n\nsecond line".to_string()),
                },
            ]
        );
        assert!(GitReader::get_commit_notes(path, &[])
            .expect("empty")
            .is_empty());
        assert!(GitReader::get_commit_notes(path, &["HEAD".to_string()]).is_err());
        let too_many = vec![second; MAX_NOTES_BATCH + 1];
        assert!(GitReader::get_commit_notes(path, &too_many).is_err());
    }

    /// Bodies come back in input order with the summary line left out, an
    /// empty body as an empty string, and nothing a note says leaking in.
    #[test]
    fn commit_bodies_answer_each_id_in_order_without_notes() {
        let dir = init_repo_with_remotes(&[], "main");
        let path = dir.path().to_str().unwrap();
        std::fs::write(dir.path().join("a.txt"), "a\n").unwrap();
        git_in(dir.path(), &["add", "."]);
        git_in(dir.path(), &["commit", "-m", "subject only"]);
        let bare = rev_parse_at(dir.path(), "HEAD");
        std::fs::write(dir.path().join("a.txt"), "b\n").unwrap();
        git_in(dir.path(), &["add", "."]);
        git_in(
            dir.path(),
            &[
                "commit",
                "-m",
                "subject",
                "-m",
                "why it changed\n\nsecond paragraph",
            ],
        );
        let full = rev_parse_at(dir.path(), "HEAD");
        git_in(dir.path(), &["notes", "add", "-m", "a note", &full]);

        let bodies = GitReader::get_commit_bodies(path, &[full.clone(), bare[..10].to_string()])
            .expect("bodies");
        assert_eq!(
            bodies,
            vec![
                CommitBody {
                    commit_id: full,
                    body: "why it changed\n\nsecond paragraph".to_string(),
                },
                CommitBody {
                    commit_id: bare[..10].to_string(),
                    body: String::new(),
                },
            ]
        );
        assert!(GitReader::get_commit_bodies(path, &["main".to_string()]).is_err());
        let too_many = vec![bare; MAX_NOTES_BATCH + 1];
        assert!(GitReader::get_commit_bodies(path, &too_many).is_err());
    }

    #[test]
    fn parse_log_fields_keeps_field_text_and_drops_layout() {
        let out = "aaa\0first line\n\nthird\n\n\u{1e}\nbbb\0\n\u{1e}\nccc\0   \n\u{1e}\n";
        assert_eq!(
            parse_log_fields(out),
            vec![
                ("aaa".to_string(), Some("first line\n\nthird".to_string())),
                ("bbb".to_string(), None),
                ("ccc".to_string(), None),
            ]
        );
        assert!(parse_log_fields("").is_empty());
    }

    /// The `-m --first-parent` spelling for git < 2.31 was removed once the
    /// floor reached 2.36: every supported git takes `--diff-merges`, and the
    /// floor must stay at or above the version that spelling needs.
    #[test]
    fn merge_rendering_has_one_spelling_the_git_floor_supports() {
        assert_eq!(
            GitReader::merge_render_args_here(),
            ["--diff-merges=first-parent"]
        );
        // 2.31 is the `--diff-merges` row of the capability table, which
        // preflight's own tests pin.
        assert!(git_cli::MIN_GIT_VERSION >= (2, 31, 0));
    }

    /// Per-file sections of a patch, keyed by the `b/` path (fixtures use
    /// names without spaces) with the added and removed line counts.
    fn patch_file_counts(patch: &str) -> std::collections::BTreeMap<String, (usize, usize)> {
        let mut out = std::collections::BTreeMap::new();
        let mut current: Option<String> = None;
        for line in patch.lines() {
            if let Some(rest) = line.strip_prefix("diff --git ") {
                let name = rest.rsplit_once(" b/").map(|(_, b)| b.to_string());
                if let Some(name) = &name {
                    out.insert(name.clone(), (0, 0));
                }
                current = name;
            } else if let Some(name) = &current {
                let entry = out.get_mut(name).expect("section");
                if line.starts_with('+') && !line.starts_with("+++") {
                    entry.0 += 1;
                } else if line.starts_with('-') && !line.starts_with("---") {
                    entry.1 += 1;
                }
            }
        }
        out
    }

    /// The row list, the details' rows and the hunks are three reads of one
    /// commit: for any merge, the files listed are the files whose diff is
    /// non-empty and the counts are the hunks' counts.
    fn assert_commit_view_agrees(path: &str, oid: &str, label: &str) {
        let whole = GitReader::get_commit_diff(path, oid).expect(label).text;
        let hunks = patch_file_counts(&whole);
        let listed = GitReader::get_commit_files(path, oid).expect(label);
        let details = GitReader::get_commit_details(path, oid).expect(label);
        let from_list: std::collections::BTreeMap<String, (usize, usize)> = listed
            .iter()
            .map(|f| (f.path.clone(), (f.additions, f.deletions)))
            .collect();
        let from_details: std::collections::BTreeMap<String, (usize, usize)> = details
            .changed_files
            .iter()
            .map(|f| (f.path.clone(), (f.additions, f.deletions)))
            .collect();
        assert_eq!(from_list, hunks, "{label}: list vs hunks\n{whole}");
        assert_eq!(from_details, hunks, "{label}: details vs hunks\n{whole}");
        for file in hunks.keys() {
            let one = GitReader::get_commit_file_diff(path, oid, file)
                .expect(label)
                .text;
            assert!(!one.is_empty(), "{label}: {file} row opens an empty diff");
            assert_eq!(
                patch_file_counts(&one).get(file.as_str()),
                hunks.get(file),
                "{label}: {file}: per-file vs whole\n{one}"
            );
        }
    }

    #[test]
    fn commit_view_list_counts_and_hunks_agree_for_every_merge_shape() {
        let dir = init_repo_with_remotes(&[], "main");
        let path = dir.path().to_str().unwrap();
        let commit = |file: &str, body: &str, msg: &str| {
            std::fs::write(dir.path().join(file), body).unwrap();
            git_in(dir.path(), &["add", "."]);
            git_in(dir.path(), &["commit", "-m", msg]);
        };
        let head = || rev_parse_at(dir.path(), "HEAD");
        commit("shared.txt", "a\nb\nc\nd\ne\n", "shared");

        // Clean merge where only the second parent added files.
        git_in(dir.path(), &["checkout", "-q", "-b", "side"]);
        commit("side1.txt", "s1\n", "side1");
        commit("side2.txt", "s2\ns2b\n", "side2");
        git_in(dir.path(), &["checkout", "-q", "main"]);
        commit("main1.txt", "m1\n", "main1");
        git_in(
            dir.path(),
            &["merge", "--no-ff", "-q", "side", "-m", "clean"],
        );
        assert_commit_view_agrees(path, &head(), "clean merge");

        // Conflict resolved by hand, plus a shared edit both sides made.
        git_in(dir.path(), &["checkout", "-q", "-b", "c1"]);
        commit("clash.txt", "one\nsame\n", "c1");
        git_in(dir.path(), &["checkout", "-q", "main"]);
        commit("clash.txt", "two\nsame\n", "c2");
        let _ = std::process::Command::new("git")
            .args(["merge", "-q", "c1", "-m", "conflict"])
            .current_dir(dir.path())
            .output_locked();
        std::fs::write(dir.path().join("clash.txt"), "resolved\nsame\nextra\n").unwrap();
        git_in(dir.path(), &["add", "clash.txt"]);
        git_in(dir.path(), &["commit", "-q", "-m", "resolved"]);
        assert_commit_view_agrees(path, &head(), "conflict merge");

        // Evil merge: changes a file neither parent changed.
        git_in(dir.path(), &["checkout", "-q", "-b", "e1"]);
        commit("e1.txt", "e1\n", "e1");
        git_in(dir.path(), &["checkout", "-q", "main"]);
        commit("m2.txt", "m2\n", "m2");
        git_in(dir.path(), &["merge", "--no-ff", "--no-commit", "-q", "e1"]);
        std::fs::write(dir.path().join("shared.txt"), "a\nEVIL\nc\nd\ne\n").unwrap();
        git_in(dir.path(), &["add", "shared.txt"]);
        git_in(dir.path(), &["commit", "-q", "-m", "evil"]);
        assert_commit_view_agrees(path, &head(), "evil merge");

        // Octopus.
        for b in ["o1", "o2"] {
            git_in(dir.path(), &["checkout", "-q", "-b", b, "main"]);
            commit(&format!("{b}.txt"), &format!("{b}\n"), b);
        }
        git_in(dir.path(), &["checkout", "-q", "main"]);
        commit("o3.txt", "o3\n", "o3");
        git_in(
            dir.path(),
            &["merge", "--no-ff", "-q", "o1", "o2", "-m", "octopus"],
        );
        assert_commit_view_agrees(path, &head(), "octopus");
    }

    /// Pathspec edges through a merge: a directory, a path renamed on the
    /// second parent, and a submodule gitlink all open the diff the whole
    /// commit shows for them.
    #[test]
    fn merge_file_diff_pathspec_edges() {
        let dir = init_repo_with_remotes(&[], "main");
        let path = dir.path().to_str().unwrap();
        std::fs::write(dir.path().join("old.txt"), "l1\nl2\nl3\nl4\nl5\nl6\n").unwrap();
        git_in(dir.path(), &["add", "."]);
        git_in(dir.path(), &["commit", "-m", "old"]);
        git_in(dir.path(), &["checkout", "-q", "-b", "second"]);
        git_in(dir.path(), &["mv", "old.txt", "renamed.txt"]);
        std::fs::create_dir(dir.path().join("pkg")).unwrap();
        std::fs::write(dir.path().join("pkg/inner.txt"), "inner\n").unwrap();
        git_in(dir.path(), &["add", "."]);
        git_in(dir.path(), &["commit", "-m", "rename and dir"]);
        git_in(dir.path(), &["checkout", "-q", "main"]);
        std::fs::write(dir.path().join("other.txt"), "o\n").unwrap();
        git_in(dir.path(), &["add", "."]);
        git_in(dir.path(), &["commit", "-m", "other"]);
        git_in(
            dir.path(),
            &["merge", "--no-ff", "-q", "second", "-m", "merge"],
        );
        let oid = rev_parse_at(dir.path(), "HEAD");

        let dir_diff = GitReader::get_commit_file_diff(path, &oid, "pkg")
            .expect("directory")
            .text;
        assert!(dir_diff.contains("+inner"), "{dir_diff}");
        let renamed = GitReader::get_commit_file_diff(path, &oid, "renamed.txt")
            .expect("renamed")
            .text;
        // The row exists and opens a diff, paired as a rename (see
        // `merge_rename_on_second_parent_pairs_in_the_one_path_view`).
        let listed = GitReader::get_commit_files(path, &oid).expect("list");
        assert!(listed.iter().any(|f| f.path == "renamed.txt"), "{listed:?}");
        assert!(renamed.contains("renamed.txt"), "{renamed}");
        assert!(!renamed.contains("@@@"), "{renamed}");
    }

    /// Builds `main` with `base` committed, a `second` branch from it that
    /// `on_second` edits (it commits itself), then a diverging `main` commit
    /// and a no-ff merge of `second`. Returns the merge's id.
    fn merge_with_second_parent(
        dir: &Path,
        base: &[(&str, &[u8])],
        on_second: impl FnOnce(&Path),
        on_main: impl FnOnce(&Path),
    ) -> String {
        for (name, body) in base {
            if let Some(parent) = dir.join(name).parent() {
                std::fs::create_dir_all(parent).unwrap();
            }
            std::fs::write(dir.join(name), body).unwrap();
        }
        git_in(dir, &["add", "."]);
        git_in(dir, &["commit", "-m", "base"]);
        git_in(dir, &["checkout", "-q", "-b", "second"]);
        on_second(dir);
        git_in(dir, &["checkout", "-q", "main"]);
        std::fs::write(dir.join("main-only.txt"), "m\n").unwrap();
        on_main(dir);
        commit_all(dir, "main");
        git_in(dir, &["merge", "--no-ff", "-q", "second", "-m", "merge"]);
        rev_parse_at(dir, "HEAD")
    }

    /// [`merge_with_second_parent`] for a repo that already has history.
    fn merge_with_second_parent_on(
        dir: &Path,
        branch: &str,
        on_second: impl FnOnce(&Path),
        on_main: impl FnOnce(&Path),
    ) -> String {
        git_in(dir, &["checkout", "-q", "-b", branch]);
        on_second(dir);
        git_in(dir, &["checkout", "-q", "main"]);
        on_main(dir);
        commit_all(dir, "main again");
        git_in(
            dir,
            &["merge", "--no-ff", "-q", branch, "-m", "merge again"],
        );
        rev_parse_at(dir, "HEAD")
    }

    fn commit_all(dir: &Path, msg: &str) {
        git_in(dir, &["add", "-A"]);
        git_in(dir, &["commit", "-m", msg]);
    }

    /// The row for a renamed (or copied) path, read every way, must agree and
    /// the one-path view must pair the rename rather than show an addition.
    fn assert_rename_pairs(path: &str, oid: &str, new: &str, old: &str, label: &str) {
        assert_commit_view_agrees(path, oid, label);
        let one = GitReader::get_commit_file_diff(path, oid, new)
            .expect(label)
            .text;
        assert!(
            one.contains(&format!("rename from {old}"))
                || one.contains(&format!("copy from {old}")),
            "{label}: {new} is not paired with {old}\n{one}"
        );
        assert!(!one.contains("new file mode"), "{label}: {one}");
    }

    const EIGHT: &[u8] = b"l1\nl2\nl3\nl4\nl5\nl6\nl7\nl8\n";

    /// The reported bug: a path renamed on the second parent is listed as 0/0
    /// but its one-path diff showed every line added.
    #[test]
    fn merge_rename_on_second_parent_pairs_in_the_one_path_view() {
        let dir = init_repo_with_remotes(&[], "main");
        let path = dir.path().to_str().unwrap();
        let oid = merge_with_second_parent(
            dir.path(),
            &[("old.txt", EIGHT)],
            |d| {
                git_in(d, &["mv", "old.txt", "new.txt"]);
                commit_all(d, "rename");
            },
            |_| {},
        );
        let listed = GitReader::get_commit_files(path, &oid).expect("list");
        let row = listed.iter().find(|f| f.path == "new.txt").expect("row");
        assert_eq!((row.additions, row.deletions), (0, 0), "{listed:?}");
        assert_rename_pairs(path, &oid, "new.txt", "old.txt", "rename");
    }

    #[test]
    fn merge_rename_plus_edit_on_second_parent_counts_only_the_edit() {
        let dir = init_repo_with_remotes(&[], "main");
        let path = dir.path().to_str().unwrap();
        let oid = merge_with_second_parent(
            dir.path(),
            &[("old.txt", EIGHT)],
            |d| {
                git_in(d, &["mv", "old.txt", "new.txt"]);
                std::fs::write(d.join("new.txt"), "l1\nl2\nEDIT\nl4\nl5\nl6\nl7\nl8\nl9\n")
                    .unwrap();
                commit_all(d, "rename and edit");
            },
            |_| {},
        );
        assert_rename_pairs(path, &oid, "new.txt", "old.txt", "rename+edit");
        let listed = GitReader::get_commit_files(path, &oid).expect("list");
        let row = listed.iter().find(|f| f.path == "new.txt").expect("row");
        assert_eq!((row.additions, row.deletions), (2, 1), "{listed:?}");
    }

    /// A rename made on both parents leaves nothing to show against the first
    /// parent; a rename made on the first parent only is the same.
    #[test]
    fn merge_rename_on_both_parents_and_on_the_first_only_agree() {
        let dir = init_repo_with_remotes(&[], "main");
        let path = dir.path().to_str().unwrap();
        let both = merge_with_second_parent(
            dir.path(),
            &[("old.txt", EIGHT)],
            |d| {
                git_in(d, &["mv", "old.txt", "new.txt"]);
                commit_all(d, "rename on second");
            },
            |d| {
                git_in(d, &["mv", "old.txt", "new.txt"]);
            },
        );
        assert_commit_view_agrees(path, &both, "rename on both parents");
        let whole = GitReader::get_commit_diff(path, &both).expect("whole").text;
        assert!(!whole.contains("new.txt"), "{whole}");

        let first_only = merge_with_second_parent_on(
            dir.path(),
            "second2",
            |d| {
                std::fs::write(d.join("side.txt"), "s\n").unwrap();
                commit_all(d, "side");
            },
            |d| {
                git_in(d, &["mv", "new.txt", "newer.txt"]);
            },
        );
        assert_commit_view_agrees(path, &first_only, "rename on first parent only");
    }

    #[test]
    fn merge_copy_detection_pairs_the_copy_in_the_one_path_view() {
        let dir = init_repo_with_remotes(&[], "main");
        let path = dir.path().to_str().unwrap();
        git_in(dir.path(), &["config", "diff.renames", "copies"]);
        let oid = merge_with_second_parent(
            dir.path(),
            &[("src.txt", EIGHT)],
            |d| {
                std::fs::write(d.join("copy.txt"), EIGHT).unwrap();
                std::fs::write(d.join("src.txt"), "l1\nCHANGED\nl3\nl4\nl5\nl6\nl7\nl8\n").unwrap();
                commit_all(d, "copy and touch source");
            },
            |_| {},
        );
        let whole = GitReader::get_commit_diff(path, &oid).expect("whole").text;
        assert!(whole.contains("copy from src.txt"), "fixture: {whole}");
        let one = GitReader::get_commit_file_diff(path, &oid, "copy.txt")
            .expect("copy")
            .text;
        assert!(one.contains("copy from src.txt"), "{one}");
        assert!(!one.contains("new file mode"), "{one}");
        // The source was edited in the same commit, but it is another file.
        assert!(whole.contains("diff --git a/src.txt b/src.txt"), "{whole}");
        assert!(!one.contains("diff --git a/src.txt b/src.txt"), "{one}");
        assert_eq!(
            patch_file_counts(&one).keys().collect::<Vec<_>>(),
            ["copy.txt"],
            "{one}"
        );
    }

    /// The old path holds a different file now and the new path carries the
    /// old content as a copy: the one-path view of the copy must not drag the
    /// reused path's own section in.
    #[test]
    fn merge_copy_from_a_reused_old_path_shows_only_the_requested_file() {
        let dir = init_repo_with_remotes(&[], "main");
        let path = dir.path().to_str().unwrap();
        git_in(dir.path(), &["config", "diff.renames", "copies"]);
        let oid = merge_with_second_parent(
            dir.path(),
            &[("old.txt", EIGHT)],
            |d| {
                std::fs::write(d.join("new.txt"), EIGHT).unwrap();
                std::fs::write(d.join("old.txt"), "an\nentirely\ndifferent\nfile\n").unwrap();
                commit_all(d, "old content moves on, old name is reused");
            },
            |_| {},
        );
        let whole = GitReader::get_commit_diff(path, &oid).expect("whole").text;
        assert!(whole.contains("copy from old.txt"), "fixture: {whole}");
        assert!(whole.contains("diff --git a/old.txt b/old.txt"), "{whole}");
        let one = GitReader::get_commit_file_diff(path, &oid, "new.txt")
            .expect("copy")
            .text;
        assert!(one.contains("copy from old.txt"), "{one}");
        assert!(!one.contains("diff --git a/old.txt b/old.txt"), "{one}");
        assert_commit_view_agrees(path, &oid, "copy from reused path");
    }

    /// Only an added file can need its pairing read: a modified file starts
    /// one `git show`, a renamed one the narrowed read, the pairing read and
    /// the re-read, and an addition with no source stops after the pairing.
    #[test]
    fn one_file_diff_pays_for_pairing_only_when_the_file_is_added() {
        use crate::engine::process::spawn_log::spawns_in;
        let dir = init_repo_with_remotes(&[], "main");
        let path = dir.path().to_str().unwrap();
        let oid = merge_with_second_parent(
            dir.path(),
            &[("keep.txt", EIGHT), ("old.txt", EIGHT)],
            |d| {
                std::fs::write(d.join("keep.txt"), "l1\nCHANGED\nl3\n").unwrap();
                git_in(d, &["mv", "old.txt", "renamed.txt"]);
                std::fs::write(d.join("fresh.txt"), "brand\nnew\n").unwrap();
                commit_all(d, "edit, rename, add");
            },
            |_| {},
        );
        let repo = crate::engine::process::canonicalize_plain(dir.path()).unwrap();
        // (all `show` spawns, those that are the pairing read)
        let shows = |file: &str| {
            let before = spawns_in(&repo).len();
            let diff = GitReader::get_commit_file_diff(path, &oid, file).expect(file);
            assert!(!diff.text.is_empty(), "{file}");
            let used: Vec<Vec<String>> = spawns_in(&repo)[before..]
                .iter()
                .filter(|argv| argv.iter().any(|a| a == "show"))
                .cloned()
                .collect();
            let pairing = used
                .iter()
                .filter(|argv| argv.iter().any(|a| a == "--name-status"))
                .count();
            (used.len(), pairing)
        };
        assert_eq!(shows("keep.txt"), (1, 0), "modified file");
        assert_eq!(shows("renamed.txt"), (3, 1), "renamed file");
        assert_eq!(shows("fresh.txt"), (2, 1), "added file without a source");
    }

    #[test]
    fn merge_binary_rename_pairs_in_the_one_path_view() {
        let dir = init_repo_with_remotes(&[], "main");
        let path = dir.path().to_str().unwrap();
        let blob: &[u8] = &[0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 0, 255, 254, 0, 1, 2];
        let oid = merge_with_second_parent(
            dir.path(),
            &[("old.bin", blob)],
            |d| {
                git_in(d, &["mv", "old.bin", "new.bin"]);
                commit_all(d, "rename binary");
            },
            |_| {},
        );
        assert_rename_pairs(path, &oid, "new.bin", "old.bin", "binary rename");
    }

    #[test]
    fn merge_rename_with_spaces_and_unicode_pairs_in_the_one_path_view() {
        let dir = init_repo_with_remotes(&[], "main");
        let path = dir.path().to_str().unwrap();
        let old = "dir one/old na\u{ef}ve.txt";
        let new = "d\u{fc}r two/new caf\u{e9}.txt";
        let oid = merge_with_second_parent(
            dir.path(),
            &[(old, EIGHT)],
            |d| {
                std::fs::create_dir_all(d.join("d\u{fc}r two")).unwrap();
                git_in(d, &["mv", old, new]);
                commit_all(d, "rename with odd names");
            },
            |_| {},
        );
        assert_rename_pairs(path, &oid, new, old, "odd names");
    }

    /// The old path comes back as a different file: git calls that a modified
    /// old path and an added new one, so there is no pair to build, and the
    /// one-path view must say what the whole commit says.
    #[test]
    fn merge_rename_whose_old_path_is_reused_matches_the_whole_commit() {
        let dir = init_repo_with_remotes(&[], "main");
        let path = dir.path().to_str().unwrap();
        let oid = merge_with_second_parent(
            dir.path(),
            &[("old.txt", EIGHT)],
            |d| {
                git_in(d, &["mv", "old.txt", "new.txt"]);
                std::fs::write(d.join("old.txt"), "completely\ndifferent\n").unwrap();
                commit_all(d, "move away and reuse the name");
            },
            |_| {},
        );
        assert_commit_view_agrees(path, &oid, "reused old path");
        let whole = GitReader::get_commit_diff(path, &oid).expect("whole").text;
        let one = GitReader::get_commit_file_diff(path, &oid, "new.txt")
            .expect("new")
            .text;
        assert_eq!(
            whole.contains("rename from old.txt"),
            one.contains("rename from old.txt"),
            "one-path view pairs differently from the whole commit\n{whole}\n---\n{one}"
        );
    }

    /// The same narrowing hurt an ordinary (non-merge) rename commit.
    #[test]
    fn plain_and_first_parent_renames_pair_in_the_one_path_view() {
        let dir = init_repo_with_remotes(&[], "main");
        let path = dir.path().to_str().unwrap();
        std::fs::write(dir.path().join("old.txt"), EIGHT).unwrap();
        commit_all(dir.path(), "old");
        git_in(dir.path(), &["mv", "old.txt", "new.txt"]);
        commit_all(dir.path(), "plain rename");
        let plain = rev_parse_at(dir.path(), "HEAD");
        assert_rename_pairs(path, &plain, "new.txt", "old.txt", "plain rename");

        git_in(dir.path(), &["checkout", "-q", "-b", "side"]);
        std::fs::write(dir.path().join("side.txt"), "s\n").unwrap();
        commit_all(dir.path(), "side");
        git_in(dir.path(), &["checkout", "-q", "main"]);
        git_in(dir.path(), &["mv", "new.txt", "newer.txt"]);
        commit_all(dir.path(), "first-parent rename");
        let renamed = rev_parse_at(dir.path(), "HEAD");
        assert_rename_pairs(path, &renamed, "newer.txt", "new.txt", "first-parent");
        git_in(
            dir.path(),
            &["merge", "--no-ff", "-q", "side", "-m", "merge"],
        );
        assert_commit_view_agrees(path, &rev_parse_at(dir.path(), "HEAD"), "merge");
    }

    /// A submodule added on the second parent: the list row and the per-file
    /// diff both exist for the gitlink.
    #[test]
    fn merge_file_diff_covers_a_submodule_added_on_the_second_parent() {
        let sub = init_repo_with_remotes(&[], "main");
        std::fs::write(sub.path().join("f.txt"), "f\n").unwrap();
        git_in(sub.path(), &["add", "."]);
        git_in(sub.path(), &["commit", "-m", "sub"]);
        let dir = init_repo_with_remotes(&[], "main");
        let path = dir.path().to_str().unwrap();
        git_in(dir.path(), &["checkout", "-q", "-b", "second"]);
        git_in(
            dir.path(),
            &[
                "-c",
                "protocol.file.allow=always",
                "submodule",
                "add",
                sub.path().to_str().unwrap(),
                "vendored",
            ],
        );
        git_in(dir.path(), &["commit", "-m", "add submodule"]);
        git_in(dir.path(), &["checkout", "-q", "main"]);
        // The checked-out submodule is untracked on main and would block the merge.
        std::fs::remove_dir_all(dir.path().join("vendored")).unwrap();
        std::fs::write(dir.path().join("other.txt"), "o\n").unwrap();
        git_in(dir.path(), &["add", "."]);
        git_in(dir.path(), &["commit", "-m", "other"]);
        git_in(
            dir.path(),
            &["merge", "--no-ff", "-q", "second", "-m", "merge"],
        );
        let oid = rev_parse_at(dir.path(), "HEAD");
        let listed = GitReader::get_commit_files(path, &oid).expect("list");
        assert!(listed.iter().any(|f| f.path == "vendored"), "{listed:?}");
        let one = GitReader::get_commit_file_diff(path, &oid, "vendored")
            .expect("gitlink")
            .text;
        assert!(one.contains("Subproject commit"), "{one}");
    }

    /// A merge whose first-parent diff passes the cap: the per-file read says
    /// it is cut, like the whole-commit read, while the row list is whole.
    #[test]
    fn merge_first_parent_diff_over_the_cap_is_reported_truncated() {
        let dir = init_repo_with_remotes(&[], "main");
        let path = dir.path().to_str().unwrap();
        git_in(dir.path(), &["checkout", "-q", "-b", "big"]);
        let line = "0123456789abcdef0123456789abcdef0123456789abcdef\n";
        let body = line.repeat(budget::MAX_DIFF_BYTES / line.len() + 4096);
        std::fs::write(dir.path().join("big.txt"), body).unwrap();
        git_in(dir.path(), &["add", "."]);
        git_in(dir.path(), &["commit", "-m", "big"]);
        git_in(dir.path(), &["checkout", "-q", "main"]);
        std::fs::write(dir.path().join("other.txt"), "o\n").unwrap();
        git_in(dir.path(), &["add", "."]);
        git_in(dir.path(), &["commit", "-m", "other"]);
        git_in(
            dir.path(),
            &["merge", "--no-ff", "-q", "big", "-m", "merge"],
        );
        let oid = rev_parse_at(dir.path(), "HEAD");
        let whole = GitReader::get_commit_diff(path, &oid).expect("whole");
        let one = GitReader::get_commit_file_diff(path, &oid, "big.txt").expect("one");
        assert!(whole.truncated && one.truncated);
        assert!(one.truncation_reason.is_some());
        assert!(one.text.len() <= budget::MAX_DIFF_BYTES);
        let listed = GitReader::get_commit_files(path, &oid).expect("list");
        assert_eq!(listed.len(), 1, "{listed:?}");
    }

    /// Helper for merge_commit_renders_standard_hunks_against_first_parent:
    /// lists the parent oids of `oid` so the fixture can assert it really
    /// produced a two-parent merge commit.
    fn merge_parents(dir: &Path, oid: &str) -> Vec<String> {
        let out = std::process::Command::new("git")
            .args(["rev-parse", &format!("{oid}^@")])
            .current_dir(dir)
            .output_locked()
            .expect("rev-parse parents");
        assert!(out.status.success());
        String::from_utf8_lossy(&out.stdout)
            .lines()
            .map(str::trim)
            .filter(|l| !l.is_empty())
            .map(String::from)
            .collect()
    }

    /// Regression (audit C): without `-c core.quotepath=off`, git C-quotes
    /// non-ASCII paths in diff headers (`"a/caf\303\251.txt"`), garbling them
    /// on the wire. File, commit and range diffs must all carry raw UTF-8,
    /// matching what status/numstat already do.
    #[test]
    fn non_ascii_paths_render_unquoted_in_diff_headers() {
        let dir = init_repo_with_remotes(&[], "main");
        let path = dir.path().to_str().unwrap();
        let unicode_name = "caf\u{e9}.txt";

        // Untracked file diff (synthesized) is raw UTF-8 by construction but
        // must still round-trip through status plumbing keyed by raw path.
        std::fs::write(dir.path().join(unicode_name), "unicode\n").unwrap();
        let diff = GitReader::get_file_diff(path, unicode_name, false, false)
            .expect("untracked")
            .text;
        assert!(
            diff.starts_with(&format!("diff --git a/{unicode_name} b/{unicode_name}\n")),
            "{diff}"
        );

        // Commit diff header.
        git_in(dir.path(), &["add", "."]);
        git_in(dir.path(), &["commit", "-m", "unicode name"]);
        let oid = rev_parse_at(dir.path(), "HEAD");
        let diff = GitReader::get_commit_diff(path, &oid)
            .expect("commit diff")
            .text;
        assert!(
            diff.contains(&format!("diff --git a/{unicode_name} b/{unicode_name}")),
            "{diff}"
        );
        let per_file = GitReader::get_commit_file_diff(path, &oid, unicode_name)
            .expect("commit file diff")
            .text;
        assert!(
            per_file.contains(&format!("diff --git a/{unicode_name}")),
            "{per_file}"
        );

        // Range diff header between two branches touching the same file.
        git_in(dir.path(), &["checkout", "-q", "-b", "feat-uni"]);
        std::fs::write(dir.path().join(unicode_name), "unicode v2\n").unwrap();
        git_in(dir.path(), &["add", "."]);
        git_in(dir.path(), &["commit", "-m", "unicode edit"]);
        let range = GitReader::get_compare_diff(path, "main", "feat-uni", CompareMode::ThreeDot)
            .expect("three_dot compare diff")
            .text;
        assert!(range.contains(unicode_name), "{range}");
        assert!(!range.contains("\\303\\251"), "{range}");
    }
    #[test]
    fn branch_stats_counts_failed_walks_instead_of_hiding_them() {
        unhurried(|| {
            // A repo with one healthy branch off the default and one "ghost" branch
            // whose tip object does not exist: the ghost's churn walk errors, which
            // previously vanished silently — now it must surface as compute_failures
            // while the healthy branch still gets its update.
            fn run_git(dir: &std::path::Path, args: &[&str]) {
                let out = std::process::Command::new("git")
                    .args(args)
                    .current_dir(dir)
                    .env("GIT_TERMINAL_PROMPT", "0")
                    .output_locked()
                    .expect("git spawn");
                assert!(
                    out.status.success(),
                    "git {:?}: {}",
                    args,
                    String::from_utf8_lossy(&out.stderr)
                );
            }
            let dir = init_repo_with_remotes(&[], "main");
            run_git(dir.path(), &["branch", "healthy"]);
            // Ghost branch: a real tip whose object file is then deleted from the
            // store — ref resolves to valid-format hex, but every churn walk fails.
            run_git(dir.path(), &["commit", "--allow-empty", "-m", "doomed"]);
            let ghost_oid = String::from_utf8_lossy(
                &std::process::Command::new("git")
                    .args(["rev-parse", "HEAD"])
                    .current_dir(dir.path())
                    .output_locked()
                    .expect("rev-parse")
                    .stdout,
            )
            .trim()
            .to_string();
            assert_eq!(ghost_oid.len(), 40);
            run_git(dir.path(), &["branch", "ghost"]);
            run_git(dir.path(), &["reset", "--hard", "HEAD~1"]);
            let obj_path = dir
                .path()
                .join(".git/objects")
                .join(&ghost_oid[..2])
                .join(&ghost_oid[2..]);
            std::fs::remove_file(&obj_path).expect("delete ghost object");

            let report = GitReader::branch_stats(dir.path().to_str().unwrap()).unwrap();
            let names: Vec<&str> = report.updates.iter().map(|u| u.name.as_str()).collect();
            assert!(names.contains(&"healthy"), "healthy branch got churn");
            assert_eq!(report.compute_failures, 1, "ghost walk counted as failure");
        });
    }

    #[test]
    fn list_repo_files_empty_repo_returns_empty_list() {
        let dir = tempfile::TempDir::new().unwrap();
        git_in(dir.path(), &["init", "-b", "main"]);
        let files = GitReader::list_repo_files(&dir.path().to_string_lossy()).expect("empty repo");
        assert!(files.is_empty());
    }

    #[test]
    fn is_tracked_separates_indexed_paths_from_untracked_and_absent_ones() {
        let dir = tempfile::TempDir::new().unwrap();
        git_in(dir.path(), &["init", "-b", "main"]);
        std::fs::write(dir.path().join("README.md"), "# t\n").unwrap();
        git_in(dir.path(), &["add", "."]);
        git_in(dir.path(), &["commit", "-m", "seed"]);
        std::fs::write(dir.path().join("fresh.txt"), "new\n").unwrap();
        let root = dir.path().to_string_lossy().to_string();

        assert_eq!(GitReader::is_tracked(&root, "README.md"), Ok(true));
        // Present on disk but not in the index: discarding this DELETES it.
        assert_eq!(GitReader::is_tracked(&root, "fresh.txt"), Ok(false));
        assert_eq!(GitReader::is_tracked(&root, "never-existed.txt"), Ok(false));
    }

    #[test]
    fn is_tracked_does_not_let_a_glob_answer_for_another_file() {
        // Without `:(literal)` a path of `*` reports "tracked" on the strength
        // of some other file entirely, and a delete would be declared a modify.
        let dir = tempfile::TempDir::new().unwrap();
        git_in(dir.path(), &["init", "-b", "main"]);
        std::fs::write(dir.path().join("README.md"), "# t\n").unwrap();
        git_in(dir.path(), &["add", "."]);
        git_in(dir.path(), &["commit", "-m", "seed"]);
        let root = dir.path().to_string_lossy().to_string();

        assert_eq!(GitReader::is_tracked(&root, "*"), Ok(false));
    }

    /// Exact-result assertion covers everything at once: tracked files, the
    /// untracked-but-not-ignored file, exclusion of the ignored file, and
    /// exclusion of .git internals (any leak breaks the equality).
    #[test]
    fn list_repo_files_mixes_tracked_untracked_and_hides_ignored() {
        let dir = tempfile::TempDir::new().unwrap();
        git_in(dir.path(), &["init", "-b", "main"]);
        std::fs::write(dir.path().join(".gitignore"), "ignored.log\n").unwrap();
        std::fs::write(dir.path().join("README.md"), "# t\n").unwrap();
        std::fs::create_dir_all(dir.path().join("src/deep")).unwrap();
        std::fs::write(dir.path().join("src/deep/nested.rs"), "fn main() {}\n").unwrap();
        git_in(dir.path(), &["add", "."]);
        git_in(dir.path(), &["commit", "-m", "seed"]);
        std::fs::write(dir.path().join("fresh.txt"), "new\n").unwrap();
        std::fs::write(dir.path().join("ignored.log"), "noise\n").unwrap();

        let files = GitReader::list_repo_files(&dir.path().to_string_lossy()).expect("listing");
        assert_eq!(
            files,
            [".gitignore", "README.md", "fresh.txt", "src/deep/nested.rs"]
        );
    }

    /// Names a C-quoted renderer would escape (or a shell reinterpret) must
    /// survive verbatim: `-z` + core.quotepath=off deliver raw UTF-8, and
    /// ls-files takes no path arguments here, so a leading dash cannot be
    /// parsed as one.
    #[test]
    fn list_repo_files_preserves_hostile_filenames_verbatim() {
        let dir = tempfile::TempDir::new().unwrap();
        git_in(dir.path(), &["init", "-b", "main"]);
        // `*`, `"` and `?` are legal POSIX filename bytes and are rejected by
        // the Win32 filename parser outright (os error 123), so the quoting
        // contract is checked with them where they can exist and without them
        // where they cannot. Chained rather than pushed into a `mut` vec: a
        // binding mutated on only one platform is an `unused_mut` error on the
        // other under `-D warnings`.
        #[cfg(unix)]
        let posix_only: &[&str] = &["*.md", "quo\"te.txt", "weird?.txt"];
        #[cfg(not(unix))]
        let posix_only: &[&str] = &[];
        let names: Vec<&str> = [
            "-dash.txt",
            "[bracket].txt",
            "a/b/c/d/e/f/g.txt",
            "café.txt",
            "emoji-🚀.txt",
            "with space.txt",
        ]
        .iter()
        .copied()
        .chain(posix_only.iter().copied())
        .collect();
        for name in &names {
            let path = dir.path().join(name);
            if let Some(parent) = path.parent() {
                std::fs::create_dir_all(parent).unwrap();
            }
            std::fs::write(&path, "x\n").unwrap();
        }
        git_in(dir.path(), &["add", "."]);
        git_in(dir.path(), &["commit", "-m", "hostile names"]);

        let mut expected: Vec<String> = names.iter().map(|n| (*n).to_string()).collect();
        expected.sort();
        let files = GitReader::list_repo_files(&dir.path().to_string_lossy()).expect("listing");
        assert_eq!(files, expected);
    }

    #[test]
    fn list_repo_files_is_deterministic_across_calls() {
        let dir = tempfile::TempDir::new().unwrap();
        git_in(dir.path(), &["init", "-b", "main"]);
        for name in ["zeta.txt", "alpha/beta.txt", "mid.txt"] {
            let path = dir.path().join(name);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(&path, "x\n").unwrap();
        }
        git_in(dir.path(), &["add", "."]);
        git_in(dir.path(), &["commit", "-m", "seed"]);

        let first = GitReader::list_repo_files(&dir.path().to_string_lossy()).expect("first");
        assert!(
            first.windows(2).all(|pair| pair[0] < pair[1]),
            "must be strictly ascending: {first:?}"
        );
        let second = GitReader::list_repo_files(&dir.path().to_string_lossy()).expect("second");
        assert_eq!(first, second);
    }

    /// validate_repo's wording ("Not a Git repository: …") is pinned here so
    /// the explorer can surface a real diagnosis rather than a generic error.
    #[test]
    fn list_repo_files_rejects_non_repository_directory() {
        let dir = tempfile::TempDir::new().unwrap();
        let err = GitReader::list_repo_files(&dir.path().to_string_lossy())
            .expect_err("plain directory is not a repository");
        assert!(
            err.message()
                .to_lowercase()
                .contains("not a git repository"),
            "got: {err}",
            err = err.message()
        );
    }

    /// The cap must fail loud, never truncate. Registered purely in the index
    /// via update-index --index-info — no blob objects are written and
    /// ls-files reads the index, not the worktree — same ghost-object trick
    /// as the ghost branch in branch_stats_counts_failed_walks_instead_of_hiding_them.
    #[test]
    fn list_repo_files_fails_loudly_past_max_repo_files_cap() {
        use std::io::Write;
        let dir = tempfile::TempDir::new().unwrap();
        git_in(dir.path(), &["init", "-b", "main"]);
        let oid = "0123456789abcdef0123456789abcdef01234567";
        let mut child = std::process::Command::new("git")
            .args(["update-index", "--index-info"])
            .current_dir(dir.path())
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn_locked()
            .expect("spawn update-index");
        {
            let stdin = child.stdin.as_mut().expect("stdin pipe");
            for i in 0..=MAX_REPO_FILES {
                writeln!(stdin, "100644 {oid} 0\tbulk-{i:06}.txt").unwrap();
            }
        }
        assert!(child.wait().unwrap().success());

        let err = GitReader::list_repo_files(&dir.path().to_string_lossy())
            .expect_err("over-cap listing must fail loudly");
        assert!(
            err.message()
                .to_lowercase()
                .contains("file explorer unavailable"),
            "got: {err}",
            err = err.message()
        );
        assert!(
            err.contains(&MAX_REPO_FILES.to_string()),
            "got: {err}",
            err = err.message()
        );
    }

    #[test]
    fn parse_ls_files_entries_empty_input_yields_empty_vec() {
        assert!(parse_ls_files_entries("").is_empty());
        // A trailing NUL is ordinary ls-files shape; the empty tail record
        // must vanish.
        assert!(parse_ls_files_entries("\0").is_empty());
    }

    /// Submodule entries arrive as "name/": the slash goes, the entry stays.
    #[test]
    fn parse_ls_files_entries_trims_submodule_trailing_slash() {
        let parsed = parse_ls_files_entries("lib/\0src/main.rs\0");
        assert_eq!(parsed, ["lib", "src/main.rs"]);
    }

    #[test]
    fn parse_ls_files_entries_skips_suspicious_entries_dedups_and_sorts_bytewise() {
        let parsed = parse_ls_files_entries(
            ".\0..\0../escape.txt\0deep/../../out.txt\0a/..\0./a\0a/./b\0a/.\0/etc/passwd\0.GIT/config\0sub/.git/HEAD\0git~1/HEAD\0.g\u{200c}it/config\0.git\\config\0.devcouncil/config.yaml\0dup.txt\0dup.txt\0keep.txt\0",
        );
        assert_eq!(parsed, [".devcouncil/config.yaml", "dup.txt", "keep.txt"]);
        // Byte-wise order, not collator order: uppercase sorts first.
        let parsed = parse_ls_files_entries("b.txt\0A.txt\0a.txt\0");
        assert_eq!(parsed, ["A.txt", "a.txt", "b.txt"]);
    }

    #[test]
    fn parse_pulse_stream_extracts_commits_and_churn() {
        let sample = "\
__GP_PULSE__\0abc123\0def456 789012\x001700000000\0feat: initial pulse\0Alice Dev\0alice@example.com\0\
Signed-off-by: Alice Dev <alice@example.com>\n\
Co-authored-by: Bob Coder <bob@example.com>\n\
Co-authored-by: Cara <cara@example.com>\0\
10\t2\tsrc/main.rs\n\
5\t0\tREADME.md\n\
-\t-\tlogo.png\n\
\n\
__GP_PULSE__\0def456\0\x001699990000\0Revert \"bad commit\"\0Bob Coder\0bob@example.com\0\0\
3\t8\tsrc/lib/util.ts\n\
1\t1\tconfig.json => config.dist.json\n\
\n\
__GP_PULSE__\0aaa111\0bbb222\x001699980000\0revert(api): drop the flag\0Cara\0cara@example.com\0\0\
-\t-\tassets/icon.bin\n\
";
        let (commits, top_files, extensions) = parse_pulse_stream(sample);
        assert_eq!(commits.len(), 3);

        // First commit
        let c1 = &commits[0];
        assert_eq!(c1.sha, "abc123");
        assert_eq!(c1.parents, vec!["def456", "789012"]);
        assert!(c1.is_merge);
        assert!(!c1.is_revert);
        assert_eq!(c1.timestamp, 1700000000);
        assert_eq!(
            c1.signature,
            CommitSignature::Unknown,
            "the log stream carries no signature field; pulse_report fills it from the objects"
        );
        assert_eq!(c1.summary, "feat: initial pulse");
        assert_eq!(c1.author_name, "Alice Dev");
        assert_eq!(c1.author_email, "alice@example.com");
        assert_eq!(c1.additions, 15);
        assert_eq!(c1.deletions, 2);
        assert_eq!(c1.files_changed, 3);
        assert_eq!(c1.binary_files, 1);
        assert_eq!(
            c1.co_authors,
            vec![
                "Bob Coder <bob@example.com>".to_string(),
                "Cara <cara@example.com>".to_string()
            ]
        );

        // Second commit
        let c2 = &commits[1];
        assert_eq!(c2.sha, "def456");
        assert!(c2.parents.is_empty());
        assert!(!c2.is_merge);
        assert!(c2.is_revert);
        assert_eq!(c2.additions, 4);
        assert_eq!(c2.deletions, 9);
        assert_eq!(c2.files_changed, 2);
        assert!(c2.co_authors.is_empty());
        assert_eq!(c2.binary_files, 0);

        let c3 = &commits[2];
        assert!(c3.is_revert, "conventional revert(scope): must count");
        assert_eq!(c3.binary_files, 1);
        assert_eq!(c3.additions, 0);
        assert_eq!(c3.deletions, 0);
        assert_eq!(c3.files_changed, 1);

        // Top files
        assert!(top_files
            .iter()
            .any(|f| f.path == "src/main.rs" && f.additions == 10 && f.deletions == 2));
        assert!(top_files
            .iter()
            .any(|f| f.path == "src/lib/util.ts" && f.additions == 3 && f.deletions == 8));
        assert!(top_files
            .iter()
            .any(|f| f.path == "config.dist.json" && f.additions == 1 && f.deletions == 1));

        // Extensions
        assert!(extensions
            .iter()
            .any(|e| e.extension == "rs" && e.additions == 10));
        assert!(extensions
            .iter()
            .any(|e| e.extension == "ts" && e.deletions == 8));
        assert!(extensions
            .iter()
            .any(|e| e.extension == "json" && e.files_count == 1));
    }

    #[test]
    fn extract_target_path_handles_all_three_rename_forms() {
        assert_eq!(
            extract_target_path("config.json => config.dist.json"),
            "config.dist.json"
        );
        assert_eq!(extract_target_path("{old => new}"), "new");
        assert_eq!(extract_target_path("dir/{a => b}/f.rs"), "dir/b/f.rs");
        assert_eq!(extract_target_path("plain/path.rs"), "plain/path.rs");
    }

    fn two_commit_pulse_log() -> String {
        "\
__GP_PULSE__\0abc123\0\x001700000000\0first\0Ada\0ada@example.com\0\0\
1\t0\ta.rs\n\
\n\
__GP_PULSE__\0def456\0abc123\x001700000100\0second\0Ada\0ada@example.com\0\0\
2\t0\tb.rs\n\
"
        .to_string()
    }

    #[test]
    fn a_deadline_with_complete_commits_is_a_truncated_pulse_not_an_error() {
        let captured = super::assemble_pulse_capture(
            &two_commit_pulse_log(),
            Some(crate::engine::process::Incomplete::Deadline {
                message: "git log timed out after 90s".into(),
                over_cap: None,
            }),
            5_000,
        )
        .expect("commits already printed survive the deadline");
        // The cut-off record is dropped, so two printed commits become one.
        assert_eq!(captured.total_commits_scanned, 1);
        assert_eq!(captured.commits[0].sha, "abc123");
        assert!(captured.truncated);
        assert!(captured.payload_truncated);
        let reason = captured.payload_truncation_reason.expect("a reason");
        assert!(reason.contains("git log timed out after 90s"), "{reason}");
        assert!(!reason.contains("waiting for a process slot"), "{reason}");
        assert!(!reason.contains("deferred under load"), "{reason}");
    }

    #[test]
    fn a_deadline_with_no_complete_commit_is_still_an_error() {
        let err = super::assemble_pulse_capture(
            "",
            Some(crate::engine::process::Incomplete::Deadline {
                message: "git log timed out after 90s".into(),
                over_cap: None,
            }),
            5_000,
        )
        .expect_err("an empty deadline must not look like a repository with no history");
        assert_eq!(err, "git log timed out after 90s");
    }

    #[test]
    fn a_finished_log_is_not_marked_truncated() {
        let captured = super::assemble_pulse_capture(&two_commit_pulse_log(), None, 5_000)
            .expect("a finished log");
        assert_eq!(captured.total_commits_scanned, 2);
        assert!(!captured.truncated);
        assert!(!captured.payload_truncated);
        assert!(captured.payload_truncation_reason.is_none());
    }

    #[test]
    fn pulse_report_runs_on_real_repo_with_mailmap() {
        let dir = init_repo_with_remotes(&[], "main");
        let path = dir.path().to_str().unwrap();

        // Initially empty repo (1 commit created by init_repo_with_remotes)
        let report = GitReader::pulse_report(path, Some(10)).expect("pulse_report should succeed");
        assert_eq!(report.total_commits_scanned, 1);
        assert!(!report.truncated);
        assert!(!report.has_mailmap);

        // Add a .mailmap file and commit
        std::fs::write(
            dir.path().join(".mailmap"),
            "Canonical Contributor <canonical@example.com> <test@example.com>\n",
        )
        .unwrap();
        git_in(dir.path(), &["add", ".mailmap"]);
        git_in(dir.path(), &["commit", "-m", "add mailmap"]);

        let report2 = GitReader::pulse_report(path, Some(10)).expect("pulse_report should succeed");
        assert_eq!(report2.total_commits_scanned, 2);
        assert!(report2.has_mailmap);

        // The latest commit author name and email should be mapped according to .mailmap
        let head_commit = &report2.commits[0];
        assert_eq!(head_commit.author_name, "Canonical Contributor");
        assert_eq!(head_commit.author_email, "canonical@example.com");
    }

    #[test]
    fn knowledge_report_calculates_ownership_and_bus_factor() {
        let dir = init_repo_with_remotes(&[], "main");
        let path = dir.path().to_str().unwrap();

        std::fs::write(
            dir.path().join("code.rs"),
            "fn main() {\n    println!(\"hello\");\n}\n",
        )
        .unwrap();
        git_in(dir.path(), &["add", "code.rs"]);
        git_in(dir.path(), &["commit", "-m", "feat: add main"]);

        let report = unhurried(|| GitReader::knowledge_report(path, Some(10)))
            .expect("knowledge_report should succeed");
        assert!(report.scanned_files >= 1);
        assert!(report.scanned_lines >= 3);
        assert!(report.bus_factor >= 1);
        assert!(!report.primary_authors.is_empty());
        assert_eq!(report.age_distribution.total_lines, report.scanned_lines);
    }

    /// A repository of `cold` one-line files under `src/` plus `hot` files at
    /// the top level whose names sort after every `src/` path, then three
    /// commits that rewrite only the hot files. By path order the hot files are
    /// last; by churn they are first.
    fn churn_fixture(cold: usize, hot: usize) -> tempfile::TempDir {
        let dir = init_repo_with_remotes(&[], "main");
        std::fs::create_dir_all(dir.path().join("src")).unwrap();
        for n in 0..cold {
            std::fs::write(dir.path().join(format!("src/c{n:03}.rs")), "fn cold() {}\n").unwrap();
        }
        for n in 0..hot {
            std::fs::write(
                dir.path().join(format!("zz_hot_{n:02}.rs")),
                "fn hot() {}\n",
            )
            .unwrap();
        }
        git_in(dir.path(), &["add", "-A"]);
        git_in(dir.path(), &["commit", "-m", "feat: seed files"]);
        for round in 0..3 {
            for n in 0..hot {
                let body: String = (0..60)
                    .map(|l| format!("let r{round}_{l} = {l};\n"))
                    .collect();
                std::fs::write(dir.path().join(format!("zz_hot_{n:02}.rs")), body).unwrap();
            }
            git_in(dir.path(), &["add", "-A"]);
            git_in(
                dir.path(),
                &["commit", "-m", &format!("feat: churn {round}")],
            );
        }
        dir
    }

    fn blame_spawns(root: &Path) -> usize {
        process::spawn_log::spawns_in(root)
            .iter()
            .filter(|argv| argv.iter().any(|a| a == "blame"))
            .count()
    }

    /// S4-09: the sample was the first 128 paths in path order, so the files
    /// that change most could be left out entirely. 128 blames run past the
    /// shipped 10 s bound on a loaded host, which cut the sample short and
    /// failed the line count, so the claim here is made with the bound lifted.
    #[test]
    fn the_ownership_sample_includes_the_highest_churn_files_that_sort_last() {
        let dir = churn_fixture(290, 10);
        let path = dir.path().to_str().unwrap();
        let report = unhurried(|| GitReader::knowledge_report(path, None)).expect("report");
        assert_eq!(report.candidate_files, 300);
        assert!(report.truncated, "128 of 300 is a sample");
        // Each hot file carries 60 lines and each cold one a single line, so
        // a hot file left out of the sample shows as a missing 59 lines.
        assert_eq!(report.scanned_files, 128);
        assert_eq!(
            report.scanned_lines,
            10 * 60 + 118,
            "ten hot files at 60 lines plus 118 one-line files: {report:?}"
        );
    }

    #[test]
    fn the_ownership_report_names_the_areas_it_sampled_and_the_ones_it_did_not() {
        let dir = churn_fixture(20, 2);
        let path = dir.path().to_str().unwrap();
        for area in ["docs", "harness", "go"] {
            std::fs::create_dir_all(dir.path().join(area)).unwrap();
            std::fs::write(dir.path().join(area).join("x.txt"), "x\n").unwrap();
        }
        git_in(dir.path(), &["add", "-A"]);
        git_in(dir.path(), &["commit", "-m", "docs: more areas"]);

        let whole = unhurried(|| GitReader::knowledge_report(path, None)).expect("whole");
        assert_eq!(whole.areas_total, 5);
        assert!(
            whole
                .areas
                .iter()
                .all(|a| a.sampled_files == a.candidate_files),
            "{:?}",
            whole.areas
        );

        // Two slots for five areas: the busiest areas are sampled, and the
        // rest are named with zero files sampled rather than left out.
        let cut = unhurried(|| GitReader::knowledge_report(path, Some(2))).expect("cut");
        assert!(cut.truncated);
        assert_eq!(cut.areas_total, 5);
        assert_eq!(cut.areas.len(), 5, "no area is silently missing");
        assert_eq!(cut.areas.iter().filter(|a| a.sampled_files > 0).count(), 2);
        let src = cut.areas.iter().find(|a| a.area == "src").expect("src");
        assert_eq!(src.candidate_files, 20);
        let root = cut.areas.iter().find(|a| a.area.is_empty()).expect("root");
        assert_eq!(root.candidate_files, 2);
        assert!(
            root.sampled_files > 0,
            "the high-churn area is sampled first"
        );
    }

    #[test]
    fn a_second_ownership_call_with_no_ref_movement_spawns_no_blame() {
        let _kept = ref_cache::retention();
        eager_unhurried(|| {
            let dir = churn_fixture(5, 2);
            let root = dir.path().canonicalize().unwrap();
            let path = root.to_str().unwrap();
            let first = GitReader::knowledge_report(path, None).expect("first");
            let cold = blame_spawns(&root);
            assert_eq!(cold, 7, "one blame per file on the cold call");
            let second = GitReader::knowledge_report(path, None).expect("second");
            assert_eq!(
                blame_spawns(&root),
                cold,
                "the memo answers the second call"
            );
            assert_eq!(second.scanned_lines, first.scanned_lines);

            git_in(
                &root,
                &["commit", "--allow-empty", "-m", "chore: move HEAD"],
            );
            GitReader::knowledge_report(path, None).expect("after a commit");
            assert!(blame_spawns(&root) > cold, "a moved HEAD is measured again");
        });
    }

    /// A user-level `mailmap.file` with no `.mailmap` in the tree: git itself
    /// resolves it, so Pulse and Ownership must name the author the same way.
    fn user_level_mailmap(home: &Path) -> std::path::PathBuf {
        let mailmap = home.join("people.mailmap");
        std::fs::write(
            &mailmap,
            "Canonical Person <canon@example.com> <old@example.com>\n",
        )
        .unwrap();
        crate::test_support::env::write_git_config(
            &home.join(".gitconfig"),
            &format!(
                "[mailmap]\n\tfile = {}\n",
                crate::test_support::env::git_config_value(&mailmap.to_string_lossy())
            ),
        )
        .unwrap();
        mailmap
    }

    /// `git blame` rejects `--use-mailmap`, so passing it whenever the tree
    /// had a `.mailmap` made every blame fail and the report came back empty.
    #[test]
    fn an_in_tree_mailmap_does_not_empty_the_ownership_report() {
        let dir = init_repo_with_remotes(&[], "main");
        std::fs::write(
            dir.path().join(".mailmap"),
            "Canonical Person <canon@example.com> <old@example.com>\n",
        )
        .unwrap();
        std::fs::write(dir.path().join("code.rs"), "fn a() {}\n").unwrap();
        git_in(dir.path(), &["add", "-A"]);
        git_in(
            dir.path(),
            &[
                "commit",
                "-m",
                "feat: code",
                "--author=Old Name <old@example.com>",
            ],
        );
        let own = unhurried(|| GitReader::knowledge_report(dir.path().to_str().unwrap(), None))
            .expect("report");
        assert_eq!(own.scanned_files, 2, "{own:?}");
        assert!(
            own.primary_authors
                .iter()
                .any(|a| a.author_email == "canon@example.com"),
            "{own:?}"
        );
        assert!(!own.truncated, "{own:?}");
    }

    #[test]
    fn a_user_level_mailmap_file_names_the_author_the_same_on_pulse_and_ownership() {
        use crate::test_support::env::{bind_env, env_serial};
        // Retention before the environment lock, the order every other test
        // takes them in through `unhurried`: the reverse deadlocks against it.
        let _kept = ref_cache::retention();
        let serial = env_serial();
        let home = tempfile::TempDir::new().unwrap();
        let mailmap = user_level_mailmap(home.path());
        let _env = bind_env(&serial)
            .set("HOME", home.path())
            .set("XDG_CONFIG_HOME", home.path().join("xdg"))
            .set("GIT_CONFIG_GLOBAL", home.path().join(".gitconfig"));
        eager_unhurried(|| {
            let dir = init_repo_with_remotes(&[], "main");
            assert!(!dir.path().join(".mailmap").exists());
            std::fs::write(dir.path().join("code.rs"), "fn a() {}\nfn b() {}\n").unwrap();
            git_in(dir.path(), &["add", "code.rs"]);
            git_in(
                dir.path(),
                &[
                    "commit",
                    "-m",
                    "feat: code",
                    "--author=Old Name <old@example.com>",
                ],
            );
            let path = dir.path().to_str().unwrap();

            let pulse = GitReader::pulse_report(path, Some(10)).expect("pulse");
            assert_eq!(pulse.commits[0].author_email, "canon@example.com");
            let own = GitReader::knowledge_report(path, None).expect("ownership");
            let names: Vec<_> = own
                .primary_authors
                .iter()
                .map(|a| (a.author_name.as_str(), a.author_email.as_str()))
                .collect();
            assert_eq!(
                names,
                [("Canonical Person", "canon@example.com")],
                "{own:?}"
            );

            // The mailmap is an input of the memo: editing it is not served
            // from the answer measured under the old one.
            std::fs::write(
                &mailmap,
                "Renamed Person <renamed@example.com> <old@example.com>\n",
            )
            .unwrap();
            let again = GitReader::knowledge_report(path, None).expect("again");
            assert_eq!(again.primary_authors[0].author_email, "renamed@example.com");
        });
    }

    /// A blame cut off at its byte budget is a prefix of the file. The report
    /// built from it used to count as a full scan, with `truncated` false.
    #[test]
    fn a_blame_cut_at_its_cap_marks_the_ownership_report_truncated() {
        let dir = init_repo_with_remotes(&[], "main");
        let path = dir.path().to_str().unwrap();
        let body: String = (0..200)
            .map(|n| format!("let value_{n} = {n};\n"))
            .collect();
        std::fs::write(dir.path().join("code.rs"), body).unwrap();
        git_in(dir.path(), &["add", "code.rs"]);
        git_in(dir.path(), &["commit", "-m", "feat: many lines"]);

        let whole = unhurried(|| GitReader::knowledge_report(path, Some(10))).expect("whole");
        assert!(!whole.truncated, "the control must be a whole scan");

        let cut =
            unhurried(|| GitReader::knowledge_report_with(path, Some(10), 8192)).expect("cut");
        assert!(
            cut.truncated,
            "a blame cut at its cap reported as a whole scan: {cut:?}"
        );
    }

    /// A path git printed as bytes that are not UTF-8 reaches us as U+FFFD.
    /// (The filesystem here may refuse such a name, so the replacement
    /// character stands in for what the decoder would have produced.)
    #[test]
    fn a_path_with_replacement_characters_carries_a_warning() {
        let dir = init_repo_with_remotes(&[], "main");
        let path = dir.path().to_str().unwrap();
        std::fs::write(dir.path().join("bad\u{FFFD}name.txt"), "x").unwrap();
        std::fs::write(dir.path().join("fine.txt"), "x").unwrap();

        let statuses = GitReader::get_status(path).expect("status");
        let bad = statuses
            .iter()
            .find(|s| s.path.contains('\u{FFFD}'))
            .expect("row");
        assert!(
            bad.warnings.iter().any(|w| w.contains("not valid UTF-8")),
            "{:?}",
            bad.warnings
        );
        let fine = statuses.iter().find(|s| s.path == "fine.txt").expect("row");
        assert!(fine.warnings.is_empty(), "{:?}", fine.warnings);
    }

    /// Growing the window reads only the chunks it has not seen, and the
    /// result is the window a single walk would have produced.
    #[test]
    fn growing_the_history_window_reads_only_the_new_chunk() {
        let _held = ref_cache::retention();
        let dir = init_repo_with_remotes(&[], "main");
        for n in 0..40 {
            git_in(
                dir.path(),
                &["commit", "--allow-empty", "-m", &format!("c{n}")],
            );
        }
        let repo = dir.path().canonicalize().unwrap();
        let path = repo.to_str().unwrap();
        let log_skips = |since: usize| -> Vec<String> {
            process::spawn_log::spawns_in(&repo)[since..]
                .iter()
                .filter(|argv| argv.iter().any(|a| a == "log"))
                .filter_map(|argv| argv.iter().find(|a| a.starts_with("--skip=")).cloned())
                .collect()
        };
        let ids = |rows: &[RawCommitNode]| rows.iter().map(|r| r.id.clone()).collect::<Vec<_>>();

        let whole = with_history_chunk(usize::MAX, || {
            GitReader::read_commit_history_paged(path, 0, 30, None, None, RefScope::Named)
        })
        .unwrap();
        assert_eq!(whole.len(), 30);

        let (first, second, before, middle) = with_history_chunk(10, || {
            eager_unhurried(|| {
                let first =
                    GitReader::read_commit_history_paged(path, 0, 20, None, None, RefScope::Named)
                        .unwrap();
                let before = process::spawn_log::spawns_in(&repo).len();
                let second =
                    GitReader::read_commit_history_paged(path, 0, 30, None, None, RefScope::Named)
                        .unwrap();
                let middle = process::spawn_log::spawns_in(&repo).len();
                (first, second, before, middle)
            })
        });
        assert_eq!(ids(&first), ids(&whole[..20]));
        assert_eq!(
            ids(&second),
            ids(&whole),
            "chunked read differs from one walk"
        );
        assert_eq!(
            log_skips(before),
            vec!["--skip=20".to_string()],
            "the larger window re-read chunks it already held (spawns {before}..{middle})"
        );
        // A page that starts mid-chunk is still exact.
        let mid = with_history_chunk(10, || {
            GitReader::read_commit_history_paged(path, 7, 18, None, None, RefScope::Named)
        })
        .unwrap();
        let direct = with_history_chunk(usize::MAX, || {
            GitReader::read_commit_history_paged(path, 7, 18, None, None, RefScope::Named)
        })
        .unwrap();
        assert_eq!(ids(&mid), ids(&direct));
        assert_eq!(mid.len(), 18);
    }

    /// The graph asks for cap + 1 rows (the has_more probe). A window of one
    /// chunk plus that row must be ONE `git log`, not a second walk for a
    /// single row (S4-04): the default page is 5,000 rows plus the probe over a
    /// 5,000-row chunk.
    #[test]
    fn a_window_of_one_chunk_plus_the_probe_row_is_one_log() {
        let _held = ref_cache::retention();
        let dir = init_repo_with_remotes(&[], "main");
        for n in 0..30 {
            git_in(
                dir.path(),
                &["commit", "--allow-empty", "-m", &format!("c{n}")],
            );
        }
        let repo = dir.path().canonicalize().unwrap();
        let path = repo.to_str().unwrap();
        let logs = || -> usize {
            process::spawn_log::spawns_in(&repo)
                .iter()
                .filter(|argv| argv.iter().any(|a| a == "log"))
                .count()
        };
        let whole = with_history_chunk(usize::MAX, || {
            GitReader::read_commit_history_paged(path, 0, 11, None, None, RefScope::Named)
        })
        .unwrap();
        let before = logs();
        let rows = with_history_chunk(10, || {
            eager_unhurried(|| {
                GitReader::read_commit_history_paged(path, 0, 11, None, None, RefScope::Named)
            })
        })
        .unwrap();
        assert_eq!(rows.len(), 11);
        assert_eq!(
            rows.iter().map(|r| &r.id).collect::<Vec<_>>(),
            whole.iter().map(|r| &r.id).collect::<Vec<_>>()
        );
        assert_eq!(
            logs() - before,
            1,
            "chunk + 1 rows was read as more than one walk"
        );
    }

    /// Windows of c, c+1, 2c, 2c+1, 2c+2 and 3c+2 rows, grown one after the
    /// other: each reads only the chunks it has not held, a chunk covers its
    /// own rows plus the first of the next, and every window equals one walk.
    #[test]
    fn chunk_windows_around_every_boundary_read_the_fewest_walks() {
        let _held = ref_cache::retention();
        let dir = init_repo_with_remotes(&[], "main");
        for n in 0..44 {
            git_in(
                dir.path(),
                &["commit", "--allow-empty", "-m", &format!("c{n}")],
            );
        }
        let repo = dir.path().canonicalize().unwrap();
        let path = repo.to_str().unwrap();
        let logs = || -> usize {
            process::spawn_log::spawns_in(&repo)
                .iter()
                .filter(|argv| argv.iter().any(|a| a == "log"))
                .count()
        };
        let ids = |rows: &[RawCommitNode]| rows.iter().map(|r| r.id.clone()).collect::<Vec<_>>();
        let whole = with_history_chunk(usize::MAX, || {
            GitReader::read_commit_history_paged(path, 0, 45, None, None, RefScope::Named)
        })
        .unwrap();
        assert_eq!(whole.len(), 45);
        let expected = [
            (10, 1),
            (11, 1),
            (20, 1),
            (21, 0),
            (22, 1),
            (32, 1),
            (45, 1),
        ];
        let mut seen = Vec::new();
        with_history_chunk(10, || {
            eager_unhurried(|| {
                for (window, _) in expected {
                    let before = logs();
                    let rows = GitReader::read_commit_history_paged(
                        path,
                        0,
                        window,
                        None,
                        None,
                        RefScope::Named,
                    )
                    .unwrap();
                    assert_eq!(ids(&rows), ids(&whole[..window]), "window {window}");
                    seen.push((window, logs() - before));
                }
            })
        });
        assert_eq!(seen, expected.to_vec(), "(window, new log walks) per step");
        // A window that ends exactly on a chunk, and one past the end of
        // history, are both exact.
        for window in [40, 41, 44, 45, 46, 60] {
            let rows = with_history_chunk(10, || {
                GitReader::read_commit_history_paged(path, 0, window, None, None, RefScope::Named)
            })
            .unwrap();
            assert_eq!(ids(&rows), ids(&whole[..window.min(45)]), "window {window}");
        }
        // Paging from the middle of a chunk across the overlap row.
        let mid = with_history_chunk(10, || {
            GitReader::read_commit_history_paged(path, 9, 13, None, None, RefScope::Named)
        })
        .unwrap();
        assert_eq!(ids(&mid), ids(&whole[9..22]));
    }

    /// A cold window of several chunks is ONE `git log`, not one `--skip` walk
    /// per chunk (each of which re-walks every commit before its skip), and
    /// every chunk it filled is kept, so reading the same window again spawns
    /// nothing. Every row equals a single unchunked walk's.
    #[test]
    fn a_cold_multi_chunk_window_is_one_log_and_fills_every_chunk() {
        let _held = ref_cache::retention();
        let dir = init_repo_with_remotes(&[], "main");
        for n in 0..44 {
            git_in(
                dir.path(),
                &["commit", "--allow-empty", "-m", &format!("c{n}")],
            );
        }
        let repo = dir.path().canonicalize().unwrap();
        let path = repo.to_str().unwrap();
        let log_argvs = |since: usize| -> Vec<Vec<String>> {
            process::spawn_log::spawns_in(&repo)[since..]
                .iter()
                .filter(|argv| argv.iter().any(|a| a == "log"))
                .cloned()
                .collect()
        };
        let spawned = || process::spawn_log::spawns_in(&repo).len();
        let ids = |rows: &[RawCommitNode]| rows.iter().map(|r| r.id.clone()).collect::<Vec<_>>();
        let whole = with_history_chunk(usize::MAX, || {
            GitReader::read_commit_history_paged(path, 0, 45, None, None, RefScope::Named)
        })
        .unwrap();
        assert_eq!(whole.len(), 45);

        // Cold: 45 rows over chunks of 10 are five chunks (starts 0..=40).
        let (cold, warm, grown, walks_cold, walks_warm, walks_grown) =
            with_history_chunk(10, || {
                eager_unhurried(|| {
                    let before = spawned();
                    let cold = GitReader::read_commit_history_paged(
                        path,
                        0,
                        45,
                        None,
                        None,
                        RefScope::Named,
                    )
                    .unwrap();
                    let walks_cold = log_argvs(before);
                    let before = spawned();
                    let warm = GitReader::read_commit_history_paged(
                        path,
                        0,
                        45,
                        None,
                        None,
                        RefScope::Named,
                    )
                    .unwrap();
                    let walks_warm = log_argvs(before);
                    // A named revision is a different question: cold again.
                    let before = spawned();
                    let grown = GitReader::read_commit_history_paged(
                        path,
                        0,
                        45,
                        Some("main"),
                        None,
                        RefScope::Named,
                    )
                    .unwrap();
                    let walks_grown = log_argvs(before);
                    (cold, warm, grown, walks_cold, walks_warm, walks_grown)
                })
            });
        assert_eq!(
            ids(&cold),
            ids(&whole),
            "the cold window differs from one walk"
        );
        assert_eq!(ids(&warm), ids(&whole));
        assert_eq!(ids(&grown), ids(&whole));
        assert_eq!(
            walks_cold.len(),
            1,
            "a cold window of five chunks must be one log, got {walks_cold:?}"
        );
        assert_eq!(
            walks_warm.len(),
            0,
            "kept chunks are not read again: {walks_warm:?}"
        );
        // A different revision is a different question: its own single walk.
        assert_eq!(walks_grown.len(), 1, "{walks_grown:?}");
    }

    /// A window that grows past kept chunks walks once from the first chunk it
    /// does not hold, however many chunks that leaves.
    #[test]
    fn growing_over_several_missing_chunks_is_one_log_from_the_first_missing() {
        let _held = ref_cache::retention();
        let dir = init_repo_with_remotes(&[], "main");
        for n in 0..44 {
            git_in(
                dir.path(),
                &["commit", "--allow-empty", "-m", &format!("c{n}")],
            );
        }
        let repo = dir.path().canonicalize().unwrap();
        let path = repo.to_str().unwrap();
        let before = process::spawn_log::spawns_in(&repo).len();
        let (rows, argvs) = with_history_chunk(10, || {
            eager_unhurried(|| {
                // Starts 0, 10, 20 are held after this.
                GitReader::read_commit_history_paged(path, 0, 22, None, None, RefScope::Named)
                    .unwrap();
                let mid = process::spawn_log::spawns_in(&repo).len();
                let rows =
                    GitReader::read_commit_history_paged(path, 0, 45, None, None, RefScope::Named)
                        .unwrap();
                let argvs: Vec<Vec<String>> = process::spawn_log::spawns_in(&repo)[mid..]
                    .iter()
                    .filter(|argv| argv.iter().any(|a| a == "log"))
                    .cloned()
                    .collect();
                (rows, argvs)
            })
        });
        assert!(process::spawn_log::spawns_in(&repo).len() > before);
        assert_eq!(rows.len(), 45);
        assert_eq!(argvs.len(), 1, "starts 30 and 40 are one walk: {argvs:?}");
        assert!(
            argvs[0].iter().any(|a| a == "--skip=30"),
            "the walk starts at the first missing chunk: {argvs:?}"
        );
    }

    /// The cut of one long walk into chunks is exactly what a walk of each
    /// chunk alone prints, for a path-limited walk (whose parents are
    /// rewritten) as for the whole history, and a walk cut short yields only
    /// the chunks it covers whole.
    #[test]
    fn a_one_walk_window_equals_chunked_walks_for_a_path_limited_history() {
        let _held = ref_cache::retention();
        let dir = init_repo_with_remotes(&[], "main");
        for n in 0..14 {
            if n % 2 == 0 {
                std::fs::write(dir.path().join("a.txt"), format!("{n}\n")).unwrap();
                git_in(dir.path(), &["add", "a.txt"]);
                git_in(dir.path(), &["commit", "-q", "-m", &format!("a{n}")]);
            } else {
                git_in(
                    dir.path(),
                    &["commit", "--allow-empty", "-m", &format!("e{n}")],
                );
            }
        }
        let repo = dir.path().canonicalize().unwrap();
        let path = repo.to_str().unwrap();
        let rows = |chunk: usize| {
            let filter = HistoryFilterSpec {
                path: Some("a.txt".to_string()),
                ..Default::default()
            };
            with_history_chunk(chunk, || {
                eager_unhurried(|| {
                    GitReader::read_commit_history_paged(
                        path,
                        0,
                        8,
                        None,
                        Some(&filter),
                        RefScope::Named,
                    )
                })
            })
            .unwrap()
        };
        let whole = rows(usize::MAX);
        assert_eq!(whole.len(), 7, "seven commits touch a.txt");
        for chunk in [1, 2, 3] {
            let got = rows(chunk);
            assert_eq!(got.len(), whole.len(), "chunk {chunk}");
            for (a, b) in got.iter().zip(&whole) {
                assert_eq!(
                    (&a.id, &a.parent_ids),
                    (&b.id, &b.parent_ids),
                    "chunk {chunk}"
                );
            }
        }
    }

    #[test]
    fn slicing_a_walk_gives_each_chunk_the_rows_its_own_walk_would() {
        let walk = |rows: std::ops::Range<usize>| -> String {
            rows.map(|n| format!("r{n}\0"))
                .collect::<Vec<_>>()
                .join("\n")
        };
        // Chunks of 4 rows (+1 overlap = 5 on the wire) from skip 8, 13 rows.
        let text = walk(0..13);
        let pieces = slice_history_walk(&text, 8, 4, 5, 16, true);
        let starts: Vec<usize> = pieces.iter().map(|(s, _)| *s).collect();
        assert_eq!(starts, vec![8, 12, 16]);
        assert_eq!(pieces[0].1, walk(0..5));
        assert_eq!(pieces[1].1, walk(4..9));
        assert_eq!(pieces[2].1, walk(8..13));
        // A walk cut after 9 whole rows covers chunk 8 (rows 0..5) and 12
        // (rows 4..9) and nothing more; the half row after them is dropped.
        let cut = format!("{}\nhalf", walk(0..9));
        let pieces = slice_history_walk(&cut, 8, 4, 5, 16, false);
        assert_eq!(pieces.len(), 2);
        assert_eq!(pieces[1].1, walk(4..9));
        // A cut that does not cover the first chunk yields nothing.
        assert!(slice_history_walk(&walk(0..3), 8, 4, 5, 16, false).is_empty());
        // History that ends inside the window: later chunks are not invented.
        let pieces = slice_history_walk(&walk(0..6), 8, 4, 5, 16, true);
        assert_eq!(pieces.len(), 2);
        assert_eq!(pieces[1].1, walk(4..6));
        // A window past the end of history is one empty chunk.
        assert_eq!(
            slice_history_walk("", 8, 4, 5, 16, true),
            vec![(8, String::new())]
        );
    }

    /// A read-ahead walk cut at its output cap (or its deadline) is not
    /// repeated: every chunk after it reads only its own rows, as the code did
    /// before it read ahead, so a window costs one cut walk plus one read per
    /// chunk, not a cut walk per chunk.
    #[test]
    fn a_cut_read_ahead_walk_is_not_repeated_for_every_later_chunk() {
        let _held = ref_cache::retention();
        let dir = init_repo_with_remotes(&[], "main");
        for n in 0..44 {
            git_in(
                dir.path(),
                &["commit", "--allow-empty", "-m", &format!("c{n}")],
            );
        }
        let repo = dir.path().canonicalize().unwrap();
        let path = repo.to_str().unwrap();
        let whole = with_history_chunk(usize::MAX, || {
            GitReader::read_commit_history_paged(path, 0, 45, None, None, RefScope::Named)
        })
        .unwrap();
        let before = process::spawn_log::spawns_in(&repo).len();
        // 400 bytes is three records: the walk covers no whole chunk of ten.
        let rows = with_history_walk_cap(400, || {
            with_history_chunk(10, || {
                eager_unhurried(|| {
                    GitReader::read_commit_history_paged(path, 0, 45, None, None, RefScope::Named)
                })
            })
        })
        .unwrap();
        assert_eq!(
            rows.iter().map(|r| &r.id).collect::<Vec<_>>(),
            whole.iter().map(|r| &r.id).collect::<Vec<_>>(),
            "a cut walk changed the window"
        );
        let logs: Vec<Vec<String>> = process::spawn_log::spawns_in(&repo)[before..]
            .iter()
            .filter(|argv| argv.iter().any(|a| a == "log"))
            .cloned()
            .collect();
        let long = logs
            .iter()
            .filter(|argv| argv.iter().any(|a| a == "-n51"))
            .count();
        assert_eq!(long, 1, "one read-ahead walk, however it ended: {logs:?}");
        assert_eq!(
            logs.len(),
            6,
            "the cut walk plus one read for each of the five chunks: {logs:?}"
        );
    }

    /// One page that fits a chunk (and its probe row) is one process in total:
    /// the `git log` and nothing else, root commit and all.
    #[test]
    fn one_history_page_spawns_exactly_one_process() {
        let _held = ref_cache::retention();
        let dir = init_repo_with_remotes(&[], "main");
        for n in 0..9 {
            git_in(
                dir.path(),
                &["commit", "--allow-empty", "-m", &format!("c{n}")],
            );
        }
        let repo = dir.path().canonicalize().unwrap();
        let path = repo.to_str().unwrap();
        let before = process::spawn_log::spawns_in(&repo).len();
        let rows = eager_unhurried(|| {
            GitReader::read_commit_history_paged(path, 0, 10, None, None, RefScope::Named)
        })
        .unwrap();
        assert_eq!(rows.len(), 10, "the page reaches the root commit");
        let spawned: Vec<Vec<String>> = process::spawn_log::spawns_in(&repo)[before..].to_vec();
        assert_eq!(spawned.len(), 1, "one page, one process: {spawned:?}");
        assert!(spawned[0].iter().any(|a| a == "log"), "{spawned:?}");
    }

    /// Every (chunk size, history length, skip, count) over a small repository
    /// reads exactly the rows one unchunked walk holds: no boundary row is
    /// doubled by the overlap, none dropped, and a history shorter than a
    /// chunk, or ending on a chunk boundary, is exact. Chunk size 1 makes the
    /// overlap row the whole of every chunk.
    #[test]
    fn chunked_history_equals_one_walk_for_every_window_and_skip() {
        let _held = ref_cache::retention();
        let dir = init_repo_with_remotes(&[], "main");
        for n in 0..7 {
            git_in(
                dir.path(),
                &["commit", "--allow-empty", "-m", &format!("c{n}")],
            );
        }
        // A branch at three depths: `h{k}` has 8 - k commits of history (the
        // fixture repository starts with one commit of its own).
        for k in [0, 3, 5] {
            git_in(
                dir.path(),
                &["branch", &format!("h{k}"), &format!("main~{k}")],
            );
        }
        let repo = dir.path().canonicalize().unwrap();
        let path = repo.to_str().unwrap();
        let ids = |rows: Vec<RawCommitNode>| rows.into_iter().map(|r| r.id).collect::<Vec<_>>();
        let mut checked = 0;
        for k in [0, 3, 5] {
            let rev = format!("h{k}");
            let len = 8 - k;
            let whole = ids(with_history_chunk(usize::MAX, || {
                GitReader::read_commit_history_paged(
                    path,
                    0,
                    len + 5,
                    Some(&rev),
                    None,
                    RefScope::Named,
                )
            })
            .unwrap());
            assert_eq!(whole.len(), len);
            for chunk in [1, 2, 3] {
                for skip in 0..=len + 1 {
                    for count in 1..=len + 2 {
                        let got = ids(with_history_chunk(chunk, || {
                            GitReader::read_commit_history_paged(
                                path,
                                skip,
                                count,
                                Some(&rev),
                                None,
                                RefScope::Named,
                            )
                        })
                        .unwrap());
                        let from = skip.min(len);
                        let to = (skip + count).min(len);
                        assert_eq!(
                            got,
                            whole[from..to].to_vec(),
                            "chunk {chunk} history {len} skip {skip} count {count}"
                        );
                        checked += 1;
                    }
                }
            }
        }
        assert!(checked > 400, "{checked}");
    }

    #[test]
    fn dora_report_computes_release_metrics_from_tags() {
        let dir = init_repo_with_remotes(&[], "main");
        let path = dir.path().to_str().unwrap();

        git_in(dir.path(), &["tag", "-a", "v1.0.0", "-m", "release 1.0.0"]);

        let report = GitReader::dora_report(path, Some(90)).expect("dora_report should succeed");
        assert_eq!(report.total_releases, 1);
        assert!(report.deploy_frequency_per_week > 0.0);
        assert!(report.is_mttr_approximation);
        assert_eq!(
            report.mttr_hours, 0.0,
            "no restore samples must not invent a restore time"
        );
        assert!(report.is_cfr_approximation);
        // The seed commit is neither a revert nor a hotfix, so this is a real
        // measured 0% over a real sample — the case that must keep rendering
        // as "0%" and that stops the empty-window fix from hiding every zero.
        assert_eq!(report.change_failure_rate_pct, 0.0);
        assert!(
            report.cfr_sample_commits >= 1,
            "a measured 0% must report the commits it examined"
        );
    }

    /// The empty-window half of the change-failure rate.
    ///
    /// `is_cfr_approximation` is set unconditionally at both construction
    /// sites, so it can only ever say "this is a heuristic" — never "there was
    /// nothing to measure". And unlike `mttr_hours`, the rate itself cannot
    /// double as the sentinel, because 0% is a legitimate measured answer
    /// (asserted directly above). `cfr_sample_commits` is the only thing that
    /// separates the two, and a check that could not run must never report the
    /// same value as one that ran and found nothing wrong.
    #[test]
    fn dora_report_reports_an_empty_change_failure_sample_as_zero_commits() {
        let dir = tempfile::TempDir::new().unwrap();
        git_in(dir.path(), &["init", "-b", "main"]);
        git_in(dir.path(), &["config", "user.email", "t@example.com"]);
        git_in(dir.path(), &["config", "user.name", "T"]);
        let path = dir.path().to_str().unwrap();

        let report = GitReader::dora_report(path, Some(90))
            .expect("dora_report should succeed on a repository with no commits");

        assert_eq!(
            report.cfr_sample_commits, 0,
            "no commits were examined, so the rate has no denominator"
        );
        assert_eq!(
            report.change_failure_rate_pct, 0.0,
            "the rate stays 0.0; cfr_sample_commits is what makes it readable as 'no sample'"
        );
        assert!(
            !report.commit_scan_truncated,
            "an empty history was not cut short; the empty sample is the signal"
        );
        assert_eq!(report.commit_scan_window_commits, None);
    }

    /// Lead time asked git once per commit (30 `describe --contains` spawns).
    /// It must be one `name-rev` for the whole batch, and still find the tag.
    #[test]
    fn dora_lead_time_is_one_process_not_one_per_commit() {
        let dir = repo_with_commits(12);
        git_in(dir.path(), &["tag", "-a", "v1.0.0", "-m", "release"]);
        let path = dir.path().to_str().unwrap();

        let (report, labels) =
            process::spawn_labels_during(|| GitReader::dora_report(path, Some(90)));
        let report = report.expect("report");
        let count = |label: &str| labels.iter().filter(|l| l.as_str() == label).count();
        assert_eq!(count("git name-rev"), 1, "{labels:?}");
        assert_eq!(count("git describe"), 0, "{labels:?}");
        assert!(
            labels.len() <= 6,
            "a DORA report is a handful of spawns, not one per commit: {labels:?}"
        );
        assert!(
            report.median_lead_time_hours >= 0.0 && report.lead_time_rating != "None",
            "the tag was found: {report:?}"
        );
    }

    /// A failed commit read is not an empty history: it used to publish 0%
    /// change failures and no lead time as if measured.
    #[test]
    fn dora_reports_a_failed_git_read_instead_of_an_empty_answer() {
        let dir = repo_with_commits(3);
        git_in(dir.path(), &["tag", "-a", "v1.0.0", "-m", "release"]);
        let path = dir.path().to_str().unwrap();
        let error = process::with_forced_spawn_failure_of("--format=%s%x00%ct", || {
            GitReader::dora_report(path, Some(90))
        })
        .expect_err("a failed commit scan must fail the report");
        assert!(
            error.contains("commit scan"),
            "{error}",
            error = error.message()
        );
    }

    /// Seeds `count` commits whose subjects alternate so the scan has both
    /// failure remedies and ordinary work to count.
    fn repo_with_commits(count: usize) -> tempfile::TempDir {
        let dir = init_repo_with_remotes(&[], "main");
        for i in 0..count {
            let subject = if i % 3 == 0 {
                format!("fix: correct regression {i}")
            } else {
                format!("feat: add capability {i}")
            };
            git_in(dir.path(), &["commit", "--allow-empty", "-m", &subject]);
        }
        dir
    }

    /// A window holding more commits than the scan reads must not render as if
    /// the whole window was examined.
    ///
    /// `cfr_sample_commits` alone cannot say this: 4 examined is a plain
    /// positive number whether it is the whole window or the newest 4 of 12.
    /// Card 1 states releases over the full window beside the rate, so "200" on
    /// a 532-commit window reads as complete coverage unless something says
    /// otherwise. Both numbers are carried for the same reason
    /// `KnowledgeReport` carries `scanned_files` beside `candidate_files`.
    #[test]
    fn dora_report_reports_a_commit_scan_cut_short_by_the_cap() {
        // 12 commits + the seed, scanned with a cap of 4.
        let dir = repo_with_commits(12);
        let path = dir.path().to_str().unwrap();

        let report = dora_scanning(path, Some(90), 4)
            .expect("dora_report should succeed on a seeded repository");

        assert_eq!(
            report.cfr_sample_commits, 4,
            "the scan reads exactly the cap"
        );
        assert!(
            report.commit_scan_truncated,
            "a window larger than the cap must report that it was cut"
        );
        assert_eq!(
            report.commit_scan_window_commits,
            Some(13),
            "the window total must be the uncapped count, not the sample"
        );
        // The pairing is what makes the caveat legible: a bare `truncated` flag
        // cannot say how much was missed.
        assert!(
            report.commit_scan_window_commits.unwrap() > report.cfr_sample_commits,
            "the total must exceed the sample whenever truncation is reported"
        );
    }

    /// The other half: a scan that read the whole window must not claim it was
    /// cut, or every report would carry a caveat and the signal would mean
    /// nothing. A cap above the window is the ordinary case.
    #[test]
    fn dora_report_does_not_claim_truncation_when_the_window_fits() {
        let dir = repo_with_commits(5);
        let path = dir.path().to_str().unwrap();

        let report = dora_scanning(path, Some(90), 4_096)
            .expect("dora_report should succeed on a seeded repository");

        assert_eq!(report.cfr_sample_commits, 6, "seed plus five commits");
        assert!(
            !report.commit_scan_truncated,
            "the scan read the whole window, so nothing was cut"
        );
        assert_eq!(
            report.commit_scan_window_commits, None,
            "a total equal to the sample says nothing and is not carried"
        );
    }

    /// A window of exactly the cap is read completely, and must not be reported
    /// as cut. `reached_cap` alone would say it was: the sample equals the cap,
    /// which is why the uncapped count decides the flag rather than the cap
    /// comparison that merely triggers the lookup.
    #[test]
    fn dora_report_does_not_claim_truncation_at_exactly_the_cap() {
        // Seed plus five commits is six; scan with a cap of exactly six.
        let dir = repo_with_commits(5);
        let path = dir.path().to_str().unwrap();

        let report = dora_scanning(path, Some(90), 6)
            .expect("dora_report should succeed on a seeded repository");

        assert_eq!(report.cfr_sample_commits, 6);
        assert!(
            !report.commit_scan_truncated,
            "the scan reached the cap but the window held no more, so nothing was cut"
        );
        assert_eq!(report.commit_scan_window_commits, None);
    }

    /// The scan the change-failure rate reads is the same scan the restore time
    /// is derived from — `restore_times_hours` is accumulated inside the loop
    /// that counts `cfr_sample_commits`. So truncation is not a caveat on one
    /// card: whatever the cap cuts is missing from both numbers, and the report
    /// must let the view say so on each.
    #[test]
    fn a_truncated_scan_bounds_the_restore_time_too() {
        let dir = repo_with_commits(12);
        let path = dir.path().to_str().unwrap();

        let capped = dora_scanning(path, Some(90), 4).expect("capped scan should succeed");
        let full = dora_scanning(path, Some(90), 4_096).expect("full scan should succeed");

        assert!(capped.commit_scan_truncated);
        assert!(!full.commit_scan_truncated);
        // Both metrics come from the one capped read, so the sample the restore
        // time was drawn from is bounded by the same number.
        assert!(
            capped.cfr_sample_commits < full.cfr_sample_commits,
            "the capped scan must examine fewer commits, bounding both metrics"
        );
        assert!(
            capped.is_mttr_approximation && full.is_mttr_approximation,
            "the restore time stays a heuristic either way; truncation is the added caveat"
        );
    }

    /// Characterization of the untracked line counts a small tree has always
    /// had: the budget that now bounds the scan must not move any of them.
    #[test]
    fn untracked_line_counts_on_a_small_tree_are_what_they_always_were() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        crate::test_support::git_in(&root, &["init", "-q", "-b", "main"]);
        std::fs::write(root.join("tracked.txt"), "t\n").unwrap();
        crate::test_support::git_in(&root, &["add", "."]);
        crate::test_support::git_in(&root, &["commit", "-q", "-m", "base"]);
        std::fs::create_dir(root.join("sub")).unwrap();
        std::fs::write(root.join("three.txt"), "1\n2\n3\n").unwrap();
        std::fs::write(root.join("no_newline.txt"), "x\ny").unwrap();
        std::fs::write(root.join("empty.txt"), "").unwrap();
        std::fs::write(root.join("binary.dat"), b"ab\0cd\n").unwrap();
        std::fs::write(root.join("sub").join("one.txt"), "one\n").unwrap();

        let rows = GitReader::get_status(root.to_str().unwrap()).unwrap();
        let churn = |name: &str| {
            let row = rows.iter().find(|r| r.path == name).expect(name);
            (row.additions, row.deletions)
        };
        assert_eq!(rows.len(), 5, "{rows:?}");
        assert_eq!(churn("three.txt"), (3, 0));
        assert_eq!(churn("no_newline.txt"), (2, 0));
        assert_eq!(churn("empty.txt"), (0, 0));
        assert_eq!(churn("binary.dat"), (0, 0));
        assert_eq!(churn("sub/one.txt"), (1, 0));
    }

    /// Every `diff --numstat` child recorded for `root` so far.
    fn numstat_spawns(root: &Path) -> Vec<Vec<String>> {
        crate::engine::process::spawn_log::spawns_in(root)
            .into_iter()
            .filter(|argv| argv.iter().any(|arg| arg == "--numstat"))
            .collect()
    }

    /// Both reads of the same worktree: the shipped one (numstat limited to
    /// the reported paths) and the whole-tree oracle, as Debug text, which is
    /// every field of every row, plus the numstat children the first one ran.
    fn status_both_ways(root: &Path) -> (String, String, Vec<Vec<String>>) {
        let path = root.to_str().unwrap();
        let seen = numstat_spawns(root).len();
        let limited = GitReader::get_status(path).unwrap();
        let spawned: Vec<Vec<String>> = numstat_spawns(root).into_iter().skip(seen).collect();
        let whole = GitReader::get_status_whole_tree_numstat(path).unwrap();
        (format!("{limited:#?}"), format!("{whole:#?}"), spawned)
    }

    /// F-3: `get_status` ran `git diff --numstat` (and `--cached`) over every
    /// index entry to find churn for the few paths `status` had just named.
    /// Now each is limited to those paths as literal pathspecs. The fixture is
    /// every shape the limit could get wrong: both sides of a staged rename
    /// that is also edited, spaces, a newline, a leading dash, glob and magic
    /// characters (with a decoy a glob would widen to), non-ASCII, a binary
    /// edit, a deletion staged and not, intent-to-add, an unmerged path, a
    /// moved submodule, and untracked files. The rows must equal the
    /// whole-tree read's, field for field.
    #[cfg(unix)]
    #[test]
    fn status_numstat_is_limited_to_reported_paths_and_matches_the_whole_tree_read() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let git = |args: &[&str]| crate::test_support::git_in(&root, args);
        git(&["init", "-q", "-b", "main"]);
        let body = |tag: &str| {
            (1..=12)
                .map(|n| format!("{tag} line {n}\n"))
                .collect::<String>()
        };
        let tracked = [
            "plain.txt",
            "sp ace.txt",
            "new\nline.txt",
            "-dash.txt",
            "glob_decoy.txt",
            "ünï.txt",
            "ren_src.txt",
            "gone.txt",
            "removed.txt",
            "staged_only.txt",
            "both.txt",
            "conflict.txt",
            "dir/nested.txt",
            // Names Git for Windows cannot take as a literal pathspec; here a
            // `:(literal)` pathspec names them exactly (a glob would widen
            // `glob*.txt` to its decoy), so the read stays limited.
            "src/routes/[id]/+page.svelte",
            "glob*.txt",
            ":colon.txt",
        ];
        for name in tracked {
            std::fs::create_dir_all(root.join(name).parent().unwrap()).unwrap();
            std::fs::write(root.join(name), body(name)).unwrap();
        }
        std::fs::write(root.join("bin.dat"), b"a\0b\n").unwrap();
        for n in 0..40 {
            std::fs::write(root.join(format!("bystander{n:02}.txt")), body("by")).unwrap();
        }
        let sub = root.join("sub");
        std::fs::create_dir(&sub).unwrap();
        crate::test_support::git_in(&sub, &["init", "-q", "-b", "main"]);
        std::fs::write(sub.join("f.txt"), "one\n").unwrap();
        crate::test_support::git_in(&sub, &["add", "f.txt"]);
        crate::test_support::git_in(&sub, &["commit", "-q", "-m", "sub one"]);
        git(&["add", "."]);
        git(&["commit", "-q", "-m", "base"]);

        // An unmerged path first: a merge will not start on a dirty index.
        git(&["checkout", "-q", "-b", "side"]);
        std::fs::write(root.join("conflict.txt"), body("side")).unwrap();
        git(&["commit", "-q", "-am", "side"]);
        git(&["checkout", "-q", "main"]);
        std::fs::write(root.join("conflict.txt"), body("main")).unwrap();
        git(&["commit", "-q", "-am", "main"]);
        let merge = std::process::Command::new("git")
            .args(["merge", "side"])
            .env("GIT_AUTHOR_NAME", "GitPulse")
            .env("GIT_AUTHOR_EMAIL", "gitpulse@test.local")
            .env("GIT_COMMITTER_NAME", "GitPulse")
            .env("GIT_COMMITTER_EMAIL", "gitpulse@test.local")
            .current_dir(&root)
            .output_locked()
            .unwrap();
        assert!(!merge.status.success(), "the merge must conflict");

        let edit = |name: &str| {
            let mut text = std::fs::read_to_string(root.join(name)).unwrap();
            text = text.replacen("line 3\n", "line 3 edited\nextra\n", 1);
            std::fs::write(root.join(name), text).unwrap();
        };
        for name in [
            "plain.txt",
            "sp ace.txt",
            "new\nline.txt",
            "-dash.txt",
            "glob_decoy.txt",
            "ünï.txt",
            "dir/nested.txt",
            "src/routes/[id]/+page.svelte",
            "glob*.txt",
            ":colon.txt",
        ] {
            edit(name);
        }
        git(&["mv", "ren_src.txt", "ren_dst.txt"]);
        edit("ren_dst.txt");
        git(&["add", "ren_dst.txt"]);
        std::fs::write(root.join("ren_dst.txt"), body("ren_src.txt") + "tail\n").unwrap();
        edit("staged_only.txt");
        git(&["add", "staged_only.txt"]);
        edit("both.txt");
        git(&["add", "both.txt"]);
        std::fs::write(root.join("both.txt"), "all new\n").unwrap();
        std::fs::remove_file(root.join("gone.txt")).unwrap();
        git(&["rm", "-q", "removed.txt"]);
        std::fs::write(root.join("bin.dat"), b"a\0b\0c\n").unwrap();
        std::fs::write(root.join("itm.txt"), body("itm")).unwrap();
        git(&["add", "-N", "itm.txt"]);
        std::fs::write(root.join("untracked.txt"), body("u")).unwrap();
        std::fs::write(sub.join("f.txt"), "two\n").unwrap();
        crate::test_support::git_in(&sub, &["commit", "-q", "-am", "sub two"]);

        let (limited, whole, spawned) = status_both_ways(&root);
        assert_eq!(limited, whole, "limited numstat must read the same churn");
        for token in [
            "ren_dst.txt",
            "ren_src.txt",
            "itm.txt",
            "conflict.txt",
            "sub",
        ] {
            assert!(
                limited.contains(token),
                "{token} is in the report: {limited}"
            );
        }

        assert_eq!(spawned.len(), 2, "one numstat each way: {spawned:?}");
        for argv in &spawned {
            let at = argv
                .iter()
                .position(|arg| arg == "--")
                .expect("pathspec fence");
            assert!(
                argv[at + 1..]
                    .iter()
                    .all(|spec| spec.starts_with(":(literal)")),
                "every pathspec is literal: {argv:?}"
            );
        }
        let worktree = spawned
            .iter()
            .find(|a| !a.iter().any(|x| x == "--cached"))
            .unwrap();
        for wanted in [
            ":(literal)-dash.txt",
            ":(literal)new\nline.txt",
            ":(literal)src/routes/[id]/+page.svelte",
            ":(literal)glob*.txt",
            ":(literal):colon.txt",
        ] {
            assert!(
                worktree.iter().any(|spec| spec == wanted),
                "{wanted}: {worktree:?}"
            );
        }
        assert!(
            !worktree.iter().any(|spec| spec.contains("bystander")),
            "paths status did not report stay out: {worktree:?}"
        );
        let staged = spawned
            .iter()
            .find(|a| a.iter().any(|x| x == "--cached"))
            .unwrap();
        for wanted in [":(literal)ren_src.txt", ":(literal)ren_dst.txt"] {
            assert!(
                staged.iter().any(|spec| spec == wanted),
                "both sides: {staged:?}"
            );
        }
    }

    /// Git for Windows reads `:(literal)X:rest` as a drive path ("is outside
    /// repository") and glob-expands `*?[` after `:(literal)`, so a status
    /// that names such a path cannot take the limited read there. The decision
    /// is a function of (paths, is_windows), so both answers are checked here
    /// on any host; the Windows behaviour of git itself is not exercised.
    /// Elsewhere the same names keep the limited read: git there names them
    /// exactly (see `status_numstat_is_limited_to_reported_paths_and_matches_the_whole_tree_read`).
    #[test]
    fn numstat_pathspecs_are_withheld_on_windows_for_paths_a_pathspec_cannot_name_exactly() {
        let row = |path: &str| RawStatusRecord {
            index_status: ' ',
            work_status: 'M',
            path: path.to_string(),
            old_path: None,
        };
        for hostile in [
            "glob*.txt",
            "q?.txt",
            "br[ac].txt",
            ":colon.txt",
            "C:rest.txt",
            "d/a:b",
            "src/routes/[id]/+page.svelte",
        ] {
            let rows = [row("fine.txt"), row(hostile)];
            assert_eq!(
                numstat_pathspecs(rows.iter(), NumstatReach::ChangedPaths, true),
                None,
                "{hostile}"
            );
            let renamed = [RawStatusRecord {
                old_path: Some(hostile.to_string()),
                ..row("fine.txt")
            }];
            assert_eq!(
                numstat_pathspecs(renamed.iter(), NumstatReach::ChangedPaths, true),
                None,
                "old side {hostile}"
            );
            // Off Windows the same rows are limited, literal and complete.
            assert_eq!(
                numstat_pathspecs(rows.iter(), NumstatReach::ChangedPaths, false),
                Some(vec![
                    literal_pathspec("fine.txt"),
                    literal_pathspec(hostile)
                ])
                .map(|mut specs| {
                    specs.sort();
                    specs
                }),
                "{hostile}"
            );
            assert_eq!(
                numstat_pathspecs(renamed.iter(), NumstatReach::ChangedPaths, false)
                    .map(|specs| specs.len()),
                Some(2),
                "old side {hostile}"
            );
        }
        assert!(
            numstat_pathspecs([row("fine.txt")].iter(), NumstatReach::ChangedPaths, true).is_some()
        );
    }

    /// The same names through a real status: the report carries their churn
    /// either way. On Windows the read is over the whole tree; everywhere else
    /// it stays limited to the dirty paths, so a SvelteKit or Next.js route
    /// (`src/routes/[id]/+page.svelte`) does not give the optimization away.
    #[test]
    fn status_numstat_with_glob_and_drive_like_names_reads_per_platform() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        crate::test_support::git_in(&root, &["init", "-q", "-b", "main"]);
        // Windows cannot hold `glob*.txt` or `:colon.txt`; the pathspec reading
        // of those two is pinned by the pure-function test above.
        let names: Vec<&str> = [
            "glob*.txt",
            "glob_decoy.txt",
            ":colon.txt",
            "src/routes/[id]/+page.svelte",
        ]
        .into_iter()
        .filter(|name| crate::test_support::platform_can_hold(name))
        .collect();
        for &name in &names {
            std::fs::create_dir_all(root.join(name).parent().unwrap()).unwrap();
            std::fs::write(root.join(name), "a\n").unwrap();
        }
        crate::test_support::git_in(&root, &["add", "."]);
        crate::test_support::git_in(&root, &["commit", "-q", "-m", "base"]);
        for &name in &names {
            std::fs::write(root.join(name), "a\nb\n").unwrap();
        }
        let (limited, whole, spawned) = status_both_ways(&root);
        assert_eq!(limited, whole);
        assert!(limited.contains("additions: 1"), "churn counted: {limited}");
        let fenced = spawned[0].iter().any(|arg| arg == "--");
        assert_eq!(
            fenced,
            !cfg!(windows),
            "limited off Windows, whole-tree on it: {:?}",
            spawned[0]
        );
    }

    /// Exactly [`MAX_NUMSTAT_PATHSPECS`] paths are limited; one more is not.
    /// The same line for their bytes: [`MAX_NUMSTAT_PATHSPEC_BYTES`] fit, one
    /// byte more does not.
    #[test]
    fn numstat_pathspecs_fall_back_exactly_past_the_count_and_byte_bounds() {
        let rows = |paths: Vec<String>| -> Vec<RawStatusRecord> {
            paths
                .into_iter()
                .map(|path| RawStatusRecord {
                    index_status: ' ',
                    work_status: 'M',
                    path,
                    old_path: None,
                })
                .collect()
        };
        let limited = |rows: &[RawStatusRecord]| {
            numstat_pathspecs(rows.iter(), NumstatReach::ChangedPaths, cfg!(windows))
                .map(|specs| specs.len())
        };
        let short = |count: usize| rows((0..count).map(|n| format!("f{n:04}")).collect());
        assert_eq!(
            limited(&short(MAX_NUMSTAT_PATHSPECS)),
            Some(MAX_NUMSTAT_PATHSPECS)
        );
        assert_eq!(limited(&short(MAX_NUMSTAT_PATHSPECS + 1)), None);
        // 16 paths of 1024 bytes each are exactly the byte bound.
        let long = |count: usize, tail: usize| {
            rows(
                (0..count)
                    .map(|n| format!("{n:04}{}", "x".repeat(1020 + usize::from(n == 0) * tail)))
                    .collect(),
            )
        };
        let per_path = MAX_NUMSTAT_PATHSPEC_BYTES / 16;
        assert_eq!(per_path, 1024);
        assert_eq!(limited(&long(16, 0)), Some(16));
        assert_eq!(limited(&long(16, 1)), None);
        // Both sides of a rename count, once each, and a path is not counted twice.
        let rename = || RawStatusRecord {
            index_status: 'R',
            work_status: ' ',
            path: "b".into(),
            old_path: Some("a".into()),
        };
        assert_eq!(limited(&[rename()]), Some(2));
        assert_eq!(limited(&[rename(), rename()]), Some(2));
    }

    /// Past the bound the list would not fit a command line, so the whole tree
    /// is read, and the rows are still the whole-tree read's.
    #[test]
    fn status_numstat_reads_the_whole_tree_past_the_pathspec_bound() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        crate::test_support::git_in(&root, &["init", "-q", "-b", "main"]);
        let count = MAX_NUMSTAT_PATHSPECS + 8;
        for n in 0..count {
            std::fs::write(root.join(format!("f{n:04}.txt")), "a\nb\n").unwrap();
        }
        crate::test_support::git_in(&root, &["add", "."]);
        crate::test_support::git_in(&root, &["commit", "-q", "-m", "base"]);
        for n in 0..count {
            std::fs::write(root.join(format!("f{n:04}.txt")), "a\nc\nd\n").unwrap();
        }
        let (limited, whole, spawned) = status_both_ways(&root);
        assert_eq!(limited, whole);
        assert_eq!(spawned.len(), 1, "{spawned:?}");
        assert!(
            !spawned[0].iter().any(|arg| arg == "--"),
            "over the bound the read is whole-tree: {:?}",
            spawned[0]
        );
        assert!(limited.contains("additions: 2"), "churn was counted");
    }

    /// The form switches exactly at the cap, counted on the numstat child's
    /// argv: `MAX_NUMSTAT_PATHSPECS` changed files are read through a pathspec
    /// list, one more reads the whole tree, and the rows are the whole-tree
    /// read's either way. No timing: which form ran is read off the command.
    #[test]
    fn status_numstat_switches_form_exactly_at_the_cap() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        crate::test_support::git_in(&root, &["init", "-q", "-b", "main"]);
        for n in 0..=MAX_NUMSTAT_PATHSPECS {
            std::fs::write(root.join(format!("f{n:03}.txt")), "a\n").unwrap();
        }
        crate::test_support::git_in(&root, &["add", "."]);
        crate::test_support::git_in(&root, &["commit", "-q", "-m", "base"]);
        let change = |count: usize| {
            for n in 0..count {
                std::fs::write(root.join(format!("f{n:03}.txt")), "a\nb\n").unwrap();
            }
        };
        change(MAX_NUMSTAT_PATHSPECS);
        let (limited, whole, spawned) = status_both_ways(&root);
        assert_eq!(limited, whole);
        let argv = &spawned[0];
        let at = argv.iter().position(|arg| arg == "--").expect("at the cap");
        assert_eq!(
            argv.len() - at - 1,
            MAX_NUMSTAT_PATHSPECS,
            "one spec per file"
        );
        change(MAX_NUMSTAT_PATHSPECS + 1);
        let (limited, whole, spawned) = status_both_ways(&root);
        assert_eq!(limited, whole);
        assert!(
            !spawned[0].iter().any(|arg| arg == "--"),
            "one past the cap reads the whole tree: {:?}",
            spawned[0]
        );
    }

    /// A path that is not valid UTF-8 reaches the report with replacement
    /// characters, which no pathspec can name. Limiting the read to it would
    /// report zero churn for a file that changed, so that status reads the
    /// whole tree and counts the churn. Linux only: APFS refuses such a name.
    #[cfg(target_os = "linux")]
    #[test]
    fn status_numstat_with_a_non_utf8_path_reads_the_whole_tree() {
        use std::os::unix::ffi::OsStrExt;
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        crate::test_support::git_in(&root, &["init", "-q", "-b", "main"]);
        let odd = root.join(std::ffi::OsStr::from_bytes(b"odd\xff.txt"));
        std::fs::write(&odd, "a\n").unwrap();
        crate::test_support::git_in(&root, &["add", "."]);
        crate::test_support::git_in(&root, &["commit", "-q", "-m", "base"]);
        std::fs::write(&odd, "a\nb\nc\n").unwrap();
        let (limited, whole, spawned) = status_both_ways(&root);
        assert_eq!(limited, whole);
        assert!(limited.contains("additions: 2"), "churn counted: {limited}");
        assert!(
            !spawned[0].iter().any(|arg| arg == "--"),
            "whole-tree read: {:?}",
            spawned[0]
        );
    }

    /// The same decision without a file system that may refuse the name: a
    /// replacement character in either side of a row means no pathspec list.
    #[test]
    fn numstat_pathspecs_are_withheld_for_an_undecodable_path_and_for_whole_tree_reach() {
        let row = |path: &str, old_path: Option<&str>| RawStatusRecord {
            index_status: 'R',
            work_status: ' ',
            path: path.to_string(),
            old_path: old_path.map(str::to_string),
        };
        let rows = [row("new.txt", Some("old.txt")), row("b.txt", None)];
        assert_eq!(
            numstat_pathspecs(rows.iter(), NumstatReach::ChangedPaths, cfg!(windows)),
            Some(vec![
                ":(literal)b.txt".to_string(),
                ":(literal)new.txt".to_string(),
                ":(literal)old.txt".to_string(),
            ]),
            "both sides of the rename, sorted and literal"
        );
        assert_eq!(
            numstat_pathspecs(rows.iter(), NumstatReach::WholeTree, cfg!(windows)),
            None
        );
        for odd in [
            [row("odd\u{FFFD}.txt", None)],
            [row("new.txt", Some("odd\u{FFFD}.txt"))],
        ] {
            assert_eq!(
                numstat_pathspecs(odd.iter(), NumstatReach::ChangedPaths, cfg!(windows)),
                None
            );
        }
    }

    /// A numstat git cannot complete fails the report; it is never zero churn.
    /// The staged blob is removed, so `status` (which compares object ids) still
    /// answers while `diff --cached --numstat` cannot read the content.
    #[cfg(unix)]
    #[test]
    fn status_fails_when_its_numstat_cannot_be_read() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        crate::test_support::git_in(&root, &["init", "-q", "-b", "main"]);
        std::fs::write(root.join("a.txt"), "one\n").unwrap();
        crate::test_support::git_in(&root, &["add", "."]);
        crate::test_support::git_in(&root, &["commit", "-q", "-m", "base"]);
        std::fs::write(root.join("a.txt"), "one\ntwo\nthree-unique-blob\n").unwrap();
        crate::test_support::git_in(&root, &["add", "a.txt"]);
        let oid = git_text(&root, &["rev-parse", ":a.txt"]).unwrap();
        let oid = oid.trim();
        let object = root.join(".git/objects").join(&oid[..2]).join(&oid[2..]);
        std::fs::set_permissions(&object, std::fs::Permissions::from_mode(0o644)).unwrap();
        std::fs::remove_file(&object).unwrap();
        // While the file still matches the index entry git reads the staged
        // side from the working tree instead of the object, so change it.
        std::fs::write(root.join("a.txt"), "edited after staging\n").unwrap();
        let alternates = root.join(".git/objects/info/alternates");
        assert!(
            git_text(&root, &["cat-file", "-t", oid]).is_err(),
            "the staged blob must be gone from every object store (alternates: {:?})",
            std::fs::read_to_string(alternates)
        );
        let error = GitReader::get_status(root.to_str().unwrap())
            .expect_err("an unreadable numstat must fail the report");
        assert!(!error.message().is_empty());
    }

    /// A repository holding one tracked file and `count` untracked ones,
    /// `u000.txt`.., each `lines` lines of two bytes.
    fn untracked_fixture(count: usize, lines: usize) -> (tempfile::TempDir, PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        crate::test_support::git_in(&root, &["init", "-q", "-b", "main"]);
        std::fs::write(root.join("tracked.txt"), "t\n").unwrap();
        crate::test_support::git_in(&root, &["add", "."]);
        crate::test_support::git_in(&root, &["commit", "-q", "-m", "base"]);
        for n in 0..count {
            std::fs::write(root.join(format!("u{n:03}.txt")), "x\n".repeat(lines)).unwrap();
        }
        (dir, root)
    }

    /// Rows split into the ones with a line count and the ones without, as
    /// `(counted additions, not-counted paths with their reasons)`.
    fn counted_and_not(rows: &[FileStatus]) -> (Vec<usize>, Vec<(&str, &[String])>) {
        let mut counted = Vec::new();
        let mut not_counted = Vec::new();
        for row in rows {
            if row.warnings.is_empty() {
                counted.push(row.additions);
            } else {
                not_counted.push((row.path.as_str(), row.warnings.as_slice()));
            }
        }
        (counted, not_counted)
    }

    /// A-git-05: every untracked file used to be opened and streamed on every
    /// refresh. The file count now bounds the opens, and each row past it says
    /// its zero is not a count.
    #[test]
    fn untracked_scan_stops_at_the_file_budget_and_marks_the_rest() {
        let (_dir, root) = untracked_fixture(20, 2);
        untracked_probe::take();
        let rows = GitReader::get_status_with_budget(
            root.to_str().unwrap(),
            UntrackedBudget {
                files: 7,
                bytes: u64::MAX,
            },
        )
        .unwrap();
        let (opened, bytes) = untracked_probe::take();
        let (counted, not_counted) = counted_and_not(&rows);
        assert_eq!(rows.len(), 20);
        assert_eq!(
            counted,
            vec![2; 7],
            "exactly the budgeted files are counted"
        );
        assert_eq!(not_counted.len(), 13);
        for (path, why) in &not_counted {
            assert_eq!(*why, [UNTRACKED_BUDGET_SPENT.to_string()], "{path}");
        }
        assert!(rows
            .iter()
            .filter(|r| !r.warnings.is_empty())
            .all(|r| r.additions == 0 && r.deletions == 0));
        assert_eq!(
            (opened, bytes),
            (7, 7 * 4),
            "nothing past the budget was read"
        );
    }

    /// The same bound in bytes: a file that would pass it is never opened, so
    /// the bytes read cannot exceed the budget.
    #[test]
    fn untracked_scan_never_reads_more_bytes_than_its_budget() {
        // 500 lines of two bytes: 1000 bytes a file.
        let (_dir, root) = untracked_fixture(20, 500);
        let budget = UntrackedBudget {
            files: usize::MAX,
            bytes: 5_500,
        };
        untracked_probe::take();
        let rows = GitReader::get_status_with_budget(root.to_str().unwrap(), budget).unwrap();
        let (opened, bytes) = untracked_probe::take();
        let (counted, not_counted) = counted_and_not(&rows);
        assert_eq!(counted, vec![500; 5]);
        assert_eq!(not_counted.len(), 15);
        assert_eq!((opened, bytes), (5, 5_000));
        assert!(bytes <= budget.bytes);
    }

    /// A file over the single-file limit is reported, not silently zero, and
    /// is not opened. Sparse, so nothing of it is ever read.
    #[test]
    fn an_untracked_file_over_the_size_limit_is_marked_not_counted() {
        let (_dir, root) = untracked_fixture(1, 3);
        let big = std::fs::File::create(root.join("big.bin")).unwrap();
        big.set_len(UNTRACKED_FILE_MAX_BYTES + 1).unwrap();
        untracked_probe::take();
        let rows = GitReader::get_status(root.to_str().unwrap()).unwrap();
        let (opened, _) = untracked_probe::take();
        let big = rows.iter().find(|r| r.path == "big.bin").unwrap();
        assert_eq!(big.warnings, [UNTRACKED_TOO_LARGE.to_string()]);
        assert_eq!(opened, 1, "only the small file was opened");
    }

    /// A settled file is remembered by (path, length, mtime, ctime): what a
    /// refresh already counted costs one `lstat` and none of the budget, so a
    /// tree larger than the budget is counted across refreshes; a rewritten
    /// file is read again.
    #[test]
    fn remembered_untracked_counts_spend_no_budget_and_follow_the_file() {
        let (_dir, root) = untracked_fixture(6, 5);
        let path = root.to_str().unwrap();
        let budget = UntrackedBudget {
            files: 3,
            bytes: u64::MAX,
        };
        let opened_by = |rows: &mut Vec<FileStatus>| {
            *rows = GitReader::get_status_with_budget(path, budget).unwrap();
            untracked_probe::take().0
        };
        let mut rows = Vec::new();

        // Written moments ago: counted, but too fresh to be remembered.
        untracked_probe::take();
        assert_eq!(opened_by(&mut rows), 3);
        assert_eq!(counted_and_not(&rows).0.len(), 3);

        std::thread::sleep(lang_cache::RACY_WINDOW + Duration::from_millis(300));
        assert_eq!(
            opened_by(&mut rows),
            3,
            "settled now, so these are read once more"
        );
        assert_eq!(counted_and_not(&rows).0.len(), 3);

        // The first three come from memory, so the budget reaches the rest.
        assert_eq!(opened_by(&mut rows), 3);
        let (counted, not_counted) = counted_and_not(&rows);
        assert_eq!((counted, not_counted.len()), (vec![5; 6], 0));

        assert_eq!(opened_by(&mut rows), 0, "all six are remembered");
        assert_eq!(counted_and_not(&rows).0, vec![5; 6]);

        std::fs::write(root.join("u002.txt"), "x\n".repeat(9)).unwrap();
        assert_eq!(opened_by(&mut rows), 1, "only the rewritten file is read");
        let row = rows.iter().find(|r| r.path == "u002.txt").unwrap();
        assert_eq!(row.additions, 9);
    }

    /// The race the card describes: a path that was a regular file when the
    /// scan measured it and is a FIFO when it opens it. A blocking open waits
    /// for a writer forever; the refresh must come back.
    #[cfg(unix)]
    #[test]
    fn a_fifo_swapped_in_after_the_stat_does_not_hang_the_status() {
        use std::os::unix::ffi::OsStrExt;
        let (_dir, root) = untracked_fixture(3, 2);
        let (reached_tx, reached_rx) = std::sync::mpsc::channel();
        let (done_tx, done_rx) = std::sync::mpsc::channel();
        let scanned = root.clone();
        std::thread::spawn(move || {
            untracked_probe::set_before_open(move |path| {
                if path.file_name().is_some_and(|name| name == "u001.txt") {
                    std::fs::remove_file(path).unwrap();
                    let c_path = std::ffi::CString::new(path.as_os_str().as_bytes()).unwrap();
                    // SAFETY: `c_path` is a valid NUL-terminated path.
                    assert_eq!(unsafe { libc::mkfifo(c_path.as_ptr(), 0o600) }, 0);
                    let _ = reached_tx.send(());
                }
            });
            let rows = GitReader::get_status_with_budget(
                scanned.to_str().unwrap(),
                UntrackedBudget::SHIPPED,
            );
            let _ = done_tx.send(rows.map_err(|e| format!("{e:?}")));
        });
        // Generous: the fixture's `git status` runs first, under whatever
        // load the machine has. The 2 s is for what follows the swap.
        reached_rx
            .recv_timeout(Duration::from_secs(60))
            .expect("the scan never reached the FIFO swap");
        let rows = done_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("get_status blocked opening a FIFO")
            .unwrap();
        let swapped = rows.iter().find(|r| r.path == "u001.txt").unwrap();
        assert_eq!(swapped.additions, 0);
        assert_eq!(swapped.warnings, vec![UNTRACKED_NOT_REGULAR.to_string()]);
        assert_eq!(
            rows.iter()
                .find(|r| r.path == "u000.txt")
                .unwrap()
                .additions,
            2
        );
        assert_eq!(
            rows.iter()
                .find(|r| r.path == "u002.txt")
                .unwrap()
                .additions,
            2
        );
    }

    #[test]
    fn untracked_empty_regular_file_is_counted_zero_without_warnings() {
        let (_dir, root) = untracked_fixture(0, 0);
        std::fs::write(root.join("empty.txt"), b"").unwrap();
        let rows = GitReader::get_status(root.to_str().unwrap()).unwrap();
        let empty = rows.iter().find(|r| r.path == "empty.txt").unwrap();
        assert_eq!(empty.additions, 0);
        assert_eq!(empty.deletions, 0);
        assert!(
            empty.warnings.is_empty(),
            "true empty file must not have warnings: {:?}",
            empty.warnings
        );
    }

    #[cfg(unix)]
    #[test]
    fn untracked_special_files_emit_diagnostic_warnings_and_zero_additions() {
        use std::os::unix::ffi::OsStrExt;
        let (_dir, root) = untracked_fixture(0, 0);

        // 1. Symbolic link (dangling / broken)
        let link_path = root.join("broken.link");
        std::os::unix::fs::symlink("nonexistent_target.txt", &link_path).unwrap();

        // 2. FIFO (named pipe)
        let fifo_path = root.join("pipe.fifo");
        let c_fifo = std::ffi::CString::new(fifo_path.as_os_str().as_bytes()).unwrap();
        assert_eq!(unsafe { libc::mkfifo(c_fifo.as_ptr(), 0o600) }, 0);

        // 3. Unix domain socket
        let sock_path = root.join("test.sock");
        let listener = std::os::unix::net::UnixListener::bind(&sock_path).unwrap();

        // 4. Regular file to ensure standard files are still counted
        std::fs::write(root.join("normal.txt"), "line1\nline2\n").unwrap();

        let mut scan = UntrackedScan::new(&root, UntrackedBudget::SHIPPED);
        match scan.lines(&fifo_path) {
            UntrackedLines::NotCounted(why) => {
                assert_eq!(why, UNTRACKED_FIFO);
            }
            UntrackedLines::Counted(n) => panic!("FIFO counted as {n}"),
        }
        match scan.lines(&sock_path) {
            UntrackedLines::NotCounted(why) => {
                assert_eq!(why, UNTRACKED_SOCKET);
            }
            UntrackedLines::Counted(n) => panic!("Socket counted as {n}"),
        }
        match scan.lines(&link_path) {
            UntrackedLines::NotCounted(why) => {
                assert_eq!(why, UNTRACKED_SYMLINK);
            }
            UntrackedLines::Counted(n) => panic!("Symlink counted as {n}"),
        }

        let rows = GitReader::get_status(root.to_str().unwrap()).unwrap();

        let symlink_row = rows.iter().find(|r| r.path == "broken.link").unwrap();
        assert_eq!(symlink_row.additions, 0);
        assert_eq!(symlink_row.warnings, vec![UNTRACKED_SYMLINK.to_string()]);

        let normal_row = rows.iter().find(|r| r.path == "normal.txt").unwrap();
        assert_eq!(normal_row.additions, 2);
        assert!(normal_row.warnings.is_empty());

        drop(listener);
    }

    #[cfg(unix)]
    #[test]
    fn untracked_unreadable_file_emits_diagnostic_warning() {
        use std::os::unix::fs::PermissionsExt;
        let (_dir, root) = untracked_fixture(0, 0);
        let unreadable = root.join("secret.txt");
        std::fs::write(&unreadable, "top secret\n").unwrap();
        std::fs::set_permissions(&unreadable, std::fs::Permissions::from_mode(0o000)).unwrap();

        let rows = GitReader::get_status(root.to_str().unwrap()).unwrap();
        let row = rows.iter().find(|r| r.path == "secret.txt").unwrap();
        assert_eq!(row.additions, 0);
        assert_eq!(row.warnings, vec![UNTRACKED_UNREADABLE.to_string()]);

        // Restore permissions for clean tempdir drop
        let _ = std::fs::set_permissions(&unreadable, std::fs::Permissions::from_mode(0o600));
    }

    #[test]
    fn scan_identity_with_zero_inode_is_never_settled_or_cached() {
        let zero_identity = ScanIdentity {
            len: 100,
            inode: 0,
            modified: Some(SystemTime::now() - Duration::from_secs(60)),
            changed: Some(SystemTime::now() - Duration::from_secs(60)),
        };
        // Zero inode identity must fail settled() check closed
        assert!(
            !lang_cache::settled(&zero_identity),
            "zero inode identity must never be settled"
        );

        let (_dir, root) = untracked_fixture(1, 5);
        let file_path = root.join("u000.txt");
        let mut scan = UntrackedScan::new(&root, UntrackedBudget::SHIPPED);

        // Fabricate a previous cache entry with inode 0
        scan.previous.insert(
            file_path.clone(),
            untracked_cache::Entry {
                identity: zero_identity,
                lines: 999,
            },
        );

        // Scanning lines() must bypass cache with inode 0 and count real lines (5, not 999)
        let lines = scan.lines(&file_path);
        match lines {
            UntrackedLines::Counted(n) => {
                assert_eq!(n, 5, "must count real lines, not dummy 0-inode cache")
            }
            UntrackedLines::NotCounted(why) => panic!("unexpected uncounted file: {why}"),
        }
    }

    /// The two numstats run only when a row reads them, and skipping them
    /// changes no number: every state below is checked against its expected
    /// churn as well as against the processes it started.
    #[test]
    fn status_runs_only_the_numstats_its_rows_read() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        crate::test_support::git_in(&root, &["init", "-q", "-b", "main"]);
        std::fs::write(root.join("a.txt"), "one\ntwo\n").unwrap();
        std::fs::write(root.join("b.txt"), "x\n").unwrap();
        crate::test_support::git_in(&root, &["add", "."]);
        crate::test_support::git_in(&root, &["commit", "-q", "-m", "base"]);
        let path = root.to_str().unwrap();
        let numstats = || -> (usize, usize) {
            let spawned = crate::engine::process::spawn_log::spawns_in(&root);
            let cached = spawned
                .iter()
                .filter(|argv| {
                    argv.iter().any(|a| a == "--numstat") && argv.iter().any(|a| a == "--cached")
                })
                .count();
            let work = spawned
                .iter()
                .filter(|argv| {
                    argv.iter().any(|a| a == "--numstat") && !argv.iter().any(|a| a == "--cached")
                })
                .count();
            (work, cached)
        };
        let row = |rows: &[FileStatus], name: &str| -> (usize, usize, usize, usize) {
            let r = rows.iter().find(|r| r.path == name).expect(name);
            (
                r.staged_additions.unwrap(),
                r.staged_deletions.unwrap(),
                r.unstaged_additions.unwrap(),
                r.unstaged_deletions.unwrap(),
            )
        };

        // Clean: neither.
        let before = numstats();
        assert!(GitReader::get_status(path).unwrap().is_empty());
        assert_eq!(numstats(), before, "a clean tree ran a numstat");

        // Untracked only: its lines are counted from the file, not a diff.
        std::fs::write(root.join("new.txt"), "1\n2\n3\n").unwrap();
        let before = numstats();
        let rows = GitReader::get_status(path).unwrap();
        assert_eq!(row(&rows, "new.txt"), (0, 0, 3, 0));
        assert_eq!(numstats(), before, "untracked files need no numstat");

        // Unstaged edit: the working numstat only.
        std::fs::write(root.join("a.txt"), "one\ntwo\nthree\n").unwrap();
        let before = numstats();
        let rows = GitReader::get_status(path).unwrap();
        assert_eq!(row(&rows, "a.txt"), (0, 0, 1, 0));
        assert_eq!(numstats(), (before.0 + 1, before.1));

        // Staged and unstaged: both.
        crate::test_support::git_in(&root, &["add", "a.txt"]);
        std::fs::write(root.join("b.txt"), "").unwrap();
        let before = numstats();
        let rows = GitReader::get_status(path).unwrap();
        assert_eq!(row(&rows, "a.txt"), (1, 0, 0, 0));
        assert_eq!(row(&rows, "b.txt"), (0, 0, 0, 1));
        assert_eq!(numstats(), (before.0 + 1, before.1 + 1));

        // Staged only: the cached numstat only.
        std::fs::write(root.join("b.txt"), "x\n").unwrap();
        std::fs::remove_file(root.join("new.txt")).unwrap();
        let before = numstats();
        let rows = GitReader::get_status(path).unwrap();
        assert_eq!(rows.len(), 1, "{rows:?}");
        assert_eq!(row(&rows, "a.txt"), (1, 0, 0, 0));
        assert_eq!(numstats(), (before.0, before.1 + 1));
    }

    /// A conflicted row reads the working numstat although nothing is staged.
    #[test]
    fn a_conflicted_row_still_reads_the_working_numstat() {
        assert!(status_kind('U', 'U').work_changed);
        assert!(!status_kind('U', 'U').staged);
        assert!(status_kind('A', 'A').conflicted);
        assert!(!status_kind('?', '?').work_changed);
        assert!(!status_kind('M', ' ').work_changed);
        assert!(status_kind('M', ' ').staged);
        assert!(status_kind(' ', 'M').work_changed);
        assert!(!status_kind(' ', 'M').staged);
    }

    /// Cold branch stats: the commit counts come from one listing instead of a
    /// `rev-list` per tip, they are what `rev-list` says, and a git that cannot
    /// answer the listing gets the same numbers from the walks.
    #[test]
    fn branch_stats_reads_counts_from_one_listing_and_falls_back_to_walks() {
        unhurried(|| {
            let build = || {
                let dir = tempfile::tempdir().unwrap();
                let root = dir.path().canonicalize().unwrap();
                crate::test_support::git_in(&root, &["init", "-q", "-b", "main"]);
                std::fs::write(root.join("base.txt"), "0\n").unwrap();
                crate::test_support::git_in(&root, &["add", "."]);
                crate::test_support::git_in(&root, &["commit", "-q", "-m", "base"]);
                for (n, extra) in [(1, 1), (2, 3), (3, 2)] {
                    let branch = format!("topic-{n}");
                    crate::test_support::git_in(&root, &["checkout", "-q", "-b", &branch, "main"]);
                    for c in 0..extra {
                        std::fs::write(root.join(format!("{branch}-{c}.txt")), "x\ny\n").unwrap();
                        crate::test_support::git_in(&root, &["add", "."]);
                        crate::test_support::git_in(
                            &root,
                            &["commit", "-q", "-m", &format!("{branch} {c}")],
                        );
                    }
                }
                crate::test_support::git_in(&root, &["checkout", "-q", "main"]);
                std::fs::write(root.join("base.txt"), "1\n").unwrap();
                crate::test_support::git_in(&root, &["commit", "-q", "-am", "main moves"]);
                (dir, root)
            };
            let walked_counts = |root: &Path, branch: &str| -> (usize, usize) {
                let text = git_cli::git_text(
                    root,
                    &[
                        "rev-list",
                        "--left-right",
                        "--count",
                        &format!("main...{branch}"),
                    ],
                )
                .unwrap();
                let (behind, ahead) = git_cli::parse_left_right_count(&text);
                (ahead, behind)
            };
            let summary = |report: &BranchStatsReport| -> Vec<(String, usize, usize, usize)> {
                let mut rows: Vec<_> = report
                    .updates
                    .iter()
                    .map(|u| {
                        (
                            u.name.clone(),
                            u.commits_ahead_of_base,
                            u.commits_behind_base,
                            u.additions,
                        )
                    })
                    .collect();
                rows.sort();
                rows
            };
            let rev_lists = |root: &Path| {
                process::spawn_log::spawns_in(root)
                    .iter()
                    .filter(|argv| argv.iter().any(|a| a == "rev-list"))
                    .count()
            };

            let (_one, listed_root) = build();
            let listed = GitReader::branch_stats(listed_root.to_str().unwrap()).unwrap();
            assert_eq!(listed.computed, 3);
            assert_eq!(
                rev_lists(&listed_root),
                0,
                "a cold tip walked for its counts"
            );
            for (name, ahead, behind, _) in summary(&listed) {
                assert_eq!(
                    (ahead, behind),
                    walked_counts(&listed_root, &name),
                    "{name}"
                );
            }

            let (_two, walked_root) = build();
            let base = git_cli::git_text(&walked_root, &["rev-parse", "main"]).unwrap();
            let format = format!("--format=%(objectname)%00%(ahead-behind:{})", base.trim());
            let walked = process::with_forced_spawn_failure_of(&format, || {
                GitReader::branch_stats(walked_root.to_str().unwrap())
            })
            .unwrap();
            assert_eq!(
                rev_lists(&walked_root),
                3,
                "one walk per tip when the listing fails"
            );
            assert_eq!(summary(&listed), summary(&walked));
        });
    }

    /// A cold pass is bounded by time, not only by the target cap: a call that
    /// has spent its budget stops starting tips, says `capped`, and the next
    /// call resumes from the churn cache. Every call still makes progress, and
    /// the computed / cached / capped counts add up across calls.
    #[test]
    fn branch_stats_stops_at_its_time_budget_and_resumes_next_call() {
        unhurried(|| {
            let dir = tempfile::tempdir().unwrap();
            let root = dir.path().canonicalize().unwrap();
            crate::test_support::git_in(&root, &["init", "-q", "-b", "main"]);
            std::fs::write(root.join("base.txt"), "0\n").unwrap();
            crate::test_support::git_in(&root, &["add", "."]);
            crate::test_support::git_in(&root, &["commit", "-q", "-m", "base"]);
            for n in 0..6 {
                let branch = format!("topic-{n}");
                crate::test_support::git_in(&root, &["checkout", "-q", "-b", &branch, "main"]);
                std::fs::write(root.join(format!("{branch}.txt")), "x\n").unwrap();
                crate::test_support::git_in(&root, &["add", "."]);
                crate::test_support::git_in(&root, &["commit", "-q", "-m", &branch]);
            }
            crate::test_support::git_in(&root, &["checkout", "-q", "main"]);

            let path = root.to_str().unwrap();
            let mut computed_total = 0;
            for call in 1..=6 {
                // A zero budget leaves room for exactly the first tip.
                let report = GitReader::branch_stats_within(path, Duration::ZERO).unwrap();
                assert_eq!(report.computed, 1, "call {call} makes progress, one tip");
                assert_eq!(
                    report.cached,
                    call - 1,
                    "call {call} rides the tips already done"
                );
                assert_eq!(
                    report.updates.len(),
                    call,
                    "call {call} reports every tip it has"
                );
                assert_eq!(
                    report.compute_failures, 0,
                    "unstarted tips are not failures"
                );
                assert_eq!(
                    report.capped,
                    call < 6,
                    "call {call}: more remain until the sixth"
                );
                computed_total += report.computed;
            }
            assert_eq!(computed_total, 6);

            let warm = GitReader::branch_stats(path).unwrap();
            assert_eq!((warm.computed, warm.cached, warm.capped), (0, 6, false));
        });
    }

    /// A base that moved leaves every answer standing with a spent budget:
    /// carrying them costs no walk, so a call with no time left still reports
    /// every stored branch, measures one new one (the progress guarantee) and
    /// says `capped` for the rest.
    #[test]
    fn a_carried_answer_is_not_spent_against_the_time_budget() {
        unhurried(|| {
            let dir = tempfile::tempdir().unwrap();
            let root = dir.path().canonicalize().unwrap();
            crate::test_support::git_in(&root, &["init", "-q", "-b", "main"]);
            crate::test_support::git_in(&root, &["config", "user.email", "t@example.invalid"]);
            crate::test_support::git_in(&root, &["config", "user.name", "t"]);
            std::fs::write(root.join("base.txt"), "0\n").unwrap();
            crate::test_support::git_in(&root, &["add", "."]);
            crate::test_support::git_in(&root, &["commit", "-q", "-m", "base"]);
            let topic = |n: usize| {
                let branch = format!("topic-{n}");
                crate::test_support::git_in(&root, &["checkout", "-q", "-b", &branch, "main"]);
                std::fs::write(root.join(format!("{branch}.txt")), "x\n").unwrap();
                crate::test_support::git_in(&root, &["add", "."]);
                crate::test_support::git_in(&root, &["commit", "-q", "-m", &branch]);
            };
            topic(0);
            topic(1);
            crate::test_support::git_in(&root, &["checkout", "-q", "main"]);
            let path = root.to_str().unwrap();
            let warm = GitReader::branch_stats(path).unwrap();
            assert_eq!((warm.computed, warm.capped), (2, false));

            crate::test_support::git_in(
                &root,
                &["commit", "-q", "--allow-empty", "-m", "unrelated"],
            );
            topic(2);
            topic(3);
            crate::test_support::git_in(&root, &["checkout", "-q", "main"]);
            let report = GitReader::branch_stats_within(path, Duration::ZERO).unwrap();
            assert_eq!(report.cached, 2, "the stored answers were carried");
            assert_eq!(report.computed, 1, "one new tip, for progress");
            assert!(
                report.capped,
                "the second new tip is left for the next call"
            );
            assert_eq!(report.updates.len(), 3);
            assert_eq!(report.compute_failures, 0);
        });
    }

    /// What `git remote` would say, read from one config listing: a legacy
    /// `.git/remotes` file still sends the count through `git remote`, a dotted
    /// remote name is one name, and a branch subsection keeps its case.
    #[test]
    fn the_default_remote_reads_one_config_listing_and_still_sees_legacy_remotes() {
        let dir = init_repo_with_remotes(&["upstream"], "Feature");
        let repo = dir.path().canonicalize().unwrap();
        let config_reads = || {
            crate::engine::process::spawn_log::spawns_in(&repo)
                .iter()
                .filter(|argv| argv.iter().any(|a| a == "config" || a == "remote"))
                .count()
        };
        let before = config_reads();
        assert_eq!(resolve_default_remote(&repo), "upstream");
        assert_eq!(
            config_reads() - before,
            1,
            "one config listing, no `git remote`"
        );

        git_in(&repo, &["config", "branch.Feature.remote", "fork.example"]);
        git_in(
            &repo,
            &[
                "remote",
                "add",
                "fork.example",
                "https://example.invalid/x.git",
            ],
        );
        assert_eq!(
            resolve_default_remote(&repo),
            "fork.example",
            "subsection case kept"
        );
        git_in(&repo, &["config", "--unset", "branch.Feature.remote"]);
        assert_eq!(
            resolve_default_remote(&repo),
            "origin",
            "two remotes, neither chosen"
        );
        git_in(&repo, &["remote", "remove", "fork.example"]);
        assert_eq!(resolve_default_remote(&repo), "upstream");

        // A legacy remote file: whether `git remote` counts it depends on the
        // git (2.56 does not), so the answer must be whatever this git says,
        // and it is `git remote` that is asked.
        let legacy = repo.join(".git/remotes");
        std::fs::create_dir_all(&legacy).unwrap();
        std::fs::write(legacy.join("old"), "URL: https://example.invalid/old.git\n").unwrap();
        let listed = crate::engine::git_cli::git_text(&repo, &["remote"]).unwrap();
        let names: Vec<&str> = listed.lines().filter(|l| !l.trim().is_empty()).collect();
        let expected = match names.as_slice() {
            [only] => only.trim().to_string(),
            _ => "origin".to_string(),
        };
        let remote_listings = || {
            crate::engine::process::spawn_log::spawns_in(&repo)
                .iter()
                .filter(|argv| argv.last().is_some_and(|a| a == "remote"))
                .count()
        };
        let before = remote_listings();
        assert_eq!(resolve_default_remote(&repo), expected);
        assert_eq!(remote_listings() - before, 1, "`git remote` was asked");
    }

    /// `branch.<b>.remote` is `.` when a branch tracks a local branch, and
    /// `checkout.defaultRemote` can hold any text. Neither names a remote, so
    /// neither may be the default remote (it made the branch and tag listings
    /// fail): a value counts only when it is a configured remote.
    #[test]
    fn the_default_remote_is_only_ever_a_configured_remote() {
        // A branch tracking a local branch: remote ".", one real remote.
        let dir = init_repo_with_remotes(&["upstream"], "main");
        let repo = dir.path().canonicalize().unwrap();
        git_in(&repo, &["branch", "--track", "feat", "main"]);
        git_in(&repo, &["checkout", "feat"]);
        let config = config_snapshot_fresh(&repo).unwrap();
        assert_eq!(
            config.get("branch.feat.remote").map(String::as_str),
            Some(".")
        );
        assert_eq!(resolve_default_remote(&repo), "upstream");
        assert_eq!(compute_default_base(&repo).remote, "upstream");
        let path = repo.to_str().unwrap();
        GitReader::list_branches(path).expect("the branch list for a branch tracking a local one");
        GitReader::list_tags(path).expect("the tag list for a branch tracking a local one");

        // Two remotes and a local-tracking branch: no choice, so "origin".
        let dir = init_repo_with_remotes(&["upstream", "fork"], "main");
        let repo = dir.path().canonicalize().unwrap();
        git_in(&repo, &["branch", "--track", "feat", "main"]);
        git_in(&repo, &["checkout", "feat"]);
        assert_eq!(resolve_default_remote(&repo), "origin");

        // A tracked remote that is not configured falls through.
        let dir = init_repo_with_remotes(&["upstream"], "main");
        let repo = dir.path().canonicalize().unwrap();
        git_in(&repo, &["config", "branch.main.remote", "ghost"]);
        assert_eq!(resolve_default_remote(&repo), "upstream");

        // checkout.defaultRemote naming "." or an unknown name falls through;
        // naming a configured remote still wins.
        let dir = init_repo_with_remotes(&["upstream", "fork"], "main");
        let repo = dir.path().canonicalize().unwrap();
        git_in(&repo, &["config", "checkout.defaultRemote", "."]);
        assert_eq!(resolve_default_remote(&repo), "origin");
        git_in(&repo, &["config", "checkout.defaultRemote", "ghost"]);
        assert_eq!(resolve_default_remote(&repo), "origin");
        git_in(&repo, &["config", "checkout.defaultRemote", "fork"]);
        assert_eq!(resolve_default_remote(&repo), "fork");

        // A configured upstream remote still wins over the lone-remote rule.
        let dir = init_repo_with_remotes(&["upstream", "fork"], "main");
        let repo = dir.path().canonicalize().unwrap();
        git_in(&repo, &["config", "branch.main.remote", "fork"]);
        assert_eq!(resolve_default_remote(&repo), "fork");

        // A legacy .git/remotes entry is a remote: honoured as the upstream
        // remote when git lists it, and "." beside it is still refused.
        let dir = init_repo_with_remotes(&[], "main");
        let repo = dir.path().canonicalize().unwrap();
        let legacy = repo.join(".git/remotes");
        std::fs::create_dir_all(&legacy).unwrap();
        std::fs::write(legacy.join("old"), "URL: https://example.invalid/old.git\n").unwrap();
        let listed = crate::engine::git_cli::git_text(&repo, &["remote"]).unwrap();
        let sees_legacy = listed.lines().any(|l| l.trim() == "old");
        git_in(&repo, &["config", "branch.main.remote", "old"]);
        let expected = if sees_legacy { "old" } else { "origin" };
        assert_eq!(resolve_default_remote(&repo), expected);
        git_in(&repo, &["config", "branch.main.remote", "."]);
        assert_eq!(resolve_default_remote(&repo), expected);
    }

    /// The default remote through the uncached reads, with the reason it was
    /// guessed, if any.
    fn default_remote_fresh(repo: &Path) -> (String, Option<CommandError>) {
        default_remote_from(repo, Reads::Fresh, config_snapshot_fresh(repo))
    }

    /// Remote names with dots, slashes, unicode and capitals are matched
    /// exactly (git keeps a remote's case), and a name differing only in case
    /// is not that remote.
    #[test]
    fn default_remote_matches_odd_remote_names_exactly() {
        for odd in ["my.remote", "a/b", "ünï", "ORIGIN", "x.y.z"] {
            let dir = init_repo_with_remotes(&["upstream", odd], "main");
            let repo = dir.path().canonicalize().unwrap();
            git_in(&repo, &["config", "branch.main.remote", odd]);
            let (remote, unread) = default_remote_fresh(&repo);
            assert_eq!((remote.as_str(), unread.is_none()), (odd, true), "{odd}");
            git_in(&repo, &["config", "--unset", "branch.main.remote"]);
            git_in(&repo, &["config", "checkout.defaultRemote", odd]);
            assert_eq!(
                default_remote_fresh(&repo).0,
                odd,
                "checkout.defaultRemote {odd}"
            );
        }
        // Case differs: "origin" is not the configured "ORIGIN", so it falls
        // through to the lone remote.
        let dir = init_repo_with_remotes(&["ORIGIN"], "main");
        let repo = dir.path().canonicalize().unwrap();
        git_in(&repo, &["config", "checkout.defaultRemote", "origin"]);
        git_in(&repo, &["config", "branch.main.remote", "origin"]);
        assert_eq!(default_remote_fresh(&repo).0, "ORIGIN");
    }

    /// `branch.<b>.remote` may be a URL; it is not a configured remote, so it
    /// falls through and the listings still work.
    #[test]
    fn default_remote_ignores_a_url_in_branch_remote() {
        let dir = init_repo_with_remotes(&["upstream"], "main");
        let repo = dir.path().canonicalize().unwrap();
        git_in(
            &repo,
            &[
                "config",
                "branch.main.remote",
                "https://example.com/other.git",
            ],
        );
        let (remote, unread) = default_remote_fresh(&repo);
        assert_eq!(remote, "upstream");
        assert!(unread.is_none());
        let path = repo.to_str().unwrap();
        GitReader::list_branches(path).expect("branches with a URL as branch remote");
        GitReader::list_tags(path).expect("tags with a URL as branch remote");
    }

    /// The branch subsection keeps its case: `branch.Feature.remote` is read
    /// for `Feature` and not for `feature`.
    #[test]
    fn default_remote_reads_a_mixed_case_branch_subsection() {
        let dir = init_repo_with_remotes(&["upstream", "fork"], "main");
        let repo = dir.path().canonicalize().unwrap();
        git_in(&repo, &["checkout", "-b", "Feature"]);
        // Only the lower-case subsection is set: it is another key, so it
        // must not answer for `Feature` (a second branch `feature` cannot be
        // made here, the filesystem folds its ref file onto `Feature`).
        git_in(&repo, &["config", "branch.feature.remote", "fork"]);
        assert_eq!(default_remote_fresh(&repo).0, "origin");
        git_in(&repo, &["config", "branch.Feature.remote", "fork"]);
        assert_eq!(default_remote_fresh(&repo).0, "fork");
    }

    /// A detached HEAD has no branch to read a remote for, and an unborn
    /// branch in a fresh repository still resolves the configured remote.
    #[test]
    fn default_remote_with_a_detached_or_unborn_head() {
        let dir = init_repo_with_remotes(&["upstream", "fork"], "main");
        let repo = dir.path().canonicalize().unwrap();
        git_in(&repo, &["config", "branch.main.remote", "fork"]);
        git_in(&repo, &["checkout", "--detach"]);
        let (remote, unread) = default_remote_fresh(&repo);
        assert_eq!(remote, "origin", "detached: no branch, two remotes");
        assert!(
            unread.is_none(),
            "detached HEAD is not an unread: {unread:?}"
        );

        let dir = tempfile::TempDir::new().unwrap();
        let repo = dir.path().canonicalize().unwrap();
        git_in(&repo, &["init", "-b", "main"]);
        git_in(
            &repo,
            &["remote", "add", "upstream", "https://example.com/u.git"],
        );
        git_in(
            &repo,
            &["remote", "add", "fork", "https://example.com/f.git"],
        );
        git_in(&repo, &["config", "branch.main.remote", "fork"]);
        let (remote, unread) = default_remote_fresh(&repo);
        assert_eq!(remote, "fork", "unborn main tracking fork");
        assert!(
            unread.is_none(),
            "unborn branch is not an unread: {unread:?}"
        );
        git_in(&repo, &["config", "--unset", "branch.main.remote"]);
        git_in(&repo, &["remote", "remove", "fork"]);
        assert_eq!(default_remote_fresh(&repo).0, "upstream");
    }

    /// An unreadable config is reported, not turned into a confident answer:
    /// the name is the guess, and the reason comes back with it.
    #[test]
    fn default_remote_reports_an_unreadable_config() {
        let dir = init_repo_with_remotes(&["upstream"], "main");
        let repo = dir.path().canonicalize().unwrap();
        git_in(&repo, &["config", "branch.main.remote", "upstream"]);
        let (_remote, unread) = default_remote_from(
            &repo,
            Reads::Fresh,
            Err(CommandError::plain("config unreadable")),
        );
        let reason = unread.expect("the config failure is reported");
        assert!(reason.message().contains("config unreadable"), "{reason:?}");
    }

    /// With a legacy `.git/remotes` entry, `git remote` is asked; when it
    /// fails the reason is reported rather than a quiet "not a remote".
    #[test]
    fn default_remote_reports_a_failing_git_remote_for_legacy_remotes() {
        let dir = init_repo_with_remotes(&[], "main");
        let repo = dir.path().canonicalize().unwrap();
        let legacy = repo.join(".git/remotes");
        std::fs::create_dir_all(&legacy).unwrap();
        std::fs::write(legacy.join("old"), "URL: https://example.invalid/old.git\n").unwrap();
        // A config read taken before the file is damaged, so only `git remote`
        // meets the breakage.
        let mut config = config_snapshot_fresh(&repo).unwrap();
        config.insert("branch.main.remote".into(), "old".into());
        std::fs::write(repo.join(".git/config"), "[core\n\tbroken = = =\n").unwrap();
        let (remote, unread) = default_remote_from(&repo, Reads::Fresh, Ok(config));
        assert_eq!(remote, "origin", "a guess built from an unread");
        assert!(unread.is_some(), "a failing `git remote` must set unread");
    }

    /// Spawn cost of the legacy case: the check of a name no config key lists
    /// and the lone-remote count each ask `git remote`.
    #[test]
    fn default_remote_legacy_case_spawn_count() {
        let dir = init_repo_with_remotes(&[], "main");
        let repo = dir.path().canonicalize().unwrap();
        let legacy = repo.join(".git/remotes");
        std::fs::create_dir_all(&legacy).unwrap();
        std::fs::write(legacy.join("old"), "URL: https://example.invalid/old.git\n").unwrap();
        git_in(&repo, &["config", "branch.main.remote", "ghost"]);
        let remote_listings = || {
            crate::engine::process::spawn_log::spawns_in(&repo)
                .iter()
                .filter(|argv| argv.last().is_some_and(|a| a == "remote"))
                .count()
        };
        let before = remote_listings();
        let _ = default_remote_fresh(&repo);
        let spawned = remote_listings() - before;
        assert!(
            spawned <= 2,
            "legacy case asked `git remote` {spawned} times"
        );
        eprintln!("LEGACY_REMOTE_SPAWNS={spawned}");
    }

    /// A repository whose one commit touches `files` files, and that
    /// commit's full object id.
    fn repo_with_commit_of(files: usize) -> (tempfile::TempDir, std::path::PathBuf, String) {
        let dir = init_repo_with_remotes(&[], "main");
        let repo = dir.path().canonicalize().unwrap();
        for n in 0..files {
            std::fs::write(repo.join(format!("file-{n:04}.txt")), format!("line {n}\n")).unwrap();
        }
        git_in(&repo, &["add", "--", "."]);
        git_in(&repo, &["commit", "-m", "touch files\n\nbody text"]);
        let head = git_stdout(&repo, &["rev-parse", "HEAD"]);
        (dir, repo, head)
    }

    /// Children started in `repo` since `before`, counted by the spawn gate's
    /// own log rather than inferred from timing.
    fn spawned_since(repo: &Path, before: usize) -> Vec<Vec<String>> {
        crate::engine::process::spawn_log::spawns_in(repo)
            .into_iter()
            .skip(before)
            .collect()
    }

    /// One click on a commit used to cost two sequential `git show` children
    /// (metadata, then numstat), each waiting on the spawn gate.
    #[test]
    fn commit_details_first_load_spawns_one_git_process() {
        eager_unhurried(|| {
            let (_dir, repo, head) = repo_with_commit_of(3);
            let path = repo.to_string_lossy().into_owned();
            let before = crate::engine::process::spawn_log::spawns_in(&repo).len();
            let details = GitReader::get_commit_details(&path, &head).expect("details");
            assert_eq!(details.summary, "touch files");
            assert_eq!(details.body, "body text");
            assert_eq!(details.changed_files.len(), 3);
            let spawned = spawned_since(&repo, before);
            assert_eq!(
                spawned.len(),
                1,
                "one git process per first load: {spawned:?}"
            );
        });
    }

    /// A commit is immutable by object id, so selecting it again is answered
    /// without a child.
    #[test]
    fn reselecting_a_commit_spawns_nothing() {
        // The answer must stay in the process-wide table between the two
        // calls; the test that fills that table's byte budget evicts it.
        let _held = ref_cache::retention();
        eager_unhurried(|| {
            let (_dir, repo, head) = repo_with_commit_of(3);
            let path = repo.to_string_lossy().into_owned();
            let first = GitReader::get_commit_details(&path, &head).expect("first");
            let before = crate::engine::process::spawn_log::spawns_in(&repo).len();
            let again = GitReader::get_commit_details(&path, &head).expect("again");
            let spawned = spawned_since(&repo, before);
            assert!(spawned.is_empty(), "re-selecting spawned {spawned:?}");
            assert_eq!(again.id, first.id);
            assert_eq!(again.changed_files.len(), first.changed_files.len());
            assert_eq!(again.total_additions, first.total_additions);
        });
    }

    /// An abbreviation is not a stable name for a commit (it turns ambiguous
    /// as objects arrive), so it is never a cache key: it is read each time.
    #[test]
    fn an_abbreviated_commit_id_is_not_cached() {
        eager_unhurried(|| {
            let (_dir, repo, head) = repo_with_commit_of(2);
            let path = repo.to_string_lossy().into_owned();
            let short = &head[..12];
            for round in 0..2 {
                let before = crate::engine::process::spawn_log::spawns_in(&repo).len();
                let details = GitReader::get_commit_details(&path, short).expect("details");
                assert_eq!(details.id, head);
                assert_eq!(
                    spawned_since(&repo, before).len(),
                    1,
                    "round {round}: an abbreviated id costs one process every time"
                );
            }
        });
    }

    /// The payload is the same one the two-process version built: the single
    /// stream's metadata/record boundary is exactly where the old pair split
    /// it, for renames, binaries, an empty commit and a merge.
    #[test]
    fn single_show_payload_matches_the_separate_file_listing() {
        let dir = init_repo_with_remotes(&[], "main");
        let repo = dir.path().canonicalize().unwrap();
        let path = repo.to_string_lossy().into_owned();
        std::fs::write(repo.join("moved.txt"), "one\ntwo\nthree\n").unwrap();
        std::fs::write(repo.join("blob.bin"), [0u8, 1, 2, 3, 0, 255]).unwrap();
        git_in(&repo, &["add", "--", "."]);
        git_in(&repo, &["commit", "-m", "seed"]);
        git_in(&repo, &["mv", "moved.txt", "renamed.txt"]);
        std::fs::write(repo.join("renamed.txt"), "one\ntwo\nthree\nfour\n").unwrap();
        std::fs::write(repo.join("blob.bin"), [9u8, 0, 0, 7]).unwrap();
        git_in(&repo, &["add", "-A"]);
        git_in(
            &repo,
            &[
                "commit",
                "-m",
                "rename and rewrite\n\nCo-authored-by: Pat <pat@example.com>",
            ],
        );
        git_in(&repo, &["checkout", "-b", "side", "HEAD~1"]);
        std::fs::write(repo.join("side.txt"), "side\n").unwrap();
        git_in(&repo, &["add", "side.txt"]);
        git_in(&repo, &["commit", "-m", "side work"]);
        git_in(&repo, &["checkout", "main"]);
        git_in(&repo, &["merge", "--no-ff", "-m", "merge side", "side"]);
        git_in(&repo, &["commit", "--allow-empty", "-m", "nothing changed"]);

        let ids = git_stdout(&repo, &["rev-list", "--reverse", "main"]);
        let mut checked = 0;
        let mut by_summary = HashMap::new();
        for id in ids.lines() {
            let details = GitReader::get_commit_details(&path, id).expect("details");
            by_summary.insert(details.summary.clone(), details.clone());
            let files = GitReader::get_commit_files(&path, id).expect("files");
            assert_eq!(details.id, id);
            assert_eq!(
                serde_json::to_value(&details.changed_files).unwrap(),
                serde_json::to_value(&files).unwrap(),
                "commit {id}: the listing must not depend on which command read it"
            );
            assert_eq!(
                details.total_additions,
                files.iter().map(|f| f.additions).sum::<usize>()
            );
            assert!(details.numstat_truncation_reason.is_none());
            assert!(!details.files_list_truncated);
            checked += 1;
        }
        assert!(
            checked >= 5,
            "seed, rename, side, merge and an empty commit: {checked}"
        );
        let renamed = &by_summary["rename and rewrite"];
        assert_eq!(
            renamed.co_authors,
            vec!["Pat <pat@example.com>".to_string()]
        );
        assert!(renamed
            .changed_files
            .iter()
            .any(|f| f.path == "renamed.txt" && f.status_code == "R"));
        assert!(renamed
            .changed_files
            .iter()
            .any(|f| f.path == "blob.bin" && f.status_code == "B"));
        assert_eq!(by_summary["merge side"].parent_ids.len(), 2);
        let empty = &by_summary["nothing changed"];
        assert!(empty.changed_files.is_empty());
        let value = serde_json::to_value(empty).unwrap();
        assert!(
            value.get("numstat_truncation_reason").is_none(),
            "absent, not null, when git was read whole: {value}"
        );
    }

    /// Output past the byte budget is a flagged prefix, never a short list
    /// passing for the whole commit: no half record survives, the count is not
    /// invented, and the cut answer is not kept.
    #[test]
    fn oversized_numstat_is_flagged_and_never_cached() {
        eager_unhurried(|| {
            let (_dir, repo, head) = repo_with_commit_of(200);
            let path = repo.to_string_lossy().into_owned();
            let cap = 2048;
            let details = GitReader::commit_details_capped(&path, &head, cap).expect("cut details");
            let reason = details
                .numstat_truncation_reason
                .as_deref()
                .expect("a cut stream says so");
            assert!(reason.starts_with("git output "), "{reason}");
            assert!(details.files_list_truncated);
            assert_eq!(details.files_total_count, None, "a floor is not a count");
            assert!(!details.changed_files.is_empty());
            assert!(details.changed_files.len() < 200, "the stream was cut");
            for (n, file) in details.changed_files.iter().enumerate() {
                assert_eq!(file.path, format!("file-{n:04}.txt"), "only whole records");
                assert_eq!((file.additions, file.deletions), (1, 0));
            }
            assert_eq!(details.total_additions, details.changed_files.len());
            assert_eq!(details.summary, "touch files");

            let before = crate::engine::process::spawn_log::spawns_in(&repo).len();
            GitReader::commit_details_capped(&path, &head, cap).expect("cut again");
            assert_eq!(
                spawned_since(&repo, before).len(),
                1,
                "a cut answer is read again, not served"
            );
            let whole = GitReader::get_commit_details(&path, &head).expect("whole");
            assert_eq!(whole.changed_files.len(), 200);
            assert!(whole.numstat_truncation_reason.is_none());
        });
    }

    #[test]
    fn a_cut_stream_drops_the_record_it_ended_inside() {
        let stream = "1\t0\ta.txt\x002\t1\t\0old name\0new name\x003\t3\tb";
        assert_eq!(
            drop_partial_numstat_tail(stream),
            "1\t0\ta.txt\x002\t1\t\0old name\0new name\0"
        );
        let renaming = "1\t0\ta.txt\x002\t1\t\0old name\0";
        assert_eq!(drop_partial_numstat_tail(renaming), "1\t0\ta.txt\0");
        assert_eq!(drop_partial_numstat_tail("4\t"), "");
        assert_eq!(drop_partial_numstat_tail(""), "");
    }

    #[test]
    fn metadata_cut_before_the_body_is_an_error_that_names_the_cut() {
        let cut = Incomplete::OverCap(1024);
        let err = parse_commit_show("abc\0def\0", Some(&cut)).unwrap_err();
        assert!(err.contains("cut short"), "{err}", err = err.message());
        assert!(err.contains("exceeded"), "{err}", err = err.message());
        assert_eq!(
            parse_commit_show("abc\0def\0", None).unwrap_err(),
            "Failed to parse commit metadata format"
        );
    }

    #[test]
    fn config_listings_parse_last_value_wins_and_valueless_keys() {
        let parsed = parse_config_list("core.bare\nfalse\0checkout.defaultremote\na\0checkout.defaultremote\nb\0flag.only\0remote.a.b.c.url\nx\0");
        assert_eq!(parsed["checkout.defaultremote"], "b");
        assert_eq!(parsed["flag.only"], "");
        assert_eq!(configured_remotes(&parsed), vec!["a.b.c".to_string()]);
    }

    fn head_of(dir: &Path) -> String {
        git_text(dir, &["rev-parse", "HEAD"])
            .unwrap()
            .trim()
            .to_string()
    }

    fn system_now() -> i64 {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_secs() as i64
    }

    /// [`GitReader::dora_report_scanning`] at the real clock on the git this
    /// machine has, for the tests whose commits are made "now".
    fn dora_scanning(
        path: &str,
        window: Option<u32>,
        cap: usize,
    ) -> Result<DoraReport, CommandError> {
        GitReader::dora_report_scanning(path, window, cap, system_now(), DateWalk::from_preflight())
    }

    /// The pulse row for `sha`.
    #[cfg(unix)]
    fn signature_of(report: &PulseReport, sha: &str) -> CommitSignature {
        report
            .commits
            .iter()
            .find(|c| c.sha == sha)
            .unwrap_or_else(|| panic!("{sha} is not in the report"))
            .signature
    }

    /// Every way a commit can carry (or not carry) a signature header, on one
    /// history, with a signing program that counts and fails when started.
    #[cfg(unix)]
    #[test]
    fn pulse_report_labels_signature_presence_and_never_starts_a_verifier() {
        use crate::test_support::{
            counting_verifier, fake_signature_header as sig, raw_commit, use_verifier,
            verifier_spawns,
        };
        let dir = init_repo_with_remotes(&[], "main");
        let path = dir.path();
        let (stub, script) = counting_verifier("exit 2");
        use_verifier(path, &script);
        let base = head_of(path);

        let pgp = raw_commit(
            path,
            &[&base],
            &sig("gpgsig", "PGP SIGNATURE"),
            "pgp",
            1_700_000_001,
        );
        let ssh = raw_commit(
            path,
            &[&pgp],
            &sig("gpgsig", "SSH SIGNATURE"),
            "ssh",
            1_700_000_002,
        );
        let x509 = raw_commit(
            path,
            &[&ssh],
            &sig("gpgsig", "SIGNED MESSAGE"),
            "x509",
            1_700_000_003,
        );
        let other = raw_commit(
            path,
            &[&x509],
            &sig("gpgsig", "SOMETHING ELSE"),
            "other",
            1_700_000_004,
        );
        let sha256 = raw_commit(
            path,
            &[&other],
            &sig("gpgsig-sha256", "PGP SIGNATURE"),
            "sha256",
            1_700_000_005,
        );
        let unsigned = raw_commit(path, &[&sha256], "", "unsigned", 1_700_000_006);
        // A merge of a signed tag carries the tag's signature as `mergetag`,
        // which does not make the merge commit itself signed.
        let side = raw_commit(path, &[&base], "", "side", 1_700_000_007);
        let mergetag = "mergetag object 0000000000000000000000000000000000000000\n type commit\n tag v1\n tagger T <t@test.local> 1 +0000\n \n tag message\n -----BEGIN PGP SIGNATURE-----\n \n c2ln\n -----END PGP SIGNATURE-----\n";
        let tag_merge = raw_commit(
            path,
            &[&unsigned, &side],
            mergetag,
            "tag merge",
            1_700_000_008,
        );
        let side2 = raw_commit(path, &[&base], "", "side two", 1_700_000_009);
        let signed_merge = raw_commit(
            path,
            &[&tag_merge, &side2],
            &format!("{mergetag}{}", sig("gpgsig", "SSH SIGNATURE")),
            "signed merge",
            1_700_000_010,
        );
        git_in(path, &["update-ref", "refs/heads/main", &signed_merge]);

        let report = GitReader::pulse_report(path.to_str().unwrap(), None).unwrap();
        assert_eq!(report.commits.len(), 11);
        for (sha, expected) in [
            (&base, CommitSignature::None),
            (&pgp, CommitSignature::Pgp),
            (&ssh, CommitSignature::Ssh),
            (&x509, CommitSignature::X509),
            (&other, CommitSignature::Other),
            // A `gpgsig-sha256` header in a SHA-1 repository is an unknown header to
            // git, which does not verify it, so it is not signed here either.
            (&sha256, CommitSignature::None),
            (&unsigned, CommitSignature::None),
            (&tag_merge, CommitSignature::None),
            (&signed_merge, CommitSignature::Ssh),
        ] {
            assert_eq!(signature_of(&report, sha), expected, "{sha}");
        }
        assert_eq!(
            verifier_spawns(&stub),
            0,
            "a bulk walk must not start any signing program"
        );
    }

    /// The log and the header read are two walks over refs that can move
    /// between them: a row the header read missed is `Unknown` (never `None`),
    /// and a header entry for a commit the log did not return is ignored.
    #[test]
    fn a_pulse_row_the_header_read_missed_is_unknown_and_extra_entries_are_ignored() {
        let row = |sha: &str| PulseCommitSummary {
            sha: sha.to_string(),
            parents: Vec::new(),
            timestamp: 0,
            summary: String::new(),
            author_name: String::new(),
            author_email: String::new(),
            signature: CommitSignature::Unknown,
            additions: 0,
            deletions: 0,
            files_changed: 0,
            is_merge: false,
            is_revert: false,
            co_authors: Vec::new(),
            binary_files: 0,
        };
        let mut commits = vec![row("aaa"), row("bbb"), row("ccc")];
        let found = HashMap::from([
            ("aaa".to_string(), CommitSignature::Ssh),
            ("ccc".to_string(), CommitSignature::None),
            // The refs moved: the header read saw a commit the log did not.
            ("zzz".to_string(), CommitSignature::Pgp),
        ]);
        apply_signatures(&mut commits, found);
        let kinds: Vec<_> = commits.iter().map(|c| c.signature).collect();
        assert_eq!(
            kinds,
            vec![
                CommitSignature::Ssh,
                CommitSignature::Unknown,
                CommitSignature::None
            ]
        );
        assert_eq!(commits.len(), 3, "an extra header entry adds no row");
    }

    /// The pulse walk's own git processes: the log, and one header read for
    /// every signature however many commits are signed.
    #[test]
    fn pulse_report_reads_every_signature_in_one_header_read() {
        use crate::test_support::{fake_signature_header as sig, raw_commit};
        let dir = init_repo_with_remotes(&[], "main");
        let path = dir.path();
        let mut parent = head_of(path);
        for n in 0..30 {
            parent = raw_commit(
                path,
                &[&parent],
                &sig("gpgsig", "PGP SIGNATURE"),
                &format!("c{n}"),
                1_700_000_000 + n,
            );
        }
        git_in(path, &["update-ref", "refs/heads/main", &parent]);
        let root = path.canonicalize().unwrap();
        let before = process::spawn_log::spawns_in(&root).len();
        let report = GitReader::pulse_report(path.to_str().unwrap(), None).unwrap();
        let used = process::spawn_log::spawns_in(&root)[before..].to_vec();
        assert_eq!(report.commits.len(), 31);
        assert!(
            report
                .commits
                .iter()
                .filter(|c| c.signature.is_signed())
                .count()
                == 30
        );
        let header_reads = used
            .iter()
            .filter(|argv| argv.iter().any(|a| a == "--header"))
            .count();
        assert_eq!(header_reads, 1, "{used:?}");
        assert!(
            used.iter().all(|argv| !argv.iter().any(|a| a == "--batch")),
            "no cat-file batch on the walk's critical path: {used:?}"
        );
        assert!(
            used.len() <= 3,
            "log, one header read and at most the mailmap probe: {used:?}"
        );
    }

    /// The first fact the design rests on: asking git for `%G?` of a commit
    /// with no signature starts no verifier, so the one-commit verify may ask
    /// about any commit and pays only for signed ones.
    #[cfg(unix)]
    #[test]
    fn git_asks_no_verifier_about_an_unsigned_commit() {
        use crate::test_support::{counting_verifier, use_verifier, verifier_spawns};
        let dir = init_repo_with_remotes(&[], "main");
        let (stub, script) = counting_verifier("exit 2");
        use_verifier(dir.path(), &script);
        // Built from parts so the source scan below does not mistake this pin
        // of git's behaviour for a format string the app runs.
        let format = format!("--format={}G?", '%');
        let out = git_text(
            dir.path(),
            &["log", "-1", "--no-walk", format.as_str(), "HEAD"],
        )
        .unwrap();
        assert_eq!(out.trim(), "N");
        assert_eq!(verifier_spawns(&stub), 0);
    }

    /// `src-tauri/src` files and their non-comment lines, for the source-scan
    /// tests below.
    fn source_lines() -> Vec<(String, usize, String)> {
        fn walk(dir: &Path, out: &mut Vec<std::path::PathBuf>) {
            for entry in std::fs::read_dir(dir).unwrap().flatten() {
                let path = entry.path();
                if path.is_dir() {
                    walk(&path, out);
                } else if path.extension().is_some_and(|ext| ext == "rs") {
                    out.push(path);
                }
            }
        }
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        let mut files = Vec::new();
        walk(&root, &mut files);
        let mut lines = Vec::new();
        for file in files {
            let text = std::fs::read_to_string(&file).unwrap();
            let name = file.strip_prefix(&root).unwrap().display().to_string();
            for (at, line) in text.lines().enumerate() {
                if !line.trim_start().starts_with("//") {
                    lines.push((name.clone(), at + 1, line.to_string()));
                }
            }
        }
        lines
    }

    /// Every `%G*` placeholder runs the signature verifier. The single place
    /// that may is the one-commit verify; a second one in a format string is
    /// a walk that costs seconds per signed commit.
    #[test]
    fn no_format_string_outside_the_one_commit_verify_runs_the_verifier() {
        let needle = format!("{}G", '%');
        let found: Vec<_> = source_lines()
            .into_iter()
            .filter(|(_, _, line)| line.contains(&needle))
            .collect();
        assert_eq!(found.len(), 1, "{found:?}");
        let (file, _, line) = &found[0];
        assert!(file.ends_with("commit_signature.rs"), "{found:?}");
        assert!(line.contains("--format="), "{found:?}");
    }

    /// Plain `--since` ends a walk at the first old committer date. Both DORA
    /// reads, and anything added later, take a date bound that filters instead.
    #[test]
    fn no_git_argument_bounds_a_walk_with_plain_since() {
        let needle = format!("--since{}", '=');
        let found: Vec<_> = source_lines()
            .into_iter()
            .filter(|(_, _, line)| line.contains(&needle))
            .collect();
        assert!(found.is_empty(), "{found:?}");
    }

    /// The fixture of `insights`' regression for the same defect: one commit
    /// with a committer date 200 days old sits among in-window commits.
    fn inverted_date_repo(anchor: i64) -> tempfile::TempDir {
        let dir = tempfile::TempDir::new().unwrap();
        git_in(dir.path(), &["init", "-b", "main"]);
        for (message, age) in [
            ("d40", 40 * 86_400),
            ("inverted", 200 * 86_400),
            ("d30", 30 * 86_400),
            ("d3", 3 * 86_400),
            ("today", 100),
        ] {
            crate::test_support::commit_at(dir.path(), message, anchor - age, "one@example.com");
        }
        dir
    }

    #[test]
    fn dora_counts_every_in_window_commit_behind_an_inverted_date_on_both_walks() {
        let anchor = 1_800_000_000i64;
        let dir = inverted_date_repo(anchor);
        let path = dir.path().to_str().unwrap();
        for walk in [DateWalk::SinceAsFilter, DateWalk::CountBounded] {
            let report =
                GitReader::dora_report_scanning(path, Some(90), 4_096, anchor, walk).unwrap();
            assert_eq!(report.cfr_sample_commits, 4, "{walk:?}");
            assert!(!report.commit_scan_truncated, "{walk:?}");
            assert_eq!(report.commit_scan_window_commits, None, "{walk:?}");
        }
    }

    #[test]
    fn dora_cap_below_the_window_is_truncated_with_the_true_count_where_one_is_known() {
        let anchor = 1_800_000_000i64;
        let dir = inverted_date_repo(anchor);
        let path = dir.path().to_str().unwrap();
        let filtered =
            GitReader::dora_report_scanning(path, Some(90), 2, anchor, DateWalk::SinceAsFilter)
                .unwrap();
        assert_eq!(filtered.cfr_sample_commits, 2);
        assert!(filtered.commit_scan_truncated);
        assert_eq!(
            filtered.commit_scan_window_commits,
            Some(4),
            "the window's true size, past the inverted commit"
        );
        let bounded =
            GitReader::dora_report_scanning(path, Some(90), 2, anchor, DateWalk::CountBounded)
                .unwrap();
        assert_eq!(bounded.cfr_sample_commits, 2);
        assert!(bounded.commit_scan_truncated);
        assert_eq!(
            bounded.commit_scan_window_commits, None,
            "a count-bounded walk does not know the window's size and says so"
        );
    }

    /// At exactly the cap, neither walk claims the window was cut. The cap
    /// counts what each walk reads: in-window commits for the filtered walk
    /// (4), every commit it passes for the count-bounded one (5, the inverted
    /// commit among them), so each is given the cap that is exactly full.
    #[test]
    fn dora_does_not_claim_truncation_when_the_cap_equals_the_window() {
        let anchor = 1_800_000_000i64;
        let dir = inverted_date_repo(anchor);
        let path = dir.path().to_str().unwrap();
        for (walk, cap) in [(DateWalk::SinceAsFilter, 4), (DateWalk::CountBounded, 5)] {
            let report =
                GitReader::dora_report_scanning(path, Some(90), cap, anchor, walk).unwrap();
            assert_eq!(report.cfr_sample_commits, 4, "{walk:?}");
            assert!(!report.commit_scan_truncated, "{walk:?}");
        }
    }

    /// A committer date in the future is inside any window ending at "now" on
    /// both walks, so the two cannot disagree about it.
    #[test]
    fn both_dora_walks_count_a_commit_dated_in_the_future() {
        let anchor = 1_800_000_000i64;
        let dir = tempfile::TempDir::new().unwrap();
        git_in(dir.path(), &["init", "-b", "main"]);
        crate::test_support::commit_at(dir.path(), "past", anchor - 86_400, "a@example.com");
        crate::test_support::commit_at(dir.path(), "future", anchor + 30 * 86_400, "a@example.com");
        let path = dir.path().to_str().unwrap();
        for walk in [DateWalk::SinceAsFilter, DateWalk::CountBounded] {
            let report =
                GitReader::dora_report_scanning(path, Some(90), 4_096, anchor, walk).unwrap();
            assert_eq!(report.cfr_sample_commits, 2, "{walk:?}");
        }
    }

    /// The third fact the design rests on: `--since-as-filter` takes a bare
    /// epoch, which is what lets the walk and the tag window share one clock.
    #[test]
    fn since_as_filter_accepts_a_bare_epoch() {
        let anchor = 1_800_000_000i64;
        let dir = inverted_date_repo(anchor);
        let since = format!("--since-as-filter={}", anchor - 90 * 86_400);
        let counted = git_text(dir.path(), &["rev-list", "--count", &since, "HEAD"]).unwrap();
        assert_eq!(counted.trim(), "4");
    }

    // ------------------------------------------------------------------
    // Adversarial DORA cases (CARD 16): inputs chosen to break the two walks,
    // each pinning the behavior that held or the fix that closed the break.
    // ------------------------------------------------------------------

    const ADV_DAY: i64 = 86_400;
    const ADV_ANCHOR: i64 = 1_800_000_000;
    const ADV_WALKS: [DateWalk; 2] = [DateWalk::SinceAsFilter, DateWalk::CountBounded];

    /// A linear history, oldest first, one commit per committer date.
    fn adv_repo_with_dates(dates: &[i64]) -> tempfile::TempDir {
        let dir = tempfile::TempDir::new().unwrap();
        git_in(dir.path(), &["init", "-b", "main"]);
        for (n, date) in dates.iter().enumerate() {
            crate::test_support::commit_at(dir.path(), &format!("c{n}"), *date, "a@example.com");
        }
        dir
    }

    fn adv_scan(
        dir: &tempfile::TempDir,
        window: Option<u32>,
        cap: usize,
        now: i64,
        walk: DateWalk,
    ) -> DoraReport {
        GitReader::dora_report_scanning(dir.path().to_str().unwrap(), window, cap, now, walk)
            .unwrap()
    }

    /// A window of 0 days is clamped to 7 and a huge one to 365, the same on
    /// both walks, with the cutoffs landing where the clamp says.
    #[test]
    fn dora_window_zero_and_huge_clamp_identically_on_both_walks() {
        let dir = adv_repo_with_dates(&[
            ADV_ANCHOR - 366 * ADV_DAY,
            ADV_ANCHOR - 364 * ADV_DAY,
            ADV_ANCHOR - 8 * ADV_DAY,
            ADV_ANCHOR - 6 * ADV_DAY,
        ]);
        for walk in ADV_WALKS {
            let zero = adv_scan(&dir, Some(0), 4_096, ADV_ANCHOR, walk);
            assert_eq!(zero.cfr_sample_commits, 1, "0 days reads as 7: {walk:?}");
            let huge = adv_scan(&dir, Some(u32::MAX), 4_096, ADV_ANCHOR, walk);
            assert_eq!(
                huge.cfr_sample_commits, 3,
                "u32::MAX reads as 365: {walk:?}"
            );
            let none = adv_scan(&dir, None, 4_096, ADV_ANCHOR, walk);
            assert_eq!(none.cfr_sample_commits, 2, "default 90 days: {walk:?}");
        }
    }

    /// A commit exactly at the cutoff second is inside, one second older is
    /// outside, on both walks, so the two can never disagree about it.
    #[test]
    fn dora_cutoff_second_is_inclusive_and_identical_on_both_walks() {
        let since = ADV_ANCHOR - 90 * ADV_DAY;
        let dir = adv_repo_with_dates(&[since - 1, since, since + 1]);
        for walk in ADV_WALKS {
            let report = adv_scan(&dir, Some(90), 4_096, ADV_ANCHOR, walk);
            assert_eq!(report.cfr_sample_commits, 2, "{walk:?}");
        }
    }

    #[test]
    fn dora_on_an_unborn_head_is_an_empty_answer_on_both_walks() {
        let dir = tempfile::TempDir::new().unwrap();
        git_in(dir.path(), &["init", "-b", "main"]);
        for walk in ADV_WALKS {
            let report = adv_scan(&dir, Some(90), 4_096, ADV_ANCHOR, walk);
            assert_eq!(report.cfr_sample_commits, 0, "{walk:?}");
            assert!(!report.commit_scan_truncated, "{walk:?}");
        }
    }

    /// A repository whose checked-out branch ref file holds garbage: HEAD names
    /// a ref that exists but cannot be read, which git words much like an
    /// unborn branch.
    fn damaged_branch_repo() -> tempfile::TempDir {
        let dir = adv_repo_with_dates(&[ADV_ANCHOR - ADV_DAY]);
        let target = git_text(dir.path(), &["symbolic-ref", "HEAD"]).unwrap();
        std::fs::write(dir.path().join(".git").join(target.trim()), "garbage\n").unwrap();
        dir
    }

    #[test]
    fn dora_and_pulse_on_a_damaged_branch_ref_are_errors_not_empty_reports() {
        let dir = damaged_branch_repo();
        let path = dir.path().to_str().unwrap();
        for walk in ADV_WALKS {
            let dora = GitReader::dora_report_scanning(path, Some(90), 4_096, ADV_ANCHOR, walk);
            assert!(
                dora.is_err(),
                "{walk:?}: an empty DORA report for a broken ref"
            );
        }
        let pulse = GitReader::pulse_report(path, None);
        assert!(pulse.is_err(), "an empty pulse report for a broken ref");
        let knowledge = GitReader::knowledge_report(path, None);
        assert!(
            knowledge.is_err(),
            "an empty knowledge report for a broken ref"
        );
    }

    #[test]
    fn dora_on_a_branch_pointing_at_a_missing_ref_is_still_an_empty_answer() {
        let dir = tempfile::TempDir::new().unwrap();
        git_in(dir.path(), &["init", "-b", "main"]);
        let path = dir.path().to_str().unwrap();
        assert!(GitReader::pulse_report(path, None)
            .unwrap()
            .commits
            .is_empty());
        assert!(GitReader::dora_report(path, Some(90)).is_ok());
    }

    #[test]
    fn dora_on_a_shallow_clone_counts_what_is_there_on_both_walks() {
        let source = adv_repo_with_dates(&[
            ADV_ANCHOR - 30 * ADV_DAY,
            ADV_ANCHOR - 20 * ADV_DAY,
            ADV_ANCHOR - 10 * ADV_DAY,
        ]);
        let parent = tempfile::TempDir::new().unwrap();
        git_in(
            parent.path(),
            &[
                "clone",
                "--depth",
                "1",
                &format!("file://{}", source.path().display()),
                "shallow",
            ],
        );
        let shallow = parent.path().join("shallow");
        crate::test_support::trust_repo(&shallow);
        assert!(
            shallow.join(".git/shallow").is_file(),
            "fixture: a shallow clone"
        );
        for walk in ADV_WALKS {
            let report = GitReader::dora_report_scanning(
                shallow.to_str().unwrap(),
                Some(90),
                4_096,
                ADV_ANCHOR,
                walk,
            )
            .unwrap();
            assert_eq!(report.cfr_sample_commits, 1, "{walk:?}");
            assert!(!report.commit_scan_truncated, "{walk:?}");
        }
    }

    /// Cap 1 and cap 0 never panic and always claim the cut when in-window
    /// commits were left behind; the true count appears only where it is known.
    #[test]
    fn dora_caps_of_one_and_zero_report_a_cut_and_do_not_panic() {
        let dir = adv_repo_with_dates(&[
            ADV_ANCHOR - 40 * ADV_DAY,
            ADV_ANCHOR - 30 * ADV_DAY,
            ADV_ANCHOR - 3 * ADV_DAY,
            ADV_ANCHOR - 100,
        ]);
        for walk in ADV_WALKS {
            let one = adv_scan(&dir, Some(90), 1, ADV_ANCHOR, walk);
            assert_eq!(one.cfr_sample_commits, 1, "{walk:?}");
            assert!(one.commit_scan_truncated, "{walk:?}");
            let zero = adv_scan(&dir, Some(90), 0, ADV_ANCHOR, walk);
            assert_eq!(zero.cfr_sample_commits, 0, "{walk:?}");
            assert!(zero.commit_scan_truncated, "{walk:?}");
            let exact = adv_scan(&dir, Some(90), 4, ADV_ANCHOR, walk);
            assert!(
                !exact.commit_scan_truncated,
                "cap equal to the window: {walk:?}"
            );
        }
        let known = adv_scan(&dir, Some(90), 1, ADV_ANCHOR, DateWalk::SinceAsFilter);
        assert_eq!(known.commit_scan_window_commits, Some(4));
    }

    /// The fallback once judged truncation by the row just past the cap alone.
    /// When that row is the inverted-date commit (old), in-window commits behind
    /// it are unread, so any row past the cap is now reported as a cut window.
    #[test]
    fn the_count_bounded_walk_reports_a_cut_window_when_the_row_past_the_cap_is_inverted() {
        let anchor = ADV_ANCHOR;
        let dir = inverted_date_repo(anchor);
        // Walk order is today, d3, d30, inverted, d40: cap 3 leaves `inverted`
        // as the probe row and d40 (in the window) unread.
        let report = adv_scan(&dir, Some(90), 3, anchor, DateWalk::CountBounded);
        assert_eq!(report.cfr_sample_commits, 3);
        assert!(
            report.commit_scan_truncated,
            "d40 is in the window and was not read, but the report says the scan was complete"
        );
        // The filtered walk gets the same history right.
        let filtered = adv_scan(&dir, Some(90), 3, anchor, DateWalk::SinceAsFilter);
        assert!(filtered.commit_scan_truncated);
    }

    /// `now` close to the epoch makes the cutoff negative: both walks must
    /// still accept the flag and count the same commits.
    #[test]
    fn dora_with_a_negative_cutoff_agrees_on_both_walks() {
        let dir = adv_repo_with_dates(&[ADV_ANCHOR - 2 * ADV_DAY, ADV_ANCHOR]);
        let counts: Vec<usize> = ADV_WALKS
            .iter()
            .map(|walk| adv_scan(&dir, Some(90), 4_096, 100, *walk).cfr_sample_commits)
            .collect();
        assert_eq!(counts, vec![2, 2], "{counts:?}");
    }

    /// Dates that make the committer clock jump back and forth: both walks see
    /// the same set.
    #[test]
    fn dora_zigzag_committer_dates_give_the_same_sample_on_both_walks() {
        let since = ADV_ANCHOR - 90 * ADV_DAY;
        let dates: Vec<i64> = (0..40)
            .map(|n| {
                if n % 2 == 0 {
                    since - 1 - n
                } else {
                    since + 1 + n
                }
            })
            .collect();
        let dir = adv_repo_with_dates(&dates);
        let samples: Vec<usize> = ADV_WALKS
            .iter()
            .map(|walk| adv_scan(&dir, Some(90), 4_096, ADV_ANCHOR, *walk).cfr_sample_commits)
            .collect();
        assert_eq!(samples, vec![20, 20], "{samples:?}");
    }

    // ---- CARD 20 adversarial review ------------------------------------

    fn adv_lookups(repo: &Path) -> usize {
        crate::engine::process::spawn_log::spawns_in(repo)
            .iter()
            .filter(|argv| argv.iter().any(|arg| arg == DEFAULT_BASE_MARKER))
            .count()
            + crate::engine::gix_refs::read_log::count_in(repo, DEFAULT_BASE_MARKER)
    }

    /// Attack 1: `include.path` is not stamped. The doc says the 60 s TTL
    /// bounds it, but a destructive caller's "uncached" compute_default_base
    /// reads `config --list` and HEAD through the ref cache too.
    #[test]
    fn include_file_change_is_seen_by_the_uncached_base_and_bounded_by_the_ttl_on_the_cached() {
        let _kept = ref_cache::retention();
        let dir = init_repo_with_remotes(&["origin", "upstream"], "main");
        let repo = dir.path().canonicalize().unwrap();
        git_in(&repo, &["branch", "develop"]);
        git_in(&repo, &["update-ref", "refs/remotes/origin/main", "HEAD"]);
        git_in(
            &repo,
            &["update-ref", "refs/remotes/upstream/develop", "HEAD"],
        );
        git_in(
            &repo,
            &[
                "symbolic-ref",
                "refs/remotes/origin/HEAD",
                "refs/remotes/origin/main",
            ],
        );
        git_in(
            &repo,
            &[
                "symbolic-ref",
                "refs/remotes/upstream/HEAD",
                "refs/remotes/upstream/develop",
            ],
        );
        let include = tempfile::TempDir::new().unwrap();
        let inc = include.path().join("inc.cfg");
        std::fs::write(&inc, "[checkout]\n\tdefaultRemote = origin\n").unwrap();
        git_in(&repo, &["config", "include.path", inc.to_str().unwrap()]);
        eager_unhurried(|| {
            assert_eq!(default_base(&repo).remote, "origin");
            assert_eq!(compute_default_base(&repo).remote, "origin");
            std::fs::write(&inc, "[checkout]\n\tdefaultRemote = upstream\n").unwrap();
            assert_eq!(
                compute_default_base(&repo).remote,
                "upstream",
                "compute_default_base ('uncached', used by the destructive merge) served the pre-include remote"
            );
            // Converted by ruling from "the cached path sees the include
            // change at once": no stamp covers an included file, so the
            // display path serves the kept answer until its 60 s TTL. That
            // admitted gap is documented at `default_base`; this pins it, and
            // the assertion above is what a destructive caller relies on.
            assert_eq!(
                default_base(&repo).remote,
                "origin",
                "the cached answer is bounded by the TTL, not by the include file"
            );
        });
    }

    /// Attack 1: set-head, local config, packed-refs rewrites and a deleted
    /// default are each seen while warm.
    #[test]
    fn adv_set_head_config_packed_and_delete_are_seen_while_warm() {
        let _kept = ref_cache::retention();
        let dir = init_repo_with_remotes(&["origin"], "main");
        let repo = dir.path().canonicalize().unwrap();
        git_in(&repo, &["branch", "develop"]);
        git_in(&repo, &["update-ref", "refs/remotes/origin/main", "HEAD"]);
        git_in(
            &repo,
            &["update-ref", "refs/remotes/origin/develop", "HEAD"],
        );
        eager_unhurried(|| {
            let name = |r: &Path| default_base(r).base.map(|(n, _)| n);
            git_in(&repo, &["remote", "set-head", "origin", "main"]);
            assert_eq!(name(&repo).as_deref(), Some("main"));
            git_in(&repo, &["remote", "set-head", "origin", "develop"]);
            assert_eq!(name(&repo).as_deref(), Some("develop"), "set-head not seen");
            // Packed only, then advanced through packed-refs alone.
            git_in(&repo, &["pack-refs", "--all"]);
            assert_eq!(name(&repo).as_deref(), Some("develop"));
            let moved = git_stdout(
                &repo,
                &["commit-tree", "HEAD^{tree}", "-p", "HEAD", "-m", "m"],
            );
            git_in(&repo, &["update-ref", "refs/heads/develop", &moved]);
            git_in(&repo, &["pack-refs", "--all"]);
            assert_eq!(
                default_base(&repo).base.map(|(_, o)| o),
                Some(moved.clone()),
                "packed-refs advance not seen"
            );
            git_in(&repo, &["branch", "-D", "develop"]);
            assert_eq!(
                default_base(&repo),
                compute_default_base(&repo),
                "delete while packed"
            );
            git_in(&repo, &["config", "checkout.defaultRemote", "nope"]);
            assert_eq!(
                default_base(&repo),
                compute_default_base(&repo),
                "config change"
            );
        });
    }

    /// Attack 1: two linked worktrees share a common dir but have private
    /// HEADs; the answer for one must not be served to the other.
    #[test]
    fn adv_linked_worktrees_do_not_share_an_answer() {
        let _kept = ref_cache::retention();
        let dir = init_repo_with_remotes(&["origin", "upstream"], "main");
        let repo = dir.path().canonicalize().unwrap();
        git_in(&repo, &["branch", "develop"]);
        git_in(&repo, &["update-ref", "refs/remotes/origin/main", "HEAD"]);
        git_in(
            &repo,
            &["update-ref", "refs/remotes/upstream/develop", "HEAD"],
        );
        git_in(
            &repo,
            &[
                "symbolic-ref",
                "refs/remotes/origin/HEAD",
                "refs/remotes/origin/main",
            ],
        );
        git_in(
            &repo,
            &[
                "symbolic-ref",
                "refs/remotes/upstream/HEAD",
                "refs/remotes/upstream/develop",
            ],
        );
        let parent = tempfile::TempDir::new().unwrap();
        let linked = parent.path().join("wt");
        git_in(
            &repo,
            &[
                "worktree",
                "add",
                "-q",
                "-b",
                "lane",
                linked.to_str().unwrap(),
            ],
        );
        crate::test_support::trust_repo(&linked);
        let linked = linked.canonicalize().unwrap();
        git_in(&repo, &["config", "branch.lane.remote", "upstream"]);
        eager_unhurried(|| {
            for _ in 0..2 {
                let a = default_base(&repo);
                let b = default_base(&linked);
                assert_eq!(a.remote, "origin");
                assert_eq!(
                    b.remote, "upstream",
                    "linked worktree got the primary's answer"
                );
                assert_eq!(a.base.as_ref().map(|x| x.0.as_str()), Some("main"));
                assert_eq!(b.base.as_ref().map(|x| x.0.as_str()), Some("develop"));
            }
            // Re-point the lane's upstream: only the linked answer moves.
            git_in(&repo, &["config", "branch.lane.remote", "origin"]);
            assert_eq!(default_base(&linked), compute_default_base(&linked));
            assert_eq!(default_base(&repo), compute_default_base(&repo));
        });
    }

    /// Attack 2: a refusal of any one of the lookups is never kept, and an
    /// unresolved default ("none") is not served once the default appears.
    #[test]
    fn adv_failed_lookups_and_none_are_not_kept() {
        let _kept = ref_cache::retention();
        for needle in ["symbolic-ref", "for-each-ref", "config"] {
            let dir = init_repo_with_remotes(&["origin"], "main");
            let repo = dir.path().canonicalize().unwrap();
            eager_unhurried(|| {
                let refused = crate::engine::process::with_forced_spawn_failure_of(needle, || {
                    default_base(&repo)
                });
                assert!(
                    refused.incomplete.is_some(),
                    "{needle}: refusal not reported: {refused:?}"
                );
                let after = default_base(&repo);
                assert!(after.incomplete.is_none(), "{needle}: {after:?}");
                assert_eq!(
                    after.base.as_ref().map(|b| b.0.as_str()),
                    Some("main"),
                    "{needle}: a refused answer was kept"
                );
            });
        }
        let dir = init_repo_with_remotes(&[], "feature");
        let repo = dir.path().canonicalize().unwrap();
        eager_unhurried(|| {
            assert_eq!(default_base(&repo).base, None);
            git_in(&repo, &["branch", "main"]);
            assert_eq!(
                default_base(&repo).base.map(|b| b.0),
                Some("main".to_string()),
                "a 'no default' answer outlived the default appearing"
            );
        });
    }

    /// Attack 2: many threads at once, each with no racy window: one lookup
    /// and one answer.
    #[test]
    fn adv_sixteen_threads_one_computation_no_torn_answer() {
        let _kept = ref_cache::retention();
        // The ref stamp reads `$HOME/.gitconfig`, so a neighbour rebinding HOME
        // mid-run would make a second thread recompute. The test thread holds
        // the environment lock across spawn and join; the sixteen never take it.
        let _stable_env = crate::test_support::env::env_serial();
        let dir = init_repo_with_remotes(&["origin"], "main");
        let repo = dir.path().canonicalize().unwrap();
        let expected = compute_default_base(&repo);
        let before = adv_lookups(&repo);
        let barrier = std::sync::Arc::new(std::sync::Barrier::new(16));
        let handles: Vec<_> = (0..16)
            .map(|_| {
                let repo = repo.clone();
                let barrier = std::sync::Arc::clone(&barrier);
                std::thread::spawn(move || {
                    barrier.wait();
                    // Not `eager_unhurried`: its environment lock would run
                    // the sixteen one after another, and the test is about
                    // what they do at once.
                    ref_cache::eager(|| unbounded(|| default_base(&repo)))
                })
            })
            .collect();
        for h in handles {
            assert_eq!(h.join().unwrap(), expected, "torn answer");
        }
        assert_eq!(adv_lookups(&repo) - before, 1, "more than one computation");
    }

    /// Attack 5, pinned by ruling as a characterisation (it was asserting one
    /// lookup): callers that arrive one after another inside the 3 s racy
    /// window after a write each recompute, because a stamp cannot tell two
    /// writes in one mtime tick apart and serving the last answer there is the
    /// staleness the ref cache exists to prevent. The cost is bounded by the
    /// number of calls, and every answer is correct.
    #[test]
    fn sequential_asks_on_a_just_written_repo_recompute_each_time_and_stay_correct() {
        let dir = init_repo_with_remotes(&["origin"], "main");
        let repo = dir.path().canonicalize().unwrap();
        let expected = compute_default_base(&repo);
        let before = adv_lookups(&repo);
        const CALLS: usize = 6;
        for _ in 0..CALLS {
            assert_eq!(default_base(&repo), expected);
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        let recomputed = adv_lookups(&repo) - before;
        assert!(
            (1..=CALLS).contains(&recomputed),
            "{recomputed} computations for {CALLS} sequential asks"
        );
    }

    // ---- adversarial tests for the one-path commit diff (bl/ccf03e33-adv) ----

    /// `(additions, deletions)` of every `diff --git` section of a patch, in
    /// order, counted only below the section's first hunk header so a header
    /// line can never be mistaken for a content line.
    fn adv_section_counts(patch: &str) -> Vec<(usize, usize)> {
        let mut out: Vec<(usize, usize)> = Vec::new();
        let mut in_hunk = false;
        for line in patch.split_inclusive('\n') {
            if line.starts_with("diff --git ") {
                out.push((0, 0));
                in_hunk = false;
            } else if line.starts_with("@@") {
                in_hunk = true;
            } else if in_hunk {
                if let Some(last) = out.last_mut() {
                    if line.starts_with('+') {
                        last.0 += 1;
                    } else if line.starts_with('-') {
                        last.1 += 1;
                    }
                }
            }
        }
        out
    }

    /// Every row the file list shows, opened one path at a time, must open one
    /// section with the list's counts, and the multiset of the whole commit's
    /// section counts must be the list's. Returns the problems found.
    fn adv_agreement_problems(path: &str, oid: &str) -> Vec<String> {
        let mut problems = Vec::new();
        let listed = GitReader::get_commit_files(path, oid).expect("list");
        let whole = GitReader::get_commit_diff(path, oid).expect("whole");
        let mut from_whole = adv_section_counts(&whole.text);
        let mut from_list: Vec<(usize, usize)> =
            listed.iter().map(|f| (f.additions, f.deletions)).collect();
        from_whole.sort_unstable();
        from_list.sort_unstable();
        if from_whole != from_list {
            problems.push(format!("whole {from_whole:?} vs list {from_list:?}"));
        }
        for row in &listed {
            let one = match GitReader::get_commit_file_diff(path, oid, &row.path) {
                Ok(one) => one,
                Err(err) => {
                    problems.push(format!("{:?}: error {err}", row.path, err = err.message()));
                    continue;
                }
            };
            let sections = adv_section_counts(&one.text);
            if sections != [(row.additions, row.deletions)] {
                problems.push(format!(
                    "{:?}: one-path sections {sections:?} (truncated {}) vs list ({}, {})\n{}",
                    row.path,
                    one.truncated,
                    row.additions,
                    row.deletions,
                    one.text
                        .lines()
                        .filter(|l| l.starts_with("diff --git")
                            || l.starts_with("copy ")
                            || l.starts_with("rename "))
                        .collect::<Vec<_>>()
                        .join("\n")
                ));
            }
        }
        problems
    }

    fn adv_tracked(dir: &Path) -> Vec<String> {
        let out = git_output(dir, &["ls-files", "-z"]);
        String::from_utf8_lossy(&out.stdout)
            .split('\0')
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .collect()
    }

    fn adv_commit(dir: &Path, msg: &str) {
        git_output(dir, &["add", "-A"]);
        git_output(dir, &["commit", "-q", "--allow-empty", "-m", msg]);
    }

    struct AdvRng(u64);
    impl AdvRng {
        fn below(&mut self, n: usize) -> usize {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            (self.0 % n as u64) as usize
        }
    }

    fn adv_body(family: usize, tweak: usize) -> String {
        let mut text = String::new();
        for i in 0..14 {
            if tweak > 0 && i == tweak % 14 {
                text.push_str(&format!("tweak {tweak}\n"));
            } else {
                text.push_str(&format!(
                    "family {family} line {i} with some padding text\n"
                ));
            }
        }
        text
    }

    /// The awkward names, less the ones this platform cannot hold.
    fn adv_names() -> Vec<&'static str> {
        ADV_NAMES_ALL
            .iter()
            .copied()
            .filter(|name| crate::test_support::platform_can_hold(name))
            .collect()
    }

    const ADV_NAMES_ALL: &[&str] = &[
        "a.txt",
        "b c.txt",
        "d b/e.txt",
        "rename to x.txt",
        "t\tab.txt",
        "q\"uote.txt",
        "back\\slash.txt",
        "caf\u{e9}.txt",
        "trail .txt",
        "\"lead.txt",
        "new\nline.txt",
        "copy to y.txt",
    ];

    fn adv_pick_new(rng: &mut AdvRng, taken: &[String]) -> String {
        let names = adv_names();
        loop {
            let dirs = ["", "pkg/", "pkg2/"];
            let name = format!(
                "{}{}",
                dirs[rng.below(dirs.len())],
                names[rng.below(names.len())]
            );
            if !taken.contains(&name) {
                return name;
            }
            if taken.len() > names.len() * 3 - 2 {
                return format!("overflow{}.txt", taken.len());
            }
        }
    }

    fn adv_write(dir: &Path, name: &str, body: &str) {
        let file = dir.join(name);
        if let Some(parent) = file.parent() {
            std::fs::create_dir_all(parent).unwrap();
        }
        std::fs::write(file, body).unwrap();
    }

    /// One random change to the working tree.
    fn adv_random_op(dir: &Path, rng: &mut AdvRng) {
        let tracked: Vec<String> = adv_tracked(dir)
            .into_iter()
            .filter(|name| dir.join(name).is_file())
            .collect();
        let existing = |rng: &mut AdvRng| tracked[rng.below(tracked.len())].clone();
        match if tracked.is_empty() { 0 } else { rng.below(8) } {
            0 => {
                let name = adv_pick_new(rng, &tracked);
                adv_write(dir, &name, &adv_body(rng.below(3), 0));
            }
            1 => {
                let name = existing(rng);
                adv_write(dir, &name, &adv_body(rng.below(3), 1 + rng.below(20)));
            }
            2 => {
                let name = existing(rng);
                std::fs::remove_file(dir.join(name)).unwrap();
            }
            3 | 4 => {
                let old = existing(rng);
                let new = adv_pick_new(rng, &tracked);
                adv_write(dir, &new, &std::fs::read_to_string(dir.join(&old)).unwrap());
                std::fs::remove_file(dir.join(&old)).unwrap();
                if rng.below(3) == 0 {
                    adv_write(dir, &new, &adv_body(rng.below(3), 1 + rng.below(20)));
                }
                if rng.below(4) == 0 {
                    // the old name comes back as another file
                    adv_write(dir, &old, &adv_body(rng.below(3), 7));
                }
            }
            5 => {
                let src = existing(rng);
                let copy = adv_pick_new(rng, &tracked);
                adv_write(
                    dir,
                    &copy,
                    &std::fs::read_to_string(dir.join(&src)).unwrap(),
                );
                if rng.below(2) == 0 {
                    adv_write(dir, &src, &adv_body(rng.below(3), 1 + rng.below(20)));
                }
            }
            6 if tracked.len() >= 2 => {
                let a = existing(rng);
                let b = existing(rng);
                if a != b {
                    let ta = std::fs::read_to_string(dir.join(&a)).unwrap();
                    let tb = std::fs::read_to_string(dir.join(&b)).unwrap();
                    std::fs::write(dir.join(&a), tb).unwrap();
                    std::fs::write(dir.join(&b), ta).unwrap();
                }
            }
            _ => {
                // move a whole directory
                let from = if rng.below(2) == 0 { "pkg" } else { "pkg2" };
                let to = if from == "pkg" { "pkg2" } else { "pkg" };
                if dir.join(from).is_dir() && !dir.join(to).exists() {
                    std::fs::rename(dir.join(from), dir.join(to)).unwrap();
                }
            }
        }
    }

    /// The seeded agreement oracle over renames, copies, edits, deletes, adds,
    /// swaps, directory moves and merges, with copy detection on or off.
    fn adv_run_oracle(seed: u64, copies: bool, steps: usize) -> Vec<String> {
        let dir = init_repo_with_remotes(&[], "main");
        let path = dir.path().to_str().unwrap();
        if copies {
            git_in(dir.path(), &["config", "diff.renames", "copies"]);
        }
        let mut rng = AdvRng(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1);
        for i in 0..6 {
            adv_write(
                dir.path(),
                &format!("{}seed{i}.txt", if i % 2 == 0 { "pkg/" } else { "" }),
                &adv_body(i % 3, 0),
            );
        }
        adv_commit(dir.path(), "seed files");
        for step in 0..steps {
            if rng.below(4) == 0 {
                let side = format!("side{step}");
                git_in(dir.path(), &["checkout", "-q", "-b", &side]);
                for _ in 0..1 + rng.below(2) {
                    adv_random_op(dir.path(), &mut rng);
                    adv_commit(dir.path(), "side");
                }
                git_in(dir.path(), &["checkout", "-q", "main"]);
                adv_random_op(dir.path(), &mut rng);
                adv_commit(dir.path(), "main");
                let merged = git_output(
                    dir.path(),
                    &["merge", "--no-ff", "-q", &side, "-m", "merge"],
                );
                if !merged.status.success() {
                    git_output(dir.path(), &["merge", "--abort"]);
                }
            } else {
                for _ in 0..1 + rng.below(2) {
                    adv_random_op(dir.path(), &mut rng);
                }
                adv_commit(dir.path(), "step");
            }
        }
        let revs = git_output(dir.path(), &["rev-list", "--all"]);
        let mut problems = Vec::new();
        for oid in String::from_utf8_lossy(&revs.stdout).lines() {
            for problem in adv_agreement_problems(path, oid) {
                problems.push(format!("seed {seed} copies {copies} {oid}: {problem}"));
            }
        }
        problems
    }

    #[test]
    fn adv_oracle_one_path_view_agrees_with_list_and_whole_commit() {
        let mut problems = Vec::new();
        for seed in 1..=14u64 {
            problems.extend(adv_run_oracle(seed, seed % 2 == 0, 14));
        }
        assert!(
            problems.is_empty(),
            "{} problems:\n{}",
            problems.len(),
            problems.join("\n")
        );
    }

    /// A name git C-quotes (a tab, a newline, a backslash, a double quote, a
    /// leading quote) must be read, not "kept": a kept unreadable section
    /// leaks into another file's view and a quoted request must still match.
    #[test]
    fn adv_keep_sections_under_reads_c_quoted_names() {
        let patch = "diff --git \"a/t\\tab.txt\" \"b/t\\tab.txt\"\nindex 1..2 100644\n--- \"a/t\\tab.txt\"\n+++ \"b/t\\tab.txt\"\n@@ -1 +1 @@\n-1\n+2\n\
diff --git a/other.txt b/other.txt\nnew file mode 100644\n--- /dev/null\n+++ b/other.txt\n@@ -0,0 +1 @@\n+x\n\
diff --git \"a/q\\\"uote.txt\" \"b/pkg/new\\nline.txt\"\nsimilarity index 90%\ncopy from \"q\\\"uote.txt\"\ncopy to \"pkg/new\\nline.txt\"\n@@ -1 +1 @@\n-1\n+2\n\
diff --git \"a/\\\"lead.txt\" \"b/\\\"lead.txt\"\nnew file mode 100644\nindex 0..1\n";
        let sections = |path: &str| {
            keep_sections_under(patch, path)
                .matches("diff --git")
                .count()
        };
        assert_eq!(sections("other.txt"), 1, "a quoted section leaked");
        assert_eq!(sections("t\tab.txt"), 1);
        assert_eq!(sections("pkg/new\nline.txt"), 1);
        assert_eq!(
            sections("pkg"),
            1,
            "a directory request leaks quoted sections"
        );
        assert_eq!(sections("\"lead.txt"), 1);
        assert_eq!(sections("nothing.txt"), 0);
    }

    /// A binary notice names two paths in one line; a directory called
    /// `z and b` must not make the file under it read as `y.bin`.
    #[test]
    fn adv_keep_sections_under_binary_notice_with_and_b_in_the_name() {
        let patch = "diff --git a/z and b/y.bin b/z and b/y.bin\nnew file mode 100644\nindex 0..1\nBinary files /dev/null and b/z and b/y.bin differ\n";
        assert_eq!(keep_sections_under(patch, "y.bin"), "", "misread as y.bin");
        assert_eq!(keep_sections_under(patch, "z and b/y.bin"), patch);
    }

    /// Every awkward name, as a rename target and as an edited copy source on
    /// a merge's second parent, must agree between list, whole and one path.
    #[test]
    fn adv_awkward_names_agree_as_rename_target_and_copy_source() {
        let mut problems = Vec::new();
        for name in adv_names() {
            let rename = init_repo_with_remotes(&[], "main");
            let path = rename.path().to_str().unwrap();
            let oid = merge_with_second_parent(
                rename.path(),
                &[("old.txt", EIGHT)],
                |d| {
                    adv_write(d, name, std::str::from_utf8(EIGHT).unwrap());
                    std::fs::remove_file(d.join("old.txt")).unwrap();
                    commit_all(d, "rename to the awkward name");
                },
                |_| {},
            );
            for p in adv_agreement_problems(path, &oid) {
                problems.push(format!("rename to {name:?}: {p}"));
            }

            let copy = init_repo_with_remotes(&[], "main");
            let path = copy.path().to_str().unwrap();
            git_in(copy.path(), &["config", "diff.renames", "copies"]);
            let oid = merge_with_second_parent(
                copy.path(),
                &[(name, EIGHT)],
                |d| {
                    adv_write(d, "a-copy.txt", std::str::from_utf8(EIGHT).unwrap());
                    adv_write(d, name, "l1\nCHANGED\nl3\nl4\nl5\nl6\nl7\nl8\n");
                    commit_all(d, "copy from the awkward name, which is also edited");
                },
                |_| {},
            );
            for p in adv_agreement_problems(path, &oid) {
                problems.push(format!("copy from {name:?}: {p}"));
            }
        }
        assert!(problems.is_empty(), "{}", problems.join("\n"));
    }

    /// `pkg` is not `pkg2`: each directory's request shows its own rows.
    #[test]
    fn adv_directory_request_does_not_take_a_prefix_sibling() {
        let dir = init_repo_with_remotes(&[], "main");
        let path = dir.path().to_str().unwrap();
        git_in(dir.path(), &["config", "diff.renames", "copies"]);
        let oid = merge_with_second_parent(
            dir.path(),
            &[("pkg/s.txt", EIGHT), ("pkg2/t.txt", EIGHT)],
            |d| {
                adv_write(d, "pkg2/s.txt", std::str::from_utf8(EIGHT).unwrap());
                adv_write(d, "pkg/s.txt", "l1\nEDIT\nl3\nl4\nl5\nl6\nl7\nl8\n");
                adv_write(d, "pkg/u.txt", "fresh\nfile\n");
                commit_all(d, "copy across siblings");
            },
            |_| {},
        );
        let two = GitReader::get_commit_file_diff(path, &oid, "pkg2").expect("pkg2");
        let sections = adv_section_counts(&two.text);
        assert_eq!(sections.len(), 1, "pkg2 request: {}", two.text);
        assert!(two.text.contains("copy from pkg/s.txt"), "{}", two.text);
        let one = GitReader::get_commit_file_diff(path, &oid, "pkg").expect("pkg");
        assert!(
            !one.text.contains("pkg2/"),
            "pkg request took pkg2: {}",
            one.text
        );
    }

    /// A directory rename of thousands of files requested as the directory:
    /// the pairing must not put every source on one command line.
    #[test]
    fn adv_directory_rename_of_thousands_of_files_opens() {
        let dir = init_repo_with_remotes(&[], "main");
        let path = dir.path().to_str().unwrap();
        // 200 bytes a name, as long as the path may be. Git for Windows refuses a
        // path past MAX_PATH (260) unless `core.longpaths` is set, and an `add`
        // that refuses leaves an empty commit, so there the name takes what the
        // temp directory leaves of 240.
        let name_len = if cfg!(windows) {
            240usize
                .saturating_sub(path.len() + "/pkg2/".len() + "00000.txt".len())
                .min(200)
        } else {
            200
        };
        let long = "n".repeat(name_len);
        for i in 0..6000 {
            adv_write(
                dir.path(),
                &format!("pkg/{long}{i:05}.txt"),
                &format!("file {i}\nbody\nbody\nbody\n"),
            );
        }
        adv_commit(dir.path(), "many files");
        std::fs::rename(dir.path().join("pkg"), dir.path().join("pkg2")).unwrap();
        adv_commit(dir.path(), "move the directory");
        let oid = rev_parse_at(dir.path(), "HEAD");
        let one = GitReader::get_commit_file_diff(path, &oid, "pkg2");
        let one = one
            .unwrap_or_else(|err| panic!("directory request failed: {err}", err = err.message()));
        assert_eq!(
            adv_section_counts(&one.text).len(),
            6000,
            "truncated {}",
            one.truncated
        );
    }

    /// A copy whose source is also rewritten by a huge edit that sorts first:
    /// the paired read runs out of budget inside the source's section, and the
    /// requested file must still open.
    #[test]
    fn adv_copy_whose_edited_source_eats_the_budget_still_opens() {
        let dir = init_repo_with_remotes(&[], "main");
        let path = dir.path().to_str().unwrap();
        git_in(dir.path(), &["config", "diff.renames", "copies"]);
        adv_write(dir.path(), "a.txt", std::str::from_utf8(EIGHT).unwrap());
        adv_commit(dir.path(), "base");
        let mut huge = String::from(std::str::from_utf8(EIGHT).unwrap());
        for i in 0..400_000 {
            huge.push_str(&format!("appended line number {i:08} padding padding\n"));
        }
        adv_write(dir.path(), "a.txt", &huge);
        adv_write(dir.path(), "z.txt", std::str::from_utf8(EIGHT).unwrap());
        adv_commit(dir.path(), "copy z from a while a grows enormous");
        let oid = rev_parse_at(dir.path(), "HEAD");
        let one = GitReader::get_commit_file_diff(path, &oid, "z.txt").expect("z");
        assert_eq!(
            adv_section_counts(&one.text).len(),
            1,
            "z.txt opened {} bytes, truncated {}",
            one.text.len(),
            one.truncated
        );
    }

    /// A rename on the second parent with edits on both sides, and an octopus
    /// merge with a rename on each of two side branches.
    #[test]
    fn adv_conflicting_edit_and_octopus_merges_agree() {
        let dir = init_repo_with_remotes(&[], "main");
        let path = dir.path().to_str().unwrap();
        let oid = merge_with_second_parent(
            dir.path(),
            &[("old.txt", EIGHT), ("c.txt", EIGHT)],
            |d| {
                git_in(d, &["mv", "old.txt", "new.txt"]);
                adv_write(d, "new.txt", "l1\nSIDE\nl3\nl4\nl5\nl6\nl7\nl8\n");
                commit_all(d, "rename and edit on the side");
            },
            |d| {
                adv_write(d, "old.txt", "l1\nl2\nl3\nl4\nl5\nl6\nl7\nMAIN\n");
            },
        );
        assert_eq!(
            adv_agreement_problems(path, &oid),
            Vec::<String>::new(),
            "rename + edits both sides"
        );
        assert_rename_pairs(path, &oid, "new.txt", "old.txt", "conflicting edits");

        git_in(dir.path(), &["checkout", "-q", "-b", "o1"]);
        git_in(dir.path(), &["mv", "c.txt", "d.txt"]);
        commit_all(dir.path(), "o1 renames c");
        git_in(dir.path(), &["checkout", "-q", "main"]);
        git_in(dir.path(), &["checkout", "-q", "-b", "o2"]);
        adv_write(dir.path(), "e.txt", std::str::from_utf8(EIGHT).unwrap());
        git_in(dir.path(), &["mv", "new.txt", "f.txt"]);
        commit_all(dir.path(), "o2 renames new and adds e");
        git_in(dir.path(), &["checkout", "-q", "main"]);
        adv_write(dir.path(), "m.txt", "m\n");
        commit_all(dir.path(), "main moves on");
        git_in(
            dir.path(),
            &["merge", "-q", "--no-ff", "o1", "o2", "-m", "octopus"],
        );
        let octo = rev_parse_at(dir.path(), "HEAD");
        assert_eq!(
            adv_agreement_problems(path, &octo),
            Vec::<String>::new(),
            "octopus"
        );
    }

    /// The viewer prints "This diff " before the reason, so a cut rename list
    /// must read as a sentence there, and must not replace a reason the read
    /// itself already gave.
    #[test]
    fn a_cut_rename_list_reason_reads_after_this_diff() {
        let whole = DiffPayload {
            text: "diff --git a/x b/x\n".to_string(),
            truncated: false,
            truncation_reason: None,
            secret_findings: Vec::new(),
            secret_findings_total: 0,
        };
        let marked = GitReader::note_pairing_list_cut(
            whole.clone(),
            Some(process::Incomplete::OverCap(4 * 1024 * 1024).describe()),
            PatchSource::Commit("abc"),
        );
        assert!(marked.truncated);
        let reason = marked.truncation_reason.unwrap();
        assert!(
            reason.starts_with("may show a renamed file as added: "),
            "This diff {reason}"
        );
        assert_eq!(marked.text, whole.text, "the text is untouched");
        let already = DiffPayload {
            truncated: true,
            truncation_reason: Some("could not be read to the end (eof)".to_string()),
            ..whole.clone()
        };
        let kept = GitReader::note_pairing_list_cut(
            already,
            Some("x".to_string()),
            PatchSource::Commit("abc"),
        );
        assert_eq!(
            kept.truncation_reason.as_deref(),
            Some("could not be read to the end (eof)")
        );
        let untouched =
            GitReader::note_pairing_list_cut(whole.clone(), None, PatchSource::Commit("abc"));
        assert_eq!(
            (
                untouched.text,
                untouched.truncated,
                untouched.truncation_reason
            ),
            (whole.text, false, None)
        );
    }

    /// A cut read reduced to a request: empty means "the cut hid it" (None),
    /// a file read whole stays whole, a directory or a cut inside the
    /// request's own section stays cut, and a cut pairing list marks the
    /// payload.
    #[test]
    fn adv_keep_payload_under_keeps_the_truncated_flag_honest() {
        let sec = |name: &str| {
            format!("diff --git a/{name} b/{name}\nnew file mode 100644\n--- /dev/null\n+++ b/{name}\n@@ -0,0 +1 @@\n+x\n")
        };
        let cut = |text: String| DiffPayload {
            text,
            truncated: true,
            truncation_reason: Some("exceeded 8 MB".into()),
            secret_findings: Vec::new(),
            secret_findings_total: 0,
        };
        // Cut inside another file before the request: nothing to show.
        assert!(keep_payload_under(cut(sec("a.txt")), "z.txt").is_none());
        // The request's own section precedes the cut inside a source: whole.
        let whole = keep_payload_under(cut(format!("{}{}", sec("a.txt"), sec("b.txt"))), "a.txt")
            .expect("kept");
        assert!(
            !whole.truncated && whole.truncation_reason.is_none(),
            "{whole:?}"
        );
        // The cut is inside the request itself: still cut.
        let inside =
            keep_payload_under(cut(format!("{}{}", sec("b.txt"), sec("pkg/a.txt"))), "pkg")
                .expect("kept");
        assert!(inside.truncated, "{inside:?}");
        // A directory's later files may be past the cut: still cut.
        let dir = keep_payload_under(cut(format!("{}{}", sec("pkg/a.txt"), sec("zz.txt"))), "pkg")
            .expect("kept");
        assert!(dir.truncated, "{dir:?}");
        let marked = GitReader::note_pairing_list_cut(
            DiffPayload {
                text: String::new(),
                truncated: false,
                truncation_reason: None,
                secret_findings: Vec::new(),
                secret_findings_total: 0,
            },
            Some("exceeded 4 MB".into()),
            PatchSource::Commit("abc"),
        );
        assert!(
            marked.truncated && marked.truncation_reason.is_some(),
            "{marked:?}"
        );
        // A comparison's cut names the comparison, not "the commit".
        let compared = GitReader::note_pairing_list_cut(
            DiffPayload {
                text: String::new(),
                truncated: false,
                truncation_reason: None,
                secret_findings: Vec::new(),
                secret_findings_total: 0,
            },
            Some("exceeded 4 MB".into()),
            PatchSource::Between {
                from: "abc",
                to: "def",
                mode: CompareMode::TwoDot,
            },
        );
        assert!(
            compared
                .truncation_reason
                .as_deref()
                .is_some_and(|r| r.contains("the comparison's list")),
            "{compared:?}"
        );
    }

    /// An evil merge: a rename that exists only in the merge commit's own
    /// content change (committed with `--amend` after a clean merge).
    #[test]
    fn adv_evil_merge_rename_agrees() {
        let dir = init_repo_with_remotes(&[], "main");
        let path = dir.path().to_str().unwrap();
        merge_with_second_parent(
            dir.path(),
            &[("keep.txt", EIGHT), ("old.txt", EIGHT)],
            |d| {
                adv_write(d, "side.txt", "s\n");
                commit_all(d, "side");
            },
            |_| {},
        );
        git_in(dir.path(), &["mv", "old.txt", "evil.txt"]);
        git_in(dir.path(), &["add", "-A"]);
        git_in(dir.path(), &["commit", "-q", "--amend", "--no-edit"]);
        let oid = rev_parse_at(dir.path(), "HEAD");
        assert_eq!(
            adv_agreement_problems(path, &oid),
            Vec::<String>::new(),
            "evil merge"
        );
        assert_rename_pairs(path, &oid, "evil.txt", "old.txt", "evil merge");
    }

    /// A directory swapped for a link after a path was validated must not
    /// redirect the read: both readers open through a pinned, no-follow parent
    /// chain. (A check by name, then an open by name, followed the link.)
    #[cfg(unix)]
    mod swapped_parent_directory {
        use super::*;

        /// `<root>/a/f.txt` was validated; `a` is then replaced by a link to a
        /// directory outside holding its own `f.txt`.
        fn swapped() -> (tempfile::TempDir, tempfile::TempDir, PathBuf) {
            let root = tempfile::tempdir().unwrap();
            let outside = tempfile::tempdir().unwrap();
            let base = root.path().canonicalize().unwrap();
            std::fs::create_dir(base.join("a")).unwrap();
            std::fs::write(base.join("a/f.txt"), "inside").unwrap();
            std::fs::write(outside.path().join("f.txt"), "outside").unwrap();
            let validated = base.join("a/f.txt");
            assert_eq!(read_working_tree_file(&validated, 1024).unwrap(), b"inside");
            std::fs::rename(base.join("a"), base.join("a.parked")).unwrap();
            std::os::unix::fs::symlink(outside.path(), base.join("a")).unwrap();
            (root, outside, validated)
        }

        #[test]
        fn read_working_tree_file_refuses_a_link_swapped_into_the_parent_chain() {
            let (_root, _outside, validated) = swapped();
            let result = read_working_tree_file(&validated, 1024);
            assert!(result.is_err(), "read through a swapped link: {result:?}");
        }

        #[test]
        fn read_file_prefix_refuses_a_link_swapped_into_the_parent_chain() {
            let (_root, _outside, validated) = swapped();
            let result = read_file_prefix(&validated, 1024, 7);
            assert!(result.is_err(), "read through a swapped link: {result:?}");
        }
    }

    /// Adversarial review of the ownership sample (card 21, S4-09). Tests that
    /// pass pin behaviour the implementation got right; `#[ignore = "break: ..."]`
    /// tests are known breaks and fail when run with `--ignored`.
    mod adversarial_ownership {
        use super::*;
        use std::io::Write as _;

        fn commit_as(dir: &Path, message: &str, author: &str) {
            git_in(dir, &["add", "-A"]);
            git_in(dir, &["commit", "-m", message, "--author", author]);
        }

        fn write(dir: &Path, rel: &str, body: &str) {
            let path = dir.join(rel);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, body).unwrap();
        }

        fn lines(n: usize, tag: &str) -> String {
            (0..n).map(|l| format!("let {tag}_{l} = {l};\n")).collect()
        }

        /// One `git fast-import` stream of `commits` commits on main, each a
        /// list of (path, body), so a 5,000-commit history costs one spawn.
        fn fast_import(dir: &Path, commits: &[Vec<(String, String)>]) {
            let mut stream = String::new();
            for (n, files) in commits.iter().enumerate() {
                let msg = format!("c{n}");
                stream += &format!(
                    "commit refs/heads/main\ncommitter T <t@example.com> {} +0000\ndata {}\n{msg}\n",
                    1_700_000_000 + n,
                    msg.len()
                );
                if n == 0 {
                    stream += "from refs/heads/main^0\n";
                }
                for (path, body) in files {
                    stream += &format!("M 644 inline {path}\ndata {}\n{body}\n", body.len());
                }
            }
            let mut child = std::process::Command::new("git")
                .args(["fast-import", "--quiet"])
                .current_dir(dir)
                .stdin(std::process::Stdio::piped())
                .spawn_locked()
                .expect("spawn fast-import");
            child
                .stdin
                .take()
                .unwrap()
                .write_all(stream.as_bytes())
                .unwrap();
            assert!(child.wait().unwrap().success(), "fast-import failed");
            git_in(dir, &["reset", "-q", "--hard"]);
        }

        fn primary_emails(report: &KnowledgeReport) -> Vec<&str> {
            report
                .primary_authors
                .iter()
                .map(|a| a.author_email.as_str())
                .collect()
        }

        /// Paths with a newline, a tab, a space, a leading dash and non-ASCII
        /// survive `numstat -z` parsing, `ls-tree -z` and `blame HEAD --`, so
        /// the busiest of them make the sample and the report is complete.
        #[test]
        fn awkward_paths_are_ranked_blamed_and_kept() {
            let _kept = ref_cache::retention();
            eager_unhurried(|| {
                let dir = init_repo_with_remotes(&[], "main");
                for n in 0..130 {
                    write(dir.path(), &format!("src/c{n:03}.rs"), "fn cold() {}\n");
                }
                // Windows cannot hold the newline and tab names; the rest stay.
                let hot: Vec<&str> = [
                    "src/zz new\nline.rs",
                    "src/zz\ttab.rs",
                    "src/zz space name.rs",
                    "src/-zz dash.rs",
                    "src/zz \u{e9}.rs",
                ]
                .into_iter()
                .filter(|name| crate::test_support::platform_can_hold(name))
                .collect();
                for &name in &hot {
                    write(dir.path(), name, "fn hot() {}\n");
                }
                commit_as(dir.path(), "feat: seed", "A <a@example.com>");
                for round in 0..3 {
                    for &name in &hot {
                        write(dir.path(), name, &lines(60, &format!("r{round}")));
                    }
                    commit_as(dir.path(), "feat: churn", "A <a@example.com>");
                }
                let root = dir.path().canonicalize().unwrap();
                let path = root.to_str().unwrap();
                let report = GitReader::knowledge_report(path, None).expect("report");
                assert_eq!(report.candidate_files, 130 + hot.len());
                assert_eq!(report.scanned_files, 128, "{report:?}");
                assert_eq!(
                    report.scanned_lines,
                    hot.len() * 60 + (128 - hot.len()),
                    "every awkward hot path is sampled: {report:?}"
                );
                let cold = blame_spawns(&root);
                GitReader::knowledge_report(path, None).expect("second");
                assert_eq!(blame_spawns(&root), cold, "a clean report is kept");
            });
        }

        /// The bound the kept-report tests no longer race: a report that ran
        /// past its deadline is partial, says so, and is measured again; the
        /// complete one after it is kept.
        #[test]
        fn a_report_past_its_deadline_is_partial_and_not_kept() {
            let _kept = ref_cache::retention();
            eager_unhurried(|| {
                let dir = init_repo_with_remotes(&[], "main");
                for n in 0..5 {
                    write(dir.path(), &format!("src/f{n}.rs"), "fn f() {}\n");
                }
                commit_as(dir.path(), "feat: seed", "A <a@example.com>");
                let root = dir.path().canonicalize().unwrap();
                let path = root.to_str().unwrap();
                let cut = with_deadline(Bound::Ownership, Duration::ZERO, || {
                    GitReader::knowledge_report(path, None).expect("cut")
                });
                assert!(cut.truncated, "{cut:?}");
                assert_eq!(cut.scanned_files, 0, "{cut:?}");
                let measured = GitReader::knowledge_report(path, None).expect("measured again");
                assert_eq!(measured.scanned_files, 5, "a partial report was served");
                let spawned = blame_spawns(&root);
                assert!(spawned >= 5, "{spawned} blames for 5 files");
                GitReader::knowledge_report(path, None).expect("kept");
                assert_eq!(blame_spawns(&root), spawned, "the complete report is kept");
            });
        }

        /// A file deleted at HEAD with the most churn in history is not in
        /// `ls-tree`, so it is neither sampled nor blamed, and no blame fails.
        #[test]
        fn a_deleted_high_churn_file_is_not_sampled_and_does_not_fail_blame() {
            let _kept = ref_cache::retention();
            eager_unhurried(|| {
                let dir = init_repo_with_remotes(&[], "main");
                for n in 0..130 {
                    write(dir.path(), &format!("src/c{n:03}.rs"), "fn cold() {}\n");
                }
                write(dir.path(), "src/gone.rs", "fn gone() {}\n");
                commit_as(dir.path(), "feat: seed", "A <a@example.com>");
                for round in 0..4 {
                    write(dir.path(), "src/gone.rs", &lines(200, &format!("r{round}")));
                    commit_as(dir.path(), "feat: churn", "A <a@example.com>");
                }
                git_in(dir.path(), &["rm", "-q", "src/gone.rs"]);
                commit_as(dir.path(), "chore: delete", "A <a@example.com>");
                let root = dir.path().canonicalize().unwrap();
                let path = root.to_str().unwrap();
                let report = GitReader::knowledge_report(path, None).expect("report");
                assert_eq!(report.candidate_files, 130);
                assert_eq!(report.scanned_files, 128);
                assert_eq!(report.scanned_lines, 128);
                let cold = blame_spawns(&root);
                assert_eq!(cold, 128);
                GitReader::knowledge_report(path, None).expect("second");
                assert_eq!(blame_spawns(&root), cold);
            });
        }

        /// Editing the uncommitted `.mailmap`, the content or the target of
        /// `mailmap.file`, or the blob `mailmap.blob` names is never answered
        /// from the report measured under the old map. Git itself reads the
        /// worktree `.mailmap` when blaming at an explicit revision.
        #[test]
        fn every_mailmap_input_invalidates_the_memo() {
            let _kept = ref_cache::retention();
            eager_unhurried(|| {
                let dir = init_repo_with_remotes(&[], "main");
                write(dir.path(), "code.rs", "fn a() {}\n");
                commit_as(dir.path(), "feat: code", "Old <old@example.com>");
                let root = dir.path().canonicalize().unwrap();
                let path = root.to_str().unwrap();
                let email = || {
                    let report = GitReader::knowledge_report(path, None).expect("report");
                    primary_emails(&report)[0].to_string()
                };
                let map = |to: &str| format!("N <{to}> <old@example.com>\n");

                assert_eq!(email(), "old@example.com");
                write(&root, ".mailmap", &map("tree1@example.com"));
                assert_eq!(email(), "tree1@example.com", "uncommitted .mailmap");
                write(&root, ".mailmap", &map("tree2@example.com"));
                assert_eq!(email(), "tree2@example.com", "edited .mailmap");
                std::fs::remove_file(root.join(".mailmap")).unwrap();
                assert_eq!(email(), "old@example.com", "deleted .mailmap");

                // Beside the repository, in a directory of its own: the
                // repository's parent is the shared temp directory, where two
                // runs of this test (two lanes' gates) overwrite each other's
                // fixed-name files and read the other's map.
                let side = tempfile::TempDir::new().unwrap();
                let (f1, f2) = (
                    side.path().join("f1.mailmap"),
                    side.path().join("f2.mailmap"),
                );
                std::fs::write(&f1, map("f1a@example.com")).unwrap();
                std::fs::write(&f2, map("f2@example.com")).unwrap();
                git_in(&root, &["config", "mailmap.file", f1.to_str().unwrap()]);
                assert_eq!(email(), "f1a@example.com", "mailmap.file");
                std::fs::write(&f1, map("f1b@example.com")).unwrap();
                assert_eq!(email(), "f1b@example.com", "mailmap.file content");
                git_in(&root, &["config", "mailmap.file", f2.to_str().unwrap()]);
                assert_eq!(email(), "f2@example.com", "mailmap.file retargeted");
                git_in(&root, &["config", "--unset", "mailmap.file"]);

                let blob = |to: &str| {
                    git_stdout_in_with_stdin(&root, &["hash-object", "-w", "--stdin"], &map(to))
                        .trim()
                        .to_string()
                };
                let (b1, b2) = (blob("b1@example.com"), blob("b2@example.com"));
                git_in(&root, &["update-ref", "refs/mm/blob", &b1]);
                git_in(&root, &["config", "mailmap.blob", "refs/mm/blob"]);
                assert_eq!(email(), "b1@example.com", "mailmap.blob");
                git_in(&root, &["update-ref", "refs/mm/blob", &b2]);
                assert_eq!(email(), "b2@example.com", "mailmap.blob ref moved");
            });
        }

        fn git_stdout_in_with_stdin(dir: &Path, args: &[&str], stdin: &str) -> String {
            let mut child = std::process::Command::new("git")
                .args(args)
                .current_dir(dir)
                .stdin(std::process::Stdio::piped())
                .stdout(std::process::Stdio::piped())
                .spawn_locked()
                .expect("spawn git");
            child
                .stdin
                .take()
                .unwrap()
                .write_all(stdin.as_bytes())
                .unwrap();
            let out = child.wait_with_output().unwrap();
            assert!(out.status.success());
            String::from_utf8(out.stdout).unwrap()
        }

        /// Two worktrees of one repository at the same HEAD with different
        /// uncommitted `.mailmap` files must not read each other's answer.
        #[test]
        fn two_worktrees_at_one_head_do_not_share_a_memo() {
            let _kept = ref_cache::retention();
            eager_unhurried(|| {
                let dir = init_repo_with_remotes(&[], "main");
                write(dir.path(), "code.rs", "fn a() {}\n");
                commit_as(dir.path(), "feat: code", "Old <old@example.com>");
                let main = dir.path().canonicalize().unwrap();
                let linked = main.parent().unwrap().join(format!(
                    "adv-wt-{}",
                    main.file_name().unwrap().to_string_lossy()
                ));
                git_in(
                    &main,
                    &[
                        "worktree",
                        "add",
                        "-q",
                        linked.to_str().unwrap(),
                        "-b",
                        "wt",
                    ],
                );
                crate::test_support::trust_repo(&linked);
                write(
                    &main,
                    ".mailmap",
                    "M <main@example.com> <old@example.com>\n",
                );
                write(
                    &linked,
                    ".mailmap",
                    "L <linked@example.com> <old@example.com>\n",
                );
                for _ in 0..2 {
                    let m = GitReader::knowledge_report(main.to_str().unwrap(), None).unwrap();
                    let l = GitReader::knowledge_report(linked.to_str().unwrap(), None).unwrap();
                    assert_eq!(primary_emails(&m), ["main@example.com"]);
                    assert_eq!(primary_emails(&l), ["linked@example.com"]);
                }
                git_in(
                    &main,
                    &["worktree", "remove", "--force", linked.to_str().unwrap()],
                );
            });
        }

        /// An unborn HEAD is an empty answer, and a shallow clone is blamed at
        /// its boundary without a failure.
        #[test]
        fn an_unborn_head_and_a_shallow_clone_are_answers() {
            let empty = tempfile::TempDir::new().unwrap();
            git_in(empty.path(), &["init", "-b", "main"]);
            let report =
                GitReader::knowledge_report(empty.path().to_str().unwrap(), None).expect("unborn");
            assert_eq!((report.candidate_files, report.areas_total), (0, 0));
            assert!(report.areas.is_empty() && !report.truncated);

            let src = init_repo_with_remotes(&[], "main");
            for n in 0..3 {
                write(src.path(), &format!("src/f{n}.rs"), &lines(n + 1, "x"));
                commit_as(src.path(), "feat: f", "A <a@example.com>");
            }
            let parent = tempfile::TempDir::new().unwrap();
            let url = format!("file://{}", src.path().canonicalize().unwrap().display());
            git_in(
                parent.path(),
                &["clone", "-q", "--depth", "1", &url, "shallow"],
            );
            let shallow = parent.path().join("shallow");
            crate::test_support::trust_repo(&shallow);
            let report =
                GitReader::knowledge_report(shallow.to_str().unwrap(), None).expect("shallow");
            assert_eq!(report.scanned_files, report.candidate_files, "{report:?}");
            assert_eq!(report.scanned_lines, 1 + 2 + 3);
        }

        /// A directory literally named `(root)` is a different area from the
        /// top-level files, which are labelled `(root)`.
        #[test]
        fn a_directory_named_root_is_not_the_root_area() {
            let sample = select_ownership_sample(
                vec!["(root)/a.rs".to_string(), "top.rs".to_string()],
                &HashMap::new(),
                8,
            );
            assert_eq!(sample.areas_total, 2, "{:?}", sample.areas);
        }

        /// More areas than the report carries rows for: the sample still takes
        /// one file per busiest area, and `areas_total` carries the real count.
        #[test]
        fn more_areas_than_rows_and_than_slots_stay_honest() {
            let mut churn = HashMap::new();
            let mut files = Vec::new();
            for n in 0..300 {
                let path = format!("a{n:03}/f.rs");
                churn.insert(path.clone(), 300 - n);
                files.push(path);
            }
            let sample = select_ownership_sample(files.clone(), &churn, 128);
            assert_eq!(sample.files.len(), 128);
            assert_eq!(sample.areas_total, 300);
            assert_eq!(sample.areas.len(), MAX_REPORTED_AREAS);
            assert_eq!(
                sample.areas.iter().filter(|a| a.sampled_files > 0).count(),
                128
            );
            // 10,000 files in one area and nine singletons: every area is seen.
            let mut big: Vec<String> = (0..10_000).map(|n| format!("big/f{n}.rs")).collect();
            big.extend((0..9).map(|n| format!("s{n}/one.rs")));
            let sample = select_ownership_sample(big, &HashMap::new(), 128);
            assert_eq!(sample.areas_total, 10);
            assert!(sample.areas.iter().all(|a| a.sampled_files >= 1));
            // Case-only differing names are two areas, as they are in the tree.
            let sample = select_ownership_sample(
                vec!["Docs/a.md".to_string(), "docs/a.md".to_string()],
                &HashMap::new(),
                8,
            );
            assert_eq!(sample.areas_total, 2);
        }

        /// A tab-bearing name that itself looks like a numstat header, as the
        /// new path of a rename, must not be taken for the next record.
        #[test]
        fn a_rename_to_a_header_shaped_name_is_a_rename() {
            let files = parse_numstat_files("0\t0\t\0old.txt\x001\t2\tx.txt\0");
            assert_eq!(files.len(), 1, "{files:?}");
            assert_eq!(files[0].path, "1\t2\tx.txt");
        }

        /// `git log --numstat` follows a rename, but counts it only under the
        /// new name for the rename commit, so a heavily churned file that was
        /// moved ranks as untouched and falls out of the sample.
        #[test]
        fn a_renamed_hot_file_keeps_its_churn_rank() {
            let dir = init_repo_with_remotes(&[], "main");
            for n in 0..130 {
                write(dir.path(), &format!("src/c{n:03}.rs"), "fn cold() {}\n");
            }
            write(dir.path(), "src/hot.rs", "fn hot() {}\n");
            commit_as(dir.path(), "feat: seed", "A <a@example.com>");
            for round in 0..5 {
                write(dir.path(), "src/hot.rs", &lines(60, &format!("r{round}")));
                commit_as(dir.path(), "feat: churn", "A <a@example.com>");
            }
            git_in(dir.path(), &["mv", "src/hot.rs", "src/zz_moved.rs"]);
            commit_as(dir.path(), "refactor: move", "A <a@example.com>");
            let report =
                GitReader::knowledge_report(dir.path().to_str().unwrap(), None).expect("report");
            assert_eq!(
                report.scanned_lines,
                60 + 127,
                "the moved file is the busiest one: {report:?}"
            );
        }

        /// A gitlink (submodule) is in `ls-tree` and cannot be blamed. That is
        /// not a failure of the sample, and must not defeat the memo or make
        /// every report permanently `truncated`.
        #[test]
        fn a_submodule_does_not_defeat_the_memo_or_truncate_the_report() {
            let _kept = ref_cache::retention();
            eager_unhurried(|| {
                let dir = init_repo_with_remotes(&[], "main");
                write(dir.path(), "src/a.rs", "fn a() {}\n");
                commit_as(dir.path(), "feat: a", "A <a@example.com>");
                let head = git_stdout(dir.path(), &["rev-parse", "HEAD"]);
                git_in(
                    dir.path(),
                    &[
                        "update-index",
                        "--add",
                        "--cacheinfo",
                        &format!("160000,{},vendor/sub", head.trim()),
                    ],
                );
                git_in(dir.path(), &["commit", "-m", "chore: gitlink"]);
                let root = dir.path().canonicalize().unwrap();
                let path = root.to_str().unwrap();
                let first = GitReader::knowledge_report(path, None).expect("first");
                assert!(
                    !first.truncated,
                    "a gitlink is not a missed file: {first:?}"
                );
                assert_eq!((first.candidate_files, first.submodules_skipped), (1, 1));
                let cold = blame_spawns(&root);
                GitReader::knowledge_report(path, None).expect("second");
                assert_eq!(blame_spawns(&root), cold, "the second call must be kept");
            });
        }

        /// Two simultaneous cold calls each blame: nothing coalesces them, so
        /// Pulse and an MCP caller activating together double the work.
        #[test]
        fn concurrent_cold_calls_blame_once() {
            let _kept = ref_cache::retention();
            eager_unhurried(|| {
                let dir = churn_fixture(40, 2);
                let root = dir.path().canonicalize().unwrap();
                let path = root.to_str().unwrap().to_string();
                let gate = std::sync::Barrier::new(2);
                std::thread::scope(|scope| {
                    for _ in 0..2 {
                        scope.spawn(|| {
                            gate.wait();
                            GitReader::knowledge_report(&path, None).expect("report");
                        });
                    }
                });
                assert_eq!(blame_spawns(&root), 42, "one blame per file, not two");
            });
        }

        /// More than OWNERSHIP_CHURN_COMMITS commits: a file that was busy
        /// only before the window ranks as untouched. One log walk cannot see
        /// further, so the report says the ranking saw a capped history; a
        /// history that ends inside the window says nothing.
        #[test]
        fn a_capped_churn_window_is_reported() {
            let dir = init_repo_with_remotes(&[], "main");
            let mut commits: Vec<Vec<(String, String)>> = Vec::new();
            let mut seed: Vec<(String, String)> = (0..200)
                .map(|n| (format!("src/cold_{n:03}.rs"), "fn c() {}\n".to_string()))
                .collect();
            seed.push(("src/zzz_hot.rs".into(), "fn h() {}\n".into()));
            commits.push(seed);
            for round in 0..50 {
                commits.push(vec![(
                    "src/zzz_hot.rs".into(),
                    lines(50, &format!("r{round}")),
                )]);
            }
            for n in 0..(OWNERSHIP_CHURN_COMMITS + 10) {
                // Spread over the cold files so no one blame walks 5,000 commits.
                commits.push(vec![(
                    format!("src/cold_{:03}.rs", n % 199 + 1),
                    format!("fn c{n}() {{}}\n"),
                )]);
            }
            fast_import(dir.path(), &commits);
            let report =
                GitReader::knowledge_report(dir.path().to_str().unwrap(), None).expect("report");
            assert_eq!(report.candidate_files, 201);
            assert!(report.churn_window_capped, "{report:?}");
            assert!(!report.churn_unavailable);
            let short = churn_fixture(200, 2);
            let report =
                GitReader::knowledge_report(short.path().to_str().unwrap(), None).expect("short");
            assert!(!report.churn_window_capped, "{report:?}");
        }

        /// `mailmap.file = ~user/...` is another account's home, which this
        /// code does not resolve: not fingerprinted, so never kept.
        #[test]
        fn a_mailmap_file_under_another_users_home_is_not_kept() {
            let _kept = ref_cache::retention();
            eager_unhurried(|| {
                let dir = init_repo_with_remotes(&[], "main");
                write(dir.path(), "code.rs", "fn a() {}\n");
                commit_as(dir.path(), "feat: code", "A <a@example.com>");
                git_in(
                    dir.path(),
                    &["config", "mailmap.file", "~nobody/people.mailmap"],
                );
                let root = dir.path().canonicalize().unwrap();
                let path = root.to_str().unwrap();
                if cfg!(windows) {
                    // Git for Windows has no `~user` expansion and refuses the
                    // setting outright, so there is no report to keep.
                    let refused = GitReader::knowledge_report(path, None)
                        .expect_err("git refuses a ~user mailmap path on Windows");
                    assert!(
                        refused.message().contains("failed to expand user dir"),
                        "{}",
                        refused.message()
                    );
                    return;
                }
                GitReader::knowledge_report(path, None).expect("first");
                let cold = blame_spawns(&root);
                GitReader::knowledge_report(path, None).expect("second");
                assert!(
                    blame_spawns(&root) > cold,
                    "an unresolvable map is not kept"
                );
            });
        }

        fn assert_knowledge_reports_equivalent(a: &KnowledgeReport, b: &KnowledgeReport) {
            assert_eq!(a.scanned_files, b.scanned_files, "scanned_files");
            assert_eq!(a.candidate_files, b.candidate_files, "candidate_files");
            assert_eq!(a.scanned_lines, b.scanned_lines, "scanned_lines");
            assert_eq!(a.bus_factor, b.bus_factor, "bus_factor");
            assert_eq!(a.primary_authors, b.primary_authors, "primary_authors");
            assert_eq!(a.orphaned_files, b.orphaned_files, "orphaned_files");
            assert_eq!(a.age_distribution, b.age_distribution, "age_distribution");
            assert_eq!(a.half_life_days, b.half_life_days, "half_life_days");
            assert_eq!(a.truncated, b.truncated, "truncated");
            assert_eq!(a.areas, b.areas, "areas");
            assert_eq!(a.areas_total, b.areas_total, "areas_total");
            assert_eq!(
                a.churn_window_capped, b.churn_window_capped,
                "churn_window_capped"
            );
            assert_eq!(
                a.churn_unavailable, b.churn_unavailable,
                "churn_unavailable"
            );
            assert_eq!(
                a.submodules_skipped, b.submodules_skipped,
                "submodules_skipped"
            );
        }

        fn commit_at_ts(dir: &Path, message: &str, author: &str, ts: i64) {
            git_in(dir, &["add", "-A"]);
            let date = format!("{ts} +0000");
            let status = std::process::Command::new("git")
                .args(["commit", "-q", "-m", message, "--author", author])
                .env("GIT_AUTHOR_DATE", &date)
                .env("GIT_COMMITTER_DATE", &date)
                .current_dir(dir)
                .status_locked()
                .expect("spawn git commit");
            assert!(status.success(), "git commit failed");
        }

        /// An incremental post-commit scan after a fast-forward commit modifying
        /// 3 files spawns `git blame` only for those 3 files, produces exact
        /// numerical equivalence with a cold full scan, and dynamically
        /// recomputes `age_distribution`, `half_life_days`, and the 180-day
        /// `orphaned_files` threshold when `now_secs` advances.
        #[test]
        fn incremental_post_commit_scan_matches_cold_scan_and_recomputes_ages() {
            unhurried(|| {
                let dir = init_repo_with_remotes(&[], "main");
                let t_old: i64 = 1_700_000_000;
                let t_mid: i64 = t_old + 60 * 86400;
                let t_now: i64 = t_old + 100 * 86400;

                for n in 0..12 {
                    write(dir.path(), &format!("src/f{n:02}.rs"), &lines(5, "seed"));
                }
                commit_at_ts(dir.path(), "feat: seed", "Alice <alice@example.com>", t_old);

                let root = dir.path().canonicalize().unwrap();
                let path = root.to_str().unwrap();

                // Cold scan at HEAD 1 populates per-file blame_cache.
                let first =
                    GitReader::knowledge_report_at_with(path, None, budget::MAX_BLAME_BYTES, t_now)
                        .expect("first");
                assert_eq!(first.scanned_files, 12);
                let after_first = blame_spawns(&root);
                assert_eq!(after_first, 12);

                // Fast-forward commit modifying 3 files.
                for n in 0..3 {
                    write(
                        dir.path(),
                        &format!("src/f{n:02}.rs"),
                        &format!("{}let added_{n} = 1;\n", lines(5, "seed")),
                    );
                }
                commit_at_ts(dir.path(), "feat: touch 3", "Bob <bob@example.com>", t_mid);

                // Incremental scan should only blame the 3 changed files.
                let incremental =
                    GitReader::knowledge_report_at_with(path, None, budget::MAX_BLAME_BYTES, t_now)
                        .expect("incremental");
                let after_inc = blame_spawns(&root);
                assert_eq!(
                    after_inc - after_first,
                    3,
                    "only the 3 modified files should be blamed on fast-forward"
                );

                // Advance `now_secs` by +200 days: served entirely from blame_cache
                // (0 new blames), yet age_distribution, half_life_days, and
                // 180-day orphaned_files must recompute from cached timestamps.
                let t_later = t_now + 200 * 86400;
                let aged_cached = GitReader::knowledge_report_at_with(
                    path,
                    None,
                    budget::MAX_BLAME_BYTES,
                    t_later,
                )
                .expect("aged cached");
                assert_eq!(
                    blame_spawns(&root),
                    after_inc,
                    "same HEAD with blame_cache should spawn 0 blames"
                );
                assert!(
                    aged_cached.half_life_days > incremental.half_life_days,
                    "half_life_days must advance with now_secs: {} vs {}",
                    aged_cached.half_life_days,
                    incremental.half_life_days
                );
                assert_ne!(aged_cached.age_distribution, incremental.age_distribution);
                assert!(
                    aged_cached.orphaned_files.len() > incremental.orphaned_files.len(),
                    "files crossing 180 days must appear in orphaned_files"
                );

                // Compare both t_now and t_later against fresh cold scans.
                blame_cache::forget(&root);
                let cold_now =
                    GitReader::knowledge_report_at_with(path, None, budget::MAX_BLAME_BYTES, t_now)
                        .expect("cold now");
                assert_knowledge_reports_equivalent(&incremental, &cold_now);

                blame_cache::forget(&root);
                let cold_later = GitReader::knowledge_report_at_with(
                    path,
                    None,
                    budget::MAX_BLAME_BYTES,
                    t_later,
                )
                .expect("cold later");
                assert_knowledge_reports_equivalent(&aged_cached, &cold_later);
            });
        }

        /// Non-fast-forward HEAD resets must invalidate the per-file blame cache.
        #[test]
        fn non_fast_forward_head_reset_invalidates_blame_cache() {
            unhurried(|| {
                let dir = init_repo_with_remotes(&[], "main");
                for n in 0..6 {
                    write(dir.path(), &format!("src/f{n}.rs"), "fn v1() {}\n");
                }
                commit_as(dir.path(), "feat: v1", "A <a@example.com>");

                write(dir.path(), "src/f0.rs", "fn v2() {}\n");
                commit_as(dir.path(), "feat: v2", "B <b@example.com>");

                let root = dir.path().canonicalize().unwrap();
                let path = root.to_str().unwrap();

                let r1 = GitReader::knowledge_report(path, None).expect("r1");
                assert_eq!(r1.scanned_files, 6);
                let after_first = blame_spawns(&root);
                assert_eq!(after_first, 6);

                // Non-fast-forward reset back to v1.
                git_in(&root, &["reset", "--hard", "HEAD~1"]);
                let r2 = GitReader::knowledge_report(path, None).expect("r2");
                assert_eq!(r2.scanned_files, 6);
                assert_eq!(
                    blame_spawns(&root) - after_first,
                    6,
                    "non-fast-forward reset must invalidate all cached files"
                );
                assert_eq!(primary_emails(&r2), ["a@example.com"]);
            });
        }

        /// Editing `.mailmap` invalidates the per-file blame cache even when
        /// HEAD and file blobs are unchanged.
        #[test]
        fn mailmap_edit_invalidates_blame_cache() {
            unhurried(|| {
                let dir = init_repo_with_remotes(&[], "main");
                for n in 0..4 {
                    write(dir.path(), &format!("src/f{n}.rs"), "fn a() {}\n");
                }
                commit_as(dir.path(), "feat: seed", "Old <old@example.com>");

                let root = dir.path().canonicalize().unwrap();
                let path = root.to_str().unwrap();

                let r1 = GitReader::knowledge_report(path, None).expect("r1");
                assert_eq!(primary_emails(&r1), ["old@example.com"]);
                let after_first = blame_spawns(&root);
                assert_eq!(after_first, 4);

                write(
                    &root,
                    ".mailmap",
                    "New <new@example.com> <old@example.com>\n",
                );
                let r2 = GitReader::knowledge_report(path, None).expect("r2");
                assert_eq!(primary_emails(&r2), ["new@example.com"]);
                assert_eq!(
                    blame_spawns(&root) - after_first,
                    4,
                    ".mailmap edit must invalidate all cached files"
                );
            });
        }

        /// Adding a `git replace` ref invalidates the per-file blame cache via
        /// the replace-ref environment stamp.
        #[test]
        fn replace_ref_change_invalidates_blame_cache() {
            unhurried(|| {
                let dir = init_repo_with_remotes(&[], "main");
                write(dir.path(), "src/a.rs", "fn a() {}\n");
                write(dir.path(), "src/b.rs", "fn b() {}\n");
                commit_as(dir.path(), "feat: orig", "Orig <orig@example.com>");

                let root = dir.path().canonicalize().unwrap();
                let path = root.to_str().unwrap();

                let r1 = GitReader::knowledge_report(path, None).expect("r1");
                assert_eq!(primary_emails(&r1), ["orig@example.com"]);
                let after_first = blame_spawns(&root);
                assert_eq!(after_first, 2);

                let orig_commit = git_stdout(&root, &["rev-parse", "HEAD"]).trim().to_string();
                let tree = git_stdout(&root, &["rev-parse", "HEAD^{tree}"])
                    .trim()
                    .to_string();
                let out = std::process::Command::new("git")
                    .args(["commit-tree", &tree, "-m", "replaced"])
                    .env("GIT_AUTHOR_NAME", "Repl")
                    .env("GIT_AUTHOR_EMAIL", "repl@example.com")
                    .env("GIT_COMMITTER_NAME", "Repl")
                    .env("GIT_COMMITTER_EMAIL", "repl@example.com")
                    .current_dir(&root)
                    .output_locked()
                    .expect("commit-tree");
                assert!(out.status.success());
                let repl_commit = String::from_utf8(out.stdout).unwrap().trim().to_string();
                git_in(&root, &["replace", &orig_commit, &repl_commit]);

                let r2 = GitReader::knowledge_report(path, None).expect("r2");
                assert_eq!(
                    blame_spawns(&root) - after_first,
                    2,
                    "replace ref change must invalidate cached files"
                );
                assert_eq!(primary_emails(&r2), ["repl@example.com"]);
            });
        }

        /// A file whose blame output was cut short by `blame_cap` is never
        /// stored in `blame_cache`, while complete files in the same pass are.
        #[test]
        fn per_file_blame_cap_truncation_is_never_cached() {
            unhurried(|| {
                let dir = init_repo_with_remotes(&[], "main");
                write(dir.path(), "src/tiny_a.rs", "fn a() {}\n");
                write(dir.path(), "src/tiny_b.rs", "fn b() {}\n");
                write(dir.path(), "src/big.rs", &lines(80, "big"));
                commit_as(dir.path(), "feat: seed", "A <a@example.com>");

                let root = dir.path().canonicalize().unwrap();
                let path = root.to_str().unwrap();

                // 512 bytes fits the 1-line porcelain output of tiny_a/tiny_b
                // but cuts short the 80-line porcelain output of big.rs.
                let first = GitReader::knowledge_report_with(path, None, 512).expect("first");
                assert!(first.truncated, "big.rs should be cut short: {first:?}");
                let after_first = blame_spawns(&root);
                assert_eq!(after_first, 3);

                let second = GitReader::knowledge_report_with(path, None, 512).expect("second");
                assert!(second.truncated);
                assert_eq!(
                    blame_spawns(&root) - after_first,
                    1,
                    "only the cut-short file should be re-blamed"
                );
            });
        }

        /// A deadline-interrupted scan saves completed per-file summaries and
        /// finishes only the remaining files on the next call, converging to a
        /// complete report kept in `ref_cache`.
        #[test]
        fn deadline_interrupted_scan_saves_summaries_and_converges_on_next_call() {
            let _kept = ref_cache::retention();
            eager_unhurried(|| {
                let dir = init_repo_with_remotes(&[], "main");
                for n in 0..8 {
                    write(dir.path(), &format!("src/f{n}.rs"), "fn f() {}\n");
                }
                commit_as(dir.path(), "feat: seed", "A <a@example.com>");

                let root = dir.path().canonicalize().unwrap();
                let path = root.to_str().unwrap();

                // Pass 1 stops after blaming 3 files (simulating deadline hit).
                let pass1 = with_ownership_blame_file_limit(3, || {
                    GitReader::knowledge_report(path, None).expect("pass1")
                });
                assert!(pass1.truncated, "{pass1:?}");
                assert_eq!(pass1.scanned_files, 3, "{pass1:?}");
                assert_eq!(blame_spawns(&root), 3);

                // Pass 2 reuses the 3 cached summaries and blames only the remaining 5.
                let pass2 = GitReader::knowledge_report(path, None).expect("pass2");
                assert!(!pass2.truncated, "{pass2:?}");
                assert_eq!(pass2.scanned_files, 8, "{pass2:?}");
                assert_eq!(
                    blame_spawns(&root),
                    8,
                    "3 from pass 1 + 5 remaining in pass 2"
                );

                // Pass 3 hits ref_cache directly (0 new blames).
                let pass3 = GitReader::knowledge_report(path, None).expect("pass3");
                assert_eq!(pass3.scanned_files, 8);
                assert_eq!(
                    blame_spawns(&root),
                    8,
                    "complete report is kept in ref_cache"
                );
            });
        }

        /// Measures cold 128-file latency, warm same-HEAD `ref_cache` latency,
        /// post-commit 3-file incremental latency, and `max_files = 512`
        /// convergence on a temporary clone of this repository.
        #[test]
        #[ignore = "benchmark: run with --ignored --nocapture"]
        fn benchmark_gitpulse_head_knowledge_report() {
            let _kept = ref_cache::retention();
            let repo_root = Path::new(env!("CARGO_MANIFEST_DIR"))
                .parent()
                .expect("repo root");
            let tmp = tempfile::TempDir::new().unwrap();
            let clone_dir = tmp.path().join("gitpulse-bench");
            let status = std::process::Command::new("git")
                .args([
                    "clone",
                    "-q",
                    repo_root.to_str().unwrap(),
                    clone_dir.to_str().unwrap(),
                ])
                .status_locked()
                .expect("git clone");
            assert!(status.success(), "git clone failed");
            let root = clone_dir.canonicalize().unwrap();
            crate::test_support::trust_repo(&root);
            git_in(&root, &["config", "user.name", "Bench"]);
            git_in(&root, &["config", "user.email", "bench@example.com"]);
            let path = root.to_str().unwrap();

            // 1. Cold 128-file scan under shipped 10s OWNERSHIP_DEADLINE.
            ref_cache::eager(|| {
                let t0 = Instant::now();
                let cold = GitReader::knowledge_report(path, None).expect("cold 128");
                let cold_ms = t0.elapsed().as_millis();
                let cold_spawns = blame_spawns(&root);
                eprintln!(
                    "[BENCH] cold_128: scanned={}/{} lines={} spawns={} elapsed={}ms",
                    cold.scanned_files,
                    cold.candidate_files,
                    cold.scanned_lines,
                    cold_spawns,
                    cold_ms
                );
                assert_eq!(
                    cold.scanned_files, 128,
                    "cold 128-file scan should complete within 10s deadline"
                );

                // 2. Warm same-HEAD ref_cache hit.
                let t1 = Instant::now();
                let warm = GitReader::knowledge_report(path, None).expect("warm 128");
                let warm_us = t1.elapsed().as_micros();
                let warm_spawns = blame_spawns(&root) - cold_spawns;
                eprintln!(
                    "[BENCH] warm_ref_cache_128: scanned={} spawns={} elapsed={}us",
                    warm.scanned_files, warm_spawns, warm_us
                );
                assert_eq!(warm_spawns, 0);

                // 3. Fast-forward commit modifying 3 files in the repository.
                for rel in [
                    "README.md",
                    "AGENTS.md",
                    "src-tauri/src/engine/ref_cache.rs",
                ] {
                    let full = root.join(rel);
                    let mut text = std::fs::read_to_string(&full).unwrap();
                    text.push_str("\n// bench touch\n");
                    std::fs::write(&full, text).unwrap();
                }
                commit_as(
                    &root,
                    "chore: bench touch 3 files",
                    "Bench <bench@example.com>",
                );

                let before_inc = blame_spawns(&root);
                let t2 = Instant::now();
                let inc = GitReader::knowledge_report(path, None).expect("incremental 128");
                let inc_ms = t2.elapsed().as_millis();
                let inc_spawns = blame_spawns(&root) - before_inc;
                eprintln!(
                    "[BENCH] post_commit_3_files_128: scanned={} spawns={} elapsed={}ms",
                    inc.scanned_files, inc_spawns, inc_ms
                );
                assert_eq!(inc.scanned_files, 128);
                assert!(
                    inc_spawns <= 10,
                    "expected only newly modified/ranked files blamed, got {inc_spawns}"
                );

                // 4. Large scan (max_files = 512) convergence under 10s deadline.
                for pass in 1..=5 {
                    let before = blame_spawns(&root);
                    let t = Instant::now();
                    let rep = GitReader::knowledge_report(path, Some(512)).expect("scan 512");
                    let ms = t.elapsed().as_millis();
                    let spawns = blame_spawns(&root) - before;
                    eprintln!(
                        "[BENCH] scan_512_pass_{pass}: scanned={}/512 spawns={} elapsed={}ms",
                        rep.scanned_files, spawns, ms
                    );
                    if rep.scanned_files == 512 {
                        break;
                    }
                }
            });
        }

        /// A moved directory keeps the rank of everything under it, through a
        /// second move of one of its files.
        #[test]
        fn churn_follows_a_directory_move_and_a_second_rename() {
            let dir = init_repo_with_remotes(&[], "main");
            for n in 0..130 {
                write(dir.path(), &format!("cold/c{n:03}.rs"), "fn cold() {}\n");
            }
            write(dir.path(), "old/hot.rs", "fn hot() {}\n");
            commit_as(dir.path(), "feat: seed", "A <a@example.com>");
            for round in 0..5 {
                write(dir.path(), "old/hot.rs", &lines(60, &format!("r{round}")));
                commit_as(dir.path(), "feat: churn", "A <a@example.com>");
            }
            git_in(dir.path(), &["mv", "old", "zz"]);
            commit_as(dir.path(), "refactor: move dir", "A <a@example.com>");
            git_in(dir.path(), &["mv", "zz/hot.rs", "zz/moved.rs"]);
            commit_as(dir.path(), "refactor: move file", "A <a@example.com>");
            let churn = ownership_churn(dir.path(), "HEAD");
            assert!(!churn.unavailable && !churn.window_capped);
            assert!(
                churn.by_path["zz/moved.rs"] > 5 * 60,
                "{:?}",
                churn.by_path.get("zz/moved.rs")
            );
            assert!(!churn.by_path.contains_key("old/hot.rs") || churn.by_path["old/hot.rs"] == 0);
        }

        /// Spawn budget for one cold call and one warm call on a 2,000-file
        /// repository. Printed with `--nocapture`; the bounds keep it honest.
        #[test]
        fn spawn_budget_on_a_two_thousand_file_repository() {
            let _kept = ref_cache::retention();
            eager_unhurried(|| {
                let dir = init_repo_with_remotes(&[], "main");
                let seed: Vec<(String, String)> = (0..2000)
                    .map(|n| {
                        (
                            format!("d{:02}/f{n:04}.rs", n % 20),
                            "fn f() {}\n".to_string(),
                        )
                    })
                    .collect();
                let hot: Vec<(String, String)> = (0..20)
                    .map(|n| (format!("d{n:02}/f{n:04}.rs"), lines(40, "h")))
                    .collect();
                fast_import(dir.path(), &[seed, hot]);
                let root = dir.path().canonicalize().unwrap();
                let path = root.to_str().unwrap();
                let before = process::spawn_log::spawns_in(&root).len();
                let report = GitReader::knowledge_report(path, None).expect("cold");
                let cold = process::spawn_log::spawns_in(&root);
                let cold_n = cold.len() - before;
                GitReader::knowledge_report(path, None).expect("warm");
                let warm = process::spawn_log::spawns_in(&root);
                let warm_n = warm.len() - before - cold_n;
                let by = |log: &[Vec<String>], word: &str| {
                    log.iter().filter(|a| a.iter().any(|x| x == word)).count()
                };
                eprintln!(
                    "SPAWNS cold={cold_n} (blame={}, ls-tree={}, log={}, config={}) warm={warm_n} scanned={} candidates={}",
                    by(&cold[before..], "blame"),
                    by(&cold[before..], "ls-tree"),
                    by(&cold[before..], "log"),
                    by(&cold[before..], "config"),
                    report.scanned_files,
                    report.candidate_files
                );
                for argv in &warm[before + cold_n..] {
                    eprintln!("WARM {argv:?}");
                }
                assert_eq!(report.candidate_files, 2000);
                assert!(cold_n <= 136, "cold spawns {cold_n}");
                assert!(warm_n <= 6, "warm spawns {warm_n}");
            });
        }
    }

    /// Adversarial lane-L4 tests: the shared ahead-behind listing against git itself.
    mod adv_l4 {
        use super::*;
        use std::path::PathBuf;

        fn out(dir: &Path, args: &[&str]) -> String {
            let o = std::process::Command::new("git")
                .args(args)
                .current_dir(dir)
                .output_locked()
                .expect("spawn git");
            assert!(
                o.status.success(),
                "git {args:?}: {}",
                String::from_utf8_lossy(&o.stderr)
            );
            String::from_utf8(o.stdout).unwrap().trim().to_string()
        }

        fn counts_of(dir: &Path, base: &str, tip: &str) -> (usize, usize) {
            let c = out(
                dir,
                &[
                    "rev-list",
                    "--left-right",
                    "--count",
                    &format!("{base}...{tip}"),
                ],
            );
            let mut it = c.split_whitespace().map(|n| n.parse::<usize>().unwrap());
            let behind = it.next().unwrap();
            let ahead = it.next().unwrap();
            (ahead, behind)
        }

        /// (refname, tip oid, (ahead, behind)) for every listed ref, from rev-list.
        fn truth(dir: &Path, base: &str) -> Vec<(String, String, (usize, usize))> {
            out(
                dir,
                &[
                    "for-each-ref",
                    "--format=%(refname) %(objectname)",
                    "refs/heads/",
                    "refs/remotes/",
                ],
            )
            .lines()
            .map(|l| {
                let (r, oid) = l.split_once(' ').unwrap();
                (r.to_string(), oid.to_string(), counts_of(dir, base, r))
            })
            .collect()
        }

        fn check(root: &Path, label: &str) -> String {
            let base = default_base(root).base.expect("a base").1;
            let want = truth(root, &base);
            let listed = GitReader::list_branches(root.to_str().unwrap()).unwrap();
            let got: HashMap<String, (usize, usize)> = listed
                .iter()
                .map(|b| {
                    (
                        b.name.clone(),
                        (b.commits_ahead_of_base, b.commits_behind_base),
                    )
                })
                .collect();
            let mut expect: HashMap<String, (usize, usize)> = HashMap::new();
            for (r, _, c) in &want {
                if let Some(n) = r.strip_prefix("refs/heads/") {
                    expect.insert(n.to_string(), *c);
                } else if let Some(n) = r.strip_prefix("refs/remotes/") {
                    if !n.ends_with("/HEAD") {
                        expect.insert(n.to_string(), *c);
                    }
                }
            }
            assert_eq!(got, expect, "list_branches stale after {label}");
            let tips = tip_counts_against(root, &base).expect("tip counts");
            let tip_expect: HashMap<String, (usize, usize)> =
                want.iter().map(|(_, o, c)| (o.clone(), *c)).collect();
            assert_eq!(tips, tip_expect, "tip_counts_against stale after {label}");
            base
        }

        fn mk(dir: &Path, parent: &str, msg: &str) -> String {
            let tree = out(dir, &["rev-parse", &format!("{parent}^{{tree}}")]);
            out(dir, &["commit-tree", &tree, "-p", parent, "-m", msg])
        }

        fn fixture() -> (tempfile::TempDir, PathBuf, PathBuf, tempfile::TempDir) {
            let dir = init_repo_with_remotes(&["origin"], "main");
            let root = dir.path().canonicalize().unwrap();
            let seed = rev_parse(&root, "main");
            let f1 = mk(&root, &seed, "f1");
            let f2 = mk(&root, &f1, "f2");
            git_in(&root, &["update-ref", "refs/heads/feat", &f2]);
            let m = mk(&root, &seed, "m1");
            git_in(&root, &["update-ref", "refs/heads/main", &m]);
            git_in(&root, &["update-ref", "refs/remotes/origin/main", &m]);
            git_in(&root, &["update-ref", "refs/remotes/origin/side", &f1]);
            git_in(
                &root,
                &[
                    "symbolic-ref",
                    "refs/remotes/origin/HEAD",
                    "refs/remotes/origin/main",
                ],
            );
            let wtparent = tempfile::TempDir::new().unwrap();
            let wt = wtparent.path().canonicalize().unwrap().join("wt");
            git_in(
                &root,
                &[
                    "worktree",
                    "add",
                    "-q",
                    "-b",
                    "wtb",
                    wt.to_str().unwrap(),
                    &f1,
                ],
            );
            (dir, root, wt, wtparent)
        }

        #[test]
        fn l4_cached_listings_are_fresh_after_every_kind_of_ref_move() {
            let _held = ref_cache::retention();
            let (_dir, root, wt, _p) = fixture();
            eager_unhurried(|| {
                let warm = || {
                    check(&root, "warm-up");
                    check(&root, "warm-up again");
                };
                warm();
                git_in(&wt, &["commit", "--allow-empty", "-m", "wt1"]);
                check(&root, "a commit in a linked worktree");

                warm();
                let f = rev_parse(&root, "feat");
                let n = mk(&root, &f, "f3");
                git_in(&root, &["update-ref", "refs/heads/feat", &n]);
                check(&root, "update-ref");

                warm();
                git_in(&root, &["pack-refs", "--all"]);
                check(&root, "pack-refs --all");

                warm();
                let n2 = mk(&root, &n, "f4");
                git_in(&root, &["update-ref", "refs/heads/feat", &n2]);
                check(&root, "a loose write over a packed ref");

                warm();
                let n3 = mk(&root, &n2, "f5");
                git_in(&root, &["update-ref", "refs/heads/feat", &n3]);
                git_in(&root, &["pack-refs", "--all", "--prune"]);
                check(&root, "move then pack-refs --prune");

                warm();
                let s = rev_parse(&root, "refs/remotes/origin/side");
                let s2 = mk(&root, &s, "s2");
                git_in(&root, &["update-ref", "refs/remotes/origin/side", &s2]);
                check(&root, "a remote-tracking-only move");

                warm();
                git_in(&root, &["branch", "-D", "feat"]);
                check(&root, "branch -D");

                warm();
                let before = check(&root, "pre base");
                git_in(&root, &["commit", "--allow-empty", "-m", "main2"]);
                let after = check(&root, "the base moving");
                assert_ne!(before, after, "the base oid did change");

                warm();
                git_in(
                    &root,
                    &[
                        "symbolic-ref",
                        "refs/remotes/origin/HEAD",
                        "refs/remotes/origin/side",
                    ],
                );
                let retarget = check(&root, "a symref retarget");
                eprintln!(
                    "base after retarget = {retarget}, side = {}",
                    rev_parse(&root, "refs/remotes/origin/side")
                );
                assert_eq!(
                    retarget,
                    rev_parse(&root, "refs/remotes/origin/HEAD"),
                    "default base follows origin/HEAD"
                );
            });
        }

        #[test]
        fn l4_same_tick_double_and_triple_writes_are_seen() {
            let _held = ref_cache::retention();
            let (_dir, root, _wt, _p) = fixture();
            eager_unhurried(|| {
                for round in 0..40 {
                    check(&root, "warm");
                    let tip = rev_parse(&root, "feat");
                    let a = mk(&root, &tip, &format!("a{round}"));
                    let b = mk(&root, &a, &format!("b{round}"));
                    let c = mk(&root, &b, &format!("c{round}"));
                    git_in(&root, &["update-ref", "refs/heads/feat", &a]);
                    git_in(&root, &["update-ref", "refs/heads/feat", &b]);
                    git_in(&root, &["update-ref", "refs/heads/feat", &c]);
                    check(&root, &format!("triple write round {round}"));
                    git_in(&root, &["update-ref", "refs/heads/feat", &a]);
                    check(&root, "after first");
                    git_in(&root, &["update-ref", "refs/heads/feat", &c]);
                    check(&root, &format!("second write in the tick, round {round}"));
                    git_in(&root, &["update-ref", "refs/heads/feat", &b]);
                    git_in(&root, &["update-ref", "refs/heads/feat", &c]);
                    git_in(&root, &["update-ref", "refs/heads/feat", &b]);
                    check(&root, "aba");
                    git_in(&root, &["update-ref", "refs/heads/feat", &c]);
                }
            });
        }

        #[test]
        fn l4_a_remote_a_local_and_a_tag_at_one_oid_share_one_key() {
            let _held = ref_cache::retention();
            let (_dir, root, _wt, _p) = fixture();
            let f = rev_parse(&root, "feat");
            git_in(&root, &["update-ref", "refs/remotes/origin/twin", &f]);
            git_in(&root, &["branch", "twin", &f]);
            git_in(&root, &["tag", "tagtwin", &f]);
            eager_unhurried(|| {
                let base = check(&root, "twins");
                let tips = tip_counts_against(&root, &base).unwrap();
                assert_eq!(tips[&f], (2, 1));
                let listed = GitReader::list_branches(root.to_str().unwrap()).unwrap();
                for n in ["feat", "twin", "origin/twin"] {
                    let b = listed.iter().find(|b| b.name == n).unwrap();
                    assert_eq!(
                        (b.commits_ahead_of_base, b.commits_behind_base),
                        (2, 1),
                        "{n}"
                    );
                }
                let tags = GitReader::list_tags(root.to_str().unwrap()).unwrap();
                let t = tags.tags.iter().find(|t| t.name == "tagtwin").unwrap();
                assert_eq!((t.commits_ahead_of_base, t.commits_behind_base), (2, 1));
            });
        }

        /// A git that rejects the atom: tip_counts_against answers None after one spawn
        /// (as main's `.ok()?` did), with no retry.
        #[test]
        fn l4_tip_counts_answer_none_without_a_retry_when_git_rejects_the_atom() {
            let (_dir, root, _wt, _p) = fixture();
            let base = default_base(&root).base.unwrap().1;
            let arg = format!("--format=%(objectname)%00%(ahead-behind:{base})");
            let retry_arg = "--format=%(objectname)".to_string();
            let retries = || {
                process::spawn_log::spawns_in(&root)
                    .iter()
                    .filter(|argv| argv.contains(&retry_arg))
                    .count()
            };
            let before = retries();
            let got =
                process::with_forced_spawn_failure_of(&arg, || tip_counts_against(&root, &base));
            assert_eq!(got, None);
            assert_eq!(
                retries(),
                before,
                "no atom-less retry for the counts-only caller"
            );
        }

        fn old_tip_counts(repo: &Path, base_oid: &str) -> Option<HashMap<String, (usize, usize)>> {
            let format = format!("--format=%(objectname)%00%(ahead-behind:{base_oid})");
            let text = ref_cache::git_text(
                repo,
                BRANCH_NAMESPACES,
                &[
                    "for-each-ref",
                    format.as_str(),
                    "refs/heads/",
                    "refs/remotes/",
                ],
            )
            .ok()?;
            Some(
                text.lines()
                    .filter_map(|line| {
                        let (tip, counts) = line.split_once('\0')?;
                        Some((tip.to_string(), parse_ahead_behind_pair(counts)?))
                    })
                    .collect(),
            )
        }

        /// Cold cost, main's narrow format against the lane's wide one, interleaved,
        /// min of 7, at ~2000 refs. A fresh repository's stamp is inside the racy
        /// window, so neither arm is ever served from the cache.
        #[test]
        #[ignore = "benchmark; run with --ignored --nocapture"]
        fn l4_cold_tip_counts_cost_at_2000_refs() {
            let (_dir, root, _wt, _p) = fixture();
            let base = default_base(&root).base.unwrap().1;
            let seed = rev_parse(&root, "main");
            let mut tips = vec![seed];
            for i in 0..40 {
                let t = mk(&root, &tips[tips.len() - 1], &format!("c{i}"));
                tips.push(t);
            }
            let mut packed = String::from("# pack-refs with: peeled fully-peeled \n");
            for i in 0..2000 {
                let kind = if i % 2 == 0 {
                    "heads/b"
                } else {
                    "remotes/origin/r"
                };
                packed.push_str(&format!("{} refs/{kind}{i}\n", tips[i % tips.len()]));
            }
            let (mut old, mut new) = (Vec::new(), Vec::new());
            for _ in 0..7 {
                // A fresh write keeps the stamp inside the racy window: always cold.
                std::fs::write(root.join(".git").join("packed-refs"), &packed).unwrap();
                let t = std::time::Instant::now();
                let a = old_tip_counts(&root, &base).unwrap();
                old.push(t.elapsed());
                std::fs::write(root.join(".git").join("packed-refs"), &packed).unwrap();
                let t = std::time::Instant::now();
                let b = tip_counts_against(&root, &base).unwrap();
                new.push(t.elapsed());
                assert_eq!(a, b);
            }
            let (o, n) = (old.iter().min().unwrap(), new.iter().min().unwrap());
            eprintln!(
                "BENCH old min {o:?} new min {n:?} ratio {:.3} all old {old:?} all new {new:?}",
                n.as_secs_f64() / o.as_secs_f64()
            );
        }

        /// The same race with no cache and no lane code: raw git rows against rev-list.
        #[test]
        #[ignore = "documents a git-level race: for-each-ref can pair an old oid with a newer ref's counts"]
        fn l4_raw_git_rows_are_not_torn_under_a_writer() {
            let (_dir, root, _wt, _p) = fixture();
            let base = default_base(&root).base.unwrap().1;
            let stop = std::sync::atomic::AtomicBool::new(false);
            let torn = std::sync::atomic::AtomicUsize::new(0);
            std::thread::scope(|s| {
                let mut readers = Vec::new();
                for _ in 0..8 {
                    readers.push(s.spawn(|| {
                        let mut n = 0;
                        while !stop.load(std::sync::atomic::Ordering::Relaxed) || n < 3 {
                            let raw = out(
                                &root,
                                &[
                                    "for-each-ref",
                                    &format!(
                                        "--format=%(refname) %(objectname) %(ahead-behind:{base})"
                                    ),
                                    "refs/heads/feat",
                                ],
                            );
                            for l in raw.lines() {
                                let f: Vec<&str> = l.split(' ').collect();
                                let want = counts_of(&root, &base, f[1]);
                                if format!("{} {}", want.0, want.1) != format!("{} {}", f[2], f[3])
                                {
                                    torn.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                                    eprintln!("RAW TORN {l} vs {want:?}");
                                }
                            }
                            n += 1;
                        }
                    }));
                }
                let mut tip = rev_parse(&root, "feat");
                for i in 0..25 {
                    tip = mk(&root, &tip, &format!("w{i}"));
                    git_in(&root, &["update-ref", "refs/heads/feat", &tip]);
                }
                stop.store(true, std::sync::atomic::Ordering::Relaxed);
                for r in readers {
                    r.join().unwrap();
                }
            });
            assert_eq!(
                torn.load(std::sync::atomic::Ordering::Relaxed),
                0,
                "raw git tore a row"
            );
        }

        /// Readers race a writer. A row's counts are a pure function of its tip and
        /// the (fixed) base, so any torn or mixed row is caught against rev-list.
        #[test]
        fn l4_concurrent_readers_never_see_a_torn_answer_and_end_fresh() {
            let _held = ref_cache::retention();
            let (_dir, root, _wt, _p) = fixture();
            let base = default_base(&root).base.unwrap().1;
            eager_unhurried(|| {
                let stop = std::sync::atomic::AtomicBool::new(false);
                // Every state `feat` has been published in, in order: its tip
                // and that tip's (ahead, behind), the pure function of the tip
                // and the fixed base. A state is pushed just before the ref is
                // moved, so the last entry may be one the ref has not reached.
                let first = rev_parse(&root, "feat");
                let published =
                    std::sync::Mutex::new(vec![(first.clone(), counts_of(&root, &base, &first))]);
                let states = || published.lock().unwrap().len();
                let state_of_tip = |tip: &str| {
                    published
                        .lock()
                        .unwrap()
                        .iter()
                        .position(|(published_tip, _)| published_tip == tip)
                };
                let state_of_counts = |counts: (usize, usize)| {
                    published
                        .lock()
                        .unwrap()
                        .iter()
                        .position(|(_, published_counts)| *published_counts == counts)
                };
                std::thread::scope(|s| {
                    let mut readers = Vec::new();
                    for _ in 0..8 {
                        readers.push(s.spawn(|| {
                            let mut n = 0;
                            // The latest published state the listing has shown
                            // this reader: the ref only moves forward.
                            let mut seen = 0usize;
                            while !stop.load(std::sync::atomic::Ordering::Relaxed) || n < 3 {
                                let listed =
                                    GitReader::list_branches(root.to_str().unwrap()).unwrap();
                                let tips = tip_counts_against(&root, &base).unwrap();
                                let published_by_now = states() - 1;
                                // git pairs a moving ref's printed oid with the
                                // counts of the oid it re-read (see the ignored raw
                                // probe), so `feat`'s row is a pair of two published
                                // states, never a made-up one: its tip is state `i`,
                                // its counts are state `j`, and the counts are never
                                // of an older state than the tip (`i <= j`) nor of
                                // one not yet published (`j <= published_by_now`),
                                // however far a loaded host let the writer run
                                // between git's two reads. Every other row is exact.
                                let mut observe =
                                    |source: usize, tip: &str, got: (usize, usize)| -> bool {
                                        let Some(i) = state_of_tip(tip) else {
                                            return false;
                                        };
                                        let j = state_of_counts(got).unwrap_or_else(|| {
                                            panic!("feat counts {got:?} are of no published state")
                                        });
                                        assert!(
                                            i <= j && j <= published_by_now,
                                            "torn feat row: tip is state {i}, counts {got:?} are \
                                         state {j}, {published_by_now} published"
                                        );
                                        // Only the branch listing names `feat`; a bare
                                        // tip row may belong to any ref at that oid.
                                        if source == 1 {
                                            assert!(
                                                i >= seen,
                                                "feat went back from state {seen} to {i}"
                                            );
                                            seen = i;
                                        }
                                        true
                                    };
                                for (tip, c) in &tips {
                                    if !observe(0, tip, *c) {
                                        let want = counts_of(&root, &base, tip);
                                        assert_eq!(*c, want, "mixed tip row {tip}");
                                    }
                                }
                                for b in &listed {
                                    let got = (b.commits_ahead_of_base, b.commits_behind_base);
                                    if b.name != "feat" || !observe(1, &b.tip_commit_id, got) {
                                        let want = counts_of(&root, &base, &b.tip_commit_id);
                                        assert_eq!(got, want, "torn row {}", b.name);
                                    }
                                }
                                n += 1;
                            }
                        }));
                    }
                    let mut tip = first;
                    for i in 0..25 {
                        tip = mk(&root, &tip, &format!("w{i}"));
                        let counts = counts_of(&root, &base, &tip);
                        published.lock().unwrap().push((tip.clone(), counts));
                        git_in(&root, &["update-ref", "refs/heads/feat", &tip]);
                    }
                    stop.store(true, std::sync::atomic::Ordering::Relaxed);
                    for r in readers {
                        r.join().unwrap();
                    }
                });
                check(&root, "the end of the concurrent run");
            });
        }
    }

    /// ADVERSARIAL W6-L3: the production configuration of the two test-only
    /// forks (`ownership_deadline`, `ref_cache::may_store`).
    mod adv_w6l3 {
        use super::*;

        /// FAILS BY DESIGN: the 10 s production bound lives in a
        /// `cfg(not(test))` fn, so no test build ever sees it. The deadline
        /// is not injectable through a parameter; only a thread-local override
        /// exists, and the default under test is 30 min.
        #[test]
        fn the_production_ownership_deadline_is_ten_seconds() {
            assert_eq!(
                ownership_deadline(),
                Duration::from_secs(10),
                "tests run with a different deadline from the shipped app"
            );
        }

        /// HELD (passes): the premise of `ref_cache::may_store`'s doc, "one
        /// ownership report stores 128 answers", is false. Blames go through
        /// `git_cli::git_text_capped`, uncached; the report is ONE memo entry.
        /// Run by a holder (which stores, as every thread does in production),
        /// a 100-blame report does not evict another repository's answer.
        #[test]
        fn a_default_ownership_report_does_not_flush_other_repositories_answers() {
            let _kept = ref_cache::retention();
            eager_unhurried(|| {
                let other = init_repo_with_remotes(&[], "main");
                std::fs::write(other.path().join("a.txt"), "a\n").unwrap();
                git_in(other.path(), &["add", "-A"]);
                git_in(other.path(), &["commit", "-m", "feat: a"]);
                let other_root = other.path().canonicalize().unwrap();
                let asks = |root: &Path| {
                    process::spawn_log::spawns_in(root)
                        .iter()
                        .filter(|argv| argv.iter().any(|a| a == "rev-parse"))
                        .count()
                };
                let ask = || {
                    ref_cache::git_text(&other_root, &["refs/heads"], &["rev-parse", "HEAD"])
                        .expect("rev-parse")
                };
                ask();
                ask();
                assert_eq!(asks(&other_root), 1, "precondition: the answer is kept");

                let big = churn_fixture(100, 1);
                let big_root = big.path().canonicalize().unwrap();
                GitReader::knowledge_report(big_root.to_str().unwrap(), None).expect("report");

                ask();
                assert_eq!(
                    asks(&other_root),
                    1,
                    "a 100-blame report evicted another repository's kept answer"
                );
            });
        }
    }

    /// ADVERSARIAL W6-L6: the tests the lane left lock-free (`unbounded`) while
    /// they still depend on the process environment.
    mod adv_w6l6 {
        use super::*;

        /// A neighbour that rebinds `HOME` the way every `tool_config`, `lappi`
        /// or sidecar test does: it holds the environment lock but NOT
        /// `retention()`, so `retention()` alone does not exclude it.
        fn rebind_home_until(stop: &std::sync::atomic::AtomicBool) {
            let homes: Vec<tempfile::TempDir> = (0..2)
                .map(|n| {
                    let home = tempfile::TempDir::new().unwrap();
                    if n == 0 {
                        std::fs::write(home.path().join(".gitconfig"), "[user]\n\tname = X\n")
                            .unwrap();
                    }
                    home
                })
                .collect();
            let mut turn = 0usize;
            while !stop.load(std::sync::atomic::Ordering::Relaxed) {
                let serial = crate::test_support::env::env_serial();
                let _env =
                    crate::test_support::env::bind_env(&serial).set("HOME", homes[turn % 2].path());
                turn += 1;
                std::thread::sleep(Duration::from_millis(2));
            }
        }

        /// FAILS BY DESIGN (severity medium): `adv_sixteen_threads_one_
        /// computation_no_torn_answer` was moved from `eager_unhurried` (which
        /// now takes the environment lock) to a lock-free `unbounded`, "so the
        /// sixteen run at once". The ref stamp reads `$HOME/.gitconfig`
        /// (ref_cache::user_config_paths), so any HOME rebinder that does not
        /// hold `retention()` makes the second thread recompute. The test
        /// thread itself could hold `env_serial()` (children never take it).
        #[test]
        fn sixteen_threads_one_lookup_while_a_neighbour_rebinds_home() {
            let _kept = ref_cache::retention();
            let stop = std::sync::atomic::AtomicBool::new(false);
            let extra = std::thread::scope(|scope| {
                let binder = scope.spawn(|| rebind_home_until(&stop));
                let mut worst = 0usize;
                for _ in 0..6 {
                    // Held for the round's spawn and join, as in the sixteen
                    // threads test: the neighbour waits its turn between rounds.
                    let _stable_env = crate::test_support::env::env_serial();
                    let dir = init_repo_with_remotes(&["origin"], "main");
                    let repo = dir.path().canonicalize().unwrap();
                    let before = adv_lookups(&repo);
                    let barrier = std::sync::Arc::new(std::sync::Barrier::new(16));
                    let handles: Vec<_> = (0..16)
                        .map(|_| {
                            let repo = repo.clone();
                            let barrier = std::sync::Arc::clone(&barrier);
                            std::thread::spawn(move || {
                                barrier.wait();
                                ref_cache::eager(|| unbounded(|| default_base(&repo)))
                            })
                        })
                        .collect();
                    for h in handles {
                        h.join().unwrap();
                    }
                    worst = worst.max(adv_lookups(&repo) - before);
                }
                stop.store(true, std::sync::atomic::Ordering::Relaxed);
                binder.join().unwrap();
                worst
            });
            assert_eq!(extra, 1, "a HOME rebind brought back extra computations");
        }
    }
}

#[cfg(test)]
mod relocated_cli_cycle_tests {
    use super::*;
    use crate::engine::git_cli::{
        git_text, sandbox_overwrite_edited_text, sandbox_save_edited_text,
        sandbox_write_edited_text, FileWriteError, PINNED_GIT_CONFIG, STATUS_ARGV,
    };
    use crate::procguard::LockedSpawn;
    use crate::test_support::{commit_at, git_in};
    use std::path::Path;

    /// S3-08. One status argv, shared by the file list and the worktree scans,
    /// and `status.showUntrackedFiles=all` pinned beside the other settings a
    /// developer's own config must not change.
    #[test]
    fn every_status_read_shares_one_argv_and_the_untracked_setting_is_pinned() {
        assert_eq!(
            crate::engine::git_reader::GitReader::STATUS_ARGV,
            STATUS_ARGV
        );
        assert!(STATUS_ARGV.contains(&"-u") && STATUS_ARGV.contains(&"-z"));
        assert!(PINNED_GIT_CONFIG.contains(&"status.showUntrackedFiles=all"));
        assert!(
            include_str!("git_reader.rs").contains("= crate::engine::git_cli::STATUS_ARGV;"),
            "GitReader::STATUS_ARGV must alias the shared constant, not restate it"
        );
        assert!(
            include_str!("worktree.rs").contains("crate::engine::git_cli::STATUS_ARGV.to_vec()"),
            "the worktree scans must read status through the shared constant"
        );
    }

    /// What the file editor's `<textarea>` hands back: the HTML spec's value
    /// sanitization turns every CRLF pair and every lone CR into LF.
    fn textarea_value(text: &str) -> String {
        text.replace("\r\n", "\n").replace('\r', "\n")
    }

    /// Open → edit one line → save, exactly as the file viewer does it.
    fn editor_round_trip(
        dir: &Path,
        file: &str,
        edit: impl Fn(&str) -> String,
    ) -> Result<(), CommandError> {
        let raw = dir.to_string_lossy().into_owned();
        let blob = crate::engine::GitReader::get_file_blob(&raw, file, None)?;
        let shown = textarea_value(blob.text.as_deref().expect("text file"));
        sandbox_write_edited_text(&raw, file, &edit(&shown)).map_err(CommandError::from)
    }

    #[test]
    fn editor_round_trip_keeps_crlf_outside_and_inside_the_edit() {
        let dir = tempfile::TempDir::new().unwrap();
        init_plain_git_repo(dir.path());
        std::fs::write(dir.path().join("win.txt"), b"one\r\ntwo\r\nthree\r\n").unwrap();
        let raw = dir.path().to_string_lossy().into_owned();
        let blob = crate::engine::GitReader::get_file_blob(&raw, "win.txt", None).unwrap();
        assert_eq!(blob.eol, Some(crate::engine::text_shape::LineEnding::Crlf));
        assert_eq!(blob.invalid_utf8_bytes, 0);

        editor_round_trip(dir.path(), "win.txt", |text| {
            text.replace("two", "TWO\nand more")
        })
        .expect("save");

        assert_eq!(
            std::fs::read(dir.path().join("win.txt")).unwrap(),
            b"one\r\nTWO\r\nand more\r\nthree\r\n"
        );
    }

    #[test]
    fn editor_round_trip_keeps_lf_files_byte_exact() {
        let dir = tempfile::TempDir::new().unwrap();
        init_plain_git_repo(dir.path());
        std::fs::write(dir.path().join("unix.txt"), "one\ntwo\ncafé\n").unwrap();

        editor_round_trip(dir.path(), "unix.txt", |text| text.replace("two", "TWO")).expect("save");

        assert_eq!(
            std::fs::read(dir.path().join("unix.txt")).unwrap(),
            "one\nTWO\ncafé\n".as_bytes()
        );
    }

    #[test]
    fn editor_round_trip_never_rewrites_latin1_bytes() {
        let dir = tempfile::TempDir::new().unwrap();
        init_plain_git_repo(dir.path());
        let original = b"caf\xe9\nna\xefve\n".to_vec();
        std::fs::write(dir.path().join("latin1.txt"), &original).unwrap();
        let raw = dir.path().to_string_lossy().into_owned();
        let blob = crate::engine::GitReader::get_file_blob(&raw, "latin1.txt", None).unwrap();
        assert_eq!(
            blob.invalid_utf8_bytes, 2,
            "the reader must report the lossy decode"
        );

        let err = editor_round_trip(dir.path(), "latin1.txt", |text| text.replace("na", "NA"))
            .expect_err("a lossy decode must not be saved");
        assert!(
            err.contains("2 byte(s)") && err.contains("not valid UTF-8"),
            "got: {err}",
            err = err.message()
        );

        assert_eq!(
            std::fs::read(dir.path().join("latin1.txt")).unwrap(),
            original,
            "a lossy decode must never be written back over the original bytes"
        );
    }

    #[test]
    fn editor_round_trip_refuses_mixed_line_endings_untouched() {
        let dir = tempfile::TempDir::new().unwrap();
        init_plain_git_repo(dir.path());
        let original = b"one\r\ntwo\nthree\r\n".to_vec();
        std::fs::write(dir.path().join("mixed.txt"), &original).unwrap();
        let raw = dir.path().to_string_lossy().into_owned();
        let blob = crate::engine::GitReader::get_file_blob(&raw, "mixed.txt", None).unwrap();
        assert_eq!(blob.eol, Some(crate::engine::text_shape::LineEnding::Mixed));

        let err = editor_round_trip(dir.path(), "mixed.txt", |text| text.replace("two", "TWO"))
            .expect_err("mixed endings cannot be kept per line");
        assert!(
            err.contains("mixes line endings"),
            "got: {err}",
            err = err.message()
        );
        assert_eq!(
            std::fs::read(dir.path().join("mixed.txt")).unwrap(),
            original
        );
    }

    fn open_base(raw: &str, file: &str) -> String {
        crate::engine::GitReader::get_file_blob(raw, file, None)
            .unwrap()
            .disk_base
            .expect("a working-tree read carries a base")
    }

    #[test]
    fn save_with_stale_base_is_refused_and_disk_keeps_external_edit() {
        let dir = tempfile::TempDir::new().unwrap();
        init_plain_git_repo(dir.path());
        std::fs::write(dir.path().join("a.txt"), "one\n").unwrap();
        let raw = dir.path().to_string_lossy().into_owned();
        let base = open_base(&raw, "a.txt");
        std::fs::write(dir.path().join("a.txt"), "agent wrote this\n").unwrap();
        let err = sandbox_save_edited_text(&raw, "a.txt", "my draft\n", Some(&base))
            .expect_err("stale base");
        match err {
            FileWriteError::ChangedOnDisk {
                expected, actual, ..
            } => {
                assert_eq!(expected, base);
                assert_eq!(actual, open_base(&raw, "a.txt"));
            }
            other => panic!("expected changed_on_disk, got {other:?}"),
        }
        assert_eq!(
            std::fs::read(dir.path().join("a.txt")).unwrap(),
            b"agent wrote this\n"
        );
    }

    #[test]
    fn save_with_current_base_succeeds() {
        let dir = tempfile::TempDir::new().unwrap();
        init_plain_git_repo(dir.path());
        std::fs::write(dir.path().join("a.txt"), "one\n").unwrap();
        let raw = dir.path().to_string_lossy().into_owned();
        let base = open_base(&raw, "a.txt");
        sandbox_save_edited_text(&raw, "a.txt", "two\n", Some(&base)).expect("current base");
        assert_eq!(std::fs::read(dir.path().join("a.txt")).unwrap(), b"two\n");
    }

    #[test]
    fn saved_returns_new_base() {
        let dir = tempfile::TempDir::new().unwrap();
        init_plain_git_repo(dir.path());
        std::fs::write(dir.path().join("a.txt"), "one\n").unwrap();
        let raw = dir.path().to_string_lossy().into_owned();
        let base = open_base(&raw, "a.txt");
        let saved = sandbox_save_edited_text(&raw, "a.txt", "two\n", Some(&base)).unwrap();
        assert_eq!(saved.disk_base, open_base(&raw, "a.txt"));
        // The returned base is the one the next save of the same draft carries.
        sandbox_save_edited_text(&raw, "a.txt", "three\n", Some(&saved.disk_base))
            .expect("chained save");
    }

    #[test]
    fn view_only_reads_skip_the_base_and_the_editor_open_keeps_it() {
        let dir = tempfile::TempDir::new().unwrap();
        init_plain_git_repo(dir.path());
        std::fs::write(dir.path().join("a.txt"), "one\n").unwrap();
        let raw = dir.path().to_string_lossy().into_owned();
        let open = crate::engine::GitReader::get_file_blob(&raw, "a.txt", None).unwrap();
        assert!(
            open.disk_base.is_some(),
            "the editor open must carry a base"
        );
        let view = crate::engine::GitReader::get_file_blob_view(&raw, "a.txt", None).unwrap();
        assert_eq!(
            view.disk_base, None,
            "a view-only read must not pay for one"
        );
        assert_eq!(view.text, open.text);
        assert_eq!(
            crate::engine::GitReader::get_file_content(&raw, "a.txt", None).unwrap(),
            "one\n"
        );
    }

    #[test]
    fn crlf_base_round_trips() {
        let dir = tempfile::TempDir::new().unwrap();
        init_plain_git_repo(dir.path());
        std::fs::write(dir.path().join("w.txt"), "a\r\nb\r\n").unwrap();
        let raw = dir.path().to_string_lossy().into_owned();
        let base = open_base(&raw, "w.txt");
        let saved = sandbox_save_edited_text(&raw, "w.txt", "a\nB\n", Some(&base)).unwrap();
        assert_eq!(
            std::fs::read(dir.path().join("w.txt")).unwrap(),
            b"a\r\nB\r\n"
        );
        assert_eq!(saved.disk_base, open_base(&raw, "w.txt"));
    }

    #[test]
    fn a_file_renamed_while_open_reports_absent_and_overwrite_recreates_it() {
        let dir = tempfile::TempDir::new().unwrap();
        init_plain_git_repo(dir.path());
        std::fs::write(dir.path().join("a.txt"), "one\n").unwrap();
        let raw = dir.path().to_string_lossy().into_owned();
        let base = open_base(&raw, "a.txt");
        std::fs::rename(dir.path().join("a.txt"), dir.path().join("b.txt")).unwrap();
        let err = sandbox_save_edited_text(&raw, "a.txt", "x\n", Some(&base)).expect_err("gone");
        let FileWriteError::ChangedOnDisk { actual, .. } = err else {
            panic!("expected changed_on_disk, got {err:?}");
        };
        assert_eq!(actual, "absent");
        sandbox_save_edited_text(&raw, "a.txt", "x\n", Some(&actual)).expect("overwrite");
        assert_eq!(std::fs::read(dir.path().join("a.txt")).unwrap(), b"x\n");
    }

    /// Overwrite keeps the user's buffer when the encoder cannot round-trip
    /// what is on disk, and an ordinary save of the same file is still refused.
    #[test]
    fn overwrite_writes_the_buffer_byte_exactly_over_unencodable_disk_files() {
        let dir = tempfile::TempDir::new().unwrap();
        init_plain_git_repo(dir.path());
        let raw = dir.path().to_string_lossy().into_owned();
        for (name, on_disk) in [
            ("mixed.txt", b"a\r\nb\nc\r\n".as_slice()),
            ("latin1.txt", b"caf\xe9\n".as_slice()),
        ] {
            std::fs::write(dir.path().join(name), on_disk).unwrap();
            let base = open_base(&raw, name);
            let refused = sandbox_save_edited_text(&raw, name, "mine\r\nline\n", Some(&base))
                .expect_err("an ordinary save is still refused");
            assert!(
                matches!(refused, FileWriteError::Refused { .. }),
                "{refused:?}"
            );
            assert_eq!(std::fs::read(dir.path().join(name)).unwrap(), on_disk);
            let saved = sandbox_overwrite_edited_text(&raw, name, "mine\r\nline\n", Some(&base))
                .unwrap_or_else(|e| panic!("{name}: {e}"));
            assert_eq!(
                std::fs::read(dir.path().join(name)).unwrap(),
                b"mine\r\nline\n",
                "{name}: the buffer, byte for byte"
            );
            assert_eq!(saved.disk_base, open_base(&raw, name));
        }
    }

    #[test]
    fn overwrite_still_judges_the_base_and_keeps_crlf_for_a_clean_crlf_file() {
        let dir = tempfile::TempDir::new().unwrap();
        init_plain_git_repo(dir.path());
        let raw = dir.path().to_string_lossy().into_owned();
        std::fs::write(dir.path().join("w.txt"), "a\r\nb\r\n").unwrap();
        let base = open_base(&raw, "w.txt");
        std::fs::write(dir.path().join("w.txt"), "moved\r\n").unwrap();
        let err = sandbox_overwrite_edited_text(&raw, "w.txt", "x\n", Some(&base))
            .expect_err("a stale base is refused");
        assert!(
            matches!(err, FileWriteError::ChangedOnDisk { .. }),
            "{err:?}"
        );
        let current = open_base(&raw, "w.txt");
        sandbox_overwrite_edited_text(&raw, "w.txt", "x\ny\n", Some(&current)).unwrap();
        assert_eq!(
            std::fs::read(dir.path().join("w.txt")).unwrap(),
            b"x\r\ny\r\n"
        );
        assert!(sandbox_overwrite_edited_text(&raw, ".git/config", "x", None).is_err());
    }

    #[test]
    fn get_file_blob_reports_no_text_shape_for_binary_files() {
        let dir = tempfile::TempDir::new().unwrap();
        init_plain_git_repo(dir.path());
        std::fs::write(dir.path().join("data.bin"), b"\x00\xff\r\n").unwrap();
        let raw = dir.path().to_string_lossy().into_owned();
        let blob = crate::engine::GitReader::get_file_blob(&raw, "data.bin", None).unwrap();
        assert!(blob.is_binary);
        assert_eq!((blob.invalid_utf8_bytes, blob.eol), (0, None));
    }

    #[test]
    fn get_file_blob_returns_text_shape_and_image_mime_for_svg() {
        let dir = tempfile::TempDir::new().unwrap();
        init_plain_git_repo(dir.path());
        let svg = "<svg xmlns=\"http://www.w3.org/2000/svg\" viewBox=\"0 0 16 16\">\r\n  <circle cx=\"8\" cy=\"8\" r=\"6\"/>\r\n</svg>\r\n";
        std::fs::write(dir.path().join("icon.svg"), svg.as_bytes()).unwrap();
        let raw = dir.path().to_string_lossy().into_owned();
        let blob = crate::engine::GitReader::get_file_blob(&raw, "icon.svg", None).unwrap();
        assert!(blob.is_image);
        assert!(!blob.is_binary);
        assert_eq!(blob.mime, "image/svg+xml");
        assert_eq!(blob.text.as_deref(), Some(svg));
        assert_eq!(blob.base64, None);
        assert_eq!(blob.invalid_utf8_bytes, 0);
        assert_eq!(blob.eol, Some(crate::engine::text_shape::LineEnding::Crlf));
        assert!(blob.disk_base.is_some());
    }

    #[test]
    fn get_file_blob_treats_nul_containing_svg_as_binary_not_image() {
        let dir = tempfile::TempDir::new().unwrap();
        init_plain_git_repo(dir.path());
        std::fs::write(dir.path().join("broken.svg"), b"<svg>\x00</svg>").unwrap();
        let raw = dir.path().to_string_lossy().into_owned();
        let blob = crate::engine::GitReader::get_file_blob(&raw, "broken.svg", None).unwrap();
        assert!(blob.is_binary);
        assert!(!blob.is_image);
        assert_eq!(blob.text, None);
        assert!(blob.base64.is_some());
        assert_eq!((blob.invalid_utf8_bytes, blob.eol), (0, None));
    }

    fn init_plain_git_repo(dir: &Path) {
        let output = std::process::Command::new("git")
            .arg("init")
            .current_dir(dir)
            .output_locked()
            .expect("spawn git init");
        assert!(output.status.success());
        crate::test_support::trust_repo(dir);
    }

    /// A history window is read as one long walk cut into chunks. Cancelled at that
    /// walk, it keeps nothing in `ref_cache` and leaves no state for the next
    /// call: a later call walks again and returns the whole window.
    #[cfg(unix)]
    #[test]
    fn a_cancelled_history_read_ahead_keeps_nothing_and_leaks_nothing_into_the_next_call() {
        use super::{with_history_chunk, GitReader};
        use crate::graph::RefScope;
        let repo = crate::test_support::git_repo();
        for n in 0..12 {
            crate::test_support::git_in(
                repo.path(),
                &["commit", "--allow-empty", "-q", "-m", &format!("c{n}")],
            );
        }
        let path = repo.path().to_str().unwrap().to_string();
        let window = |path: &str| {
            GitReader::read_commit_history_paged(path, 0, 10, None, None, RefScope::Named)
        };
        crate::engine::ref_cache::eager(|| {
            with_history_chunk(3, || {
                // The window's first walk is cancelled as it starts, by the caller
                // leaving: the hook is the caller's abort landing at that spawn.
                let scope =
                    crate::engine::process::read_cancel::ReadScope::open(Some("rc-readahead"));
                let outcome = {
                    let _in = scope.enter();
                    crate::engine::process::with_forced_spawn_failure_then(
                        || {
                            crate::engine::process::read_cancel::cancel("rc-readahead");
                        },
                        || window(&path),
                    )
                };
                assert!(
                    outcome.is_err(),
                    "the cancelled window must not return rows"
                );
                drop(scope);

                // Nothing was kept: the same window, asked again, walks.
                let (again, walks) = crate::engine::process::spawn_labels_during(|| window(&path));
                let rows = again.expect("a later call is a fresh read");
                assert_eq!(rows.len(), 10, "the whole window comes back");
                assert!(
                    walks.iter().any(|label| label == "git log"),
                    "an answer was kept from the cancelled read: {walks:?}"
                );

                // And what that call kept is whole: asked a third time, it is served.
                let (third, walks) = crate::engine::process::spawn_labels_during(|| window(&path));
                assert_eq!(third.unwrap().len(), rows.len());
                assert!(
                    !walks.iter().any(|label| label == "git log"),
                    "the control: a complete window is kept ({walks:?})"
                );
            })
        });
    }

    fn repo_with_commit() -> tempfile::TempDir {
        let dir = tempfile::TempDir::new().unwrap();
        git_in(dir.path(), &["init", "-q", "-b", "main"]);
        commit_at(dir.path(), "one", 1_700_000_000, "a@example.com");
        git_in(dir.path(), &["branch", "x"]);
        dir
    }

    // ---- unborn HEAD -------------------------------------------------------------

    fn head_error(repo: &Path) -> String {
        git_text(repo, &["log", "-n1", "--format=%H"])
            .expect_err("HEAD does not resolve")
            .into_message()
    }

    #[test]
    fn fresh_init_and_orphan_branch_are_unborn() {
        let fresh = tempfile::TempDir::new().unwrap();
        git_in(fresh.path(), &["init", "-q", "-b", "main"]);
        assert!(head_is_unborn(fresh.path(), &head_error(fresh.path())));
        let p = fresh.path().to_str().unwrap();
        assert!(GitReader::pulse_report(p, None).unwrap().commits.is_empty());
        assert!(GitReader::dora_report(p, Some(90)).is_ok());

        let repo = repo_with_commit();
        git_in(repo.path(), &["checkout", "-q", "--orphan", "o"]);
        assert!(head_is_unborn(repo.path(), &head_error(repo.path())));
        // `main` still has history, so the named walk is an answer, not an error.
        assert!(GitReader::pulse_report(repo.path().to_str().unwrap(), None).is_ok());
    }

    #[test]
    fn a_linked_worktree_with_an_unborn_branch_is_unborn() {
        let repo = repo_with_commit();
        let wt_parent = tempfile::TempDir::new().unwrap();
        let wt = wt_parent.path().join("wt");
        git_in(
            repo.path(),
            &[
                "worktree",
                "add",
                "-q",
                "--orphan",
                "-b",
                "wtb",
                wt.to_str().unwrap(),
            ],
        );
        assert!(head_is_unborn(&wt, &head_error(&wt)), "{}", head_error(&wt));
    }

    #[test]
    fn a_damaged_loose_ref_is_not_unborn() {
        for garbage in ["garbage\n", ""] {
            let repo = repo_with_commit();
            git_in(repo.path(), &["branch", "-D", "x"]);
            std::fs::write(repo.path().join(".git/refs/heads/main"), garbage).unwrap();
            let err = head_error(repo.path());
            assert!(!head_is_unborn(repo.path(), &err), "{garbage:?}: {err}");
            let p = repo.path().to_str().unwrap();
            assert!(GitReader::pulse_report(p, None).is_err(), "{garbage:?}");
            assert!(GitReader::dora_report(p, Some(90)).is_err(), "{garbage:?}");
        }
    }

    #[test]
    fn a_packed_only_ref_resolves_and_is_not_unborn() {
        let repo = repo_with_commit();
        git_in(repo.path(), &["pack-refs", "--all"]);
        assert!(!repo.path().join(".git/refs/heads/main").exists());
        let p = repo.path().to_str().unwrap();
        assert_eq!(GitReader::pulse_report(p, None).unwrap().commits.len(), 1);
    }

    /// BREAK: git calls a branch whose ref path is an (empty) DIRECTORY unborn
    /// (`your current branch 'main' does not have any commits yet`), but
    /// `head_ref_is_absent` tests `Path::exists`, which is true for a directory. A
    /// leftover empty `refs/heads/feature/` directory after `feature/x` was
    /// deleted, with HEAD on a new unborn `feature`, is a real unborn repository
    /// that is reported as an error.
    #[test]
    fn an_unborn_branch_whose_ref_path_is_an_empty_directory_is_unborn() {
        let dir = tempfile::TempDir::new().unwrap();
        git_in(dir.path(), &["init", "-q", "-b", "main"]);
        std::fs::create_dir_all(dir.path().join(".git/refs/heads/main")).unwrap();
        let err = head_error(dir.path());
        assert!(err.contains("does not have any commits"), "{err}");
        assert!(head_is_unborn(dir.path(), &err), "{err}");
        let p = dir.path().to_str().unwrap();
        assert!(GitReader::pulse_report(p, None).unwrap().commits.is_empty());
        assert!(GitReader::dora_report(p, Some(90)).is_ok());
    }

    /// Reftable: refs are not files, so `rev-parse --git-path refs/heads/main`
    /// names a path that never exists. An unborn branch is correctly unborn; the
    /// absent-file test cannot tell a present-but-broken reftable ref from an
    /// absent one (see the report: unverified, no way found to damage one).
    #[test]
    fn a_fresh_reftable_repo_is_unborn() {
        let dir = tempfile::TempDir::new().unwrap();
        let init = std::process::Command::new("git")
            .args(["init", "-q", "-b", "main", "--ref-format=reftable"])
            .arg(dir.path())
            .output_locked()
            .unwrap();
        if !init.status.success() {
            return;
        }
        // GitPulse's repository trust gate refuses a reftable repository before
        // any read, so the classifier is never asked: the git probe itself says so.
        let error = git_text(dir.path(), &["log", "-n1", "--format=%H"]).expect_err("no commits");
        assert!(
            error.contains("REPOSITORY_TRUST_REQUIRED")
                || head_is_unborn(dir.path(), error.message()),
            "{error}",
            error = error.message()
        );
    }

    /// A deferred or timed-out probe never reads as unborn.
    #[test]
    fn a_probe_that_did_not_run_is_not_unborn() {
        let dir = tempfile::TempDir::new().unwrap();
        git_in(dir.path(), &["init", "-q", "-b", "main"]);
        for err in [
        "git log timed out after 90s",
        "git log deferred under load after 0.500s: the git spawn rate limit admitted nothing sooner",
        "fatal: not a git repository",
    ] {
        assert!(!head_is_unborn(dir.path(), err), "{err}");
    }
    }

    fn synthesized_test_pat() -> String {
        format!("ghp_{}", "1234567890abcdefghijklmnopqrstuvwxyz")
    }

    #[test]
    fn diff_payload_annotates_secret_lines_without_modifying_text() {
        let secret = synthesized_test_pat();
        let raw = format!(
            "diff --git a/cfg.env b/cfg.env\n\
             --- a/cfg.env\n\
             +++ b/cfg.env\n\
             @@ -1,2 +1,3 @@\n\
              SAFE=1\n\
             +TOKEN={secret}\n\
              DONE=1\n"
        );
        let payload = GitReader::diff_payload(raw.clone());
        assert_eq!(payload.text, raw, "DiffPayload.text must stay unmodified");
        assert_eq!(payload.secret_findings_total, 1);
        assert_eq!(
            payload.secret_findings,
            vec![SecretFinding {
                line_index: 5,
                rule: "github personal access token".to_string(),
            }]
        );
        // Never leak matched credential bytes into serialized findings.
        let json = serde_json::to_string(&payload.secret_findings).unwrap();
        assert!(!json.contains(&secret));
    }

    #[test]
    fn diff_payload_caps_secret_findings_at_max_reported_hits_and_tracks_total() {
        let secret = synthesized_test_pat();
        let total_secret_lines = crate::leak_scan::MAX_REPORTED_HITS + 15;
        let mut raw = String::from("diff --git a/many.env b/many.env\n@@ -0,0 +1,215 @@\n");
        for i in 0..total_secret_lines {
            raw.push_str(&format!("+KEY_{i}={secret}\n"));
        }
        let payload = GitReader::diff_payload(raw.clone());
        assert_eq!(payload.text, raw);
        assert_eq!(
            payload.secret_findings.len(),
            crate::leak_scan::MAX_REPORTED_HITS
        );
        assert_eq!(payload.secret_findings_total, total_secret_lines);
        assert_eq!(payload.secret_findings[0].line_index, 2);
        assert_eq!(
            payload.secret_findings[crate::leak_scan::MAX_REPORTED_HITS - 1].line_index,
            2 + crate::leak_scan::MAX_REPORTED_HITS - 1
        );
    }

    #[test]
    fn get_file_diff_populates_secret_findings_with_accurate_line_indices() {
        let dir = tempfile::TempDir::new().unwrap();
        git_in(dir.path(), &["init", "-q", "-b", "main"]);
        git_in(dir.path(), &["config", "user.name", "Test"]);
        git_in(dir.path(), &["config", "user.email", "test@example.com"]);
        std::fs::write(dir.path().join("app.env"), "APP_ENV=dev\n").unwrap();
        git_in(dir.path(), &["add", "app.env"]);
        git_in(dir.path(), &["commit", "-q", "-m", "init"]);

        let secret = synthesized_test_pat();
        std::fs::write(
            dir.path().join("app.env"),
            format!("APP_ENV=dev\nAPI_TOKEN={secret}\n"),
        )
        .unwrap();

        let repo_path = dir.path().to_string_lossy().to_string();
        let payload = GitReader::get_file_diff(&repo_path, "app.env", false, false)
            .expect("get_file_diff succeeds");
        assert!(payload.text.contains(&secret), "raw diff text is preserved");
        assert_eq!(payload.secret_findings_total, 1);
        assert_eq!(payload.secret_findings.len(), 1);
        let finding = &payload.secret_findings[0];
        assert_eq!(finding.rule, "github personal access token");
        let lines: Vec<&str> = payload.text.split('\n').collect();
        assert!(
            lines[finding.line_index].contains(&secret),
            "line_index {} did not point at the secret line: {:?}",
            finding.line_index,
            lines.get(finding.line_index)
        );
    }

    #[test]
    fn get_reflog_page_returns_disjoint_offset_slices_with_adjusted_selectors_and_total() {
        let repo = repo_with_commit();
        let p = repo.path();
        for i in 1..=4 {
            std::fs::write(p.join("f.txt"), format!("v{i}\n")).unwrap();
            git_in(p, &["add", "f.txt"]);
            git_in(p, &["commit", "-q", "-m", &format!("commit {i}")]);
        }
        let repo_str = p.to_str().unwrap();
        let full = GitReader::get_reflog(repo_str, 50).expect("full reflog");
        assert!(full.len() >= 5);

        let page1 = GitReader::get_reflog_page(repo_str, 2, 0).expect("page 1");
        assert_eq!(page1.total, full.len());
        assert_eq!(page1.entries.len(), 2);
        assert!(page1.has_more);
        assert_eq!(page1.next_offset, 2);
        assert_eq!(page1.entries[0].selector, "HEAD@{0}");
        assert_eq!(page1.entries[1].selector, "HEAD@{1}");
        assert_eq!(page1.entries[0].commit_id, full[0].commit_id);
        assert_eq!(page1.entries[1].commit_id, full[1].commit_id);

        let page2 = GitReader::get_reflog_page(repo_str, 2, page1.next_offset).expect("page 2");
        assert_eq!(page2.total, full.len());
        assert_eq!(page2.entries.len(), 2);
        assert_eq!(page2.next_offset, 4);
        assert_eq!(page2.entries[0].index, 2);
        assert_eq!(page2.entries[0].selector, "HEAD@{2}");
        assert_eq!(page2.entries[1].index, 3);
        assert_eq!(page2.entries[1].selector, "HEAD@{3}");
        assert_eq!(page2.entries[0].commit_id, full[2].commit_id);
        assert_eq!(page2.entries[1].commit_id, full[3].commit_id);

        let rest = GitReader::get_reflog_page(repo_str, 20, page2.next_offset).expect("rest");
        assert_eq!(rest.total, full.len());
        assert!(!rest.has_more);
        assert_eq!(rest.next_offset, full.len());
        assert_eq!(rest.entries.len(), full.len() - 4);
        assert_eq!(rest.entries[0].selector, "HEAD@{4}");

        let past_end = GitReader::get_reflog_page(repo_str, 5, full.len() + 10).expect("past end");
        assert_eq!(past_end.total, full.len());
        assert!(past_end.entries.is_empty());
        assert!(!past_end.has_more);
        assert_eq!(past_end.next_offset, full.len());
    }
}
