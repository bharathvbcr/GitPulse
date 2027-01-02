// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! What changed in a worktree during one Mavi turn, without writing anything.
//!
//! The agent reports its own file edits (`Edit`, `Write`, `MultiEdit` with
//! exact hunks in `tool_use_result.structuredPatch`), and the page renders
//! those live. A shell command, a formatter, a code generator or the person
//! typing in an editor changes files the agent never reports. So at each turn
//! boundary the host takes a **fingerprint**: the porcelain status of every
//! changed path plus each file's size and modification time. Two fingerprints
//! name every path whose state moved during the turn.
//!
//! Deliberately not a turn checkpoint (`engine::turn_checkpoint`): a checkpoint
//! writes a commit and a hidden ref holding file contents, which the person
//! turns on with `turn_checkpoints.enabled` (off by default). A fingerprint is
//! read-only and kept in memory: no object, no ref, no file contents. A file's
//! patch is read only when the person opens it ([`file_diff`]), redacted the
//! same way the checkpoint diff is.
//!
//! **Limits, stated.** Two edits inside one filesystem timestamp tick that
//! leave the same size are one state (git's own racy-clean caveat). A
//! worktree with more than [`MAX_ENTRIES`] changed paths is fingerprinted
//! partially, and the turn says so. Another program editing the worktree
//! during the turn is indistinguishable from the agent's shell; the page calls
//! those paths "other changes during this turn", never "the agent's". A remote
//! fingerprint ([`parse_remote_fingerprint`]) reads the same porcelain status
//! over ssh; on a host whose `stat` prints whole seconds (BSD), the tick is a
//! second.

use std::collections::BTreeMap;
use std::path::{Component, Path};
use std::time::Duration;

pub(crate) const MAX_ENTRIES: usize = 5_000;
const STATUS_DEADLINE: Duration = Duration::from_secs(20);
const MAX_STATUS_BYTES: usize = 4 * 1024 * 1024;
pub(crate) const MAX_DIFF_BYTES: usize = 256 * 1024;

/// One changed path's state.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct State {
    pub code: String,
    pub len: Option<u64>,
    pub mtime_ns: Option<u128>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct Fingerprint {
    pub paths: BTreeMap<String, State>,
    pub partial: bool,
}

/// One path that moved between two fingerprints.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub(crate) struct Moved {
    pub path: String,
    /// The porcelain code now (`" M"`, `"??"`, `"D "`…), or `"  "` when the
    /// path is clean again (the turn reverted it, or committed it).
    pub code: String,
}

/// Runs `program args` in `cwd` with a deadline and an output cap, through the
/// process seam (`engine::process`): trust admission, the descriptor gate and
/// the deadline are its, so a Mavi read is bounded like every other one.
///
/// Returns whether it exited cleanly, what it printed (at most `max` bytes) and
/// whether that was cut at the cap. Past the deadline it is an error: a
/// fingerprint or a patch read halfway is not one to show.
pub(crate) fn run_capped(
    program: &str,
    args: &[&str],
    cwd: Option<&Path>,
    deadline: Duration,
    max: usize,
) -> Result<(bool, Vec<u8>, bool), String> {
    run_capped_with(program, args, cwd, deadline, max, |_| {})
}

/// [`run_capped`], letting `prepare` adjust the command before it starts (an
/// ssh read clears its environment: [`super::ssh::confine_env`]).
pub(crate) fn run_capped_with(
    program: &str,
    args: &[&str],
    cwd: Option<&Path>,
    deadline: Duration,
    max: usize,
    prepare: impl FnOnce(&mut std::process::Command),
) -> Result<(bool, Vec<u8>, bool), String> {
    use crate::engine::process::{self, Incomplete};
    if let Some(dir) = cwd.filter(|_| program == "git") {
        crate::engine::git_cli::admit(dir, args).map_err(|e| e.into_message())?;
    }
    let path_var = std::env::var_os("PATH");
    let home = std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE"));
    let mut cmd = process::build_capture_command(
        program,
        args,
        cwd,
        &[("GIT_OPTIONAL_LOCKS", "0"), ("GIT_TERMINAL_PROMPT", "0")],
        path_var.as_deref(),
        home.as_deref(),
    );
    prepare(&mut cmd);
    let run = process::run_bounded_capped(cmd, program, deadline, None, max)
        .map_err(|e| format!("Could not run {program}: {}", e.message()))?;
    let cut = match &run.incomplete {
        None => false,
        Some(Incomplete::OverCap(_)) => true,
        Some(Incomplete::Deadline { .. }) => {
            return Err(format!(
                "{program} took longer than {}s.",
                deadline.as_secs()
            ))
        }
        Some(other) => return Err(format!("{program} output {}", other.describe())),
    };
    Ok((run.success, run.stdout, cut))
}

/// Parses `git status --porcelain=v1 -z --untracked-files=all` output into
/// `(code, path)` pairs. A rename's second (source) path is skipped.
pub(crate) fn parse_porcelain(bytes: &[u8]) -> Vec<(String, String)> {
    let mut out = Vec::new();
    let mut fields = bytes.split(|b| *b == 0).filter(|f| !f.is_empty());
    while let Some(field) = fields.next() {
        if field.len() < 4 {
            continue;
        }
        let code = String::from_utf8_lossy(&field[..2]).into_owned();
        let path = String::from_utf8_lossy(&field[3..]).into_owned();
        if code.starts_with('R') || code.starts_with('C') {
            fields.next();
        }
        out.push((code, path));
    }
    out
}

/// Takes a fingerprint of the worktree at `root`.
pub(crate) fn fingerprint(root: &Path) -> Result<Fingerprint, String> {
    let (ok, bytes, cut) = run_capped(
        "git",
        &[
            "--no-optional-locks",
            "status",
            "--porcelain=v1",
            "-z",
            "--untracked-files=all",
            "--ignore-submodules=dirty",
        ],
        Some(root),
        STATUS_DEADLINE,
        MAX_STATUS_BYTES,
    )?;
    if !ok {
        return Err("git status failed here.".into());
    }
    Ok(from_porcelain(&bytes, cut, |path| {
        let meta = std::fs::symlink_metadata(root.join(path)).ok();
        let mtime_ns = meta
            .as_ref()
            .and_then(|m| m.modified().ok())
            .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
            .map(|d| d.as_nanos());
        (meta.map(|m| m.len()), mtime_ns)
    }))
}

/// A fingerprint from porcelain status bytes, with each path's size and
/// modification time from `stat`: the one builder the local and the remote
/// fingerprint share, so both bound and key their paths the same way.
fn from_porcelain(
    porcelain: &[u8],
    partial: bool,
    mut stat: impl FnMut(&str) -> (Option<u64>, Option<u128>),
) -> Fingerprint {
    let mut print = Fingerprint {
        partial,
        ..Fingerprint::default()
    };
    for (code, path) in parse_porcelain(porcelain) {
        if print.paths.len() >= MAX_ENTRIES {
            print.partial = true;
            break;
        }
        let (len, mtime_ns) = stat(&path);
        print.paths.insert(
            path,
            State {
                code,
                len,
                mtime_ns,
            },
        );
    }
    print
}

/// The most a remote fingerprint prints: the porcelain status, plus a
/// `size mtime path` record per path.
pub(crate) const MAX_REMOTE_STATUS_BYTES: usize = 2 * MAX_STATUS_BYTES;

/// A modification time as `stat` prints it (`1796190307` or
/// `1796190307.616814600`) in nanoseconds since the epoch.
fn parse_mtime_ns(text: &str) -> Option<u128> {
    let (secs, frac) = text.split_once('.').unwrap_or((text, ""));
    if secs.is_empty() || !secs.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    if frac.len() > 9 || !frac.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let nanos: u128 = if frac.is_empty() {
        0
    } else {
        format!("{frac:0<9}").parse().ok()?
    };
    secs.parse::<u128>()
        .ok()?
        .checked_mul(1_000_000_000)?
        .checked_add(nanos)
}

/// Parses what [`super::ssh::remote_fingerprint_script`] printed: the
/// repository's top level, porcelain status, [`super::ssh::FINGERPRINT_STAT_MARK`],
/// then `size mtime path` records. Returns the top level and the fingerprint,
/// paths relative to it. A deleted path has no record, so no size or time, as
/// a local one would. A path the status lists as present with no record makes
/// the fingerprint partial, and when none of them has one, `stat` did not run
/// and the answer is an error. `cut` marks the fingerprint partial.
pub(crate) fn parse_remote_fingerprint(
    bytes: &[u8],
    cut: bool,
) -> Result<(String, Fingerprint), String> {
    let incomplete = || "The host's answer was incomplete.".to_string();
    let end = bytes.iter().position(|b| *b == 0).ok_or_else(incomplete)?;
    let top = String::from_utf8_lossy(&bytes[..end]).into_owned();
    if !top.starts_with('/') || top.contains(['\n', '\r']) {
        return Err(incomplete());
    }
    let bytes = &bytes[end + 1..];
    let mark = super::ssh::FINGERPRINT_STAT_MARK;
    // The marker opens the rest (a clean worktree) or follows the NUL that
    // ends the last porcelain field; anywhere else it is part of a path.
    let at = (0..=bytes.len().saturating_sub(mark.len()))
        .find(|&i| bytes[i..].starts_with(mark) && (i == 0 || bytes[i - 1] == 0))
        .ok_or_else(incomplete)?;
    // Every record ends with a NUL; one without (the answer was cut at the
    // size cap) may hold half a size or half a path, so it is dropped.
    let records = &bytes[at + mark.len()..];
    let records = &records[..records.iter().rposition(|b| *b == 0).map_or(0, |i| i + 1)];
    let mut stats: BTreeMap<String, (Option<u64>, Option<u128>)> = BTreeMap::new();
    for record in records.split(|b| *b == 0).filter(|r| !r.is_empty()) {
        let text = String::from_utf8_lossy(record);
        let mut parts = text.splitn(3, ' ');
        let (Some(len), Some(mtime), Some(path)) = (parts.next(), parts.next(), parts.next())
        else {
            continue;
        };
        stats.insert(path.to_owned(), (len.parse().ok(), parse_mtime_ns(mtime)));
    }
    let (mut expected, mut missing) = (0usize, 0usize);
    let mut print = from_porcelain(&bytes[..at], cut, |path| {
        stats.get(path).copied().unwrap_or((None, None))
    });
    // A path the status does not call deleted should have a record. None for
    // any of them means `stat` could not run there, which is no reading at
    // all; some missing (a file removed between status and stat) is partial.
    for state in print.paths.values() {
        if !state.code.contains('D') {
            expected += 1;
            missing += usize::from(state.len.is_none() || state.mtime_ns.is_none());
        }
    }
    if missing > 0 {
        if missing == expected && !cut {
            return Err("Couldn't read file sizes on the host.".to_string());
        }
        print.partial = true;
    }
    Ok((top, print))
}

/// Nanoseconds since the epoch, on the clock the local file system stamps with.
pub(crate) fn now_ns() -> u128 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos())
}

/// When `path` last changed, as far as the file system says: also a rename or a
/// restored modification time, which leave the modification time old.
fn changed_ns(path: &Path) -> Option<u128> {
    let meta = std::fs::symlink_metadata(path).ok()?;
    let modified = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| d.as_nanos());
    #[cfg(unix)]
    let modified = {
        use std::os::unix::fs::MetadataExt;
        let changed = u128::try_from(meta.ctime()).ok().map(|secs| {
            secs * 1_000_000_000 + u128::try_from(meta.ctime_nsec()).unwrap_or_default()
        });
        modified.max(changed)
    };
    modified
}

/// Whether `path` of the worktree at `root` may have changed from `moment` on.
/// A deleted one is dated by the nearest folder that is left.
fn changed_since(root: &Path, path: &str, moment: u128) -> bool {
    let file = root.join(path);
    let at = changed_ns(&file).or_else(|| {
        file.ancestors()
            .skip(1)
            .take_while(|dir| dir.starts_with(root))
            .find_map(changed_ns)
    });
    // A file system that stamps whole seconds rounds down.
    at.is_some_and(|at| at >= moment || (at % 1_000_000_000 == 0 && at + 999_999_999 >= moment))
}

impl Fingerprint {
    /// This fingerprint without the paths that changed from `moment` on: it was
    /// read while the agent of a turn that began then was already at work, and
    /// an edit of that turn must not count as there before it. A path that was
    /// already changed before and changed again is left out too, so it shows as
    /// moved. Costs one `stat` a path.
    pub(crate) fn changed_before(mut self, root: &Path, moment: u128) -> Self {
        self.paths
            .retain(|path, _| !changed_since(root, path, moment));
        self
    }
}

/// `after`, the closing fingerprint of a turn, without the edits of the turn
/// that began at `moment`, before it was read. Whether the closed turn changed
/// those paths too cannot be told, so they count as it found them and the
/// fingerprint is partial.
pub(crate) fn without_later_edits(
    before: &Fingerprint,
    after: Fingerprint,
    root: &Path,
    moment: u128,
) -> Fingerprint {
    let mut kept = after.clone().changed_before(root, moment);
    for path in after.paths.keys() {
        if kept.paths.contains_key(path) {
            continue;
        }
        kept.partial = true;
        if let Some(state) = before.paths.get(path) {
            kept.paths.insert(path.clone(), state.clone());
        }
    }
    kept
}

/// Every path whose state differs between `before` and `after`, sorted.
pub(crate) fn moved(before: &Fingerprint, after: &Fingerprint) -> Vec<Moved> {
    let mut out = Vec::new();
    for (path, now) in &after.paths {
        if before.paths.get(path) != Some(now) {
            out.push(Moved {
                path: path.clone(),
                code: now.code.clone(),
            });
        }
    }
    for path in before.paths.keys() {
        if !after.paths.contains_key(path) {
            out.push(Moved {
                path: path.clone(),
                code: "  ".into(),
            });
        }
    }
    out.sort_by(|a, b| a.path.cmp(&b.path));
    out
}

/// Whether `path` is a plain relative path inside the worktree: no root, no
/// `..`, no NUL, at most 4096 bytes.
pub(crate) fn safe_relative(path: &str) -> bool {
    !path.is_empty()
        && path.len() <= 4096
        && !path.contains('\0')
        && Path::new(path)
            .components()
            .all(|c| matches!(c, Component::Normal(_) | Component::CurDir))
}

/// Whether Git tracks `path` (in the index), so an empty diff means "unchanged".
fn tracked(root: &Path, path: &str) -> bool {
    run_capped(
        "git",
        &[
            "--no-optional-locks",
            "ls-files",
            "--error-unmatch",
            "--",
            path,
        ],
        Some(root),
        STATUS_DEADLINE,
        4096,
    )
    .map(|(ok, _, _)| ok)
    .unwrap_or(false)
}

/// `path` relative to `root` with `/` separators, when it lies inside it.
///
/// Claude Code reports Windows paths with `\`, git porcelain with `/`; both
/// must name the same file, so separators are compared as one and, on
/// Windows only, letter case is ignored (NTFS paths are case-insensitive).
pub(crate) fn relative_text(root: &str, path: &str) -> Option<String> {
    let norm = |s: &str| s.replace('\\', "/");
    let root = norm(root);
    let root = root.trim_end_matches('/');
    let path = norm(path);
    if root.is_empty() || path.len() <= root.len() + 1 || !path.is_char_boundary(root.len()) {
        return None;
    }
    let (head, rest) = path.split_at(root.len());
    let same = if cfg!(windows) {
        head.eq_ignore_ascii_case(root)
    } else {
        head == root
    };
    let rest = rest.strip_prefix('/')?;
    (same && !rest.is_empty()).then(|| rest.to_owned())
}

/// The patch of one path against `HEAD` (or, for an untracked file, against
/// nothing), bounded and redacted. Returns `(patch, truncated)`.
pub(crate) fn file_diff(root: &Path, path: &str) -> Result<(String, bool), String> {
    if !safe_relative(path) {
        return Err("That path is not inside this worktree.".into());
    }
    let flags = [
        "--no-ext-diff",
        "--no-textconv",
        "--no-color",
        "--no-renames",
    ];
    let mut args = vec!["--no-optional-locks", "diff", "HEAD"];
    args.extend(flags);
    args.extend(["--", path]);
    let (_, mut bytes, mut cut) =
        run_capped("git", &args, Some(root), STATUS_DEADLINE, MAX_DIFF_BYTES)?;
    if bytes.is_empty() && root.join(path).is_file() && !tracked(root, path) {
        // Untracked: `diff --no-index` exits 1 when the files differ, which is
        // the answer, not a failure. A tracked file with no diff is unchanged
        // and must not be shown as wholly new.
        let mut args = vec!["--no-optional-locks", "diff", "--no-index"];
        args.extend(flags);
        args.extend(["--", "/dev/null", path]);
        (_, bytes, cut) = run_capped("git", &args, Some(root), STATUS_DEADLINE, MAX_DIFF_BYTES)?;
    }
    let text = String::from_utf8_lossy(&bytes);
    Ok((crate::ledger::redact::vendor_text(&text), cut))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::procguard::LockedSpawn;
    use std::process::Command;

    fn git(root: &Path, args: &[&str]) {
        let mut command = Command::new("git");
        let ok = crate::test_support::pin_git(&mut command)
            .args([
                "-c",
                "user.email=t@t",
                "-c",
                "user.name=t",
                "-c",
                "commit.gpgsign=false",
            ])
            .args(args)
            .current_dir(root)
            .status_locked()
            .unwrap()
            .success();
        assert!(ok, "git {args:?}");
    }

    /// An edit made while the baseline is being read is the turn's, not one it
    /// started from, and not one of the turn before either.
    #[test]
    fn a_fingerprint_read_late_leaves_out_what_changed_since() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let state = |len| State {
            code: " M".to_owned(),
            len: Some(len),
            mtime_ns: Some(1),
        };
        std::fs::create_dir(root.join("old")).unwrap();
        for name in ["kept.txt", "again.txt"] {
            std::fs::write(root.join(name), name).unwrap();
        }
        std::thread::sleep(Duration::from_millis(30));
        let began = now_ns();
        std::thread::sleep(Duration::from_millis(30));
        std::fs::write(root.join("again.txt"), "again").unwrap();
        std::fs::write(root.join("new.txt"), "new").unwrap();

        // Read after the turn began: it saw that turn's edits.
        let mut read = Fingerprint::default();
        for path in ["kept.txt", "again.txt", "new.txt", "old/deleted.txt"] {
            read.paths.insert(path.to_owned(), state(5));
        }
        let baseline = read.clone().changed_before(root, began);
        let paths: Vec<&str> = baseline.paths.keys().map(String::as_str).collect();
        assert_eq!(paths, ["kept.txt", "old/deleted.txt"]);

        // The turn before that one had found `again.txt` changed already.
        let mut before = Fingerprint::default();
        before.paths.insert("again.txt".to_owned(), state(3));
        let closing = without_later_edits(&before, read, root, began);
        assert!(closing.partial);
        let named: Vec<String> = moved(&before, &closing)
            .into_iter()
            .map(|m| m.path)
            .collect();
        assert_eq!(named, ["kept.txt", "old/deleted.txt"]);
    }

    #[test]
    fn porcelain_parsing_handles_renames_and_spaces() {
        let raw = b" M src/a b.rs\0R  new.rs\0old.rs\0?? x\0";
        assert_eq!(
            parse_porcelain(raw),
            vec![
                (" M".to_string(), "src/a b.rs".to_string()),
                ("R ".to_string(), "new.rs".to_string()),
                ("??".to_string(), "x".to_string()),
            ]
        );
    }

    #[test]
    fn an_unchanged_tracked_file_has_no_diff_and_an_untracked_one_is_new() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        git(root, &["init", "-q"]);
        // Every git run in a worktree goes through the process seam, which
        // admits only trusted repositories.
        crate::test_support::trust_repo(root);
        std::fs::write(root.join("same.txt"), "a\n").unwrap();
        git(root, &["add", "."]);
        git(root, &["commit", "-qm", "init"]);
        std::fs::write(root.join("new.txt"), "n\n").unwrap();
        assert_eq!(file_diff(root, "same.txt").unwrap().0, "");
        assert!(file_diff(root, "new.txt").unwrap().0.contains("+n"));
    }

    #[test]
    fn paths_relative_to_a_root_whatever_the_separator() {
        assert_eq!(
            relative_text("/repo", "/repo/src/a.rs").as_deref(),
            Some("src/a.rs")
        );
        assert_eq!(relative_text("/repo/", "/repo/a").as_deref(), Some("a"));
        assert_eq!(
            relative_text(r"C:\repo", r"C:\repo\src\a.ts").as_deref(),
            Some("src/a.ts")
        );
        assert_eq!(relative_text("/repo", "/repository/a"), None);
        assert_eq!(relative_text("/repo", "/repo"), None);
        assert_eq!(relative_text("/repo", "/other/a"), None);
    }

    #[test]
    fn relative_paths_cannot_escape() {
        assert!(safe_relative("src/a.rs"));
        assert!(safe_relative("./a"));
        assert!(!safe_relative("../a"));
        assert!(!safe_relative("/etc/passwd"));
        assert!(!safe_relative("a/../../b"));
        assert!(!safe_relative(""));
    }

    #[test]
    fn a_turn_names_every_path_that_moved_including_ones_made_clean() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        git(root, &["init", "-q"]);
        // Every git run in a worktree goes through the process seam, which
        // admits only trusted repositories.
        crate::test_support::trust_repo(root);
        std::fs::write(root.join("kept.txt"), "a\n").unwrap();
        std::fs::write(root.join("reverted.txt"), "a\n").unwrap();
        git(root, &["add", "."]);
        git(root, &["commit", "-qm", "init"]);
        std::fs::write(root.join("reverted.txt"), "dirty\n").unwrap();
        std::fs::write(root.join("still.txt"), "untracked\n").unwrap();
        let before = fingerprint(root).unwrap();

        // The turn: a shell edit, a new file, and a revert.
        std::fs::write(root.join("kept.txt"), "a\nb\n").unwrap();
        std::fs::write(root.join("new.txt"), "n\n").unwrap();
        std::fs::write(root.join("reverted.txt"), "a\n").unwrap();
        let after = fingerprint(root).unwrap();

        let moved = moved(&before, &after);
        let names: Vec<_> = moved
            .iter()
            .map(|m| (m.path.as_str(), m.code.as_str()))
            .collect();
        assert_eq!(
            names,
            vec![
                ("kept.txt", " M"),
                ("new.txt", "??"),
                ("reverted.txt", "  ")
            ]
        );
        assert!(!after.partial);

        let (patch, cut) = file_diff(root, "kept.txt").unwrap();
        assert!(patch.contains("+b") && !cut);
        let (untracked, _) = file_diff(root, "new.txt").unwrap();
        assert!(untracked.contains("+n"), "{untracked}");
        assert!(file_diff(root, "../x").is_err());
    }

    #[test]
    fn stat_times_parse_in_nanoseconds_whatever_the_precision() {
        assert_eq!(
            parse_mtime_ns("1796190307"),
            Some(1_796_190_307_000_000_000)
        );
        assert_eq!(
            parse_mtime_ns("1796190307.616814600"),
            Some(1_796_190_307_616_814_600)
        );
        assert_eq!(
            parse_mtime_ns("1796190307.5"),
            Some(1_796_190_307_500_000_000)
        );
        for bad in ["", ".5", "17x", "1.1234567890", "-1", "1.-2", "?"] {
            assert_eq!(parse_mtime_ns(bad), None, "{bad}");
        }
    }

    #[test]
    fn a_remote_answer_splits_at_the_marker_and_nowhere_else() {
        // A clean worktree: the marker opens what follows the top level.
        let (top, clean) = parse_remote_fingerprint(b"/r\0\0MAVI_STAT\0", false).unwrap();
        assert_eq!(top, "/r");
        assert!(clean.paths.is_empty() && !clean.partial);
        // A rename whose source path is the marker's word is still a path.
        let raw = b"/r\0R  new\0MAVI_STAT\0 M a b\0\0MAVI_STAT\x007 1796190307.5 a b\x002 9 new\0";
        let (_, print) = parse_remote_fingerprint(raw, true).unwrap();
        assert!(print.partial);
        let states: Vec<_> = print
            .paths
            .iter()
            .map(|(p, s)| (p.as_str(), s.code.as_str(), s.len, s.mtime_ns))
            .collect();
        assert_eq!(
            states,
            vec![
                ("a b", " M", Some(7), Some(1_796_190_307_500_000_000)),
                ("new", "R ", Some(2), Some(9_000_000_000)),
            ]
        );
        // No top level, or no marker: the answer was cut or is not ours.
        assert!(parse_remote_fingerprint(b" M a\0\0MAVI_STAT\0", false).is_err());
        assert!(parse_remote_fingerprint(b"/r\0 M a\0", false).is_err());
        assert!(parse_remote_fingerprint(b"", false).is_err());
        assert!(parse_remote_fingerprint(b"/r", false).is_err());
        // A record with no path, or junk numbers, gives no size or time: with
        // one other path read, the fingerprint is partial; with none read,
        // `stat` did not run and there is no fingerprint.
        let (_, print) = parse_remote_fingerprint(
            b"/r\0 M x\0 M y\0\0MAVI_STAT\0junk\0z q x\x003 4 y\0",
            false,
        )
        .unwrap();
        assert_eq!(print.paths["x"].len, None);
        assert_eq!(print.paths["x"].mtime_ns, None);
        assert_eq!(print.paths["y"].len, Some(3));
        assert!(print.partial);
        assert!(parse_remote_fingerprint(b"/r\0 M x\0\0MAVI_STAT\0junk\0z q x\0", false).is_err());
        // A deleted path needs no record.
        let (_, print) =
            parse_remote_fingerprint(b"/r\0 D gone\0D  old\0\0MAVI_STAT\0", false).unwrap();
        assert!(!print.partial && print.paths["gone"].len.is_none());
        // A last record the size cap cut has no NUL and is dropped, not read
        // as a short size or path.
        let (_, print) =
            parse_remote_fingerprint(b"/r\0 M ab\0 M a\0\0MAVI_STAT\x002 5 a\x0012 5 a", true)
                .unwrap();
        assert_eq!(print.paths["a"].len, Some(2));
        assert_eq!(print.paths["ab"].len, None);
        assert!(print.partial);
    }
}
