// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Secret scan of what a push sends, and the push gate on it. [`guard_land`]
//! is the same scan for a branch landing on a target.
//!
//! A push sends every commit reachable from the refs it updates that the
//! remote does not already have. For each of those commits this reads what
//! the commit itself added — the added lines of its diff against its parent,
//! and the whole blob of every file git calls binary — the way
//! [`super::staged`] reads the index: the same parser ([`parse_patch`],
//! [`parse_raw`]), the same detector ([`Tally`]) and the same blob reader
//! ([`super::staged::scan_blobs`]).
//!
//! **What "the remote already has" means here.** Everything reachable from
//! the remote's tracking refs, `refs/remotes/<remote>/*`, as the last fetch
//! recorded them. For a branch with no upstream that already covers the
//! merge-base with the default branch (it is reachable from
//! `refs/remotes/<remote>/<default>`), and it is tighter: commits that are on
//! any branch the remote has are left out too, so a new branch cut from a
//! teammate's published branch is scanned only for its own commits. A remote
//! with no tracking refs (a new, empty remote) has nothing, and every
//! reachable commit is in range, up to [`RangeLimits::commits`].
//!
//! One case reads less than git sends: a branch deleted on the remote whose
//! tracking ref was never pruned still counts as the remote's. A stale ref in
//! the other direction (the remote moved on) only makes the scan read more.
//!
//! **Which refs.** The branch the push names; otherwise what git would push
//! with no arguments, always read as a superset of what it sends:
//! - `remote.<name>.mirror`: every ref under `refs/`. A mirror sends
//!   backups, snapshots and notes too, not only branches and tags.
//! - `remote.<name>.push` refspecs: each one's source. A glob reads every ref
//!   under its prefix, `:` reads every branch and tag, and a plain source
//!   reads the revision it names.
//! - `push.default=matching`: every local branch and tag.
//! - Otherwise: the current branch.
//!
//! A push with `--follow-tags` ([`PushRefs::BranchFollowingTags`]) also sends
//! annotated tags. Git picks those the remote lacks that point at a commit
//! reachable from a pushed ref or from any ref the remote has; every annotated
//! tag reachable from those is read here.
//!
//! A ref pointing at a tree or blob rather than a commit is counted as a skip.
//!
//! **Merges.** A merge is read with `--remerge-diff`: its diff against what
//! git's own merge of its parents would have produced, so the lines a person
//! added while resolving it (or slipped into it) are read, and the parents'
//! own changes are not read again. Git does not remerge an octopus merge
//! (three or more parents); one is counted as a skip, never passed.
//!
//! **Bounds.** At most [`RangeLimits::commits`] commits, [`RangeLimits::
//! patch_bytes`] bytes of patch and [`RangeLimits::time`] of git time per
//! scan, plus [`super::staged`]'s blob budgets. Each bound reached is a
//! counted skip, and a skip refuses the push like a finding does.
//!
//! **Messages.** The full message of every commit in range is read, and the
//! body (message and signature) of every annotated tag object the refs above
//! name. A remote's tags have no tracking refs, so a push that sends every tag,
//! or follows tags, reads the messages of tags the remote already has too.
//!
//! **Not covered.** The message of a tag git adds to a branch push because the
//! user's own configuration says so (`push.followTags`); a push GitPulse does not run (a shell or an agent's
//! `git push`, the console's argv), unless the repository has the scan as a git
//! hook ([`crate::hooks::git_hooks`]); and a ref that moves between this scan and
//! the push, which sends what the ref then holds. Missing objects are not
//! fetched from a promisor remote: a commit whose objects are not all here
//! fails the scan.

use super::staged::{
    refusal, refuse_unless_shown, scan_blobs, scan_diff_into, scan_message, Gate, Policy,
    ScanFailure,
};
use super::{
    note_scan_completed, pair_sections, parse_patch, parse_raw, Paired, RawEntry, SkipReason,
    Tally, ENGINE,
};
use crate::engine::git_cli::{git, git_captured, git_observed, git_with_stdin, without_lazy_fetch};
use crate::engine::process::{is_timed_out, Incomplete, DEFAULT_TIMEOUT, MAX_OUTPUT_BYTES};
use crate::ipc_error::CommandError;
use std::collections::HashSet;
use std::path::Path;
use std::time::{Duration, Instant};

/// The bounds one push scan works within.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RangeLimits {
    /// Commits read, newest first. The rest are one counted skip.
    pub commits: usize,
    /// Bytes of `git log -p` output read across the whole scan.
    pub patch_bytes: u64,
    /// Wall time for the commits' diffs. A batch git has not finished by then
    /// is stopped, and it and every commit after it are counted as skipped.
    pub time: Duration,
}

impl RangeLimits {
    /// What a push from GitPulse is scanned within.
    ///
    /// Measured by `benches/leak_scan.rs` (2026-11-15, 18 CPUs, load 16):
    /// 20 commits of 50 added lines scan in 228 ms p50 and 500 commits
    /// (2.3 MB of patch) in 792 ms p50. So the commit limit is reached at
    /// about 2.6 s of scanning on such commits, the time limit is for
    /// large commits or a starved host, and the byte limit sits about a
    /// hundred times above the 500-commit row.
    pub const DEFAULT: Self = Self {
        commits: 2_000,
        patch_bytes: 256 * 1024 * 1024,
        time: Duration::from_secs(60),
    };

    /// What a landing is scanned within. Less time than a push: the lanes
    /// behind it wait, and reaching a bound does not refuse a landing.
    pub const LAND: Self = Self {
        time: Duration::from_secs(20),
        ..Self::DEFAULT
    };
}

/// Commits read per `git log` run. A batch whose patch overflows the
/// runner's output cap is split in half and read again.
const BATCH_COMMITS: usize = 64;

/// Commits named in one `git for-each-ref --merged`, which takes them only as
/// arguments.
const MERGED_TIPS: usize = 512;

/// Which refs a push updates.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PushRefs<'a> {
    /// `git push [<remote> [<branch>]]`: the named branch, or what git
    /// pushes when none is named.
    Branch(Option<&'a str>),
    /// The same with `--follow-tags`, which adds annotated tags.
    BranchFollowingTags(Option<&'a str>),
    /// One tag, `refs/tags/<name>`.
    Tag(&'a str),
    /// The notes commit `commit`, for a remote whose own notes ref is at
    /// `remote_has`. Notes are tracked outside `refs/remotes/`, so the caller
    /// says what the remote has.
    Notes {
        commit: &'a str,
        remote_has: Option<&'a str>,
    },
}

/// What a push would send, by object id: the commits reachable from
/// `include` and from none of `exclude`. Resolved once, so a ref moved by
/// someone else while the scan runs cannot change what is read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PushRange {
    pub remote: String,
    pub include: Vec<String>,
    pub exclude: Vec<String>,
    /// Refs the push would send that do not point at a commit.
    pub non_commits: Vec<String>,
    /// Annotated tag objects the push would send: (name, tag object id).
    pub tags: Vec<(String, String)>,
}

/// A completed scan of a push's commits.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RangeScan {
    pub tally: Tally,
    /// Commits whose diffs were read.
    pub commits_scanned: u64,
    pub duration_ms: u64,
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).trim().to_string()
}

/// A git read whose non-zero exit is an answer ("not set"), not a failure.
pub(super) fn optional(repo: &Path, args: &[&str]) -> Result<Option<String>, ScanFailure> {
    let run = git_captured(repo, args)
        .map_err(|_| ScanFailure("git could not read which refs the push sends".into()))?;
    if run.incomplete.is_some() {
        return Err(ScanFailure(
            "git's answer about which refs the push sends was cut short".into(),
        ));
    }
    Ok(match run.status_code {
        0 => Some(text(&run.stdout)),
        1 => None,
        _ => {
            return Err(ScanFailure(
                "git could not read which refs the push sends".into(),
            ))
        }
    })
}

/// Commit ids the refs matching `patterns` point at, peeled through tags;
/// refs that do not end at a commit go to `non_commits`. The annotated tag
/// objects peeled through go to `tags`.
pub(super) fn ref_commits(
    repo: &Path,
    patterns: &[&str],
    include: &mut Vec<String>,
    non_commits: &mut Vec<String>,
    tags: &mut Vec<(String, String)>,
) -> Result<(), ScanFailure> {
    let mut args = vec![
        "for-each-ref",
        "--format=%(refname)%00%(objectname)%00%(objecttype)%00%(*objectname)%00%(*objecttype)",
    ];
    args.extend_from_slice(patterns);
    let out = git(repo, &args)
        .map_err(|_| ScanFailure("git could not list the refs the push would send".into()))?;
    for line in out.split(|b| *b == b'\n').filter(|l| !l.is_empty()) {
        let fields: Vec<String> = line
            .split(|b| *b == 0)
            .map(|f| String::from_utf8_lossy(f).into_owned())
            .collect();
        let [name, oid, kind, peeled, peeled_kind] = fields.as_slice() else {
            return Err(ScanFailure(
                "git listed the refs the push would send in an unexpected form".into(),
            ));
        };
        match (kind.as_str(), peeled_kind.as_str()) {
            ("commit", _) => include.push(oid.clone()),
            ("tag", "commit") => {
                tags.push((name.clone(), oid.clone()));
                include.push(peeled.clone());
            }
            _ => non_commits.push(name.clone()),
        }
    }
    Ok(())
}

/// The commit a pushed name resolves to. Git resolves it the way it resolves
/// any revision, so a name with no branch behind it can still push a tag.
fn named_commit(
    repo: &Path,
    name: &str,
    include: &mut Vec<String>,
    non_commits: &mut Vec<String>,
    tags: &mut Vec<(String, String)>,
) -> Result<(), ScanFailure> {
    if let Some(oid) = optional(repo, &["rev-parse", "--verify", "--quiet", name])? {
        let peeled = format!("{oid}^{{commit}}");
        match optional(repo, &["rev-parse", "--verify", "--quiet", &peeled])? {
            Some(commit) => {
                // Only a tag object peels to a commit other than itself.
                if commit != oid {
                    tags.push((name.to_string(), oid));
                }
                include.push(commit);
            }
            None => non_commits.push(name.to_string()),
        }
    }
    Ok(())
}

/// What one configured `remote.<name>.push` refspec sends, read as a
/// superset: a glob source reads every ref under its prefix, `:` (matching)
/// every branch and tag, and a plain source the revision it names. A refspec
/// with no source deletes a remote ref and sends nothing.
fn refspec_commits(
    repo: &Path,
    refspec: &str,
    include: &mut Vec<String>,
    non_commits: &mut Vec<String>,
    tags: &mut Vec<(String, String)>,
) -> Result<(), ScanFailure> {
    let spec = refspec.trim_start_matches('+');
    if spec.starts_with('^') {
        // A negative refspec only narrows the others; reading more is safe.
        return Ok(());
    }
    if spec == ":" {
        return ref_commits(
            repo,
            &["refs/heads/", "refs/tags/"],
            include,
            non_commits,
            tags,
        );
    }
    let source = spec.split_once(':').map_or(spec, |(source, _)| source);
    if source.is_empty() {
        return Ok(());
    }
    match source.split_once('*') {
        Some((prefix, _)) => {
            // `for-each-ref` matches a pattern ending in `/` as a prefix.
            let prefix = match prefix.rfind('/') {
                Some(slash) => &prefix[..=slash],
                None => "refs/",
            };
            ref_commits(repo, &[prefix], include, non_commits, tags)
        }
        None => named_commit(repo, source, include, non_commits, tags),
    }
}

/// The annotated tags that point at a commit reachable from one of `tips`. A
/// tag of a tag is one too; [`scan_tag_messages`] reads through it.
fn followed_tags(
    repo: &Path,
    tips: &[String],
    tags: &mut Vec<(String, String)>,
) -> Result<(), ScanFailure> {
    let merged: Vec<String> = tips.iter().map(|oid| format!("--merged={oid}")).collect();
    for merged in merged.chunks(MERGED_TIPS) {
        let mut args = vec![
            "for-each-ref",
            "--format=%(objecttype)%00%(objectname)%00%(refname)",
        ];
        args.extend(merged.iter().map(String::as_str));
        args.push("refs/tags/");
        let out = git(repo, &args)
            .map_err(|_| ScanFailure("git could not list the tags the push would send".into()))?;
        for line in String::from_utf8_lossy(&out).lines() {
            let mut fields = line.splitn(3, '\0');
            let (Some(kind), Some(oid), Some(name)) = (fields.next(), fields.next(), fields.next())
            else {
                return Err(ScanFailure(
                    "git listed the tags the push would send in an unexpected form".into(),
                ));
            };
            if kind == "tag" {
                tags.push((name.to_string(), oid.to_string()));
            }
        }
    }
    Ok(())
}

/// Where `remote`'s tracking refs point: what this repository knows the remote
/// to have. Without the refs of another remote whose name nests under this
/// one's (`team` and `team/fork`).
pub(crate) fn tracking_tips(repo: &Path, remote: &str) -> Result<Vec<String>, ScanFailure> {
    let names =
        git(repo, &["remote"]).map_err(|_| ScanFailure("git could not list the remotes".into()))?;
    let nested: Vec<String> = String::from_utf8_lossy(&names)
        .lines()
        .map(str::trim)
        .filter(|other| other.starts_with(&format!("{remote}/")))
        .map(|other| format!("refs/remotes/{other}/"))
        .collect();
    let tracking = format!("refs/remotes/{remote}/");
    let out = git(
        repo,
        &[
            "for-each-ref",
            "--format=%(refname)%00%(objectname)",
            &tracking,
        ],
    )
    .map_err(|_| ScanFailure("git could not list what the remote already has".into()))?;
    let mut tips = Vec::new();
    for line in out.split(|b| *b == b'\n').filter(|l| !l.is_empty()) {
        let line = String::from_utf8_lossy(line);
        let Some((name, oid)) = line.split_once('\0') else {
            return Err(ScanFailure(
                "git listed the remote's refs in an unexpected form".into(),
            ));
        };
        if !nested
            .iter()
            .any(|prefix| name.starts_with(prefix.as_str()))
        {
            tips.push(oid.to_string());
        }
    }
    Ok(tips)
}

/// Resolve what a push of `refs` to `remote` (or the remote git would push
/// to) sends. See the module documentation for the rules.
pub fn resolve_push(
    repo: &Path,
    remote: Option<&str>,
    refs: PushRefs<'_>,
) -> Result<PushRange, ScanFailure> {
    let head = text(
        &git(repo, &["rev-parse", "--symbolic-full-name", "HEAD"])
            .map_err(|_| ScanFailure("git could not read the current branch".into()))?,
    );
    let current = head.starts_with("refs/heads/").then_some(head.as_str());
    let remote = match remote {
        Some(remote) => remote.to_string(),
        None => {
            let branch = current.ok_or_else(|| {
                ScanFailure("a push without a named remote needs a checked-out branch".into())
            })?;
            let named = text(
                &git(
                    repo,
                    &["for-each-ref", "--format=%(push:remotename)", branch],
                )
                .map_err(|_| ScanFailure("git could not tell where this push goes".into()))?,
            );
            if named.is_empty() {
                return Err(ScanFailure(
                    "git could not tell where this push goes".into(),
                ));
            }
            named
        }
    };

    let mut include = Vec::new();
    let mut non_commits = Vec::new();
    let mut tags = Vec::new();
    match refs {
        PushRefs::Tag(tag) => {
            let pattern = format!("refs/tags/{tag}");
            ref_commits(repo, &[&pattern], &mut include, &mut non_commits, &mut tags)?;
        }
        PushRefs::Notes { commit, .. } => {
            named_commit(repo, commit, &mut include, &mut non_commits, &mut tags)?;
            if include.is_empty() {
                return Err(ScanFailure("git has no such commit of notes".into()));
            }
        }
        PushRefs::Branch(Some(branch)) | PushRefs::BranchFollowingTags(Some(branch)) => {
            named_commit(repo, branch, &mut include, &mut non_commits, &mut tags)?;
        }
        PushRefs::Branch(None) | PushRefs::BranchFollowingTags(None) => {
            let refspecs = optional(
                repo,
                &["config", "--get-all", &format!("remote.{remote}.push")],
            )?;
            let mirror = optional(
                repo,
                &[
                    "config",
                    "--type=bool",
                    "--get",
                    &format!("remote.{remote}.mirror"),
                ],
            )?;
            let default = optional(repo, &["config", "--get", "push.default"])?;
            let refspecs = refspecs.filter(|r| !r.trim().is_empty());
            if mirror.as_deref() == Some("true") {
                // `--mirror` sends every ref under refs/, not only branches
                // and tags: backups, snapshots, notes, other remotes' refs.
                ref_commits(repo, &["refs/"], &mut include, &mut non_commits, &mut tags)?;
            } else if let Some(refspecs) = refspecs {
                for refspec in refspecs.lines().map(str::trim).filter(|r| !r.is_empty()) {
                    refspec_commits(repo, refspec, &mut include, &mut non_commits, &mut tags)?;
                }
            } else if default.as_deref() == Some("matching") {
                ref_commits(
                    repo,
                    &["refs/heads/", "refs/tags/"],
                    &mut include,
                    &mut non_commits,
                    &mut tags,
                )?;
            } else {
                let branch = current.ok_or_else(|| {
                    ScanFailure("a push of the current branch needs a checked-out branch".into())
                })?;
                ref_commits(repo, &[branch], &mut include, &mut non_commits, &mut tags)?;
            }
        }
    }
    // A push of refs that do not exist sends nothing; git says so itself.

    let mut exclude = tracking_tips(repo, &remote)?;
    if let PushRefs::Notes {
        remote_has: Some(has),
        ..
    } = refs
    {
        exclude.push(has.to_string());
    }
    if matches!(refs, PushRefs::BranchFollowingTags(_)) {
        let tips: Vec<String> = include.iter().chain(&exclude).cloned().collect();
        followed_tags(repo, &tips, &mut tags)?;
    }
    Ok(PushRange {
        remote,
        include,
        exclude,
        non_commits,
        tags,
    })
}

/// One commit in range: its id and how many parents it has.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Commit {
    oid: String,
    parents: usize,
}

impl Commit {
    fn short(&self) -> &str {
        &self.oid[..self.oid.len().min(12)]
    }
}

/// The commits in range, newest first, at most `limit` of them, and how many
/// more there are.
fn commits_in(
    repo: &Path,
    range: &PushRange,
    limit: usize,
) -> Result<(Vec<Commit>, u64), ScanFailure> {
    let mut request = Vec::new();
    for oid in &range.include {
        request.extend_from_slice(oid.as_bytes());
        request.push(b'\n');
    }
    for oid in &range.exclude {
        request.push(b'^');
        request.extend_from_slice(oid.as_bytes());
        request.push(b'\n');
    }
    let max = format!("--max-count={}", limit.saturating_add(1));
    let out = without_lazy_fetch(|| {
        git_with_stdin(repo, &["rev-list", "--parents", &max, "--stdin"], &request)
    })
    .map_err(|_| ScanFailure("git could not list the commits this push would send".into()))?;
    let mut commits = Vec::new();
    for line in String::from_utf8_lossy(&out).lines() {
        let mut ids = line.split(' ');
        let Some(oid) = ids.next().filter(|id| !id.is_empty()) else {
            return Err(ScanFailure(
                "git listed the push's commits in an unexpected form".into(),
            ));
        };
        commits.push(Commit {
            oid: oid.to_string(),
            parents: ids.count(),
        });
    }
    if commits.len() <= limit {
        return Ok((commits, 0));
    }
    commits.truncate(limit);
    let counted =
        without_lazy_fetch(|| git_with_stdin(repo, &["rev-list", "--count", "--stdin"], &request))
            .map_err(|_| {
                ScanFailure("git could not count the commits this push would send".into())
            })?;
    let total: u64 = text(&counted)
        .parse()
        .map_err(|_| ScanFailure("git counted the push's commits in an unexpected form".into()))?;
    Ok((commits, total.saturating_sub(limit as u64)))
}

/// Options for both listings of a batch, so the user's configuration cannot
/// change what is read and both list the same files in the same order.
const LOG_OPTIONS: [&str; 12] = [
    "log",
    "--no-walk=unsorted",
    "--root",
    "--no-ext-diff",
    "--no-textconv",
    "--no-color",
    "--no-relative",
    "--no-notes",
    "--no-show-signature",
    "--submodule=short",
    "-M",
    "--diff-merges=remerge",
];

/// The header each commit's listing starts with: a NUL, which no line of a
/// patch and no field of a raw listing can start with.
const HEADER: &[u8] = b"\0C ";

/// How one git run over a batch ended, when it did not fail outright.
enum Run {
    Done(Vec<u8>),
    OverCap,
    TimedOut,
}

fn run_log(repo: &Path, args: &[&str], timeout: Duration) -> Result<Run, ScanFailure> {
    let failed =
        || ScanFailure("git could not produce the diff of the commits this push would send".into());
    let run =
        match without_lazy_fetch(|| git_observed(repo, args, timeout, MAX_OUTPUT_BYTES, &mut ())) {
            Ok(run) => run,
            Err(error) if is_timed_out(error.message()) => return Ok(Run::TimedOut),
            Err(_) => return Err(failed()),
        };
    match run.incomplete {
        None if run.success => Ok(Run::Done(run.stdout)),
        None => Err(failed()),
        Some(Incomplete::OverCap(_)) => Ok(Run::OverCap),
        Some(Incomplete::Deadline { .. }) => Ok(Run::TimedOut),
        Some(Incomplete::Unread(_)) => Err(failed()),
    }
}

/// Split a batch's listing into one body per commit, checking the headers
/// name exactly `batch`, in order. `in_raw` says the listing is `--raw -z`,
/// where the header is a NUL-terminated field; in a patch it is a line.
fn split_listing<'a>(
    listing: &'a [u8],
    batch: &[&Commit],
    in_raw: bool,
) -> Result<Vec<&'a [u8]>, ScanFailure> {
    let unexpected = || ScanFailure("git listed the push's commits in an unexpected form".into());
    // A header starts the listing or follows the end of a line. In a raw
    // listing it also follows the end of a field; after a commit with no
    // entries git ends the header's field with a newline instead. A file
    // name that happens to end the same way can only fail the check below
    // that each header names the commit expected next.
    let after_boundary = |byte: u8| byte == b'\n' || (in_raw && byte == 0);
    let mut starts = Vec::new();
    let mut at = 0usize;
    while let Some(found) = listing[at..]
        .windows(HEADER.len())
        .position(|w| w == HEADER)
    {
        let pos = at + found;
        if pos == 0 || after_boundary(listing[pos - 1]) {
            starts.push(pos);
        }
        at = pos + 1;
    }
    if starts.first() != Some(&0) || starts.len() != batch.len() {
        return Err(unexpected());
    }
    let terminator = if in_raw { 0u8 } else { b'\n' };
    let mut bodies = Vec::with_capacity(batch.len());
    for (index, start) in starts.iter().enumerate() {
        let end = starts.get(index + 1).copied().unwrap_or(listing.len());
        let section = &listing[*start + 1..end];
        let header_end = section
            .iter()
            .position(|b| *b == terminator)
            .unwrap_or(section.len());
        let header = String::from_utf8_lossy(&section[..header_end]);
        let named = header.strip_prefix("C ").and_then(|h| h.split(' ').next());
        if named != Some(batch[index].oid.as_str()) {
            return Err(unexpected());
        }
        let mut body = &section[(header_end + 1).min(section.len())..];
        // A blank line (patch) or newline (raw) separates header and body.
        if let Some(rest) = body.strip_prefix(b"\n") {
            body = rest;
        }
        bodies.push(body);
    }
    Ok(bodies)
}

/// Scan the full message of every commit in `commits`, reported as
/// `<commit>:commit-message`.
fn scan_commit_messages(
    repo: &Path,
    commits: &[Commit],
    deadline: Instant,
    tally: &mut Tally,
) -> Result<(), ScanFailure> {
    let mut left: Vec<&Commit> = commits.iter().collect();
    while !left.is_empty() {
        let batch = &left[..left.len().min(BATCH_COMMITS)];
        let mut args = vec![
            "log",
            "--no-walk=unsorted",
            "--no-color",
            "--no-notes",
            "--no-show-signature",
            "--encoding=UTF-8",
            "--format=%x00C %H%n%B",
        ];
        args.extend(batch.iter().map(|c| c.oid.as_str()));
        let timeout = deadline
            .saturating_duration_since(Instant::now())
            .min(DEFAULT_TIMEOUT);
        let run = if timeout.is_zero() {
            Run::TimedOut
        } else {
            run_log(repo, &args, timeout)?
        };
        match run {
            Run::Done(out) => {
                for (commit, body) in batch.iter().zip(split_listing(&out, batch, false)?) {
                    scan_message(&format!("{}:commit-message", commit.short()), body, tally);
                }
            }
            Run::OverCap => tally.skip_many(
                &format!(
                    "{} commit messages from {} on",
                    batch.len(),
                    batch[0].short()
                ),
                SkipReason::Oversized,
                None,
                batch.len() as u64,
            ),
            Run::TimedOut => {
                tally.skip_many(
                    &format!("{} commit messages from {} on", left.len(), left[0].short()),
                    SkipReason::TimeLimit,
                    None,
                    left.len() as u64,
                );
                break;
            }
        }
        let read = batch.len();
        left.drain(..read);
    }
    Ok(())
}

/// Scan the body of every annotated tag object in `tags`, and of the tag
/// objects those point at, reported as `tag:<name>`.
fn scan_tag_messages(
    repo: &Path,
    tags: &[(String, String)],
    tally: &mut Tally,
) -> Result<(), ScanFailure> {
    let unexpected =
        || ScanFailure("git returned an annotated tag of this push in an unexpected form".into());
    let mut seen: HashSet<String> = HashSet::new();
    let mut pending = tags.to_vec();
    loop {
        pending.retain(|(_, oid)| seen.insert(oid.clone()));
        if pending.is_empty() {
            return Ok(());
        }
        let mut request = Vec::new();
        for (_, oid) in &pending {
            request.extend_from_slice(oid.as_bytes());
            request.push(b'\n');
        }
        let out = without_lazy_fetch(|| git_with_stdin(repo, &["cat-file", "--batch"], &request))
            .map_err(|_| {
            ScanFailure("git could not read the annotated tags this push would send".into())
        })?;
        let mut rest = out.as_slice();
        let mut nested = Vec::new();
        for (name, oid) in pending {
            // `<oid> tag <size>`, the object, then one newline.
            let header_end = rest
                .iter()
                .position(|b| *b == b'\n')
                .ok_or_else(unexpected)?;
            let header = String::from_utf8_lossy(&rest[..header_end]);
            let size: usize = header
                .strip_prefix(&format!("{oid} tag "))
                .and_then(|size| size.parse().ok())
                .ok_or_else(unexpected)?;
            let object = rest
                .get(header_end + 1..)
                .and_then(|body| body.get(..size))
                .ok_or_else(unexpected)?;
            rest = rest.get(header_end + 1 + size + 1..).unwrap_or_default();
            // The header lines (`object`, `type`, `tag`, `tagger`) end at the
            // first blank line; a tag without one has no message.
            let split = object.windows(2).position(|w| w == b"\n\n");
            let (fields, body) = match split {
                Some(at) => (&object[..at], &object[at + 2..]),
                None => (object, &[][..]),
            };
            let short = name.strip_prefix("refs/tags/").unwrap_or(&name);
            scan_message(&format!("tag:{short}"), body, tally);
            let fields = String::from_utf8_lossy(fields);
            let mut lines = fields.lines();
            let target = lines.next().and_then(|line| line.strip_prefix("object "));
            if let (Some(target), Some("type tag")) = (target, lines.next()) {
                nested.push((name, target.to_string()));
            }
        }
        pending = nested;
    }
}

/// Scan the push's commits, newest first, within `limits`.
pub fn scan_range(
    repo: &Path,
    range: &PushRange,
    limits: RangeLimits,
) -> Result<RangeScan, ScanFailure> {
    let started = Instant::now();
    let mut tally = Tally::default();
    let commits_scanned = scan_range_into(repo, range, limits, &mut tally)?;
    Ok(RangeScan {
        tally,
        commits_scanned,
        duration_ms: u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX),
    })
}

/// [`scan_range`] adding to `tally`, so that what was found before a failure
/// is still there for the caller. Returns how many commits' diffs were read.
fn scan_range_into(
    repo: &Path,
    range: &PushRange,
    limits: RangeLimits,
    tally: &mut Tally,
) -> Result<u64, ScanFailure> {
    let deadline = Instant::now() + limits.time;
    for name in &range.non_commits {
        tally.skip(name, SkipReason::Unsupported, None);
    }
    let (commits, past_limit) = commits_in(repo, range, limits.commits)?;
    if past_limit > 0 {
        tally.skip_many(
            &format!(
                "{past_limit} commits older than {}",
                commits.last().map_or("", Commit::short)
            ),
            SkipReason::CommitLimit,
            None,
            past_limit,
        );
    }
    let mut queue: Vec<Vec<&Commit>> = Vec::new();
    let mut readable: Vec<&Commit> = Vec::new();
    for commit in &commits {
        if commit.parents > 2 {
            tally.skip(commit.short(), SkipReason::Unsupported, None);
        } else {
            readable.push(commit);
        }
    }
    // Batches newest first; the queue is a stack, so push them in reverse.
    for batch in readable.chunks(BATCH_COMMITS).rev() {
        queue.push(batch.to_vec());
    }

    let mut patch_bytes = 0u64;
    let mut commits_scanned = 0u64;
    let mut timed_out = false;
    let mut blobs: Vec<RawEntry> = Vec::new();
    let mut seen_blobs: HashSet<String> = HashSet::new();
    while let Some(batch) = queue.pop() {
        let unread = |queue: &[Vec<&Commit>], batch: &[&Commit]| {
            batch.len() as u64 + queue.iter().map(|b| b.len() as u64).sum::<u64>()
        };
        let now = Instant::now();
        if now >= deadline || patch_bytes >= limits.patch_bytes {
            let reason = if now >= deadline {
                timed_out = true;
                SkipReason::TimeLimit
            } else {
                SkipReason::BudgetExhausted
            };
            let left = unread(&queue, &batch);
            tally.skip_many(
                &format!("{left} commits from {} on", batch[0].short()),
                reason,
                None,
                left,
            );
            break;
        }
        let timeout = (deadline - now).min(DEFAULT_TIMEOUT);
        let oids: Vec<&str> = batch.iter().map(|c| c.oid.as_str()).collect();

        let mut patch_args = LOG_OPTIONS.to_vec();
        patch_args.extend([
            "--format=%x00C %H %P",
            "-p",
            "-U0",
            "--inter-hunk-context=0",
        ]);
        patch_args.extend(&oids);
        let mut raw_args = LOG_OPTIONS.to_vec();
        raw_args.extend(["--format=%x00C %H", "--raw", "-z", "--no-abbrev"]);
        raw_args.extend(&oids);

        let outcome = match run_log(repo, &patch_args, timeout)? {
            Run::Done(patch) => match run_log(repo, &raw_args, timeout)? {
                Run::Done(raw) => Ok((patch, raw)),
                other => Err(other),
            },
            other => Err(other),
        };
        let (patch, raw) = match outcome {
            Ok(pair) => pair,
            Err(Run::OverCap) if batch.len() > 1 => {
                let (newer, older) = batch.split_at(batch.len() / 2);
                queue.push(older.to_vec());
                queue.push(newer.to_vec());
                continue;
            }
            Err(Run::OverCap) => {
                tally.skip(batch[0].short(), SkipReason::Oversized, None);
                continue;
            }
            Err(Run::TimedOut | Run::Done(_)) => {
                timed_out = true;
                let left = unread(&queue, &batch);
                tally.skip_many(
                    &format!("{left} commits from {} on", batch[0].short()),
                    SkipReason::TimeLimit,
                    None,
                    left,
                );
                break;
            }
        };
        patch_bytes += patch.len() as u64;
        let patches = split_listing(&patch, &batch, false)?;
        let listings = split_listing(&raw, &batch, true)?;
        for ((commit, body), listing) in batch.iter().zip(patches).zip(listings) {
            let sections = parse_patch(body).map_err(|e| ScanFailure(e.describe().into()))?;
            let sections: Vec<_> = sections.into_iter().filter(|s| !s.remerge_only).collect();
            let entries = parse_raw(listing).ok_or_else(|| {
                ScanFailure("a commit's change listing was not in the expected form".into())
            })?;
            let pairs = match pair_sections(&sections, &entries) {
                Ok(pairs) => pairs,
                Err(mismatch) => {
                    // Which lines belong to which file is unknown. A merge's
                    // remerge listing is the one known way to get here.
                    if commit.parents > 1 {
                        tally.skip(commit.short(), SkipReason::Unsupported, None);
                        continue;
                    }
                    return Err(ScanFailure(format!(
                        "commit {}: {}",
                        commit.short(),
                        mismatch.describe()
                    )));
                }
            };
            commits_scanned += 1;
            for Paired {
                section,
                entry,
                removed_half,
            } in pairs
            {
                let path = format!("{}:{}", commit.short(), entry.path);
                if section.binary {
                    // A removed binary is history, and `entry` names the
                    // blob that replaced it.
                    if !removed_half && entry.has_blob() && seen_blobs.insert(entry.dst_oid.clone())
                    {
                        blobs.push(RawEntry {
                            path,
                            ..entry.clone()
                        });
                    }
                    continue;
                }
                if section.added.is_empty() {
                    continue;
                }
                tally.inputs_scanned += 1;
                for (line_no, bytes) in &section.added {
                    tally.scan_line(&path, *line_no, &body[bytes.clone()]);
                }
            }
        }
    }
    // Out of time, the skip counted above already refuses the push.
    if !timed_out {
        scan_commit_messages(repo, &commits, deadline, tally)?;
    }
    scan_tag_messages(repo, &range.tags, tally)?;
    if !blobs.is_empty() {
        let refs: Vec<&RawEntry> = blobs.iter().collect();
        without_lazy_fetch(|| scan_blobs(repo, &refs, tally))?;
    }
    note_scan_completed();
    Ok(commits_scanned)
}

/// The push gate. `Ok` means every commit the push would send, and every tag
/// message it is known to, was scanned and is clean, or holds only what a
/// person was shown and let through. Run it under the repository lock, just
/// before the push, so GitPulse's own writes cannot move the refs in between.
pub fn guard_push(
    repo: &Path,
    remote: Option<&str>,
    refs: PushRefs<'_>,
    policy: Policy,
) -> Result<(), CommandError> {
    guard_push_within(repo, remote, refs, policy, RangeLimits::DEFAULT)
}

/// [`guard_push`] within `limits` rather than the default ones.
pub fn guard_push_within(
    repo: &Path,
    remote: Option<&str>,
    refs: PushRefs<'_>,
    policy: Policy,
    limits: RangeLimits,
) -> Result<(), CommandError> {
    let scan = resolve_push(repo, remote, refs).and_then(|range| scan_range(repo, &range, limits));
    match scan {
        Ok(scan) if scan.tally.is_clean() => {
            log::info!(
                target: "leak_scan",
                "push scanned clean by {ENGINE}: {} commits, {} inputs, {} lines, {} bytes in {} ms",
                scan.commits_scanned,
                scan.tally.inputs_scanned,
                scan.tally.lines_scanned,
                scan.tally.bytes_scanned,
                scan.duration_ms
            );
            Ok(())
        }
        Ok(scan) => refuse_unless_shown(Gate::Push, &policy, Some(&scan.tally), None),
        Err(failure) => refuse_unless_shown(Gate::Push, &policy, None, Some(&failure)),
    }
}

/// Whether one scan of everything `sources` add to `onto` is complete and finds
/// nothing, so [`guard_land`] would refuse none of them: a batch of clean lanes
/// then costs one scan, not one each. A finding, or input left unread, says
/// `false` without saying whose it is; ask [`guard_land`] for each source then.
/// A squash is covered too: the lines of its net change were added by the
/// commits read here.
pub fn lands_clean(repo: &Path, sources: &[&str], onto: &str) -> bool {
    let range = PushRange {
        remote: String::new(),
        include: sources.iter().map(|source| source.to_string()).collect(),
        exclude: vec![onto.to_string()],
        non_commits: Vec::new(),
        tags: Vec::new(),
    };
    scan_range(repo, &range, RangeLimits::LAND).is_ok_and(|scan| scan.tally.is_clean())
}

/// What the landing gate could say about a landing it did not refuse.
#[derive(Debug, Clone, PartialEq, Eq)]
#[must_use = "a landing that was not scanned must not look like a clean one"]
pub enum LandScan {
    /// Everything the landing adds was read and holds no credential.
    Clean,
    /// This many inputs were not read; the rest holds no credential.
    PartlyUnscanned(u64),
    /// The scan reached no verdict, for this reason.
    NotScanned(String),
}

impl LandScan {
    /// The sentence a landing carries, `None` for a clean scan.
    pub fn note(&self) -> Option<String> {
        match self {
            Self::Clean => None,
            Self::PartlyUnscanned(1) => Some(
                "The secret scan could not read 1 input of this landing; it found no \
                 credential in the rest."
                    .to_string(),
            ),
            Self::PartlyUnscanned(inputs) => Some(format!(
                "The secret scan could not read {inputs} inputs of this landing; it found no \
                 credential in the rest."
            )),
            Self::NotScanned(why) => Some(format!(
                "This landing was not scanned for secrets: {}.",
                why.trim_end_matches('.')
            )),
        }
    }
}

/// The landing gate, for merges built in the object database, where no commit
/// hook runs. Refuses when what `source` adds to `onto` (a commit or a full
/// ref name) holds a credential: in any of its commits, or for a squash,
/// which leaves those commits out of the target's history, in the net change.
///
/// Unlike the commit and push gates, only a finding refuses. Input that could
/// not be read does not stop the landing: a landing stays in this repository,
/// no one can override it here, and [`guard_push`] still refuses to send what
/// it cannot read. The [`LandScan`] says so, and the landing has to carry it.
pub fn guard_land(
    repo: &Path,
    source: &str,
    onto: &str,
    squash: bool,
) -> Result<LandScan, CommandError> {
    guard_land_within(repo, source, onto, squash, RangeLimits::LAND)
}

/// [`guard_land`] within `limits` rather than the default ones.
fn guard_land_within(
    repo: &Path,
    source: &str,
    onto: &str,
    squash: bool,
    limits: RangeLimits,
) -> Result<LandScan, CommandError> {
    let mut tally = Tally::default();
    let scanned = if squash {
        without_lazy_fetch(|| scan_diff_into(repo, &format!("{onto}...{source}"), &[], &mut tally))
    } else {
        let range = PushRange {
            remote: String::new(),
            include: vec![source.to_string()],
            exclude: vec![onto.to_string()],
            non_commits: Vec::new(),
            tags: Vec::new(),
        };
        scan_range_into(repo, &range, limits, &mut tally).map(drop)
    };
    // A finding refuses whatever else went wrong, before or after it.
    if tally.hits_total > 0 {
        return Err(refusal(Gate::Land, Some(&tally), scanned.err().as_ref()));
    }
    let found = match scanned {
        Err(failure) => LandScan::NotScanned(failure.0),
        Ok(()) if tally.skipped_total > 0 => LandScan::PartlyUnscanned(tally.skipped_total),
        Ok(()) => LandScan::Clean,
    };
    match found.note() {
        Some(note) => log::warn!(target: "leak_scan", "{note}"),
        None => log::info!(
            target: "leak_scan",
            "landing scanned clean by {ENGINE}: {} inputs, {} lines, {} bytes",
            tally.inputs_scanned,
            tally.lines_scanned,
            tally.bytes_scanned
        ),
    }
    Ok(found)
}

#[cfg(test)]
#[path = "range_tests.rs"]
mod tests;
