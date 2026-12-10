//! Ref decorations: which branches, tags and HEAD point at which commit.
//!
//! The graph is read as much through its labels as through its lanes — a lane
//! with no name on it is just a coloured line — so the rows carry the refs that
//! point at them. They are resolved once per graph load with a single
//! `for-each-ref`, rather than per row, because a repository with thousands of
//! refs would otherwise pay a process spawn for each one.
//!
//! Which refs are read is NOT decided here: [`crate::graph::ref_scope`] owns
//! that for the walk and this listing together, so the graph can never draw a
//! lane this module has no name for.

use std::collections::{HashMap, HashSet};

use crate::ipc_error::CommandError;
use serde::{Deserialize, Serialize};

use crate::engine::git_cli::{git_text, validate_repo};
use crate::engine::git_reader::REFS_TAG_CAP;
use crate::engine::process::with_spawn_source;
use crate::graph::ref_scope::{self, HiddenHistory, RefScope};

/// What a ref is, so the UI can style and order them.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum RefKind {
    Local,
    Remote,
    Tag,
    /// A detached HEAD. A named branch's HEAD is reported on the branch itself
    /// via `is_head`, not as a separate ref.
    Head,
    /// A ref outside branches, remotes and tags — an agent-harness checkpoint,
    /// a prefetch mirror, `refs/stash`. Only ever produced under
    /// [`RefScope::All`], which is also the only scope that walks them, and
    /// named by its full ref path because such refs have no short form a user
    /// would recognise.
    Other,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RefDecoration {
    /// Short name: `main`, `origin/main`, `v1.2.0`.
    pub name: String,
    pub kind: RefKind,
    /// The commit this ref resolves to. For an annotated tag this is the
    /// commit it peels to, not the tag object, so it lands on a graph row.
    pub commit_id: String,
    /// True for the branch HEAD is currently on.
    pub is_head: bool,
    /// For a remote-tracking ref, the remote that owns it, by the longest
    /// configured remote name (`team/fork` for `team/fork/main`). Carried so a
    /// consumer never has to guess it from the first path segment.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remote: Option<String>,
}

/// Ceiling on decorations for refs outside branches, remotes and tags per page.
pub const REFS_OTHER_CAP: usize = 200;

/// Hard memory safety ceiling on raw `for-each-ref` parsing so pathological CI
/// mirrors with hundreds of thousands of refs cannot exhaust memory before
/// window scoping runs.
pub const MAX_PARSED_REFS: usize = 50_000;

/// Per-commit cap for non-HEAD local branches on a single loaded commit row.
pub const WINDOW_LOCAL_PER_COMMIT_CAP: usize = 16;
/// Per-commit cap for remote-tracking branches on a single loaded commit row.
pub const WINDOW_REMOTE_PER_COMMIT_CAP: usize = 16;
/// Per-commit cap for tags on a single loaded commit row.
pub const WINDOW_TAG_PER_COMMIT_CAP: usize = 16;
/// Per-commit cap for `RefKind::Other` refs on a single loaded commit row.
pub const WINDOW_OTHER_PER_COMMIT_CAP: usize = 16;

/// Per-page cap for non-HEAD local branches across the loaded commit window.
pub const WINDOW_LOCAL_PAGE_CAP: usize = 200;
/// Per-page cap for remote-tracking branches across the loaded commit window.
pub const WINDOW_REMOTE_PAGE_CAP: usize = 200;
/// Per-page cap for tags across the loaded commit window.
pub const WINDOW_TAG_PAGE_CAP: usize = REFS_TAG_CAP;
/// Per-page cap for `RefKind::Other` refs across the loaded commit window.
pub const WINDOW_OTHER_PAGE_CAP: usize = REFS_OTHER_CAP;

/// A decoration listing, and what it had to leave out.
///
/// Raw listings from [`list_ref_decorations`] retain all parsed refs (up to
/// [`MAX_PARSED_REFS`]) so mainline resolution and cache keys see the complete
/// ref set. Window-scoped listings produced by [`RefListing::scope_to_window`]
/// carry only decorations for the loaded commit page and exact per-kind dropped
/// counts for visible commits that exceeded per-commit or per-page caps.
#[derive(Debug, Clone, Default)]
pub struct RefListing {
    pub decorations: Vec<RefDecoration>,
    /// Local branches dropped by per-commit or per-page window caps, oldest-first.
    pub local_dropped: usize,
    /// Remote-tracking branches dropped by per-commit or per-page window caps, oldest-first.
    pub remote_dropped: usize,
    /// Tags dropped by per-commit or per-page window caps, oldest-first.
    pub tags_dropped: usize,
    /// Non-named refs dropped by per-commit or per-page window caps, oldest-first.
    pub other_dropped: usize,
    /// True when raw `for-each-ref` parsing stopped at [`MAX_PARSED_REFS`].
    pub parse_capped: bool,
    /// Parallel `creatordate:unix` timestamps for `decorations`, used by
    /// [`RefListing::scope_to_window`] to retain the newest refs under each cap.
    pub(crate) creatordates: Vec<i64>,
}

fn kind_display_rank(kind: RefKind) -> u8 {
    match kind {
        RefKind::Head => 0,
        RefKind::Local => 1,
        RefKind::Remote => 2,
        RefKind::Tag => 3,
        RefKind::Other => 4,
    }
}

fn sort_decorations_with_dates(items: &mut [(RefDecoration, i64)]) {
    items.sort_by(|(a, _), (b, _)| {
        (!a.is_head)
            .cmp(&(!b.is_head))
            .then_with(|| kind_display_rank(a.kind).cmp(&kind_display_rank(b.kind)))
            .then_with(|| a.name.cmp(&b.name))
    });
}

fn cap_kind_in_window(
    items: Vec<(RefDecoration, i64)>,
    per_commit_cap: usize,
    page_cap: usize,
) -> (Vec<(RefDecoration, i64)>, usize) {
    if items.is_empty() {
        return (Vec::new(), 0);
    }
    let mut by_commit: HashMap<String, Vec<(RefDecoration, i64)>> = HashMap::new();
    for item in items {
        by_commit
            .entry(item.0.commit_id.clone())
            .or_default()
            .push(item);
    }
    let mut dropped = 0usize;
    let mut survivors: Vec<(RefDecoration, i64)> = Vec::new();
    for (_, mut group) in by_commit {
        if group.len() > per_commit_cap {
            group.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| b.0.name.cmp(&a.0.name)));
            dropped += group.len() - per_commit_cap;
            group.truncate(per_commit_cap);
        }
        survivors.extend(group);
    }
    if survivors.len() > page_cap {
        survivors.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| b.0.name.cmp(&a.0.name)));
        dropped += survivors.len() - page_cap;
        survivors.truncate(page_cap);
    }
    (survivors, dropped)
}

impl RefListing {
    /// Wraps an externally constructed decoration list with default recency (`0`).
    pub fn from_decorations(decorations: Vec<RefDecoration>) -> Self {
        let len = decorations.len();
        Self {
            decorations,
            local_dropped: 0,
            remote_dropped: 0,
            tags_dropped: 0,
            other_dropped: 0,
            parse_capped: false,
            creatordates: vec![0; len],
        }
    }

    /// Filters this listing to decorations pointing at `commit_ids`, then
    /// applies fair recency-ordered per-commit and per-page caps across all
    /// ref kinds. `RefKind::Head` and the checked-out branch (`is_head`) are
    /// always kept and never count against caps.
    pub fn scope_to_window(&self, commit_ids: &HashSet<&str>) -> RefListing {
        if commit_ids.is_empty() {
            return RefListing::default();
        }
        let mut pinned: Vec<(RefDecoration, i64)> = Vec::new();
        let mut locals: Vec<(RefDecoration, i64)> = Vec::new();
        let mut remotes: Vec<(RefDecoration, i64)> = Vec::new();
        let mut tags: Vec<(RefDecoration, i64)> = Vec::new();
        let mut others: Vec<(RefDecoration, i64)> = Vec::new();

        for (idx, decoration) in self.decorations.iter().enumerate() {
            if !commit_ids.contains(decoration.commit_id.as_str()) {
                continue;
            }
            let creatordate = self.creatordates.get(idx).copied().unwrap_or(0);
            let pair = (decoration.clone(), creatordate);
            if decoration.kind == RefKind::Head || decoration.is_head {
                pinned.push(pair);
            } else {
                match decoration.kind {
                    RefKind::Local => locals.push(pair),
                    RefKind::Remote => remotes.push(pair),
                    RefKind::Tag => tags.push(pair),
                    RefKind::Other => others.push(pair),
                    RefKind::Head => pinned.push(pair),
                }
            }
        }

        let (kept_locals, local_dropped) =
            cap_kind_in_window(locals, WINDOW_LOCAL_PER_COMMIT_CAP, WINDOW_LOCAL_PAGE_CAP);
        let (kept_remotes, remote_dropped) = cap_kind_in_window(
            remotes,
            WINDOW_REMOTE_PER_COMMIT_CAP,
            WINDOW_REMOTE_PAGE_CAP,
        );
        let (kept_tags, tags_dropped) =
            cap_kind_in_window(tags, WINDOW_TAG_PER_COMMIT_CAP, WINDOW_TAG_PAGE_CAP);
        let (kept_others, other_dropped) =
            cap_kind_in_window(others, WINDOW_OTHER_PER_COMMIT_CAP, WINDOW_OTHER_PAGE_CAP);

        let mut combined = pinned;
        combined.extend(kept_locals);
        combined.extend(kept_remotes);
        combined.extend(kept_tags);
        combined.extend(kept_others);
        sort_decorations_with_dates(&mut combined);

        let (decorations, creatordates): (Vec<_>, Vec<_>) = combined.into_iter().unzip();
        RefListing {
            decorations,
            local_dropped,
            remote_dropped,
            tags_dropped,
            other_dropped,
            parse_capped: self.parse_capped,
            creatordates,
        }
    }

    /// One sentence naming what the listing left out, or `None` when it is
    /// complete.
    pub fn truncation_warning(&self) -> Option<String> {
        let mut parts = Vec::new();
        if self.local_dropped > 0 {
            parts.push(format!("{} older local branch(es)", self.local_dropped));
        }
        if self.remote_dropped > 0 {
            parts.push(format!("{} older remote branch(es)", self.remote_dropped));
        }
        if self.tags_dropped > 0 {
            parts.push(format!("{} older tag(s)", self.tags_dropped));
        }
        if self.other_dropped > 0 {
            parts.push(format!(
                "{} ref(s) outside branches, remotes and tags",
                self.other_dropped
            ));
        }
        if self.parse_capped {
            parts.push(format!(
                "refs beyond the {MAX_PARSED_REFS}-ref scan safety ceiling"
            ));
        }
        if parts.is_empty() {
            return None;
        }
        Some(format!(
            "Ref labels are capped for this page: {} are not shown. Rows they point at \
             are still drawn, just unlabelled.",
            parts.join(", and ")
        ))
    }
}

/// Ceiling on the hidden-history probe. It bounds one `rev-list` on a
/// repository whose custom namespaces hold their own deep history; the result
/// is then reported as a floor rather than rounded down silently.
pub const HIDDEN_PROBE_CAP: usize = 5_000;

/// Ceiling on the ref listing that names the hidden namespaces. A CI mirror
/// can hold six figures of `refs/pull/*`; naming the namespace does not
/// require reading every ref in it.
pub const HIDDEN_REF_SCAN_CAP: usize = 5_000;

fn is_unsupported_exclude_error(msg: &str) -> bool {
    let lower = msg.to_ascii_lowercase();
    lower.contains("unknown option") && lower.contains("exclude")
}

/// Counts the history a [`RefScope::Named`] walk leaves out, and names the
/// namespaces holding it.
///
/// The commit probe runs first and the ref listing only when it finds
/// something: with no refs outside the named set every tip is immediately
/// uninteresting and `rev-list` returns at once, so the common repository pays
/// one cheap process and never the full ref scan.
pub fn probe_hidden_history(repo_path: &str) -> Result<HiddenHistory, CommandError> {
    let repo = validate_repo(repo_path)?;
    let max_count = format!("--max-count={}", HIDDEN_PROBE_CAP);
    let mut args: Vec<&str> = vec!["rev-list", max_count.as_str(), "--all", "--not"];
    args.extend_from_slice(ref_scope::history_rev_args(RefScope::Named));
    // Both reads are functions of the whole ref store (`--all` includes every
    // worktree's HEAD), so an edit that moves no ref costs neither.
    let all_refs: &[&str] = &[crate::engine::ref_cache::ALL_REFS];
    let stdout = crate::engine::ref_cache::git_text(&repo, all_refs, &args)?;
    let commits = stdout
        .lines()
        .filter(|line| !line.trim().is_empty())
        .count();
    if commits == 0 {
        return Ok(HiddenHistory::default());
    }

    // Request one name past the cap so hitting the scan ceiling is
    // detectable. Named refs are excluded on both paths so the cap counts
    // only refs that could actually hide history.
    let (mut lines, refs_scan_capped): (Vec<String>, bool) =
        match crate::engine::gix_refs::for_each_ref_names_capped(&repo, "refs/", usize::MAX)? {
            crate::engine::gix_refs::GixRead::Ok(names) => {
                let lines: Vec<String> = names
                    .into_iter()
                    .filter(|name| !name.trim().is_empty() && !ref_scope::is_named_ref(name))
                    .take(HIDDEN_REF_SCAN_CAP + 1)
                    .collect();
                let capped = lines.len() > HIDDEN_REF_SCAN_CAP;
                (lines, capped)
            }
            crate::engine::gix_refs::GixRead::Fallback(_) => {
                let count_arg = format!("--count={}", HIDDEN_REF_SCAN_CAP + 1);
                let exclude_args: Vec<String> = ref_scope::NAMED_REF_PATTERNS
                    .iter()
                    .map(|pattern| format!("--exclude={pattern}"))
                    .collect();
                let mut scan_args: Vec<&str> =
                    vec!["for-each-ref", "--format=%(refname)", count_arg.as_str()];
                for exclude in &exclude_args {
                    scan_args.push(exclude.as_str());
                }
                scan_args.push("refs/");

                let listed = match crate::engine::ref_cache::git_text(&repo, all_refs, &scan_args) {
                    Ok(out) => out,
                    Err(err) if is_unsupported_exclude_error(err.message()) => {
                        crate::engine::ref_cache::git_text(
                            &repo,
                            all_refs,
                            &[
                                "for-each-ref",
                                "--format=%(refname)",
                                count_arg.as_str(),
                                "refs/",
                            ],
                        )?
                    }
                    Err(err) => return Err(err),
                };
                let lines: Vec<String> = listed
                    .lines()
                    .filter(|line| !line.trim().is_empty())
                    .map(str::to_string)
                    .collect();
                let capped = lines.len() > HIDDEN_REF_SCAN_CAP;
                (lines, capped)
            }
        };
    if refs_scan_capped {
        lines.truncate(HIDDEN_REF_SCAN_CAP);
    }
    Ok(HiddenHistory {
        commits,
        capped: commits >= HIDDEN_PROBE_CAP,
        refs_scan_capped,
        namespaces: ref_scope::hidden_ref_namespaces(lines.iter().map(String::as_str)),
    })
}

/// Reads the refs `scope` covers, and marks the checked-out one.
///
/// Retains all parsed refs in memory up to [`MAX_PARSED_REFS`] without
/// applying per-kind IPC payload caps; callers scope and cap the returned
/// listing to the loaded commit window via [`RefListing::scope_to_window`].
pub fn list_ref_decorations(repo_path: &str, scope: RefScope) -> Result<RefListing, CommandError> {
    let repo = validate_repo(repo_path)?;

    // A branch name can contain anything but the ASCII control characters and a
    // few specials, so the fields are NUL-separated and the records
    // \x01-separated rather than parsed out of whitespace. Sorting by
    // `-creatordate` with `--count=MAX_PARSED_REFS + 1` keeps memory bounded on
    // pathological CI mirrors while retaining the newest refs across all
    // namespaces. The in-process gix read is name-ordered, so its records are
    // re-sorted newest-first below before the same parse cap applies.
    let patterns = ref_scope::decoration_patterns(scope);
    let (raw, needs_recency_sort) = match crate::engine::gix_refs::for_each_ref_decorations(
        &repo, patterns,
    )? {
        crate::engine::gix_refs::GixRead::Ok(text) => (text, true),
        crate::engine::gix_refs::GixRead::Fallback(_) => {
            let count_arg = format!("--count={}", MAX_PARSED_REFS + 1);
            let mut for_each_ref: Vec<&str> = vec![
                    "for-each-ref",
                    "--sort=-creatordate",
                    count_arg.as_str(),
                    "--format=%(objectname)%00%(refname)%00%(objecttype)%00%(*objectname)%00%(creatordate:unix)%01",
                ];
            for_each_ref.extend_from_slice(patterns);
            (
                crate::engine::ref_cache::git_text(&repo, patterns, &for_each_ref)?,
                false,
            )
        }
    };
    let remote_names = crate::engine::git_reader::configured_remote_names(&repo);

    // A detached HEAD makes this exit 1, which is an answer: no current
    // branch. A refusal is not, and used to render the graph with no HEAD
    // branch label at all, so it fails the listing with its own cause.
    let failures = crate::engine::process::process_failures();
    let current_branch = crate::engine::git_reader::head_branch_cached(&repo)
        .unwrap_or_default()
        .unwrap_or_default();
    if crate::engine::process::process_failures() != failures {
        return Err(crate::engine::process::last_process_failure()
            .unwrap_or_else(|| "the current-branch lookup produced no answer".into()));
    }

    let mut entries: Vec<(RefDecoration, i64)> = Vec::new();
    let mut raw_records = 0usize;
    let mut parse_capped = false;
    let mut records: Vec<&str> = raw
        .split('\x01')
        .map(|record| record.trim_matches(['\n', '\r']))
        .filter(|record| !record.trim().is_empty())
        .collect();
    if needs_recency_sort {
        // Match `--sort=-creatordate`: newest first, refname ascending (the
        // gix read's order) as the stable tie-break, so the parse cap below
        // keeps the same refs on either path.
        records.sort_by_key(|record| {
            std::cmp::Reverse(
                record
                    .split('\x00')
                    .nth(4)
                    .and_then(|s| s.trim().parse::<i64>().ok())
                    .unwrap_or(0),
            )
        });
    }
    for record in records {
        raw_records += 1;
        if raw_records > MAX_PARSED_REFS {
            parse_capped = true;
            break;
        }
        let fields: Vec<&str> = record.split('\x00').collect();
        if fields.len() < 3 {
            continue;
        }
        let object_id = fields[0].trim();
        let refname = fields[1].trim();
        let peeled = fields.get(3).map(|s| s.trim()).unwrap_or("");
        // An annotated tag's own object is not on the graph; the commit it
        // peels to is.
        let commit_id = if peeled.is_empty() { object_id } else { peeled };
        let creatordate = fields
            .get(4)
            .and_then(|s| s.trim().parse::<i64>().ok())
            .unwrap_or(0);

        let (kind, name) = if let Some(short) = refname.strip_prefix("refs/heads/") {
            (RefKind::Local, short)
        } else if let Some(short) = refname.strip_prefix("refs/remotes/") {
            // `origin/HEAD` is a symbolic pointer, not a branch a user checks
            // out from the graph; showing it duplicates the branch it names.
            // A branch merely named `release/HEAD` is a branch.
            if crate::engine::git_reader::is_remote_head(&remote_names, refname) {
                continue;
            }
            (RefKind::Remote, short)
        } else if let Some(short) = refname.strip_prefix("refs/tags/") {
            (RefKind::Tag, short)
        } else if scope == RefScope::All {
            // Under the scope that WALKS these, they must be labelled too, or
            // the lane they open is unexplainable again. The full path is the
            // name: `cmux/last-turn/<sha>` has no meaningful short form.
            match refname.strip_prefix("refs/") {
                Some(rest) if !rest.is_empty() => (RefKind::Other, rest),
                _ => continue,
            }
        } else {
            continue;
        };

        if commit_id.is_empty() || name.is_empty() {
            continue;
        }
        let decoration = RefDecoration {
            name: name.to_string(),
            kind,
            commit_id: commit_id.to_string(),
            is_head: kind == RefKind::Local && !current_branch.is_empty() && name == current_branch,
            remote: (kind == RefKind::Remote)
                .then(|| crate::engine::remotes::split_tracking_ref(&remote_names, name))
                .flatten()
                .map(|(owner, _)| owner.to_string()),
        };
        entries.push((decoration, creatordate));
    }

    // A detached HEAD points at a commit no branch names; without this the
    // graph shows no "you are here" at all. Likewise, if a pathological mirror
    // hit MAX_PARSED_REFS and cut off an older checked-out branch, resolve HEAD
    // so the current branch is never lost.
    let need_head_lookup =
        current_branch.is_empty() || (parse_capped && !entries.iter().any(|(d, _)| d.is_head));
    if need_head_lookup {
        let head_lookup = match crate::engine::gix_refs::rev_parse_head(&repo) {
            Ok(crate::engine::gix_refs::GixRead::Ok(head)) => Ok(head),
            _ => with_spawn_source("graph.refs.detached_head", || {
                git_text(&repo, &["rev-parse", "HEAD"])
            }),
        };
        if let Ok(head) = head_lookup {
            let head = head.trim().to_string();
            if !head.is_empty() {
                let decoration = if current_branch.is_empty() {
                    RefDecoration {
                        name: "HEAD".to_string(),
                        kind: RefKind::Head,
                        commit_id: head,
                        is_head: true,
                        remote: None,
                    }
                } else {
                    RefDecoration {
                        name: current_branch,
                        kind: RefKind::Local,
                        commit_id: head,
                        is_head: true,
                        remote: None,
                    }
                };
                entries.push((decoration, i64::MAX));
            }
        }
    }

    // HEAD first, then local branches, then remotes, then tags: the order the
    // chips are drawn in, decided once here rather than in the renderer.
    sort_decorations_with_dates(&mut entries);
    let (decorations, creatordates): (Vec<_>, Vec<_>) = entries.into_iter().unzip();
    Ok(RefListing {
        decorations,
        local_dropped: 0,
        remote_dropped: 0,
        tags_dropped: 0,
        other_dropped: 0,
        parse_capped,
        creatordates,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::procguard::LockedSpawn;
    use std::process::Command;

    fn init_repo() -> tempfile::TempDir {
        let dir = tempfile::TempDir::new().unwrap();
        let run = |args: &[&str], env: &[(&str, &str)]| {
            let mut cmd = Command::new("git");
            cmd.args([
                "-c",
                "user.name=t",
                "-c",
                "user.email=t@t",
                "-c",
                "commit.gpgsign=false",
            ])
            .args(args)
            .current_dir(dir.path());
            for (k, v) in env {
                cmd.env(k, v);
            }
            let out = cmd.output_locked().expect("git helper");
            assert!(
                out.status.success(),
                "git {args:?} failed: {}",
                String::from_utf8_lossy(&out.stderr)
            );
        };
        run(&["init", "-q", "-b", "main"], &[]);
        crate::test_support::trust_repo(dir.path());
        run(&["config", "user.name", "t"], &[]);
        run(&["config", "user.email", "t@t"], &[]);
        run(&["config", "commit.gpgsign", "false"], &[]);
        std::fs::write(dir.path().join("f.txt"), "one\n").unwrap();
        run(&["add", "--", "f.txt"], &[]);
        run(&["commit", "-m", "init"], &[]);
        dir
    }

    fn tag_names(decorations: &[RefDecoration]) -> Vec<String> {
        decorations
            .iter()
            .filter(|d| d.kind == RefKind::Tag)
            .map(|d| d.name.clone())
            .collect()
    }

    #[test]
    fn all_tags_are_kept_when_under_the_cap() {
        let dir = init_repo();
        for i in 0..5 {
            let out = Command::new("git")
                .args([
                    "-c",
                    "user.name=t",
                    "-c",
                    "user.email=t@t",
                    "-c",
                    "commit.gpgsign=false",
                ])
                .args(["tag", "-a", "-m", "t", &format!("v0.0.{i}")])
                .env(
                    "GIT_COMMITTER_DATE",
                    format!("2026-01-{:02}T00:00:00Z", i + 1),
                )
                .current_dir(dir.path())
                .output_locked()
                .expect("git tag");
            assert!(
                out.status.success(),
                "tag v0.0.{i} failed: {}",
                String::from_utf8_lossy(&out.stderr)
            );
        }
        let listing = list_ref_decorations(dir.path().to_str().unwrap(), RefScope::Named).unwrap();
        assert_eq!(listing.tags_dropped, 0, "five tags are under the cap");
        assert_eq!(listing.truncation_warning(), None);
        let decorations = listing.decorations;
        let names = tag_names(&decorations);
        assert_eq!(names.len(), 5);
    }

    /// A single commit with 250 tags retains all 250 in memory, and scoping to
    /// the page caps that commit fairly at `WINDOW_TAG_PER_COMMIT_CAP` by
    /// recency while emitting an accurate truncation warning.
    #[test]
    fn tag_decorations_cap_per_commit_on_window_scope_and_keep_newest() {
        let dir = init_repo();
        let head = String::from_utf8(
            Command::new("git")
                .args(["rev-parse", "HEAD"])
                .current_dir(dir.path())
                .output_locked()
                .expect("rev-parse HEAD")
                .stdout,
        )
        .unwrap()
        .trim()
        .to_string();
        for i in 0..250u32 {
            // Spread dates so recency ordering is unambiguous: v0.0.249 is
            // the newest, v0.0.0 the oldest.
            let day = 1 + (i % 28);
            let month = 1 + i / 28;
            let out = Command::new("git")
                .args([
                    "-c",
                    "user.name=t",
                    "-c",
                    "user.email=t@t",
                    "-c",
                    "commit.gpgsign=false",
                ])
                .args(["tag", "-a", "-m", "t", &format!("v0.0.{i}")])
                .env(
                    "GIT_COMMITTER_DATE",
                    format!("2026-{month:02}-{day:02}T00:00:00Z"),
                )
                .current_dir(dir.path())
                .output_locked()
                .expect("git tag");
            assert!(
                out.status.success(),
                "tag v0.0.{i} failed: {}",
                String::from_utf8_lossy(&out.stderr)
            );
        }
        let listing = list_ref_decorations(dir.path().to_str().unwrap(), RefScope::Named).unwrap();
        // Raw listing retains all 250 tags in memory without global 200-tag cutoff.
        assert_eq!(listing.tags_dropped, 0);
        assert_eq!(tag_names(&listing.decorations).len(), 250);

        let window: HashSet<&str> = [head.as_str()].into_iter().collect();
        let scoped = listing.scope_to_window(&window);
        let expected_dropped = 250 - WINDOW_TAG_PER_COMMIT_CAP;
        assert_eq!(
            scoped.tags_dropped, expected_dropped,
            "per-commit cap dropped {expected_dropped} tags and must report it"
        );
        let note = scoped
            .truncation_warning()
            .expect("a truncated window listing must produce a warning");
        assert!(
            note.contains(&format!("{expected_dropped} older tag(s)")),
            "{note}"
        );
        let mut names = tag_names(&scoped.decorations);
        assert_eq!(
            names.len(),
            WINDOW_TAG_PER_COMMIT_CAP,
            "per-commit cap must hold"
        );
        names.sort();
        let cutoff = 250 - WINDOW_TAG_PER_COMMIT_CAP as u32;
        for i in 0..cutoff {
            assert!(
                !names.contains(&format!("v0.0.{i}")),
                "oldest tag {i} survived"
            );
        }
        for i in cutoff..250u32 {
            assert!(
                names.contains(&format!("v0.0.{i}")),
                "newest tag {i} dropped"
            );
        }
        // The checked-out branch is always preserved.
        assert!(
            scoped
                .decorations
                .iter()
                .any(|d| d.kind == RefKind::Local && d.name == "main" && d.is_head),
            "checked-out branch decoration missing"
        );
    }

    /// A repository with 250 tags across separate commits still labels visible
    /// commits on an older page instead of dropping tags globally at 200.
    #[test]
    fn older_page_commits_keep_their_tags_beyond_two_hundred_total_tags() {
        let dir = tempfile::TempDir::new().unwrap();
        let mut stream = String::new();
        for n in 1..=250usize {
            let msg = format!("release {n}");
            let ts = 1_700_000_000 + n * 60;
            stream.push_str(&format!(
                "commit refs/heads/main\nmark :{n}\ncommitter T <t@t> {ts} +0000\ndata {}\n{msg}\n",
                msg.len()
            ));
            if n > 1 {
                stream.push_str(&format!("from :{}\n", n - 1));
            }
            stream.push_str("M 100644 inline f.txt\ndata 2\nx\n\n");
            stream.push_str(&format!("reset refs/tags/v0.0.{n}\nfrom :{n}\n\n"));
        }
        let mut child = Command::new("git")
            .args(["init", "-q", "-b", "main"])
            .current_dir(dir.path())
            .output_locked()
            .unwrap();
        assert!(child.status.success());
        crate::test_support::trust_repo(dir.path());
        crate::engine::git_cli::git_with_stdin(
            dir.path(),
            &["fast-import", "--quiet"],
            stream.as_bytes(),
        )
        .expect("fast-import");
        child = Command::new("git")
            .args(["symbolic-ref", "HEAD", "refs/heads/main"])
            .current_dir(dir.path())
            .output_locked()
            .unwrap();
        assert!(child.status.success());

        let listing = list_ref_decorations(dir.path().to_str().unwrap(), RefScope::Named).unwrap();
        assert_eq!(tag_names(&listing.decorations).len(), 250);

        // Pick the 20 oldest commits (v0.0.1 .. v0.0.20) — all would have been
        // dropped by the old global 200-tag cutoff.
        let oldest_ids: Vec<String> = (1..=20)
            .map(|n| {
                String::from_utf8(
                    Command::new("git")
                        .args(["rev-parse", &format!("refs/tags/v0.0.{n}^{{commit}}")])
                        .current_dir(dir.path())
                        .output_locked()
                        .unwrap()
                        .stdout,
                )
                .unwrap()
                .trim()
                .to_string()
            })
            .collect();
        let window: HashSet<&str> = oldest_ids.iter().map(String::as_str).collect();
        let scoped = listing.scope_to_window(&window);
        assert_eq!(scoped.tags_dropped, 0);
        assert_eq!(scoped.truncation_warning(), None);
        let names = tag_names(&scoped.decorations);
        assert_eq!(names.len(), 20);
        for n in 1..=20 {
            assert!(
                names.contains(&format!("v0.0.{n}")),
                "older page tag v0.0.{n} was lost"
            );
        }
        // Off-page branch `main` (pointing at commit 250) must be excluded.
        assert!(
            !scoped.decorations.iter().any(|d| d.name == "main"),
            "off-page branch must not appear in window-scoped refs"
        );
    }

    #[test]
    fn scope_to_window_excludes_off_page_branches_and_preserves_head_under_caps() {
        let mut decorations = Vec::new();
        let mut creatordates = Vec::new();
        // Checked-out branch on c1 with the oldest timestamp — must still survive.
        decorations.push(RefDecoration {
            name: "main".to_string(),
            kind: RefKind::Local,
            commit_id: "c1".to_string(),
            is_head: true,
            remote: None,
        });
        creatordates.push(1);
        // 25 other local branches on c1.
        for i in 0..25 {
            decorations.push(RefDecoration {
                name: format!("feat-{i:02}"),
                kind: RefKind::Local,
                commit_id: "c1".to_string(),
                is_head: false,
                remote: None,
            });
            creatordates.push(100 + i as i64);
        }
        // Off-page local and remote branches on c_off.
        decorations.push(RefDecoration {
            name: "off-local".to_string(),
            kind: RefKind::Local,
            commit_id: "c_off".to_string(),
            is_head: false,
            remote: None,
        });
        creatordates.push(500);
        decorations.push(RefDecoration {
            name: "origin/off-remote".to_string(),
            kind: RefKind::Remote,
            commit_id: "c_off".to_string(),
            is_head: false,
            remote: Some("origin".to_string()),
        });
        creatordates.push(500);

        let listing = RefListing {
            decorations,
            creatordates,
            ..RefListing::default()
        };
        let window: HashSet<&str> = ["c1"].into_iter().collect();
        let scoped = listing.scope_to_window(&window);

        assert!(
            scoped
                .decorations
                .iter()
                .any(|d| d.name == "main" && d.is_head),
            "checked-out branch must always be kept"
        );
        assert!(
            !scoped
                .decorations
                .iter()
                .any(|d| d.name == "off-local" || d.name == "origin/off-remote"),
            "off-page branches and remotes must be excluded"
        );
        assert_eq!(scoped.local_dropped, 25 - WINDOW_LOCAL_PER_COMMIT_CAP);
        assert_eq!(scoped.remote_dropped, 0);
        assert_eq!(scoped.decorations.len(), 1 + WINDOW_LOCAL_PER_COMMIT_CAP);
        let warning = scoped.truncation_warning().expect("local overflow warning");
        assert!(
            warning.contains(&format!(
                "{} older local branch(es)",
                25 - WINDOW_LOCAL_PER_COMMIT_CAP
            )),
            "{warning}"
        );
    }

    /// A detached HEAD is an answer (no current branch); a refused lookup is
    /// not, and used to draw the graph with no HEAD label at all.
    #[test]
    fn a_refused_current_branch_lookup_fails_the_listing() {
        let dir = init_repo();
        let path = dir.path().to_str().unwrap();
        let refused = crate::engine::process::with_forced_spawn_failure_of("symbolic-ref", || {
            list_ref_decorations(path, RefScope::Named)
        });
        let error = refused.expect_err("no current branch was learned");
        assert!(
            error.contains("forced by test"),
            "{error}",
            error = error.message()
        );
        let listing = list_ref_decorations(path, RefScope::Named).unwrap();
        assert!(listing
            .decorations
            .iter()
            .any(|d| d.is_head && d.name == "main"));
    }
}
