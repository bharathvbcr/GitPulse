// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! In-process `for-each-ref`, `remote`, and `symbolic-ref` reads via `gix_pool`.
//!
//! Replaces hot subprocess reads across `git_reader`, `worktree`, and `remotes`
//! while preserving exact Git semantics and falling back transparently to
//! `git_cli` for unsupported repository extensions, legacy `.git/remotes` /
//! `.git/branches`, shallow commit walks, or non-standard refspecs.

use std::cmp::Reverse;
use std::collections::{BinaryHeap, HashMap, HashSet, VecDeque};
use std::path::Path;

use gix::bstr::{BStr, ByteSlice};

use crate::engine::gix_pool;
use crate::ipc_error::CommandError;

/// Cap on commits visited during a single in-process ahead/behind walk before
/// falling back to `git_cli`.
const MAX_AHEAD_BEHIND_WALK_COMMITS: usize = 50_000;

/// Result of attempting an in-process `gix` ref/remote read.
#[derive(Debug)]
pub(crate) enum GixRead<T> {
    /// Answered completely in-process.
    Value(T),
    /// Caller should fall back to `git_cli`.
    #[cfg_attr(not(test), allow(dead_code))]
    Fallback(&'static str),
}

/// Reads `git symbolic-ref --quiet <refname>` in-process via `gix_pool`.
///
/// Returns `Ok(GixRead::Value(Some(target)))` when `refname` is a symbolic ref,
/// `Ok(GixRead::Value(None))` when it is direct (e.g. detached `HEAD`) or
/// absent, `Ok(GixRead::Fallback(_))` when `gix` declines, and `Err` when
/// trust or admission refuses the read.
pub(crate) fn symbolic_ref_target(
    repo: &Path,
    refname: &str,
) -> Result<GixRead<Option<String>>, CommandError> {
    #[cfg(test)]
    if crate::engine::process::forced_failure_matches_arg("symbolic-ref")
        || crate::engine::process::forced_failure_matches_arg(refname)
    {
        return Ok(GixRead::Fallback("forced_spawn_failure"));
    }

    let Some(gix_repo) = gix_pool::open_repo(repo, "gix symbolic-ref")? else {
        return Ok(GixRead::Fallback("gix_open"));
    };
    let Ok(found) = gix_repo.try_find_reference(refname) else {
        return Ok(GixRead::Fallback("ref_lookup"));
    };
    let Some(reference) = found else {
        return Ok(GixRead::Value(None));
    };
    match reference.target() {
        gix::refs::TargetRef::Symbolic(target) => {
            let Ok(text) = target.as_bstr().to_str() else {
                return Ok(GixRead::Fallback("non_utf8_ref"));
            };
            let trimmed = text.trim();
            Ok(GixRead::Value(
                (!trimmed.is_empty()).then(|| trimmed.to_string()),
            ))
        }
        gix::refs::TargetRef::Object(_) => Ok(GixRead::Value(None)),
    }
}

/// Lists configured remote names (`git remote`) in-process via `gix_pool`,
/// falling back to `git_cli` when legacy `.git/remotes` or `.git/branches`
/// directories are non-empty.
pub(crate) fn list_remote_names(repo: &Path) -> Result<GixRead<Vec<String>>, CommandError> {
    #[cfg(test)]
    if crate::engine::process::forced_failure_matches_arg("remote") {
        return Ok(GixRead::Fallback("forced_spawn_failure"));
    }

    let Some(gix_repo) = gix_pool::open_repo(repo, "gix remote")? else {
        return Ok(GixRead::Fallback("gix_open"));
    };
    if has_legacy_remotes_in_common_dir(gix_repo.common_dir()) {
        return Ok(GixRead::Fallback("legacy_remotes"));
    }

    let mut names = Vec::new();
    for name in gix_repo.remote_names() {
        let bstr: &BStr = name.as_ref();
        let Ok(text) = bstr.to_str() else {
            return Ok(GixRead::Fallback("non_utf8_remote"));
        };
        let trimmed = text.trim();
        if !trimmed.is_empty() {
            names.push(trimmed.to_string());
        }
    }
    Ok(GixRead::Value(names))
}

fn has_legacy_remotes_in_common_dir(common_dir: &Path) -> bool {
    ["remotes", "branches"].into_iter().any(|dir| {
        std::fs::read_dir(common_dir.join(dir))
            .ok()
            .and_then(|mut it| it.next())
            .is_some()
    })
}

/// Resolves `HEAD` to its full hex OID (`git rev-parse HEAD`) in-process.
pub(crate) fn head_oid(repo: &Path) -> Result<GixRead<String>, CommandError> {
    #[cfg(test)]
    if crate::engine::process::forced_failure_matches_arg("rev-parse") {
        return Ok(GixRead::Fallback("forced_spawn_failure"));
    }

    let Some(gix_repo) = gix_pool::open_repo(repo, "gix rev-parse HEAD")? else {
        return Ok(GixRead::Fallback("gix_open"));
    };
    let Ok(id) = gix_repo.head_id() else {
        return Ok(GixRead::Fallback("head_id"));
    };
    Ok(GixRead::Value(id.detach().to_hex().to_string()))
}

/// Enumerates `(full_refname, oid_hex)` for every ref under `prefixes`
/// (e.g. `&["refs/heads/", "refs/remotes/"]`) in sorted refname order, matching
/// `git for-each-ref --format=%(refname)%00%(objectname) <prefixes...>`.
pub(crate) fn for_each_ref_oids(
    repo: &Path,
    prefixes: &[&str],
) -> Result<GixRead<Vec<(String, String)>>, CommandError> {
    #[cfg(test)]
    if crate::engine::process::forced_failure_matches_arg("for-each-ref") {
        return Ok(GixRead::Fallback("forced_spawn_failure"));
    }

    let Some(gix_repo) = gix_pool::open_repo(repo, "gix for-each-ref")? else {
        return Ok(GixRead::Fallback("gix_open"));
    };
    let Ok(platform) = gix_repo.references() else {
        return Ok(GixRead::Fallback("references"));
    };

    let mut out: Vec<(String, String)> = Vec::new();
    for prefix in prefixes {
        let Ok(iter) = platform.prefixed(*prefix) else {
            return Ok(GixRead::Fallback("prefixed_iter"));
        };
        for item in iter {
            let Ok(mut r) = item else {
                return Ok(GixRead::Fallback("ref_iter_item"));
            };
            let Ok(name) = r.name().as_bstr().to_str().map(str::to_string) else {
                return Ok(GixRead::Fallback("non_utf8_ref"));
            };
            let oid = match r.target() {
                gix::refs::TargetRef::Object(id) => id.to_hex().to_string(),
                gix::refs::TargetRef::Symbolic(_) => match r.peel_to_id() {
                    Ok(id) => id.detach().to_hex().to_string(),
                    Err(_) => continue,
                },
            };
            out.push((name, oid));
        }
    }
    out.sort_by(|a, b| a.0.cmp(&b.0));
    out.dedup_by(|a, b| a.0 == b.0);
    Ok(GixRead::Value(out))
}

/// Looks up an ordered list of exact full refnames (`resolve_default_base_on`)
/// and returns the first `(short, oid_hex)` that resolves.
pub(crate) fn resolve_first_ref_oid(
    repo: &Path,
    candidates: &[(String, String)],
) -> Result<GixRead<Option<(String, String)>>, CommandError> {
    #[cfg(test)]
    if crate::engine::process::forced_failure_matches_arg("for-each-ref") {
        return Ok(GixRead::Fallback("forced_spawn_failure"));
    }

    let Some(gix_repo) = gix_pool::open_repo(repo, "gix for-each-ref")? else {
        return Ok(GixRead::Fallback("gix_open"));
    };
    for (short, refname) in candidates {
        let Ok(found) = gix_repo.try_find_reference(refname.as_str()) else {
            return Ok(GixRead::Fallback("ref_lookup"));
        };
        if let Some(mut r) = found {
            if let Ok(id) = r.peel_to_id() {
                return Ok(GixRead::Value(Some((
                    short.clone(),
                    id.detach().to_hex().to_string(),
                ))));
            }
        }
    }
    Ok(GixRead::Value(None))
}

/// Cached commit header info (timestamp + parents) shared across multiple
/// ahead/behind calculations within a single listing pass.
#[derive(Default)]
struct CommitGraphCache {
    commits: HashMap<gix::ObjectId, (i64, Vec<gix::ObjectId>)>,
}

impl CommitGraphCache {
    fn get_or_load(
        &mut self,
        repo: &gix::Repository,
        oid: gix::ObjectId,
    ) -> Option<(i64, Vec<gix::ObjectId>)> {
        if let Some(entry) = self.commits.get(&oid) {
            return Some(entry.clone());
        }
        let obj = repo.find_object(oid).ok()?;
        let commit = obj.peel_to_commit().ok()?;
        let ts = commit.committer().ok()?.seconds();
        let parents: Vec<gix::ObjectId> = commit.parent_ids().map(|id| id.detach()).collect();
        let entry = (ts, parents);
        self.commits.insert(oid, entry.clone());
        Some(entry)
    }

    /// Computes `(ahead, behind)` of `tip` relative to `base` (equivalent to
    /// `git for-each-ref %(ahead-behind:<base>)` for `tip`).
    ///
    /// Returns `None` if either commit cannot be loaded or the walk exceeds
    /// [`MAX_AHEAD_BEHIND_WALK_COMMITS`].
    fn ahead_behind(
        &mut self,
        repo: &gix::Repository,
        tip: gix::ObjectId,
        base: gix::ObjectId,
    ) -> Option<(usize, usize)> {
        if tip == base {
            return Some((0, 0));
        }
        let (tip_ts, _) = self.get_or_load(repo, tip)?;
        let (base_ts, _) = self.get_or_load(repo, base)?;

        const TIP: u8 = 1;
        const BASE: u8 = 2;
        const BOTH: u8 = 3;

        let mut marks: HashMap<gix::ObjectId, u8> = HashMap::new();
        let mut heap: BinaryHeap<(i64, Reverse<u64>, gix::ObjectId)> = BinaryHeap::new();
        let mut seq: u64 = 0;

        marks.insert(tip, TIP);
        heap.push((tip_ts, Reverse(seq), tip));
        seq += 1;

        marks.insert(base, BASE);
        heap.push((base_ts, Reverse(seq), base));
        seq += 1;

        let mut uncommon_queued: usize = 2;
        let mut visited: usize = 0;

        while uncommon_queued > 0 {
            let Some((_, _, oid)) = heap.pop() else {
                break;
            };
            let m = *marks.get(&oid).unwrap_or(&0);
            if m != BOTH {
                uncommon_queued = uncommon_queued.saturating_sub(1);
            }
            visited += 1;
            if visited > MAX_AHEAD_BEHIND_WALK_COMMITS {
                return None;
            }
            let (_, parents) = self.get_or_load(repo, oid)?;
            for parent in parents {
                let prev = marks.get(&parent).copied().unwrap_or(0);
                let next = prev | m;
                if next == prev {
                    continue;
                }
                marks.insert(parent, next);
                if prev == 0 {
                    let (pts, _) = self.get_or_load(repo, parent)?;
                    heap.push((pts, Reverse(seq), parent));
                    seq += 1;
                    if next != BOTH {
                        uncommon_queued += 1;
                    }
                } else if next == BOTH {
                    // `parent` just transitioned from TIP or BASE to BOTH.
                    // Propagate BOTH to any already-visited ancestors to stay
                    // exact even under skewed commit timestamps.
                    let (pts, _) = self.get_or_load(repo, parent)?;
                    heap.push((pts, Reverse(seq), parent));
                    seq += 1;
                    self.propagate_both(parent, &mut marks);
                }
            }
        }

        let mut ahead = 0usize;
        let mut behind = 0usize;
        for &m in marks.values() {
            if m == TIP {
                ahead += 1;
            } else if m == BASE {
                behind += 1;
            }
        }
        Some((ahead, behind))
    }

    fn propagate_both(&self, start: gix::ObjectId, marks: &mut HashMap<gix::ObjectId, u8>) {
        const BOTH: u8 = 3;
        let mut queue = VecDeque::new();
        queue.push_back(start);
        while let Some(oid) = queue.pop_front() {
            if let Some((_, parents)) = self.commits.get(&oid) {
                for &p in parents {
                    if let Some(m) = marks.get_mut(&p) {
                        if *m != BOTH {
                            *m = BOTH;
                            queue.push_back(p);
                        }
                    }
                }
            }
        }
    }
}

/// Ahead/behind counts keyed by refname or commit OID hex.
pub(crate) type AheadBehindMap = HashMap<String, (usize, usize)>;

/// Computes `%(ahead-behind:<base_oid>)` for a set of branch patterns in-process.
///
/// - When `patterns` is empty, scans all `refs/heads/`.
/// - When `key_by_oid` is true, returns `oid_hex -> (ahead, behind)` (for `batch_head_divergence`).
/// - When `key_by_oid` is false, returns `full_refname -> (ahead, behind)` (for `batch_divergence`).
pub(crate) fn batch_ahead_behind(
    repo: &Path,
    base_oid_hex: &str,
    patterns: &[&str],
    key_by_oid: bool,
) -> Result<GixRead<AheadBehindMap>, CommandError> {
    #[cfg(test)]
    if crate::engine::process::forced_failure_matches_arg("for-each-ref")
        || crate::engine::process::forced_failure_matches_substr("ahead-behind:")
    {
        return Ok(GixRead::Fallback("forced_spawn_failure"));
    }

    let Some(gix_repo) = gix_pool::open_repo(repo, "gix for-each-ref")? else {
        return Ok(GixRead::Fallback("gix_open"));
    };
    if gix_repo.is_shallow().unwrap_or(true) {
        return Ok(GixRead::Fallback("shallow_repo"));
    }
    let Ok(base_id) = gix::ObjectId::from_hex(base_oid_hex.as_bytes()) else {
        return Ok(GixRead::Fallback("invalid_base_oid"));
    };

    let mut targets: Vec<(String, gix::ObjectId)> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();

    if patterns.is_empty() {
        let Ok(platform) = gix_repo.references() else {
            return Ok(GixRead::Fallback("references"));
        };
        let Ok(iter) = platform.prefixed("refs/heads/") else {
            return Ok(GixRead::Fallback("prefixed_iter"));
        };
        for item in iter {
            let Ok(mut r) = item else {
                return Ok(GixRead::Fallback("ref_iter_item"));
            };
            let Ok(name) = r.name().as_bstr().to_str().map(str::to_string) else {
                return Ok(GixRead::Fallback("non_utf8_ref"));
            };
            if let Ok(id) = r.peel_to_id() {
                if seen.insert(name.clone()) {
                    targets.push((name, id.detach()));
                }
            }
        }
    } else {
        let mut platform_opt: Option<gix::reference::iter::Platform<'_>> = None;
        for &pat in patterns {
            let is_namespace = pat.ends_with('/')
                || matches!(pat, "refs" | "refs/heads" | "refs/remotes" | "refs/tags");
            if is_namespace {
                let prefix = if pat.ends_with('/') {
                    pat.to_string()
                } else {
                    format!("{pat}/")
                };
                if platform_opt.is_none() {
                    let Ok(p) = gix_repo.references() else {
                        return Ok(GixRead::Fallback("references"));
                    };
                    platform_opt = Some(p);
                }
                let Ok(iter) = platform_opt.as_ref().unwrap().prefixed(prefix.as_str()) else {
                    return Ok(GixRead::Fallback("prefixed_iter"));
                };
                for item in iter {
                    let Ok(mut r) = item else {
                        return Ok(GixRead::Fallback("ref_iter_item"));
                    };
                    let Ok(name) = r.name().as_bstr().to_str().map(str::to_string) else {
                        return Ok(GixRead::Fallback("non_utf8_ref"));
                    };
                    if let Ok(id) = r.peel_to_id() {
                        if seen.insert(name.clone()) {
                            targets.push((name, id.detach()));
                        }
                    }
                }
            } else if let Ok(Some(mut r)) = gix_repo.try_find_reference(pat) {
                if let Ok(id) = r.peel_to_id() {
                    if seen.insert(pat.to_string()) {
                        targets.push((pat.to_string(), id.detach()));
                    }
                }
            }
        }
    }

    let mut graph = CommitGraphCache::default();
    let mut out = HashMap::with_capacity(targets.len());
    for (refname, tip_id) in targets {
        let Some(counts) = graph.ahead_behind(&gix_repo, tip_id, base_id) else {
            return Ok(GixRead::Fallback("ahead_behind_walk"));
        };
        let key = if key_by_oid {
            tip_id.to_hex().to_string()
        } else {
            refname
        };
        out.insert(key, counts);
    }
    Ok(GixRead::Value(out))
}

/// Resolves the upstream tracking ref for a local branch from Git config.
///
/// Returns:
/// - `Ok(None)` when the branch has no upstream configured.
/// - `Ok(Some((full_ref, short_name)))` when mapped cleanly.
/// - `Err(())` when the remote uses a non-standard fetch refspec we should
///   delegate to `git_cli`.
fn resolve_upstream_ref(
    repo: &gix::Repository,
    branch_short: &str,
) -> Result<Option<(String, String)>, ()> {
    let config = repo.config_snapshot();
    let Some(remote_raw) = config.string_by("branch", Some(branch_short.into()), "remote") else {
        return Ok(None);
    };
    let Some(merge_raw) = config.string_by("branch", Some(branch_short.into()), "merge") else {
        return Ok(None);
    };
    let remote_bstr: &BStr = remote_raw.as_ref();
    let Ok(remote) = remote_bstr.to_str() else {
        return Err(());
    };
    let merge_bstr: &BStr = merge_raw.as_ref();
    let Ok(merge) = merge_bstr.to_str() else {
        return Err(());
    };
    let remote = remote.trim();
    let merge = merge.trim();
    if remote.is_empty() || merge.is_empty() {
        return Ok(None);
    }
    if remote == "." {
        let short = merge.strip_prefix("refs/heads/").unwrap_or(merge);
        return Ok(Some((merge.to_string(), short.to_string())));
    }
    let Some(branch_part) = merge.strip_prefix("refs/heads/") else {
        return Err(());
    };
    // Verify the remote's fetch refspec maps `refs/heads/*` -> `refs/remotes/<remote>/*`.
    let expected_default = format!("refs/heads/*:refs/remotes/{remote}/*");
    let fetch_specs = config.strings_by("remote", Some(remote.into()), "fetch");
    if let Some(specs) = fetch_specs {
        let standard = specs.iter().any(|s| {
            let s_bstr: &BStr = s.as_ref();
            let s_str = s_bstr.to_str().unwrap_or("");
            let trimmed = s_str.strip_prefix('+').unwrap_or(s_str);
            trimmed == expected_default
        });
        if !standard {
            return Err(());
        }
    }
    let full = format!("refs/remotes/{remote}/{branch_part}");
    let short = format!("{remote}/{branch_part}");
    Ok(Some((full, short)))
}

fn format_upstream_track(ahead: usize, behind: usize) -> String {
    match (ahead, behind) {
        (0, 0) => String::new(),
        (a, 0) => format!("[ahead {a}]"),
        (0, b) => format!("[behind {b}]"),
        (a, b) => format!("[ahead {a}, behind {b}]"),
    }
}

/// Builds the NUL-delimited text payload for `git_reader::BRANCH_QUERY`
/// (`%(HEAD)%00%(refname)%00%(objectname)%00%(upstream:track)%00%(upstream:short)%00%(committerdate:unix)%00%(authorname)%00%(contents:subject)`
/// plus optional `%00%(ahead-behind:<base_oid>)`) completely in-process.
pub(crate) fn list_branches_payload(
    repo: &Path,
    base_oid_hex: Option<&str>,
) -> Result<GixRead<(String, bool)>, CommandError> {
    #[cfg(test)]
    if crate::engine::process::forced_failure_matches_arg("for-each-ref")
        || crate::engine::process::forced_failure_matches_substr("ahead-behind:")
    {
        return Ok(GixRead::Fallback("forced_spawn_failure"));
    }

    let Some(gix_repo) = gix_pool::open_repo(repo, "gix for-each-ref")? else {
        return Ok(GixRead::Fallback("gix_open"));
    };
    if base_oid_hex.is_some() && gix_repo.is_shallow().unwrap_or(true) {
        return Ok(GixRead::Fallback("shallow_repo"));
    }
    let base_id = match base_oid_hex {
        Some(hex) => match gix::ObjectId::from_hex(hex.as_bytes()) {
            Ok(id) => Some(id),
            Err(_) => return Ok(GixRead::Fallback("invalid_base_oid")),
        },
        None => None,
    };

    let head_target_ref: Option<String> = match gix_repo.try_find_reference("HEAD") {
        Ok(Some(r)) => match r.target() {
            gix::refs::TargetRef::Symbolic(name) => {
                name.as_bstr().to_str().ok().map(str::to_string)
            }
            gix::refs::TargetRef::Object(_) => None,
        },
        Ok(None) => None,
        Err(_) => return Ok(GixRead::Fallback("head_lookup")),
    };

    let Ok(platform) = gix_repo.references() else {
        return Ok(GixRead::Fallback("references"));
    };
    #[cfg(test)]
    {
        use crate::engine::worktree::read_log;
        read_log::record(
            read_log::Kind::BranchListing,
            repo,
            read_log::Route::InProcess,
        );
    }

    let mut refs: Vec<(String, gix::ObjectId)> = Vec::new();
    for prefix in ["refs/heads/", "refs/remotes/"] {
        let Ok(iter) = platform.prefixed(prefix) else {
            return Ok(GixRead::Fallback("prefixed_iter"));
        };
        for item in iter {
            let Ok(mut r) = item else {
                return Ok(GixRead::Fallback("ref_iter_item"));
            };
            let Ok(name) = r.name().as_bstr().to_str().map(str::to_string) else {
                return Ok(GixRead::Fallback("non_utf8_ref"));
            };
            // Resolve symbolic refs without reading any object, as git's
            // `%(objectname)` does. Only a dangling symbolic ref is skipped,
            // as git skips a broken ref. A tip object that cannot be read
            // falls back below: skipping it would keep a list without that
            // branch until the ref cache expires.
            let Ok(id) = r.follow_to_object() else {
                continue;
            };
            refs.push((name, id.detach()));
        }
    }
    refs.sort_by(|a, b| a.0.cmp(&b.0));
    refs.dedup_by(|a, b| a.0 == b.0);

    let mut graph = CommitGraphCache::default();
    let mut out = String::with_capacity(refs.len() * 128);

    for (refname, tip_id) in refs {
        let Ok(obj) = gix_repo.find_object(tip_id) else {
            return Ok(GixRead::Fallback("commit_lookup"));
        };
        // Not peeled: on a tag, git prints the tag's own subject and empty
        // commit fields, so git answers for a tip that is not a commit.
        let Ok(commit) = obj.try_into_commit() else {
            return Ok(GixRead::Fallback("non_commit_branch"));
        };
        let commit_oid = commit.id().detach();
        let Ok(committer) = commit.committer() else {
            return Ok(GixRead::Fallback("committer_parse"));
        };
        let Ok(author) = commit.author() else {
            return Ok(GixRead::Fallback("author_parse"));
        };
        let committer_secs = committer.seconds();
        let author_name = String::from_utf8_lossy(author.name.as_ref());
        let subject_raw = commit.message().map(|m| m.summary()).ok();
        let subject = subject_raw
            .as_ref()
            .map(|s| String::from_utf8_lossy(s.as_ref()).into_owned())
            .unwrap_or_default();
        // Sanitize any unexpected NUL or newline so fields stay aligned.
        let author_clean = author_name.replace(['\0', '\r', '\n'], " ");
        let subject_clean = subject.replace(['\0', '\r', '\n'], " ");

        let head_marker = if head_target_ref.as_deref() == Some(refname.as_str()) {
            "*"
        } else {
            " "
        };

        let (upstream_track, upstream_short) =
            if let Some(short) = refname.strip_prefix("refs/heads/") {
                match resolve_upstream_ref(&gix_repo, short) {
                    Ok(None) => (String::new(), String::new()),
                    Ok(Some((up_full, up_short))) => {
                        match gix_repo.try_find_reference(up_full.as_str()) {
                            Ok(Some(mut up_ref)) => match up_ref.peel_to_id() {
                                Ok(up_id) => {
                                    let Some((a, b)) =
                                        graph.ahead_behind(&gix_repo, commit_oid, up_id.detach())
                                    else {
                                        return Ok(GixRead::Fallback("upstream_ahead_behind"));
                                    };
                                    (format_upstream_track(a, b), up_short)
                                }
                                Err(_) => ("[gone]".to_string(), up_short),
                            },
                            Ok(None) => ("[gone]".to_string(), up_short),
                            Err(_) => return Ok(GixRead::Fallback("upstream_lookup")),
                        }
                    }
                    Err(()) => return Ok(GixRead::Fallback("custom_fetch_refspec")),
                }
            } else {
                (String::new(), String::new())
            };

        out.push_str(head_marker);
        out.push('\0');
        out.push_str(&refname);
        out.push('\0');
        out.push_str(&tip_id.to_hex().to_string());
        out.push('\0');
        out.push_str(&upstream_track);
        out.push('\0');
        out.push_str(&upstream_short);
        out.push('\0');
        out.push_str(&committer_secs.to_string());
        out.push('\0');
        out.push_str(&author_clean);
        out.push('\0');
        out.push_str(&subject_clean);

        if let Some(base) = base_id {
            let Some((ahead, behind)) = graph.ahead_behind(&gix_repo, commit_oid, base) else {
                return Ok(GixRead::Fallback("base_ahead_behind"));
            };
            out.push('\0');
            out.push_str(&format!("{ahead} {behind}"));
        }
        out.push('\n');
    }

    Ok(GixRead::Value((out, base_id.is_some())))
}

/// Builds the NUL-delimited text payload for `git_reader::TAG_QUERY`
/// (`%(refname:short)%00%(objectname)%00%(contents:subject)%00%(*objectname)`
/// plus optional `%00%(ahead-behind:<base_oid>)`, sorted by `-creatordate`
/// with full refname ascending as tie-breaker) completely in-process.
pub(crate) fn list_tags_payload(
    repo: &Path,
    base_oid_hex: Option<&str>,
) -> Result<GixRead<(String, bool)>, CommandError> {
    #[cfg(test)]
    if crate::engine::process::forced_failure_matches_arg("tag")
        || crate::engine::process::forced_failure_matches_substr("ahead-behind:")
    {
        return Ok(GixRead::Fallback("forced_spawn_failure"));
    }

    let Some(gix_repo) = gix_pool::open_repo(repo, "gix tag")? else {
        return Ok(GixRead::Fallback("gix_open"));
    };
    if gix_pool::has_replacements(&gix_repo) {
        return Ok(GixRead::Fallback("replace_refs"));
    }
    if base_oid_hex.is_some()
        && (gix_repo.is_shallow().unwrap_or(true)
            || gix_repo.common_dir().join("info").join("grafts").exists())
    {
        return Ok(GixRead::Fallback("altered_history"));
    }
    let base_id = match base_oid_hex {
        Some(hex) => match gix::ObjectId::from_hex(hex.as_bytes()) {
            Ok(id) => Some(id),
            Err(_) => return Ok(GixRead::Fallback("invalid_base_oid")),
        },
        None => None,
    };

    let Ok(platform) = gix_repo.references() else {
        return Ok(GixRead::Fallback("references"));
    };
    let Ok(iter) = platform.prefixed("refs/tags/") else {
        return Ok(GixRead::Fallback("prefixed_iter"));
    };
    #[cfg(test)]
    {
        use crate::engine::worktree::read_log;
        read_log::record(read_log::Kind::TagListing, repo, read_log::Route::InProcess);
    }

    struct TagRow {
        refname: String,
        short: String,
        oid_hex: String,
        subject: String,
        peeled_hex: String,
        commit_oid: gix::ObjectId,
        creator_secs: i64,
    }

    let mut rows: Vec<TagRow> = Vec::new();
    for item in iter {
        let Ok(mut r) = item else {
            return Ok(GixRead::Fallback("ref_iter_item"));
        };
        let Ok(refname) = r.name().as_bstr().to_str().map(str::to_string) else {
            return Ok(GixRead::Fallback("non_utf8_ref"));
        };
        let Some(short) = refname.strip_prefix("refs/tags/").map(str::to_string) else {
            continue;
        };
        // If another ref shares the short name (e.g. `refs/heads/<short>`),
        // `%(refname:short)` disambiguates to `tags/<short>`; fall back to
        // git so disambiguation rules stay exact.
        for candidate in [
            format!("refs/heads/{short}"),
            format!("refs/remotes/{short}"),
            format!("refs/{short}"),
        ] {
            match gix_repo.try_find_reference(candidate.as_str()) {
                Ok(Some(_)) => return Ok(GixRead::Fallback("ambiguous_short_tag")),
                Ok(None) => {}
                Err(_) => return Ok(GixRead::Fallback("ref_lookup")),
            }
        }
        let oid = match r.target() {
            gix::refs::TargetRef::Object(id) => id.to_owned(),
            gix::refs::TargetRef::Symbolic(_) => match r.follow_to_object() {
                Ok(id) => id.detach(),
                Err(_) => continue,
            },
        };
        let Ok(obj) = gix_repo.find_object(oid) else {
            return Ok(GixRead::Fallback("object_lookup"));
        };

        let (subject, peeled_hex, commit_oid, creator_secs) = match obj.kind {
            gix::object::Kind::Commit => {
                let commit = obj.into_commit();
                let Ok(committer) = commit.committer() else {
                    return Ok(GixRead::Fallback("committer_parse"));
                };
                let summary = commit
                    .message()
                    .map(|m| String::from_utf8_lossy(m.summary().as_ref()).into_owned())
                    .unwrap_or_default();
                (summary, String::new(), oid, committer.seconds())
            }
            gix::object::Kind::Tag => {
                let Ok(tag_ref) = obj.try_to_tag_ref() else {
                    return Ok(GixRead::Fallback("tag_parse"));
                };
                let tagger_secs = match tag_ref.tagger() {
                    Ok(Some(sig)) => match sig.time() {
                        Ok(t) => Some(t.seconds),
                        Err(_) => return Ok(GixRead::Fallback("tagger_time_parse")),
                    },
                    Ok(None) => None,
                    Err(_) => return Ok(GixRead::Fallback("tagger_parse")),
                };
                let summary = String::from_utf8_lossy(
                    gix::objs::commit::MessageRef::from_bytes(tag_ref.message)
                        .summary()
                        .as_ref(),
                )
                .into_owned();
                let Ok(peeled) = obj.peel_tags_to_end() else {
                    return Ok(GixRead::Fallback("tag_peel"));
                };
                if peeled.kind != gix::object::Kind::Commit {
                    return Ok(GixRead::Fallback("non_commit_tag"));
                }
                let peeled_oid = peeled.id().detach();
                let fallback_secs = if tagger_secs.is_none() {
                    let commit = peeled.into_commit();
                    let Ok(committer) = commit.committer() else {
                        return Ok(GixRead::Fallback("committer_parse"));
                    };
                    committer.seconds()
                } else {
                    0
                };
                (
                    summary,
                    peeled_oid.to_hex().to_string(),
                    peeled_oid,
                    tagger_secs.unwrap_or(fallback_secs),
                )
            }
            _ => return Ok(GixRead::Fallback("non_commit_tag")),
        };

        rows.push(TagRow {
            refname,
            short,
            oid_hex: oid.to_hex().to_string(),
            subject: subject.replace(['\0', '\r', '\n'], " "),
            peeled_hex,
            commit_oid,
            creator_secs,
        });
    }

    rows.sort_by(|a, b| {
        b.creator_secs
            .cmp(&a.creator_secs)
            .then_with(|| a.refname.cmp(&b.refname))
    });
    rows.dedup_by(|a, b| a.refname == b.refname);

    let mut graph = CommitGraphCache::default();
    let mut out = String::with_capacity(rows.len() * 128);
    for row in rows {
        out.push_str(&row.short);
        out.push('\0');
        out.push_str(&row.oid_hex);
        out.push('\0');
        out.push_str(&row.subject);
        out.push('\0');
        out.push_str(&row.peeled_hex);
        if let Some(base) = base_id {
            let Some((ahead, behind)) = graph.ahead_behind(&gix_repo, row.commit_oid, base) else {
                return Ok(GixRead::Fallback("base_ahead_behind"));
            };
            out.push('\0');
            out.push_str(&format!("{ahead} {behind}"));
        }
        out.push('\n');
    }

    Ok(GixRead::Value((out, base_id.is_some())))
}

/// Builds the `\x01`-delimited record payload for `graph::refs::list_ref_decorations`:
/// `%(objectname)%00%(refname)%00%(objecttype)%00%(*objectname)%00%(creatordate:unix)%01`
/// across `patterns` (e.g. `&["refs/heads/", "refs/remotes/", "refs/tags/"]` or `&["refs/"]`).
pub(crate) fn list_ref_decorations_payload(
    repo: &Path,
    patterns: &[&str],
) -> Result<GixRead<String>, CommandError> {
    #[cfg(test)]
    if crate::engine::process::forced_failure_matches_arg("for-each-ref") {
        return Ok(GixRead::Fallback("forced_spawn_failure"));
    }

    let Some(gix_repo) = gix_pool::open_repo(repo, "gix for-each-ref")? else {
        return Ok(GixRead::Fallback("gix_open"));
    };
    let Ok(platform) = gix_repo.references() else {
        return Ok(GixRead::Fallback("references"));
    };
    #[cfg(test)]
    {
        use crate::engine::worktree::read_log;
        read_log::record(
            read_log::Kind::RefDecorations,
            repo,
            read_log::Route::InProcess,
        );
    }

    let mut refs: Vec<(String, gix::ObjectId)> = Vec::new();
    for pattern in patterns {
        let prefix = if pattern.ends_with('/') {
            (*pattern).to_string()
        } else {
            format!("{pattern}/")
        };
        let Ok(iter) = platform.prefixed(prefix.as_str()) else {
            return Ok(GixRead::Fallback("prefixed_iter"));
        };
        for item in iter {
            let Ok(mut r) = item else {
                return Ok(GixRead::Fallback("ref_iter_item"));
            };
            let Ok(name) = r.name().as_bstr().to_str().map(str::to_string) else {
                return Ok(GixRead::Fallback("non_utf8_ref"));
            };
            // Preserve the direct object OID (do not peel annotated tags to
            // commits) so `%(objecttype)`, `%(*objectname)`, and annotated
            // tagger `%(creatordate:unix)` match `git for-each-ref`.
            let oid = match r.target() {
                gix::refs::TargetRef::Object(id) => id.to_owned(),
                gix::refs::TargetRef::Symbolic(_) => match r.peel_to_id() {
                    Ok(id) => id.detach(),
                    Err(_) => continue,
                },
            };
            refs.push((name, oid));
        }
    }
    refs.sort_by(|a, b| a.0.cmp(&b.0));
    refs.dedup_by(|a, b| a.0 == b.0);

    let mut out = String::with_capacity(refs.len() * 112);
    for (refname, oid) in refs {
        let Ok(obj) = gix_repo.find_object(oid) else {
            return Ok(GixRead::Fallback("object_lookup"));
        };
        let kind_str = match obj.kind {
            gix::object::Kind::Commit => "commit",
            gix::object::Kind::Tag => "tag",
            gix::object::Kind::Tree => "tree",
            gix::object::Kind::Blob => "blob",
        };
        let (peeled_hex, creator_secs): (String, i64) = match obj.kind {
            gix::object::Kind::Commit => {
                let commit = obj.into_commit();
                let secs = commit.committer().map(|c| c.seconds()).unwrap_or(0);
                (String::new(), secs)
            }
            gix::object::Kind::Tag => {
                let tagger_secs = obj
                    .try_to_tag_ref()
                    .ok()
                    .and_then(|t| t.tagger().ok().flatten())
                    .and_then(|t| t.time().ok())
                    .map(|t| t.seconds);
                let peeled = obj.peel_tags_to_end().ok();
                let (p_hex, fallback_secs) = match peeled {
                    Some(po) if po.id().detach() != oid => {
                        let hex = po.id().detach().to_hex().to_string();
                        let secs = if po.kind == gix::object::Kind::Commit {
                            po.into_commit()
                                .committer()
                                .map(|c| c.seconds())
                                .unwrap_or(0)
                        } else {
                            0
                        };
                        (hex, secs)
                    }
                    _ => (String::new(), 0),
                };
                (p_hex, tagger_secs.unwrap_or(fallback_secs))
            }
            _ => (String::new(), 0),
        };

        out.push_str(&oid.to_hex().to_string());
        out.push('\0');
        out.push_str(&refname);
        out.push('\0');
        out.push_str(kind_str);
        out.push('\0');
        out.push_str(&peeled_hex);
        out.push('\0');
        out.push_str(&creator_secs.to_string());
        out.push('\x01');
        out.push('\n');
    }

    Ok(GixRead::Value(out))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::git_reader::GitReader;
    use crate::engine::process::spawn_labels_during;
    use crate::engine::remotes;
    use crate::test_support::{git_in, git_stdout};

    fn init_trusted_repo() -> tempfile::TempDir {
        let dir = tempfile::tempdir().expect("tempdir");
        git_in(dir.path(), &["init", "-q", "-b", "main"]);
        git_in(dir.path(), &["config", "commit.gpgsign", "false"]);
        git_in(dir.path(), &["config", "user.name", "Test"]);
        git_in(dir.path(), &["config", "user.email", "test@example.com"]);
        std::fs::write(dir.path().join("a.txt"), "hello\n").unwrap();
        git_in(dir.path(), &["add", "-A"]);
        git_in(dir.path(), &["commit", "-q", "-m", "initial commit"]);
        git_in(dir.path(), &["checkout", "-q", "-b", "feature"]);
        std::fs::write(dir.path().join("b.txt"), "world\n").unwrap();
        git_in(dir.path(), &["add", "-A"]);
        git_in(dir.path(), &["commit", "-q", "-m", "feature commit"]);
        git_in(dir.path(), &["checkout", "-q", "main"]);
        git_in(
            dir.path(),
            &["remote", "add", "origin", "https://example.com/repo.git"],
        );
        let path = dir.path().to_str().unwrap();
        let preview = crate::repository_trust::inspect(path).expect("inspect");
        crate::repository_trust::grant(path, &preview.identity, false).expect("trust");
        dir
    }

    #[test]
    fn zero_spawn_parity_for_symbolic_ref_remote_and_for_each_ref() {
        let dir = init_trusted_repo();
        let p = dir.path();
        let path_str = p.to_str().unwrap();

        let (result, labels) = spawn_labels_during(|| {
            let branch = GitReader::current_branch(path_str).expect("current_branch");
            let head = GitReader::head_id(path_str).expect("head_id");
            let branches = GitReader::list_branches(path_str).expect("list_branches");
            let stats = GitReader::branch_stats(path_str).expect("branch_stats");
            let remote_names = remotes::list_names(p).expect("list_names");
            (branch, head, branches, stats, remote_names)
        });
        let (branch, head, branches, _stats, remote_names) = result;

        assert_eq!(branch.as_deref(), Some("main"));
        assert_eq!(head.len(), 40);
        assert_eq!(remote_names, vec!["origin".to_string()]);
        assert!(branches.iter().any(|b| b.name == "main" && b.is_current));
        let feat = branches
            .iter()
            .find(|b| b.name == "feature")
            .expect("feature branch");
        assert_eq!(feat.commits_ahead_of_base, 1);
        assert_eq!(feat.commits_behind_base, 0);

        for forbidden in ["for-each-ref", "symbolic-ref"] {
            assert!(
                !labels.iter().any(|l| l.contains(forbidden)),
                "expected 0 `{forbidden}` spawns, saw {labels:?}"
            );
        }
        assert!(
            !labels.iter().any(|l| l == "git remote"),
            "expected 0 `git remote` spawns, saw {labels:?}"
        );
    }

    /// The branch listing's format, as `git_reader::list_against` asks it.
    const BRANCH_FORMAT: &str = "%(HEAD)%00%(refname)%00%(objectname)%00%(upstream:track)%00%(upstream:short)%00%(committerdate:unix)%00%(authorname)%00%(contents:subject)";

    #[test]
    fn branch_listing_matches_git_for_each_ref_byte_for_byte() {
        let dir = init_trusted_repo();
        let p = dir.path();
        // A remote-tracking branch as an upstream, and a symbolic ref.
        let main = git_stdout(p, &["rev-parse", "main"]);
        let main = main.trim();
        git_in(p, &["update-ref", "refs/remotes/origin/main", main]);
        git_in(
            p,
            &[
                "symbolic-ref",
                "refs/remotes/origin/HEAD",
                "refs/remotes/origin/main",
            ],
        );
        git_in(p, &["config", "branch.feature.remote", "origin"]);
        git_in(p, &["config", "branch.feature.merge", "refs/heads/main"]);
        // A symbolic ref to nothing, which git skips with a warning.
        git_in(
            p,
            &["symbolic-ref", "refs/heads/dangling", "refs/heads/absent"],
        );

        for base in [None, Some(main)] {
            let GixRead::Value((text, measured)) = list_branches_payload(p, base).unwrap() else {
                panic!("in-process listing fell back (base {base:?})");
            };
            assert_eq!(measured, base.is_some());
            let format = match base {
                Some(base) => format!("--format={BRANCH_FORMAT}%00%(ahead-behind:{base})"),
                None => format!("--format={BRANCH_FORMAT}"),
            };
            let git = git_stdout(
                p,
                &["for-each-ref", &format, "refs/heads/", "refs/remotes/"],
            );
            assert_eq!(
                text, git,
                "in-process listing differs from git for-each-ref (base {base:?})"
            );
        }
    }

    /// An answer is kept in the ref cache, so the in-process listing must
    /// fall back, not answer without a branch it could not read the way git
    /// does.
    #[test]
    fn branch_listing_falls_back_where_it_cannot_match_git() {
        let dir = init_trusted_repo();
        let p = dir.path();
        // A tip object that is not in the repository.
        std::fs::write(
            p.join(".git/refs/heads/ghost"),
            "1111111111111111111111111111111111111111\n",
        )
        .unwrap();
        assert!(matches!(
            list_branches_payload(p, None).unwrap(),
            GixRead::Fallback("commit_lookup")
        ));
        std::fs::remove_file(p.join(".git/refs/heads/ghost")).unwrap();
        // A remote-tracking ref on an annotated tag (git refuses one under
        // refs/heads): git prints the tag's own subject for it.
        git_in(p, &["tag", "-a", "-m", "a tag", "v1", "feature"]);
        let tag = git_stdout(p, &["rev-parse", "v1"]);
        git_in(p, &["update-ref", "refs/remotes/origin/on-tag", tag.trim()]);
        assert!(matches!(
            list_branches_payload(p, None).unwrap(),
            GixRead::Fallback("non_commit_branch")
        ));
    }

    #[test]
    fn legacy_remotes_directory_falls_back_to_git_cli() {
        let dir = init_trusted_repo();
        let p = dir.path();
        let legacy_dir = p.join(".git").join("remotes");
        std::fs::create_dir_all(&legacy_dir).unwrap();
        std::fs::write(
            legacy_dir.join("legacy_origin"),
            "URL: https://example.com/legacy.git\n",
        )
        .unwrap();

        let res = list_remote_names(p).expect("list_remote_names");
        assert!(matches!(res, GixRead::Fallback("legacy_remotes")));

        let expected: Vec<String> = crate::engine::git_cli::git_text(p, &["remote"])
            .expect("git remote")
            .lines()
            .map(str::trim)
            .filter(|l| !l.is_empty())
            .map(str::to_string)
            .collect();
        let (names, labels) =
            spawn_labels_during(|| remotes::list_names(p).expect("remotes::list_names"));
        assert!(
            labels.iter().any(|l| l == "git remote"),
            "expected legacy_remotes fallback to spawn `git remote`, saw {labels:?}"
        );
        assert_eq!(names, expected);
    }

    #[test]
    fn tag_listing_matches_git_tag_byte_for_byte_and_spawns_nothing() {
        let dir = init_trusted_repo();
        let p = dir.path();
        let main_oid = git_stdout(p, &["rev-parse", "main"]).trim().to_string();
        git_in(p, &["tag", "light-main", "main"]);
        git_in(
            p,
            &[
                "tag",
                "-a",
                "-m",
                "release v1\nsecond line\n\nbody",
                "v1.0",
                "feature",
            ],
        );

        const TAG_FMT: &str =
            "%(refname:short)%00%(objectname)%00%(contents:subject)%00%(*objectname)";
        for base in [None, Some(main_oid.as_str())] {
            let GixRead::Value((text, measured)) = list_tags_payload(p, base).unwrap() else {
                panic!("in-process tag listing fell back (base {base:?})");
            };
            assert_eq!(measured, base.is_some());
            let format = match base {
                Some(b) => format!("--format={TAG_FMT}%00%(ahead-behind:{b})"),
                None => format!("--format={TAG_FMT}"),
            };
            let git = git_stdout(p, &["tag", "-l", "--sort=-creatordate", &format]);
            assert_eq!(
                text, git,
                "in-process tag listing differs from git tag -l (base {base:?})"
            );
        }

        let (tags, labels) =
            spawn_labels_during(|| GitReader::list_tags(p.to_str().unwrap()).expect("list_tags"));
        assert_eq!(tags.tags.len(), 2);
        assert!(
            !labels.iter().any(|l| l.contains("tag")),
            "expected 0 `git tag` spawns, saw {labels:?}"
        );
    }

    #[test]
    fn tag_listing_forced_failure_hook_falls_back() {
        let dir = init_trusted_repo();
        let p = dir.path();
        crate::engine::process::with_forced_spawn_failure_of("tag", || {
            let res = list_tags_payload(p, None).expect("list_tags_payload");
            assert!(matches!(res, GixRead::Fallback("forced_spawn_failure")));
        });
    }
}
