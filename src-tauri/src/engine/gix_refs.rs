//! In-process Git ref, remote, and worktree reads backed by [`crate::engine::gix_pool`].
//!
//! Each adapter borrows a trust-checked, admission-checked thread-local
//! [`gix::Repository`] from [`gix_pool::open_for_refs`] and returns
//! [`GixRead::Ok`] on success or [`GixRead::Fallback`] whenever it encounters
//! an unsupported feature (reftable storage, unreadable config, `include` /
//! `includeIf` directives, legacy `.git/remotes` or `.git/branches`, replace
//! refs, non-UTF-8 paths/names, or `gix` errors), letting the caller delegate
//! cleanly to `engine::git_cli`.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use gix::bstr::BStr;
use gix::object::Kind;

use crate::engine::gix_pool::{self, PoolLookup};
use crate::engine::process::read_cancel::{self, ReadCancel};
use crate::engine::worktree::ParsedWorktree;
use crate::ipc_error::CommandError;

/// Result of an in-process `gix` read attempt.
#[derive(Debug)]
pub(crate) enum GixRead<T> {
    /// Complete answer computed in-process with `git` CLI parity.
    Ok(T),
    /// Caller must delegate to `engine::git_cli` for the named reason.
    #[cfg_attr(not(test), allow(dead_code))]
    Fallback(&'static str),
}

/// Test-only ledger of in-process `gix_refs` reads keyed by canonical
/// directory, so coalescing and memoization tests can count in-process
/// lookups alongside `engine::process::spawn_log` (matching
/// `worktree::status_reads` for `gix_status`).
#[cfg(test)]
pub(crate) mod read_log {
    use std::collections::HashMap;
    use std::path::{Path, PathBuf};
    use std::sync::{Mutex, OnceLock, PoisonError};

    fn entries() -> &'static Mutex<HashMap<PathBuf, Vec<Vec<String>>>> {
        static LOG: OnceLock<Mutex<HashMap<PathBuf, Vec<Vec<String>>>>> = OnceLock::new();
        LOG.get_or_init(|| Mutex::new(HashMap::new()))
    }

    fn key(dir: &Path) -> PathBuf {
        crate::engine::process::canonicalize_plain(dir).unwrap_or_else(|_| dir.to_path_buf())
    }

    pub(super) fn record(dir: &Path, tokens: &[&str]) {
        let mut guard = entries().lock().unwrap_or_else(PoisonError::into_inner);
        guard
            .entry(key(dir))
            .or_default()
            .push(tokens.iter().map(|s| (*s).to_string()).collect());
    }

    pub(crate) fn count_in(dir: &Path, needle: &str) -> usize {
        let guard = entries().lock().unwrap_or_else(PoisonError::into_inner);
        guard
            .get(&key(dir))
            .map(|rows| {
                rows.iter()
                    .filter(|argv| argv.iter().any(|arg| arg == needle))
                    .count()
            })
            .unwrap_or(0)
    }

    pub(crate) fn count_in_all(dir: &Path, a: &str, b: &str) -> usize {
        let guard = entries().lock().unwrap_or_else(PoisonError::into_inner);
        guard
            .get(&key(dir))
            .map(|rows| {
                rows.iter()
                    .filter(|argv| {
                        argv.iter().any(|arg| arg == a) && argv.iter().any(|arg| arg == b)
                    })
                    .count()
            })
            .unwrap_or(0)
    }
}

fn check_cancelled() -> Result<(), CommandError> {
    if read_cancel::current()
        .as_ref()
        .is_some_and(ReadCancel::is_cancelled)
    {
        return Err(read_cancel::cancelled());
    }
    Ok(())
}

fn bstr_to_utf8(bytes: &BStr) -> Option<&str> {
    std::str::from_utf8(bytes.as_ref()).ok()
}

/// Formats `%(contents:subject)` from a raw commit or tag message, matching
/// Git's `ref-filter.c`: skip leading blank lines, take the first paragraph up
/// to the first blank line, strip `\r`, and join internal newlines with spaces.
fn format_contents_subject(raw: &[u8]) -> Option<String> {
    let text = std::str::from_utf8(raw).ok()?;
    let mut lines = text.lines().peekable();
    while let Some(line) = lines.peek() {
        if line.trim_end_matches('\r').is_empty() {
            lines.next();
        } else {
            break;
        }
    }
    let mut subject = String::new();
    for line in lines {
        let trimmed = line.trim_end_matches('\r');
        if trimmed.is_empty() {
            break;
        }
        if !subject.is_empty() {
            subject.push(' ');
        }
        subject.push_str(trimmed);
    }
    Some(subject)
}

fn object_creatordate_unix(obj: &gix::Object<'_>) -> Option<i64> {
    match obj.kind {
        Kind::Tag => {
            let tag = obj.clone().into_tag();
            tag.tagger()
                .ok()
                .flatten()
                .and_then(|sig| sig.time().ok())
                .map(|t| t.seconds)
        }
        Kind::Commit => {
            let commit = obj.clone().into_commit();
            commit
                .committer()
                .ok()
                .and_then(|sig| sig.time().ok())
                .map(|t| t.seconds)
        }
        Kind::Tree | Kind::Blob => None,
    }
}

fn object_kind_name(kind: Kind) -> &'static str {
    match kind {
        Kind::Commit => "commit",
        Kind::Tag => "tag",
        Kind::Tree => "tree",
        Kind::Blob => "blob",
    }
}

/// In-process equivalent of `git symbolic-ref --quiet <refname>`.
///
/// Returns `GixRead::Ok(Some(full_ref))` when `refname` is a symbolic ref,
/// `GixRead::Ok(None)` when `refname` is detached / direct / absent (matching
/// `git symbolic-ref --quiet` exit code 1), and `GixRead::Fallback` on any
/// error or unsupported repository feature so `git_cli` produces the exact
/// error semantics.
pub(crate) fn symbolic_ref_target(
    repo_path: &Path,
    refname: &str,
) -> Result<GixRead<Option<String>>, CommandError> {
    let repo = match gix_pool::open_for_refs(repo_path, "git symbolic-ref", None)? {
        PoolLookup::Ready(r) => r,
        PoolLookup::Fallback(why) => return Ok(GixRead::Fallback(why)),
    };

    #[cfg(test)]
    read_log::record(repo_path, &["symbolic-ref", "--quiet", refname]);

    if refname == "HEAD" {
        let Ok(head) = repo.head() else {
            return Ok(GixRead::Fallback("gix_head_err"));
        };
        return match head.referent_name() {
            Some(name) => match bstr_to_utf8(name.as_bstr()) {
                Some(s) => Ok(GixRead::Ok(Some(s.to_string()))),
                None => Ok(GixRead::Fallback("non_utf8_ref")),
            },
            None => Ok(GixRead::Ok(None)),
        };
    }

    let Ok(found) = repo.try_find_reference(refname) else {
        return Ok(GixRead::Fallback("gix_ref_err"));
    };
    let Some(reference) = found else {
        return Ok(GixRead::Ok(None));
    };
    match reference.target() {
        gix::refs::TargetRef::Symbolic(target) => match bstr_to_utf8(target.as_bstr()) {
            Some(s) => Ok(GixRead::Ok(Some(s.to_string()))),
            None => Ok(GixRead::Fallback("non_utf8_ref")),
        },
        gix::refs::TargetRef::Object(_) => Ok(GixRead::Ok(None)),
    }
}

/// In-process equivalent of `git rev-parse HEAD`.
///
/// Falls back on unborn `HEAD` or errors so callers observing `git_cli`'s
/// unborn-HEAD error message keep exact error semantics.
pub(crate) fn rev_parse_head(repo_path: &Path) -> Result<GixRead<String>, CommandError> {
    let repo = match gix_pool::open_for_refs(repo_path, "git rev-parse", None)? {
        PoolLookup::Ready(r) => r,
        PoolLookup::Fallback(why) => return Ok(GixRead::Fallback(why)),
    };
    let Ok(mut head) = repo.head() else {
        return Ok(GixRead::Fallback("gix_head_err"));
    };
    match head.try_peel_to_id() {
        Ok(Some(id)) => Ok(GixRead::Ok(id.to_hex().to_string())),
        Ok(None) => Ok(GixRead::Fallback("unborn_head")),
        Err(_) => Ok(GixRead::Fallback("gix_head_peel")),
    }
}

/// In-process equivalent of `git rev-parse --verify --quiet <refname>^{commit}`.
pub(crate) fn verify_commit_ref(
    repo_path: &Path,
    refname: &str,
) -> Result<GixRead<Option<String>>, CommandError> {
    let repo = match gix_pool::open_for_refs(repo_path, "git rev-parse", None)? {
        PoolLookup::Ready(r) => r,
        PoolLookup::Fallback(why) => return Ok(GixRead::Fallback(why)),
    };
    let Ok(found) = repo.try_find_reference(refname) else {
        return Ok(GixRead::Fallback("gix_ref_err"));
    };
    let Some(mut reference) = found else {
        return Ok(GixRead::Ok(None));
    };
    let res = match reference.peel_to_commit() {
        Ok(commit) => Ok(GixRead::Ok(Some(commit.id().to_hex().to_string()))),
        Err(_) => Ok(GixRead::Fallback("gix_peel_commit")),
    };
    res
}

/// In-process equivalent of `git for-each-ref --format=%(refname)%00%(objectname) <prefixes...>`.
pub(crate) fn for_each_ref_name_and_oid(
    repo_path: &Path,
    prefixes: &[&str],
) -> Result<GixRead<String>, CommandError> {
    let repo = match gix_pool::open_for_refs(repo_path, "git for-each-ref", None)? {
        PoolLookup::Ready(r) => r,
        PoolLookup::Fallback(why) => return Ok(GixRead::Fallback(why)),
    };
    let Ok(platform) = repo.references() else {
        return Ok(GixRead::Fallback("gix_refs_platform"));
    };

    let mut rows: BTreeMap<String, String> = BTreeMap::new();
    let mut seen = 0usize;
    for prefix in prefixes {
        let Ok(iter) = platform.prefixed(*prefix) else {
            return Ok(GixRead::Fallback("gix_refs_prefix"));
        };
        for item in iter {
            seen += 1;
            if seen.is_multiple_of(64) {
                check_cancelled()?;
            }
            let Ok(mut reference) = item else {
                return Ok(GixRead::Fallback("gix_ref_iter"));
            };
            let Some(name) = bstr_to_utf8(reference.name().as_bstr()) else {
                return Ok(GixRead::Fallback("non_utf8_ref"));
            };
            let name = name.to_string();
            let Ok(id) = reference.follow_to_object() else {
                return Ok(GixRead::Fallback("gix_ref_follow"));
            };
            rows.insert(name, id.to_hex().to_string());
        }
    }

    let mut out = String::new();
    for (name, oid) in rows {
        out.push_str(&name);
        out.push('\0');
        out.push_str(&oid);
        out.push('\n');
    }
    Ok(GixRead::Ok(out))
}

/// In-process equivalent of `git for-each-ref --format=%(refname)%00%(objectname) <exact_refs...>`
/// when the caller only inspects the exact full ref names passed in `refnames`.
pub(crate) fn for_each_ref_exact_name_and_oid(
    repo_path: &Path,
    refnames: &[&str],
) -> Result<GixRead<String>, CommandError> {
    let repo = match gix_pool::open_for_refs(repo_path, "git for-each-ref", None)? {
        PoolLookup::Ready(r) => r,
        PoolLookup::Fallback(why) => return Ok(GixRead::Fallback(why)),
    };

    #[cfg(test)]
    read_log::record(repo_path, &["for-each-ref"]);

    let mut rows: BTreeMap<String, String> = BTreeMap::new();
    for (idx, refname) in refnames.iter().enumerate() {
        if idx.is_multiple_of(64) {
            check_cancelled()?;
        }
        let Ok(found) = repo.try_find_reference(*refname) else {
            return Ok(GixRead::Fallback("gix_ref_find"));
        };
        let Some(mut reference) = found else {
            continue;
        };
        let Some(name) = bstr_to_utf8(reference.name().as_bstr()) else {
            return Ok(GixRead::Fallback("non_utf8_ref"));
        };
        let name = name.to_string();
        let Ok(id) = reference.follow_to_object() else {
            return Ok(GixRead::Fallback("gix_ref_follow"));
        };
        rows.insert(name, id.to_hex().to_string());
    }

    let mut out = String::new();
    for (name, oid) in rows {
        out.push_str(&name);
        out.push('\0');
        out.push_str(&oid);
        out.push('\n');
    }
    Ok(GixRead::Ok(out))
}

/// In-process equivalent of `git for-each-ref --format=%(objectname) <prefixes...>`.
pub(crate) fn for_each_tip_oids(
    repo_path: &Path,
    prefixes: &[&str],
) -> Result<GixRead<String>, CommandError> {
    let repo = match gix_pool::open_for_refs(repo_path, "git for-each-ref", None)? {
        PoolLookup::Ready(r) => r,
        PoolLookup::Fallback(why) => return Ok(GixRead::Fallback(why)),
    };
    let Ok(platform) = repo.references() else {
        return Ok(GixRead::Fallback("gix_refs_platform"));
    };

    let mut rows: BTreeMap<String, String> = BTreeMap::new();
    let mut seen = 0usize;
    for prefix in prefixes {
        let Ok(iter) = platform.prefixed(*prefix) else {
            return Ok(GixRead::Fallback("gix_refs_prefix"));
        };
        for item in iter {
            seen += 1;
            if seen.is_multiple_of(64) {
                check_cancelled()?;
            }
            let Ok(mut reference) = item else {
                return Ok(GixRead::Fallback("gix_ref_iter"));
            };
            let Some(name) = bstr_to_utf8(reference.name().as_bstr()) else {
                return Ok(GixRead::Fallback("non_utf8_ref"));
            };
            let name = name.to_string();
            let Ok(id) = reference.follow_to_object() else {
                return Ok(GixRead::Fallback("gix_ref_follow"));
            };
            rows.insert(name, id.to_hex().to_string());
        }
    }

    let mut out = String::new();
    for oid in rows.into_values() {
        out.push_str(&oid);
        out.push('\n');
    }
    Ok(GixRead::Ok(out))
}

/// In-process equivalent of
/// `git for-each-ref --sort=-creatordate --format=%(refname:short)%00%(objectname)%00%(creatordate:unix) refs/tags`.
pub(crate) fn for_each_tag_creatordate(repo_path: &Path) -> Result<GixRead<String>, CommandError> {
    let repo = match gix_pool::open_for_refs(repo_path, "git for-each-ref", None)? {
        PoolLookup::Ready(r) => r,
        PoolLookup::Fallback(why) => return Ok(GixRead::Fallback(why)),
    };
    let Ok(platform) = repo.references() else {
        return Ok(GixRead::Fallback("gix_refs_platform"));
    };

    // Check short-name collisions with heads/remotes so `%(refname:short)`
    // disambiguation (`tags/<name>`) stays 100% identical to git.
    let mut non_tag_shorts: BTreeSet<String> = BTreeSet::new();
    for prefix in ["refs/heads/", "refs/remotes/"] {
        let Ok(iter) = platform.prefixed(prefix) else {
            return Ok(GixRead::Fallback("gix_refs_prefix"));
        };
        for item in iter {
            let Ok(reference) = item else {
                return Ok(GixRead::Fallback("gix_ref_iter"));
            };
            let Some(name) = bstr_to_utf8(reference.name().as_bstr()) else {
                return Ok(GixRead::Fallback("non_utf8_ref"));
            };
            if let Some(short) = name.strip_prefix(prefix) {
                non_tag_shorts.insert(short.to_string());
            }
        }
    }

    let Ok(iter) = platform.prefixed("refs/tags/") else {
        return Ok(GixRead::Fallback("gix_refs_prefix"));
    };
    let mut rows: Vec<(String, String, String, Option<i64>)> = Vec::new();
    let mut seen = 0usize;
    for item in iter {
        seen += 1;
        if seen.is_multiple_of(64) {
            check_cancelled()?;
        }
        let Ok(mut reference) = item else {
            return Ok(GixRead::Fallback("gix_ref_iter"));
        };
        let Some(full_name) = bstr_to_utf8(reference.name().as_bstr()) else {
            return Ok(GixRead::Fallback("non_utf8_ref"));
        };
        let Some(short) = full_name.strip_prefix("refs/tags/") else {
            continue;
        };
        if non_tag_shorts.contains(short) {
            return Ok(GixRead::Fallback("ambiguous_tag_short_name"));
        }
        let full_name = full_name.to_string();
        let short = short.to_string();
        let Ok(id) = reference.follow_to_object() else {
            return Ok(GixRead::Fallback("gix_ref_follow"));
        };
        let Ok(obj) = repo.find_object(id) else {
            return Ok(GixRead::Fallback("gix_find_object"));
        };
        let creatordate = object_creatordate_unix(&obj);
        rows.push((full_name, short, id.to_hex().to_string(), creatordate));
    }

    rows.sort_by(|a, b| {
        b.3.unwrap_or(0)
            .cmp(&a.3.unwrap_or(0))
            .then_with(|| a.0.cmp(&b.0))
    });

    let mut out = String::new();
    for (_, short, oid, creatordate) in rows {
        out.push_str(&short);
        out.push('\0');
        out.push_str(&oid);
        out.push('\0');
        if let Some(ts) = creatordate {
            out.push_str(&ts.to_string());
        }
        out.push('\n');
    }
    Ok(GixRead::Ok(out))
}

/// In-process equivalent of
/// `git tag -l --sort=-creatordate --format=%(refname:short)%00%(objectname)%00%(contents:subject)%00%(*objectname)`.
pub(crate) fn for_each_tag_list(repo_path: &Path) -> Result<GixRead<String>, CommandError> {
    let repo = match gix_pool::open_for_refs(repo_path, "git tag", None)? {
        PoolLookup::Ready(r) => r,
        PoolLookup::Fallback(why) => return Ok(GixRead::Fallback(why)),
    };
    let Ok(platform) = repo.references() else {
        return Ok(GixRead::Fallback("gix_refs_platform"));
    };
    let Ok(iter) = platform.prefixed("refs/tags/") else {
        return Ok(GixRead::Fallback("gix_refs_prefix"));
    };

    let mut rows: Vec<(String, String, String, String, String, Option<i64>)> = Vec::new();
    let mut seen = 0usize;
    for item in iter {
        seen += 1;
        if seen.is_multiple_of(64) {
            check_cancelled()?;
        }
        let Ok(mut reference) = item else {
            return Ok(GixRead::Fallback("gix_ref_iter"));
        };
        let Some(full_name) = bstr_to_utf8(reference.name().as_bstr()) else {
            return Ok(GixRead::Fallback("non_utf8_ref"));
        };
        let Some(short) = full_name.strip_prefix("refs/tags/") else {
            continue;
        };
        let full_name = full_name.to_string();
        let short = short.to_string();
        let Ok(id) = reference.follow_to_object() else {
            return Ok(GixRead::Fallback("gix_ref_follow"));
        };
        let Ok(obj) = repo.find_object(id) else {
            return Ok(GixRead::Fallback("gix_find_object"));
        };
        let creatordate = object_creatordate_unix(&obj);
        let (subject, peeled) = match obj.kind {
            Kind::Tag => {
                let tag = obj.clone().into_tag();
                let Ok(decoded) = tag.decode() else {
                    return Ok(GixRead::Fallback("gix_tag_decode"));
                };
                let Some(subject) = format_contents_subject(decoded.message.as_ref()) else {
                    return Ok(GixRead::Fallback("non_utf8_tag_message"));
                };
                let Ok(peeled_obj) = obj.peel_tags_to_end() else {
                    return Ok(GixRead::Fallback("gix_tag_peel"));
                };
                (subject, peeled_obj.id.to_hex().to_string())
            }
            Kind::Commit => {
                let commit = obj.into_commit();
                let Ok(raw_msg) = commit.message_raw() else {
                    return Ok(GixRead::Fallback("gix_commit_msg"));
                };
                let Some(subject) = format_contents_subject(raw_msg.as_ref()) else {
                    return Ok(GixRead::Fallback("non_utf8_commit_message"));
                };
                (subject, String::new())
            }
            Kind::Tree | Kind::Blob => (String::new(), String::new()),
        };
        rows.push((
            full_name,
            short,
            id.to_hex().to_string(),
            subject,
            peeled,
            creatordate,
        ));
    }

    rows.sort_by(|a, b| {
        b.5.unwrap_or(0)
            .cmp(&a.5.unwrap_or(0))
            .then_with(|| a.0.cmp(&b.0))
    });

    let mut out = String::new();
    for (_, short, oid, subject, peeled, _) in rows {
        out.push_str(&short);
        out.push('\0');
        out.push_str(&oid);
        out.push('\0');
        out.push_str(&subject);
        out.push('\0');
        out.push_str(&peeled);
        out.push('\n');
    }
    Ok(GixRead::Ok(out))
}

/// In-process equivalent of `BRANCH_QUERY` (`list_against` with `base_oid = None`).
///
/// Falls back to `git_cli` when any local branch has upstream tracking
/// configured so `%(upstream:track)` never reimplements commit-graph walks.
pub(crate) fn for_each_branch_list(repo_path: &Path) -> Result<GixRead<String>, CommandError> {
    let repo = match gix_pool::open_for_refs(repo_path, "git for-each-ref", None)? {
        PoolLookup::Ready(r) => r,
        PoolLookup::Fallback(why) => return Ok(GixRead::Fallback(why)),
    };

    let head_ref_name: Option<String> = match repo.head() {
        Ok(head) => match head.referent_name() {
            Some(name) => match bstr_to_utf8(name.as_bstr()) {
                Some(s) => Some(s.to_string()),
                None => return Ok(GixRead::Fallback("non_utf8_ref")),
            },
            None => None,
        },
        Err(_) => return Ok(GixRead::Fallback("gix_head_err")),
    };

    let config = repo.config_snapshot();
    let Ok(platform) = repo.references() else {
        return Ok(GixRead::Fallback("gix_refs_platform"));
    };

    let mut rows: BTreeMap<String, String> = BTreeMap::new();
    let mut seen = 0usize;
    for prefix in ["refs/heads/", "refs/remotes/"] {
        let Ok(iter) = platform.prefixed(prefix) else {
            return Ok(GixRead::Fallback("gix_refs_prefix"));
        };
        for item in iter {
            seen += 1;
            if seen.is_multiple_of(64) {
                check_cancelled()?;
            }
            let Ok(mut reference) = item else {
                return Ok(GixRead::Fallback("gix_ref_iter"));
            };
            let Some(refname) = bstr_to_utf8(reference.name().as_bstr()) else {
                return Ok(GixRead::Fallback("non_utf8_ref"));
            };
            let refname = refname.to_string();
            if let Some(short) = refname.strip_prefix("refs/heads/") {
                if config
                    .string_by("branch", Some(short.into()), "merge")
                    .is_some()
                    || config
                        .string_by("branch", Some(short.into()), "remote")
                        .is_some()
                {
                    return Ok(GixRead::Fallback("upstream_track"));
                }
            }
            let Ok(id) = reference.follow_to_object() else {
                return Ok(GixRead::Fallback("gix_ref_follow"));
            };
            let Ok(obj) = repo.find_object(id) else {
                return Ok(GixRead::Fallback("gix_find_object"));
            };
            let Ok(commit) = obj.peel_to_commit() else {
                return Ok(GixRead::Fallback("gix_peel_commit"));
            };
            let committer_secs = commit
                .committer()
                .ok()
                .and_then(|s| s.time().ok())
                .map(|t| t.seconds)
                .unwrap_or(0);
            let Ok(author) = commit.author() else {
                return Ok(GixRead::Fallback("gix_commit_author"));
            };
            let Some(author_name) = bstr_to_utf8(author.name) else {
                return Ok(GixRead::Fallback("non_utf8_author"));
            };
            let Ok(raw_msg) = commit.message_raw() else {
                return Ok(GixRead::Fallback("gix_commit_msg"));
            };
            let Some(subject) = format_contents_subject(raw_msg.as_ref()) else {
                return Ok(GixRead::Fallback("non_utf8_commit_message"));
            };
            let head_marker = if head_ref_name.as_deref() == Some(refname.as_str()) {
                "*"
            } else {
                " "
            };
            let line = format!(
                "{head_marker}\0{refname}\0{}\0\0\0{committer_secs}\0{author_name}\0{subject}\n",
                id.to_hex()
            );
            rows.insert(refname, line);
        }
    }

    let mut out = String::new();
    for line in rows.into_values() {
        out.push_str(&line);
    }
    Ok(GixRead::Ok(out))
}

/// In-process equivalent of `git for-each-ref --format=%(refname) --count=<cap> <prefix>`.
pub(crate) fn for_each_ref_names_capped(
    repo_path: &Path,
    prefix: &str,
    cap: usize,
) -> Result<GixRead<Vec<String>>, CommandError> {
    let repo = match gix_pool::open_for_refs(repo_path, "git for-each-ref", None)? {
        PoolLookup::Ready(r) => r,
        PoolLookup::Fallback(why) => return Ok(GixRead::Fallback(why)),
    };
    let Ok(platform) = repo.references() else {
        return Ok(GixRead::Fallback("gix_refs_platform"));
    };
    let Ok(iter) = platform.prefixed(prefix) else {
        return Ok(GixRead::Fallback("gix_refs_prefix"));
    };

    let mut names: BTreeSet<String> = BTreeSet::new();
    let mut seen = 0usize;
    for item in iter {
        seen += 1;
        if seen.is_multiple_of(64) {
            check_cancelled()?;
        }
        let Ok(reference) = item else {
            return Ok(GixRead::Fallback("gix_ref_iter"));
        };
        let Some(name) = bstr_to_utf8(reference.name().as_bstr()) else {
            return Ok(GixRead::Fallback("non_utf8_ref"));
        };
        names.insert(name.to_string());
    }
    Ok(GixRead::Ok(names.into_iter().take(cap).collect()))
}

/// In-process equivalent of
/// `git for-each-ref --format=%(objectname)%00%(refname)%00%(objecttype)%00%(*objectname)%00%(creatordate:unix)%01 <patterns...>`.
pub(crate) fn for_each_ref_decorations(
    repo_path: &Path,
    patterns: &[&str],
) -> Result<GixRead<String>, CommandError> {
    let repo = match gix_pool::open_for_refs(repo_path, "git for-each-ref", None)? {
        PoolLookup::Ready(r) => r,
        PoolLookup::Fallback(why) => return Ok(GixRead::Fallback(why)),
    };
    let Ok(platform) = repo.references() else {
        return Ok(GixRead::Fallback("gix_refs_platform"));
    };

    let mut rows: BTreeMap<String, String> = BTreeMap::new();
    let mut seen = 0usize;
    for pattern in patterns {
        let Ok(iter) = platform.prefixed(*pattern) else {
            return Ok(GixRead::Fallback("gix_refs_prefix"));
        };
        for item in iter {
            seen += 1;
            if seen.is_multiple_of(64) {
                check_cancelled()?;
            }
            let Ok(mut reference) = item else {
                return Ok(GixRead::Fallback("gix_ref_iter"));
            };
            let Some(refname) = bstr_to_utf8(reference.name().as_bstr()) else {
                return Ok(GixRead::Fallback("non_utf8_ref"));
            };
            let refname = refname.to_string();
            let Ok(id) = reference.follow_to_object() else {
                return Ok(GixRead::Fallback("gix_ref_follow"));
            };
            let Ok(obj) = repo.find_object(id) else {
                return Ok(GixRead::Fallback("gix_find_object"));
            };
            let kind_name = object_kind_name(obj.kind);
            let creatordate = object_creatordate_unix(&obj)
                .map(|ts| ts.to_string())
                .unwrap_or_default();
            let peeled = if obj.kind == Kind::Tag {
                let Ok(peeled_obj) = obj.peel_tags_to_end() else {
                    return Ok(GixRead::Fallback("gix_tag_peel"));
                };
                peeled_obj.id.to_hex().to_string()
            } else {
                String::new()
            };
            let record = format!(
                "{}\0{refname}\0{kind_name}\0{peeled}\0{creatordate}\x01\n",
                id.to_hex()
            );
            rows.insert(refname, record);
        }
    }

    let mut out = String::new();
    for record in rows.into_values() {
        out.push_str(&record);
    }
    Ok(GixRead::Ok(out))
}

/// In-process equivalent of reading configured remote names from the `gix`
/// config snapshot when the repository has no legacy `.git/remotes` or
/// `.git/branches` entries.
pub(crate) fn configured_remote_names(
    repo_path: &Path,
    has_legacy_remotes: bool,
) -> Result<GixRead<Vec<String>>, CommandError> {
    if has_legacy_remotes {
        return Ok(GixRead::Fallback("legacy_remotes"));
    }
    let repo = match gix_pool::open_for_refs(repo_path, "git remote", None)? {
        PoolLookup::Ready(r) => r,
        PoolLookup::Fallback(why) => return Ok(GixRead::Fallback(why)),
    };
    let mut names: Vec<String> = Vec::new();
    for name in repo.remote_names() {
        let Some(s) = bstr_to_utf8(name.as_ref()) else {
            return Ok(GixRead::Fallback("non_utf8_remote"));
        };
        if !s.is_empty() {
            names.push(s.to_string());
        }
    }
    names.sort();
    names.dedup();
    Ok(GixRead::Ok(names))
}

fn format_worktree_path(path: &Path, canonicalize_existing: bool) -> Option<String> {
    let resolved = if canonicalize_existing && path.exists() {
        crate::engine::process::canonicalize_plain(path).unwrap_or_else(|_| path.to_path_buf())
    } else {
        path.to_path_buf()
    };
    let text = resolved.to_str()?;
    // Strip trailing path separator (except root "/") to match `git worktree list`.
    let trimmed = if text.len() > 1 {
        text.trim_end_matches(['/', '\\'])
    } else {
        text
    };
    Some(trimmed.to_string())
}

fn inspect_repo_head(
    repo: &gix::Repository,
) -> Result<(String, Option<String>, bool), &'static str> {
    let Ok(mut head) = repo.head() else {
        return Err("worktree_head_err");
    };
    if head.is_detached() {
        let id = head.id().ok_or("worktree_detached_no_id")?;
        return Ok((id.to_hex().to_string(), None, true));
    }
    if head.is_unborn() {
        let branch = head
            .referent_name()
            .and_then(|n| bstr_to_utf8(n.as_bstr()))
            .map(|s| s.strip_prefix("refs/heads/").unwrap_or(s).to_string());
        let null_hex = gix::ObjectId::null(repo.object_hash()).to_hex().to_string();
        return Ok((null_hex, branch, false));
    }
    let branch = head
        .referent_name()
        .and_then(|n| bstr_to_utf8(n.as_bstr()))
        .map(|s| s.strip_prefix("refs/heads/").unwrap_or(s).to_string());
    let Ok(Some(id)) = head.try_peel_to_id() else {
        return Err("worktree_head_peel");
    };
    Ok((id.to_hex().to_string(), branch, false))
}

/// In-process equivalent of `git worktree list --porcelain -z`, producing
/// exact [`ParsedWorktree`] entries for the main repository and all linked
/// worktrees.
pub(crate) fn read_worktree_entries(
    repo_path: &Path,
) -> Result<GixRead<Vec<ParsedWorktree>>, CommandError> {
    let repo = match gix_pool::open_for_refs(repo_path, "git worktree list", None)? {
        PoolLookup::Ready(r) => r,
        PoolLookup::Fallback(why) => return Ok(GixRead::Fallback(why)),
    };

    let Ok(main_repo) = repo.main_repo() else {
        return Ok(GixRead::Fallback("gix_main_repo"));
    };

    let mut entries: Vec<ParsedWorktree> = Vec::new();
    let main_is_bare = main_repo.is_bare();
    let main_path_raw = if main_is_bare {
        main_repo.git_dir()
    } else {
        let Some(workdir) = main_repo.workdir() else {
            return Ok(GixRead::Fallback("gix_main_workdir"));
        };
        workdir
    };
    let Some(main_path) = format_worktree_path(main_path_raw, true) else {
        return Ok(GixRead::Fallback("non_utf8_path"));
    };

    let (main_head, main_branch, main_detached) = if main_is_bare {
        (String::new(), None, false)
    } else {
        match inspect_repo_head(&main_repo) {
            Ok(v) => v,
            Err(why) => return Ok(GixRead::Fallback(why)),
        }
    };

    entries.push(ParsedWorktree {
        path: main_path,
        head: main_head,
        branch: main_branch,
        is_bare: main_is_bare,
        is_detached: main_detached,
        is_locked: false,
        is_prunable: false,
    });

    let Ok(proxies) = repo.worktrees() else {
        return Ok(GixRead::Fallback("gix_worktrees"));
    };

    for proxy in proxies {
        check_cancelled()?;
        let is_locked = proxy.is_locked();
        let is_prunable = proxy.is_prunable();
        let Ok(base) = proxy.base() else {
            return Ok(GixRead::Fallback("gix_worktree_base"));
        };
        let Some(wt_path) = format_worktree_path(&base, !is_prunable) else {
            return Ok(GixRead::Fallback("non_utf8_path"));
        };
        let Ok(wt_repo) = proxy.into_repo_with_possibly_inaccessible_worktree() else {
            return Ok(GixRead::Fallback("gix_worktree_open"));
        };
        let (head, branch, is_detached) = match inspect_repo_head(&wt_repo) {
            Ok(v) => v,
            Err(why) => return Ok(GixRead::Fallback(why)),
        };
        entries.push(ParsedWorktree {
            path: wt_path,
            head,
            branch,
            is_bare: false,
            is_detached,
            is_locked,
            is_prunable,
        });
    }

    #[cfg(test)]
    read_log::record(repo_path, &["worktree", "list", "--porcelain", "-z"]);

    Ok(GixRead::Ok(entries))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::git_cli;
    use crate::test_support::{git_in, git_repo};

    fn seed_commit(root: &Path, file: &str, content: &str, msg: &str) -> String {
        std::fs::write(root.join(file), content).unwrap();
        git_in(root, &["add", file]);
        git_in(root, &["commit", "-q", "-m", msg]);
        git_cli::git_text(root, &["rev-parse", "HEAD"])
            .unwrap()
            .trim()
            .to_string()
    }

    #[test]
    fn parity_symbolic_ref_and_head_id_across_normal_detached_and_unborn() {
        // 1. Unborn repo
        let unborn = git_repo();
        let gix_sym = match symbolic_ref_target(unborn.path(), "HEAD").unwrap() {
            GixRead::Ok(v) => v,
            GixRead::Fallback(why) => panic!("unexpected fallback on unborn HEAD: {why}"),
        };
        let cli_sym = git_cli::git_text(unborn.path(), &["symbolic-ref", "--quiet", "HEAD"])
            .unwrap()
            .trim()
            .to_string();
        assert_eq!(gix_sym.as_deref(), Some(cli_sym.as_str()));
        // Unborn rev_parse_head must fall back so git_cli preserves exact error text
        assert!(matches!(
            rev_parse_head(unborn.path()).unwrap(),
            GixRead::Fallback("unborn_head")
        ));

        // 2. Normal branch
        let oid = seed_commit(unborn.path(), "a.txt", "1\n", "first");
        let gix_oid = match rev_parse_head(unborn.path()).unwrap() {
            GixRead::Ok(v) => v,
            GixRead::Fallback(why) => panic!("unexpected fallback: {why}"),
        };
        assert_eq!(gix_oid, oid);

        let branch = git_cli::git_text(unborn.path(), &["symbolic-ref", "--short", "HEAD"])
            .unwrap()
            .trim()
            .to_string();
        let verified =
            match verify_commit_ref(unborn.path(), &format!("refs/heads/{branch}")).unwrap() {
                GixRead::Ok(v) => v,
                GixRead::Fallback(why) => panic!("unexpected fallback: {why}"),
            };
        assert_eq!(verified.as_deref(), Some(oid.as_str()));

        // 3. Detached HEAD
        git_in(unborn.path(), &["checkout", "-q", "--detach", "HEAD"]);
        let gix_detached = match symbolic_ref_target(unborn.path(), "HEAD").unwrap() {
            GixRead::Ok(v) => v,
            GixRead::Fallback(why) => panic!("unexpected fallback on detached HEAD: {why}"),
        };
        assert_eq!(gix_detached, None);
        let gix_detached_oid = match rev_parse_head(unborn.path()).unwrap() {
            GixRead::Ok(v) => v,
            GixRead::Fallback(why) => panic!("unexpected fallback on detached rev-parse: {why}"),
        };
        assert_eq!(gix_detached_oid, oid);

        // 4. Non-existent symbolic ref
        let absent = match symbolic_ref_target(unborn.path(), "refs/remotes/origin/HEAD").unwrap() {
            GixRead::Ok(v) => v,
            GixRead::Fallback(why) => panic!("unexpected fallback: {why}"),
        };
        assert_eq!(absent, None);
    }

    #[test]
    fn parity_for_each_ref_branches_tags_and_decorations() {
        let dir = git_repo();
        let root = dir.path();
        seed_commit(root, "a.txt", "1\n", "first commit");
        git_in(root, &["tag", "v0.1-light"]);
        std::thread::sleep(std::time::Duration::from_secs(1));
        seed_commit(root, "b.txt", "2\n", "second commit");
        git_in(
            root,
            &[
                "tag",
                "-a",
                "v0.2-annot",
                "-m",
                "annotated release\n\nbody line",
            ],
        );
        git_in(root, &["branch", "feature/alpha"]);

        // 1. for_each_ref_name_and_oid
        let gix_refs =
            match for_each_ref_name_and_oid(root, &["refs/heads/", "refs/remotes/"]).unwrap() {
                GixRead::Ok(s) => s,
                GixRead::Fallback(why) => panic!("unexpected fallback: {why}"),
            };
        let cli_refs = git_cli::git_text(
            root,
            &[
                "for-each-ref",
                "--format=%(refname)%00%(objectname)",
                "refs/heads/",
                "refs/remotes/",
            ],
        )
        .unwrap();
        assert_eq!(gix_refs, cli_refs);

        // 1b. for_each_ref_exact_name_and_oid
        let exact_targets = &["refs/heads/feature/alpha", "refs/heads/does-not-exist"];
        let gix_exact = match for_each_ref_exact_name_and_oid(root, exact_targets).unwrap() {
            GixRead::Ok(s) => s,
            GixRead::Fallback(why) => panic!("unexpected fallback: {why}"),
        };
        let cli_exact = git_cli::git_text(
            root,
            &[
                "for-each-ref",
                "--format=%(refname)%00%(objectname)",
                "refs/heads/feature/alpha",
                "refs/heads/does-not-exist",
            ],
        )
        .unwrap();
        assert_eq!(gix_exact, cli_exact);

        // 2. for_each_tag_creatordate
        let gix_tags_cd = match for_each_tag_creatordate(root).unwrap() {
            GixRead::Ok(s) => s,
            GixRead::Fallback(why) => panic!("unexpected fallback: {why}"),
        };
        let cli_tags_cd = git_cli::git_text(
            root,
            &[
                "for-each-ref",
                "--sort=-creatordate",
                "--format=%(refname:short)%00%(objectname)%00%(creatordate:unix)",
                "refs/tags",
            ],
        )
        .unwrap();
        assert_eq!(gix_tags_cd, cli_tags_cd);

        // 3. for_each_tag_list
        let gix_tag_list = match for_each_tag_list(root).unwrap() {
            GixRead::Ok(s) => s,
            GixRead::Fallback(why) => panic!("unexpected fallback: {why}"),
        };
        let cli_tag_list = git_cli::git_text(
            root,
            &[
                "tag",
                "-l",
                "--sort=-creatordate",
                "--format=%(refname:short)%00%(objectname)%00%(contents:subject)%00%(*objectname)",
            ],
        )
        .unwrap();
        assert_eq!(gix_tag_list, cli_tag_list);

        // 4. for_each_ref_decorations
        let patterns = &["refs/heads/", "refs/remotes/", "refs/tags/"];
        let gix_dec = match for_each_ref_decorations(root, patterns).unwrap() {
            GixRead::Ok(s) => s,
            GixRead::Fallback(why) => panic!("unexpected fallback: {why}"),
        };
        let cli_dec = git_cli::git_text(
            root,
            &[
                "for-each-ref",
                "--format=%(objectname)%00%(refname)%00%(objecttype)%00%(*objectname)%00%(creatordate:unix)%01",
                "refs/heads/",
                "refs/remotes/",
                "refs/tags/",
            ],
        )
        .unwrap();
        assert_eq!(gix_dec, cli_dec);

        // 5. for_each_branch_list (no upstream)
        let gix_branches = match for_each_branch_list(root).unwrap() {
            GixRead::Ok(s) => s,
            GixRead::Fallback(why) => panic!("unexpected fallback: {why}"),
        };
        let cli_branches = git_cli::git_text(
            root,
            &[
                "for-each-ref",
                "--format=%(HEAD)%00%(refname)%00%(objectname)%00%(upstream:track)%00%(upstream:short)%00%(committerdate:unix)%00%(authorname)%00%(contents:subject)",
                "refs/heads/",
                "refs/remotes/",
            ],
        )
        .unwrap();
        assert_eq!(gix_branches, cli_branches);
    }

    #[test]
    fn parity_remote_names_and_legacy_remotes_fallback() {
        let dir = git_repo();
        let root = dir.path();

        // Empty remotes
        let empty = match configured_remote_names(root, false).unwrap() {
            GixRead::Ok(v) => v,
            GixRead::Fallback(why) => panic!("unexpected fallback: {why}"),
        };
        assert!(empty.is_empty());

        // Configured remotes including dotted name
        git_in(
            root,
            &["remote", "add", "origin", "https://example.invalid/a.git"],
        );
        git_in(
            root,
            &[
                "remote",
                "add",
                "corp.mirror",
                "https://example.invalid/b.git",
            ],
        );
        let gix_remotes = match configured_remote_names(root, false).unwrap() {
            GixRead::Ok(v) => v,
            GixRead::Fallback(why) => panic!("unexpected fallback: {why}"),
        };
        let mut cli_remotes: Vec<String> = git_cli::git_text(root, &["remote"])
            .unwrap()
            .lines()
            .map(str::to_string)
            .collect();
        cli_remotes.sort();
        assert_eq!(gix_remotes, cli_remotes);

        // Legacy .git/remotes fallback
        std::fs::create_dir_all(root.join(".git/remotes")).unwrap();
        std::fs::write(
            root.join(".git/remotes/legacy"),
            "URL: https://example.invalid/legacy.git\n",
        )
        .unwrap();
        assert!(matches!(
            configured_remote_names(root, true).unwrap(),
            GixRead::Fallback("legacy_remotes")
        ));
    }

    #[test]
    fn parity_read_worktree_entries_across_normal_detached_locked_prunable_and_bare() {
        let dir = git_repo();
        let root = dir.path();
        seed_commit(root, "seed.txt", "seed\n", "seed");

        let wt_parent = tempfile::tempdir().unwrap();
        let wt_normal = wt_parent.path().join("wt-normal");
        let wt_detached = wt_parent.path().join("wt-detached");
        let wt_locked = wt_parent.path().join("wt-locked");
        let wt_prunable = wt_parent.path().join("wt-prunable");

        git_in(
            root,
            &[
                "worktree",
                "add",
                "-b",
                "wt-branch",
                wt_normal.to_str().unwrap(),
            ],
        );
        git_in(
            root,
            &["worktree", "add", "--detach", wt_detached.to_str().unwrap()],
        );
        git_in(
            root,
            &[
                "worktree",
                "add",
                "--lock",
                "-b",
                "wt-locked-b",
                wt_locked.to_str().unwrap(),
            ],
        );
        git_in(
            root,
            &[
                "worktree",
                "add",
                "-b",
                "wt-prunable-b",
                wt_prunable.to_str().unwrap(),
            ],
        );
        std::fs::remove_dir_all(&wt_prunable).unwrap();

        let gix_entries = match read_worktree_entries(root).unwrap() {
            GixRead::Ok(v) => v,
            GixRead::Fallback(why) => panic!("unexpected fallback: {why}"),
        };
        let cli_entries =
            crate::engine::worktree::read_worktree_entries_cli_for_test(root).unwrap();
        assert_eq!(gix_entries, cli_entries);

        // Bare repo with linked worktree
        let bare_parent = tempfile::tempdir().unwrap();
        let bare_dir = bare_parent.path().join("bare.git");
        git_in(
            root,
            &[
                "clone",
                "--bare",
                root.to_str().unwrap(),
                bare_dir.to_str().unwrap(),
            ],
        );
        let bare_wt = bare_parent.path().join("bare-wt");
        git_in(
            &bare_dir,
            &[
                "worktree",
                "add",
                "-b",
                "from-bare",
                bare_wt.to_str().unwrap(),
            ],
        );
        let gix_bare = match read_worktree_entries(&bare_dir).unwrap() {
            GixRead::Ok(v) => v,
            GixRead::Fallback(why) => panic!("unexpected bare fallback: {why}"),
        };
        let cli_bare =
            crate::engine::worktree::read_worktree_entries_cli_for_test(&bare_dir).unwrap();
        assert_eq!(gix_bare, cli_bare);
    }

    #[test]
    fn damaged_ref_falls_back_cleanly() {
        let dir = git_repo();
        let root = dir.path();
        seed_commit(root, "a.txt", "1\n", "first");
        let branch = git_cli::git_text(root, &["symbolic-ref", "--short", "HEAD"])
            .unwrap()
            .trim()
            .to_string();
        std::fs::write(
            root.join(".git/refs/heads").join(&branch),
            "not-a-valid-oid\n",
        )
        .unwrap();

        assert!(matches!(
            rev_parse_head(root).unwrap(),
            GixRead::Fallback(_)
        ));
    }
}
