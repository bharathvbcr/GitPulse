//! The commit window, and the blob identity that makes a join sound.
//!
//! Two jobs. The first is bounding which commits are even candidates: a
//! regression window is `since..until`, capped so a repository with a hundred
//! thousand commits since the last known-good tag does not become an unbounded
//! walk. The second is establishing a [`BlobIdentity`] — reading the *content*
//! a rev resolves a path to, together with the object id of that content, so
//! the span-to-line join has something it can check rather than assume.
//!
//! Reading the content and the id in **one** resolution is the point. Asking
//! git for the blob id and then separately reading the working tree would pair
//! an id with bytes that are not it, which is the whole failure mode the
//! identity exists to catch, reintroduced one layer down.

use std::path::Path;
use std::time::Duration;

use dc_proc::{git_with_program, run_bounded, Bounds, Failure};
use serde::{Deserialize, Serialize};

use crate::blob::BlobReader;
use crate::BlobIdentity;

/// Wall clock for one history read.
pub const HISTORY_DEADLINE: Duration = Duration::from_secs(15);

/// Most commits a window will consider.
///
/// Past it the window is a **suffix** of what was asked for and the report
/// says so, rather than silently analysing part of a range and presenting the
/// result as the whole.
pub const COMMIT_CAP: usize = 2_000;

/// Bytes of `git log` output kept.
pub const LOG_OUTPUT_CAP: usize = 4 * 1024 * 1024;

/// Bytes of a single file's content read for a line index.
///
/// A file past this is not analysed. Blame on it would be refused by its own
/// cap anyway, and reading it would be the larger cost of the two.
pub const CONTENT_CAP: usize = 8 * 1024 * 1024;

/// Why a history read produced nothing.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum HistoryRefusal {
    GitUnavailable {
        reason: String,
    },
    Deadline {
        what: String,
    },
    OutputCapped {
        what: String,
        cap: usize,
    },
    GitRefused {
        what: String,
        stderr: String,
    },
    /// The content is not UTF-8, so it has no lines to index.
    NotText {
        path: String,
    },
    /// A revision was refused before it reached any read: it begins with `-`,
    /// or `git rev-parse --verify` does not resolve it to a commit.
    RevisionRefused {
        rev: String,
        reason: String,
    },
}

impl HistoryRefusal {
    pub fn describe(&self) -> String {
        match self {
            HistoryRefusal::GitUnavailable { reason } => format!("git could not be run: {reason}"),
            HistoryRefusal::Deadline { what } => {
                format!("{what} exceeded {HISTORY_DEADLINE:?} and was killed")
            }
            HistoryRefusal::OutputCapped { what, cap } => {
                format!(
                    "{what} produced more than {cap} bytes and was refused rather than truncated"
                )
            }
            HistoryRefusal::GitRefused { what, stderr } => {
                if stderr.is_empty() {
                    format!("{what} was refused by git")
                } else {
                    format!("{what} was refused by git: {stderr}")
                }
            }
            HistoryRefusal::NotText { path } => {
                format!("{path} is not UTF-8 text, so it has no lines to attribute")
            }
            HistoryRefusal::RevisionRefused { rev, reason } => {
                format!("the revision {rev:?} was refused: {reason}")
            }
        }
    }
}

/// The commits in a window, newest first, and whether the cap was hit.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CommitWindow {
    pub commits: Vec<String>,
    /// True when [`COMMIT_CAP`] was reached, so `commits` is a suffix of the
    /// range rather than all of it.
    pub capped: bool,
}

/// One file's content at a rev, with the object id of exactly those bytes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedBlob {
    pub content: String,
    pub identity: BlobIdentity,
}

fn bounds_with_deadline(stdout_cap: usize, deadline: Duration) -> Bounds {
    Bounds {
        deadline,
        stdout_cap,
        stderr_cap: 8 * 1024,
    }
}

/// Run one bounded git command, refusing a capped read rather than returning
/// its prefix.
///
/// `pub(crate)` rather than private because [`crate::change`] runs `git diff`
/// under exactly these bounds and exactly this refusal order. A second copy
/// there would be a second place for the truncation-before-status rule to be
/// got wrong, and that rule is the one that decides whether a partial read is
/// presented as a whole answer.
pub(crate) fn run_git(
    program: &std::ffi::OsStr,
    repo: &Path,
    args: &[&str],
    what: &str,
    stdout_cap: usize,
) -> Result<dc_proc::Captured, HistoryRefusal> {
    run_git_with_deadline(program, repo, args, what, stdout_cap, HISTORY_DEADLINE)
}

/// [`run_git`] with an explicit wall-clock budget, so a caller walking several
/// paths can spend the remainder of a shared deadline on each next path rather
/// than resetting the clock.
pub(crate) fn run_git_with_deadline(
    program: &std::ffi::OsStr,
    repo: &Path,
    args: &[&str],
    what: &str,
    stdout_cap: usize,
    deadline: Duration,
) -> Result<dc_proc::Captured, HistoryRefusal> {
    let mut command = match git_with_program(program, repo, args) {
        Ok(command) => command,
        Err(failure) => {
            return Err(HistoryRefusal::GitUnavailable {
                reason: failure.to_string(),
            })
        }
    };
    let captured = match run_bounded(&mut command, bounds_with_deadline(stdout_cap, deadline)) {
        Ok(captured) => captured,
        Err(Failure::Deadline { .. }) => {
            return Err(HistoryRefusal::Deadline {
                what: what.to_string(),
            })
        }
        Err(failure) => {
            return Err(HistoryRefusal::GitUnavailable {
                reason: failure.to_string(),
            })
        }
    };
    // Truncation before status, for the same reason as in `blame`: a capped
    // read can carry a success status, and accepting it would present a prefix
    // as the whole answer.
    if captured.stdout_truncated {
        return Err(HistoryRefusal::OutputCapped {
            what: what.to_string(),
            cap: stdout_cap,
        });
    }
    if !captured.status.success() {
        return Err(HistoryRefusal::GitRefused {
            what: what.to_string(),
            stderr: captured.stderr_trimmed(),
        });
    }
    Ok(captured)
}

/// Maximum bytes buffered for any single line during streaming git reads.
///
/// Diff headers (`diff --git`, `---`, `+++`, `@@`) are far shorter than this;
/// payload lines (`+`/`-`) past this length are discarded in place without
/// growing memory.
const STREAM_LINE_CAP: usize = 64 * 1024;

/// Maximum bytes of stderr retained from a streaming git command.
const STREAM_STDERR_CAP: usize = 8 * 1024;

/// Error from a streaming git command: either a git/deadline failure or a
/// callback refusal.
pub(crate) enum StreamGitError<E> {
    Git(HistoryRefusal),
    Callback(E),
}

/// Stream a git command's stdout line by line under a wall-clock deadline,
/// with O(1) memory per line and no aggregate stdout byte cap.
///
/// Every line is passed to `on_line` without its trailing `\n` (or `\r\n`),
/// bounded to [`STREAM_LINE_CAP`] bytes so even a single multi-megabyte
/// payload line cannot blow working memory. All [`dc_proc::git_with_program`]
/// guards and wall-clock deadline enforcement remain active.
pub(crate) fn run_git_stream_lines_with_deadline<F, E>(
    program: &std::ffi::OsStr,
    repo: &Path,
    args: &[&str],
    what: &str,
    deadline: Duration,
    mut on_line: F,
) -> Result<(), StreamGitError<E>>
where
    F: FnMut(&[u8]) -> Result<(), E>,
{
    run_git_stream_delimited_with_deadline(
        program,
        repo,
        args,
        what,
        deadline,
        b'\n',
        Some(STREAM_LINE_CAP),
        |mut line| {
            if line.last() == Some(&b'\r') {
                line = &line[..line.len() - 1];
            }
            on_line(line)
        },
    )
}

/// Stream a git command's stdout NUL-delimited records under a wall-clock
/// deadline with no aggregate byte cap.
pub(crate) fn run_git_stream_nul_records_with_deadline<F, E>(
    program: &std::ffi::OsStr,
    repo: &Path,
    args: &[&str],
    what: &str,
    deadline: Duration,
    on_record: F,
) -> Result<(), StreamGitError<E>>
where
    F: FnMut(&[u8]) -> Result<(), E>,
{
    run_git_stream_delimited_with_deadline(
        program,
        repo,
        args,
        what,
        deadline,
        0,
        Some(STREAM_LINE_CAP),
        on_record,
    )
}

#[allow(clippy::too_many_arguments)]
fn run_git_stream_delimited_with_deadline<F, E>(
    program: &std::ffi::OsStr,
    repo: &Path,
    args: &[&str],
    what: &str,
    deadline: Duration,
    delimiter: u8,
    record_cap: Option<usize>,
    mut on_record: F,
) -> Result<(), StreamGitError<E>>
where
    F: FnMut(&[u8]) -> Result<(), E>,
{
    use std::io::{BufRead as _, BufReader, Read as _};
    use std::process::Stdio;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Arc, Condvar, Mutex};
    use std::time::Instant;

    let mut command = match git_with_program(program, repo, args) {
        Ok(command) => command,
        Err(failure) => {
            return Err(StreamGitError::Git(HistoryRefusal::GitUnavailable {
                reason: failure.to_string(),
            }))
        }
    };
    command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

    let mut child = match command.spawn() {
        Ok(child) => child,
        Err(error) => {
            return Err(StreamGitError::Git(HistoryRefusal::GitUnavailable {
                reason: format!("cannot spawn git: {error}"),
            }))
        }
    };

    let stdout = child.stdout.take().expect("piped stdout");
    let stderr = child.stderr.take().expect("piped stderr");

    // Drain stderr concurrently so git cannot block on a full stderr pipe.
    let stderr_thread = std::thread::spawn(move || {
        let mut reader = stderr;
        let mut kept = Vec::new();
        let mut chunk = [0u8; 4096];
        while let Ok(n) = reader.read(&mut chunk) {
            if n == 0 {
                break;
            }
            if kept.len() < STREAM_STDERR_CAP {
                let take = (STREAM_STDERR_CAP - kept.len()).min(n);
                kept.extend_from_slice(&chunk[..take]);
            }
        }
        kept
    });

    let deadline_at = Instant::now() + deadline;
    let child_slot = Arc::new(Mutex::new(Some(child)));
    let done = Arc::new((Mutex::new(false), Condvar::new()));
    let timed_out = Arc::new(AtomicBool::new(false));

    let watchdog = {
        let child_slot = Arc::clone(&child_slot);
        let done = Arc::clone(&done);
        let timed_out = Arc::clone(&timed_out);
        std::thread::spawn(move || {
            let (lock, cvar) = &*done;
            let mut finished = lock.lock().unwrap_or_else(|p| p.into_inner());
            while !*finished {
                let Some(rem) = deadline_at.checked_duration_since(Instant::now()) else {
                    timed_out.store(true, Ordering::SeqCst);
                    if let Some(ref mut c) = *child_slot.lock().unwrap_or_else(|p| p.into_inner()) {
                        let _ = c.kill();
                    }
                    break;
                };
                let (guard, wait_res) = cvar
                    .wait_timeout(finished, rem)
                    .unwrap_or_else(|p| p.into_inner());
                finished = guard;
                if wait_res.timed_out() && !*finished {
                    timed_out.store(true, Ordering::SeqCst);
                    if let Some(ref mut c) = *child_slot.lock().unwrap_or_else(|p| p.into_inner()) {
                        let _ = c.kill();
                    }
                    break;
                }
            }
        })
    };

    let mut reader = BufReader::with_capacity(64 * 1024, stdout);
    let mut record = Vec::with_capacity(1024);
    let mut discarding = false;
    let mut callback_err: Option<E> = None;
    let mut read_err: Option<std::io::Error> = None;

    loop {
        if Instant::now() >= deadline_at {
            timed_out.store(true, Ordering::SeqCst);
            if let Some(ref mut c) = *child_slot.lock().unwrap_or_else(|p| p.into_inner()) {
                let _ = c.kill();
            }
            break;
        }
        let buf = match reader.fill_buf() {
            Ok([]) => break,
            Ok(b) => b,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(e) => {
                read_err = Some(e);
                break;
            }
        };

        let mut consumed = 0usize;
        while consumed < buf.len() {
            let rest = &buf[consumed..];
            if let Some(pos) = rest.iter().position(|&b| b == delimiter) {
                if !discarding {
                    let slice = &rest[..pos];
                    if let Some(cap) = record_cap {
                        let avail = cap.saturating_sub(record.len());
                        record.extend_from_slice(&slice[..slice.len().min(avail)]);
                    } else {
                        record.extend_from_slice(slice);
                    }
                }
                consumed += pos + 1;
                if let Err(err) = on_record(&record) {
                    callback_err = Some(err);
                    break;
                }
                record.clear();
                discarding = false;
            } else {
                if !discarding {
                    if let Some(cap) = record_cap {
                        let avail = cap.saturating_sub(record.len());
                        if rest.len() > avail {
                            record.extend_from_slice(&rest[..avail]);
                            discarding = true;
                        } else {
                            record.extend_from_slice(rest);
                        }
                    } else {
                        record.extend_from_slice(rest);
                    }
                }
                consumed = buf.len();
            }
        }
        reader.consume(consumed);
        if callback_err.is_some() {
            break;
        }
    }

    if callback_err.is_none()
        && read_err.is_none()
        && !timed_out.load(Ordering::SeqCst)
        && !record.is_empty()
    {
        if let Err(err) = on_record(&record) {
            callback_err = Some(err);
        }
    }
    drop(reader);

    // Signal watchdog to stop and reclaim the child process.
    {
        let (lock, cvar) = &*done;
        let mut finished = lock.lock().unwrap_or_else(|p| p.into_inner());
        *finished = true;
        cvar.notify_all();
    }
    let _ = watchdog.join();

    let mut child = child_slot
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .take()
        .expect("child handle");

    if callback_err.is_some() || timed_out.load(Ordering::SeqCst) {
        let _ = child.kill();
    }

    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break Ok(status),
            Ok(None) => {
                if Instant::now() >= deadline_at {
                    timed_out.store(true, Ordering::SeqCst);
                    let _ = child.kill();
                    break child.wait();
                }
                std::thread::sleep(Duration::from_millis(5));
            }
            Err(e) => break Err(e),
        }
    };

    let stderr_bytes = stderr_thread.join().unwrap_or_default();

    if timed_out.load(Ordering::SeqCst) {
        return Err(StreamGitError::Git(HistoryRefusal::Deadline {
            what: what.to_string(),
        }));
    }
    if let Some(err) = callback_err {
        return Err(StreamGitError::Callback(err));
    }
    if let Some(err) = read_err {
        return Err(StreamGitError::Git(HistoryRefusal::GitUnavailable {
            reason: format!("reading stdout of {what}: {err}"),
        }));
    }
    let status = match status {
        Ok(status) => status,
        Err(err) => {
            return Err(StreamGitError::Git(HistoryRefusal::GitUnavailable {
                reason: format!("waiting for {what}: {err}"),
            }))
        }
    };
    if !status.success() {
        return Err(StreamGitError::Git(HistoryRefusal::GitRefused {
            what: what.to_string(),
            stderr: String::from_utf8_lossy(&stderr_bytes).trim().to_string(),
        }));
    }
    Ok(())
}

/// Whether `rev` is a full object id, in either object format: 40 hex digits
/// for sha1, 64 for sha256.
fn is_full_oid(rev: &str) -> bool {
    matches!(rev.len(), 40 | 64) && rev.bytes().all(|b| b.is_ascii_hexdigit())
}

/// The object id of the commit `rev` names, so that only an object id ever
/// reaches `diff`, `log`, `show` or `blame`.
///
/// A revision is caller input — over MCP, an agent's — and git reads an
/// argument that begins with `-` as an option wherever it stands. Passed as
/// `since`, `--ext-diff` switched the repository's `diff.external` back on
/// and ran its program; `--output=<file>` truncated a file; both answered
/// with a clean, empty change. So a revision is resolved first, by
/// `rev-parse --verify --end-of-options <rev>^{commit}`, which reads it as a
/// name and nothing else, and the commands that follow see the id it
/// answers. A leading `-` is refused before anything runs: no ref git
/// creates begins with one, and `--end-of-options` is not understood by
/// every git a host may have. A full object id is already that answer and
/// costs no spawn; a full id that names nothing is git's to refuse in the
/// read that uses it.
pub fn commit_oid(
    program: &std::ffi::OsStr,
    repo: &Path,
    rev: &str,
) -> Result<String, HistoryRefusal> {
    let refuse = |reason: &str| HistoryRefusal::RevisionRefused {
        rev: rev.to_string(),
        reason: reason.to_string(),
    };
    if rev.is_empty() {
        return Err(refuse("an empty revision names no commit"));
    }
    if rev.starts_with('-') {
        return Err(refuse(
            "it begins with '-', so git would read it as an option rather than a revision",
        ));
    }
    if is_full_oid(rev) {
        return Ok(rev.to_ascii_lowercase());
    }
    let spec = format!("{rev}^{{commit}}");
    let captured = run_git(
        program,
        repo,
        &[
            "rev-parse",
            "--verify",
            "--quiet",
            "--end-of-options",
            &spec,
        ],
        "git rev-parse --verify",
        4 * 1024,
    )
    .map_err(|refusal| match refusal {
        HistoryRefusal::GitRefused { .. } => refuse("git does not resolve it to a commit"),
        other => other,
    })?;
    let oid = captured.stdout_lossy().trim().to_string();
    if !is_full_oid(&oid) {
        return Err(refuse(&format!(
            "git rev-parse answered {oid:?}, which is not an object id"
        )));
    }
    Ok(oid)
}

/// The commits reachable from `until` but not from `since`, newest first.
pub fn commit_window(
    repo: &Path,
    since: &str,
    until: &str,
) -> Result<CommitWindow, HistoryRefusal> {
    commit_window_with_program(std::ffi::OsStr::new("git"), repo, since, until)
}

#[doc(hidden)]
pub fn commit_window_with_program(
    program: &std::ffi::OsStr,
    repo: &Path,
    since: &str,
    until: &str,
) -> Result<CommitWindow, HistoryRefusal> {
    // One past the cap, so hitting it is distinguishable from exactly filling
    // it. Asking for exactly `COMMIT_CAP` and getting `COMMIT_CAP` back cannot
    // tell "the range is this long" from "the range is longer".
    let since = commit_oid(program, repo, since)?;
    let until = commit_oid(program, repo, until)?;
    let max_count = format!("--max-count={}", COMMIT_CAP + 1);
    let range = format!("{since}..{until}");
    let captured = run_git(
        program,
        repo,
        &["log", &max_count, "--format=%H", "--no-merges", &range],
        "git log",
        LOG_OUTPUT_CAP,
    )?;
    let mut commits: Vec<String> = captured
        .stdout_lossy()
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .map(str::to_string)
        .collect();
    let capped = commits.len() > COMMIT_CAP;
    commits.truncate(COMMIT_CAP);
    Ok(CommitWindow { commits, capped })
}

/// Read `path` at `rev`: its bytes and the object id of those bytes.
///
/// One `cat-file` answer carries both, so the id returned is the id *of the
/// content returned* — which is what lets [`crate::join::attribute`] trust the
/// pairing. A caller reading several files builds one [`BlobReader`] and
/// reuses it; this is the one-file form.
pub fn resolve_blob(repo: &Path, rev: &str, path: &str) -> Result<ResolvedBlob, HistoryRefusal> {
    resolve_blob_with_program(std::ffi::OsStr::new("git"), repo, rev, path)
}

#[doc(hidden)]
pub fn resolve_blob_with_program(
    program: &std::ffi::OsStr,
    repo: &Path,
    rev: &str,
    path: &str,
) -> Result<ResolvedBlob, HistoryRefusal> {
    BlobReader::new(program, repo).read(rev, path)
}

/// The files a commit changed, as repository-relative paths.
pub fn files_changed(repo: &Path, commit: &str) -> Result<Vec<String>, HistoryRefusal> {
    files_changed_with_program(std::ffi::OsStr::new("git"), repo, commit)
}

#[doc(hidden)]
pub fn files_changed_with_program(
    program: &std::ffi::OsStr,
    repo: &Path,
    commit: &str,
) -> Result<Vec<String>, HistoryRefusal> {
    let commit = commit_oid(program, repo, commit)?;
    let captured = run_git(
        program,
        repo,
        &[
            "show",
            "--name-only",
            "--format=",
            "--no-renames",
            // NUL-separated and unquoted, so a non-ASCII path arrives as its
            // own bytes rather than as a C-escaped rendering that would never
            // match a graph's `file_path`.
            "-z",
            &commit,
        ],
        "git show --name-only",
        LOG_OUTPUT_CAP,
    )?;
    Ok(captured
        .stdout_lossy()
        .split('\0')
        .map(str::trim)
        .filter(|entry| !entry.is_empty())
        .map(str::to_string)
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_refusal_describes_which_command_it_was() {
        let refusal = HistoryRefusal::Deadline {
            what: "git log".into(),
        };
        assert!(refusal.describe().contains("git log"));
    }

    #[test]
    fn a_capped_read_is_named_as_capped_not_as_a_short_answer() {
        let refusal = HistoryRefusal::OutputCapped {
            what: "git show".into(),
            cap: 10,
        };
        let described = refusal.describe();
        assert!(described.contains("refused rather than truncated"));
    }

    #[test]
    fn a_non_text_file_says_it_has_no_lines() {
        let refusal = HistoryRefusal::NotText {
            path: "logo.png".into(),
        };
        assert!(refusal.describe().contains("no lines"));
    }
}
