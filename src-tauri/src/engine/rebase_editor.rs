//! Non-interactive `GIT_SEQUENCE_EDITOR` and `GIT_EDITOR` helper for native
//! `git rebase -i`.
//!
//! Waylode drives Git's own interactive rebase sequencer rather than replaying
//! commits through detached cherry-picks. Git expects `GIT_SEQUENCE_EDITOR`
//! (to install the generated todo list) and `GIT_EDITOR` (to supply pre-authored
//! `reword` and custom `squash` commit messages) to be executable commands.
//!
//! This module owns both halves of that seam:
//! - Building explicitly quoted command strings pointing at the Waylode binary
//!   (`--rebase-editor sequence <todo>` / `--rebase-editor message <queue>`),
//!   working identically on macOS, Linux, and Windows without POSIX shell
//!   assumptions.
//! - Executing `--rebase-editor` when Git spawns the helper, matching the
//!   active step in `.git/rebase-merge/done` against the per-rebase message
//!   queue so a conflicted `pick` continuing via `git rebase --continue` never
//!   steals a later `reword` or `squash` message, and always exiting 0
//!   immediately when no custom message applies so Git never hangs.

use std::ffi::OsString;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::ipc_error::CommandError;

/// Filename inside the worktree's private git dir holding the per-rebase
/// pre-authored message queue.
pub(crate) const REBASE_QUEUE_FILE: &str = "waylode-rebase-messages.json";

/// Filename prefix inside the worktree's private git dir for the temporary
/// generated rebase todo file.
const REBASE_TODO_PREFIX: &str = "waylode-rebase-todo-";

/// A single pre-authored commit message for a `reword` or custom `squash` step.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct QueuedRebaseMessage {
    /// `"reword"` or `"squash"`.
    pub kind: String,
    /// Resolved full commit OID from the rebase plan.
    pub commit_id: String,
    /// Full commit message to write into Git's `COMMIT_EDITMSG` target.
    pub message: String,
    /// Marked true once applied so a repeated invocation never replays it.
    #[serde(default)]
    pub consumed: bool,
}

/// Per-rebase message queue stored in `<private_git_dir>/waylode-rebase-messages.json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RebaseMessageQueue {
    /// Absolute path to the worktree's private git directory (parent of `rebase-merge/`).
    pub git_dir: String,
    /// Ordered entries for `reword` and custom `squash` steps.
    pub entries: Vec<QueuedRebaseMessage>,
}

/// Path to the per-rebase message queue file inside `private_git_dir`.
pub(crate) fn queue_path(private_git_dir: &Path) -> PathBuf {
    private_git_dir.join(REBASE_QUEUE_FILE)
}

/// Persists `queue` into `<private_git_dir>/waylode-rebase-messages.json`, or
/// removes any stale queue file when `entries` is empty.
pub(crate) fn write_queue(
    private_git_dir: &Path,
    entries: Vec<QueuedRebaseMessage>,
) -> Result<Option<PathBuf>, CommandError> {
    let path = queue_path(private_git_dir);
    if entries.is_empty() {
        cleanup_queue(private_git_dir);
        return Ok(None);
    }
    let queue = RebaseMessageQueue {
        git_dir: private_git_dir.to_string_lossy().into_owned(),
        entries,
    };
    let json = serde_json::to_string_pretty(&queue).map_err(|e| {
        CommandError::from(format!("Failed to serialize rebase message queue: {e}"))
    })?;
    std::fs::write(&path, json)
        .map_err(|e| CommandError::from(format!("Failed to write rebase message queue: {e}")))?;

    #[cfg(test)]
    write_test_fallback_messages(private_git_dir, &queue.entries);

    Ok(Some(path))
}

/// Removes the per-rebase message queue file (and any test-only sidecar dir)
/// once a rebase completes, aborts, or fails before parking.
pub(crate) fn cleanup_queue(private_git_dir: &Path) {
    let _ = std::fs::remove_file(queue_path(private_git_dir));
    #[cfg(test)]
    {
        let _ = std::fs::remove_dir_all(private_git_dir.join("waylode-rebase-msgs-test"));
    }
}

/// Writes the generated Git interactive rebase todo list to a unique file
/// inside `private_git_dir` and returns its path.
pub(crate) fn write_todo_file(
    private_git_dir: &Path,
    content: &str,
) -> Result<PathBuf, CommandError> {
    let mut nonce = [0u8; 8];
    let suffix = match getrandom::fill(&mut nonce) {
        Ok(()) => nonce.iter().map(|b| format!("{b:02x}")).collect::<String>(),
        Err(_) => format!("{}", std::process::id()),
    };
    let path = private_git_dir.join(format!("{REBASE_TODO_PREFIX}{suffix}.txt"));
    std::fs::write(&path, content)
        .map_err(|e| CommandError::from(format!("Failed to write rebase todo file: {e}")))?;
    Ok(path)
}

/// Quotes a single argument for Git's `sh -c` editor invocation across macOS,
/// Linux, and Windows (Git for Windows MSYS2 `sh`).
pub(crate) fn shell_quote_arg(arg: &str) -> String {
    let mut out = String::with_capacity(arg.len() + 2);
    out.push('\'');
    for ch in arg.chars() {
        if ch == '\'' {
            out.push_str("'\\''");
        } else {
            out.push(ch);
        }
    }
    out.push('\'');
    out
}

fn path_for_git_editor(path: &Path) -> String {
    let raw = path.to_string_lossy();
    #[cfg(windows)]
    {
        raw.replace('\\', "/")
    }
    #[cfg(not(windows))]
    {
        raw.into_owned()
    }
}

/// Resolves the Waylode executable that supports `--rebase-editor`.
fn resolve_helper_exe() -> Option<PathBuf> {
    let current = std::env::current_exe().ok()?;
    let stem = current
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or_default();
    if matches!(
        stem,
        "waylode" | "waylode-hook" | "wayloded" | "waylode-mcp"
    ) {
        return Some(current);
    }

    let suffix = std::env::consts::EXE_SUFFIX;
    let candidates = [format!("waylode-hook{suffix}"), format!("waylode{suffix}")];
    for dir in [current.parent(), current.parent().and_then(Path::parent)]
        .into_iter()
        .flatten()
    {
        for name in &candidates {
            let candidate = dir.join(name);
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }
    None
}

/// Builds the `GIT_SEQUENCE_EDITOR` value that installs `todo_src` into Git's
/// todo path.
pub(crate) fn sequence_editor_command(todo_src: &Path) -> Result<String, CommandError> {
    let todo_str = path_for_git_editor(todo_src);
    if let Some(exe) = resolve_helper_exe() {
        let exe_str = path_for_git_editor(&exe);
        return Ok(format!(
            "{} --rebase-editor sequence {}",
            shell_quote_arg(&exe_str),
            shell_quote_arg(&todo_str),
        ));
    }

    #[cfg(test)]
    {
        Ok(format!("cp -- {}", shell_quote_arg(&todo_str)))
    }

    #[cfg(not(test))]
    {
        Err(
            "Cannot locate Waylode rebase editor helper executable; unable to run interactive rebase"
                .into(),
        )
    }
}

/// Builds the `GIT_EDITOR` value backed by `queue_path` (or `"true"` when no
/// queue file is needed).
pub(crate) fn message_editor_command(
    private_git_dir: &Path,
    queue_file: Option<&Path>,
) -> Result<String, CommandError> {
    let Some(queue_file) = queue_file else {
        return Ok("true".to_string());
    };
    if let Some(exe) = resolve_helper_exe() {
        let exe_str = path_for_git_editor(&exe);
        let queue_str = path_for_git_editor(queue_file);
        return Ok(format!(
            "{} --rebase-editor message {}",
            shell_quote_arg(&exe_str),
            shell_quote_arg(&queue_str),
        ));
    }

    #[cfg(test)]
    {
        Ok(test_fallback_message_editor_command(private_git_dir))
    }

    #[cfg(not(test))]
    {
        let _ = private_git_dir;
        Err(
            "Cannot locate Waylode rebase editor helper executable; unable to run interactive rebase"
                .into(),
        )
    }
}

/// CLI entrypoint for `--rebase-editor <sequence|message> <source> <target>`.
///
/// Returns the process exit code (0 on success, non-zero on malformed args or
/// I/O error). Never blocks on stdin.
pub fn run_cli(args: &[OsString]) -> i32 {
    let result = match args {
        [mode, source, target] => match mode.to_str() {
            Some("sequence") => run_sequence_editor(Path::new(source), Path::new(target)),
            Some("message") => run_message_editor(Path::new(source), Path::new(target)),
            other => Err(format!(
                "unknown --rebase-editor mode '{}'",
                other.unwrap_or("<non-utf8>")
            )),
        },
        _ => Err("usage: --rebase-editor <sequence|message> <source> <target>".to_string()),
    };
    match result {
        Ok(()) => 0,
        Err(err) => {
            use std::io::Write as _;
            let _ = writeln!(std::io::stderr().lock(), "waylode rebase-editor: {err}");
            1
        }
    }
}

/// Copies the generated todo file into Git's target todo path.
pub(crate) fn run_sequence_editor(todo_src: &Path, target: &Path) -> Result<(), String> {
    let bytes = std::fs::read(todo_src)
        .map_err(|e| format!("failed to read todo source {}: {e}", todo_src.display()))?;
    std::fs::write(target, bytes)
        .map_err(|e| format!("failed to write todo target {}: {e}", target.display()))?;
    Ok(())
}

/// Applies the next matching pre-authored message from `queue_file` to
/// `target`, keyed by the active step in `.git/rebase-merge/done`.
///
/// Always exits `Ok(())` without modifying `target` when the queue is absent,
/// exhausted, or does not match the current step (for example, when continuing
/// after a conflict on a `pick` commit).
pub(crate) fn run_message_editor(queue_file: &Path, target: &Path) -> Result<(), String> {
    let raw = match std::fs::read_to_string(queue_file) {
        Ok(text) => text,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(err) => {
            return Err(format!(
                "failed to read message queue {}: {err}",
                queue_file.display()
            ));
        }
    };
    let mut queue: RebaseMessageQueue = serde_json::from_str(&raw).map_err(|e| {
        format!(
            "failed to parse message queue {}: {e}",
            queue_file.display()
        )
    })?;

    let done_path = Path::new(&queue.git_dir).join("rebase-merge").join("done");
    let done_raw = match std::fs::read_to_string(&done_path) {
        Ok(text) => text,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(err) => {
            return Err(format!("failed to read {}: {err}", done_path.display()));
        }
    };

    let done_steps = parse_done_steps(&done_raw);
    let Some(last) = done_steps.last() else {
        return Ok(());
    };

    let matched_index = match last.kind {
        DoneKind::Reword => find_unconsumed(&queue.entries, "reword", last.oid),
        DoneKind::Squash => {
            // Git combines consecutive `squash` steps into a single editor
            // invocation after the last `squash` in the contiguous group.
            // Check from the last squash backwards so a custom message on any
            // commit in that contiguous squash run applies.
            let mut found = None;
            for step in done_steps.iter().rev() {
                if step.kind != DoneKind::Squash {
                    break;
                }
                if let Some(idx) = find_unconsumed(&queue.entries, "squash", step.oid) {
                    found = Some(idx);
                    break;
                }
            }
            found
        }
        DoneKind::Other => None,
    };

    let Some(idx) = matched_index else {
        return Ok(());
    };

    let mut message = queue.entries[idx].message.clone();
    if !message.ends_with('\n') {
        message.push('\n');
    }
    std::fs::write(target, message.as_bytes())
        .map_err(|e| format!("failed to write commit message {}: {e}", target.display()))?;

    queue.entries[idx].consumed = true;
    if last.kind == DoneKind::Squash {
        // Mark any earlier unconsumed squash entries in this same contiguous
        // squash run as consumed so they cannot leak onto a later squash.
        for step in done_steps.iter().rev() {
            if step.kind != DoneKind::Squash {
                break;
            }
            if let Some(earlier) = find_unconsumed(&queue.entries, "squash", step.oid) {
                queue.entries[earlier].consumed = true;
            }
        }
    }

    if let Ok(updated) = serde_json::to_string_pretty(&queue) {
        let _ = std::fs::write(queue_file, updated);
    }
    Ok(())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DoneKind {
    Reword,
    Squash,
    Other,
}

struct DoneStep<'a> {
    kind: DoneKind,
    oid: &'a str,
}

fn parse_done_steps(raw: &str) -> Vec<DoneStep<'_>> {
    let mut steps = Vec::new();
    for line in raw.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let mut parts = trimmed.split_whitespace();
        let Some(verb) = parts.next() else {
            continue;
        };
        let oid = parts.next().unwrap_or("");
        let kind = match verb {
            "reword" | "r" => DoneKind::Reword,
            "squash" | "s" => DoneKind::Squash,
            _ => DoneKind::Other,
        };
        steps.push(DoneStep { kind, oid });
    }
    steps
}

fn oid_matches(full_or_short_a: &str, full_or_short_b: &str) -> bool {
    if full_or_short_a.is_empty() || full_or_short_b.is_empty() {
        return false;
    }
    full_or_short_a == full_or_short_b
        || full_or_short_a.starts_with(full_or_short_b)
        || full_or_short_b.starts_with(full_or_short_a)
}

fn find_unconsumed(entries: &[QueuedRebaseMessage], kind: &str, oid: &str) -> Option<usize> {
    entries
        .iter()
        .position(|e| !e.consumed && e.kind == kind && oid_matches(&e.commit_id, oid))
}

#[cfg(test)]
fn write_test_fallback_messages(private_git_dir: &Path, entries: &[QueuedRebaseMessage]) {
    let dir = private_git_dir.join("waylode-rebase-msgs-test");
    let _ = std::fs::remove_dir_all(&dir);
    if std::fs::create_dir_all(&dir).is_err() {
        return;
    }
    for entry in entries {
        let mut msg = entry.message.clone();
        if !msg.ends_with('\n') {
            msg.push('\n');
        }
        let _ = std::fs::write(
            dir.join(format!("{}-{}.txt", entry.kind, entry.commit_id)),
            msg,
        );
    }
}

/// Test-only fallback for `cargo test --lib` when neither `waylode` nor
/// `waylode-hook` has been compiled into `target/debug/`.
#[cfg(test)]
fn test_fallback_message_editor_command(private_git_dir: &Path) -> String {
    let git_dir_str = path_for_git_editor(private_git_dir);
    let script = format!(
        "sh -c 'target=\"$1\"; gd={gd}; done_file=\"$gd/rebase-merge/done\"; \
         [ -f \"$done_file\" ] || exit 0; \
         line=$(grep -v \"^#\" \"$done_file\" | grep -v \"^[[:space:]]*$\" | tail -n 1); \
         set -- $line; verb=\"$1\"; oid=\"$2\"; \
         case \"$verb\" in \
           reword|r) kind=reword ;; \
           squash|s) kind=squash ;; \
           *) exit 0 ;; \
         esac; \
         for f in \"$gd/waylode-rebase-msgs-test/${{kind}}-${{oid}}\"*.txt; do \
           [ -f \"$f\" ] && cp -- \"$f\" \"$target\" && rm -f -- \"$f\" && exit 0; \
         done; exit 0' --",
        gd = shell_quote_arg(&git_dir_str),
    );
    script
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shell_quote_escapes_spaces_and_single_quotes() {
        assert_eq!(shell_quote_arg("/tmp/a b/c"), "'/tmp/a b/c'");
        assert_eq!(shell_quote_arg("/tmp/it's/file"), "'/tmp/it'\\''s/file'");
    }

    #[test]
    fn sequence_editor_copies_todo_content() {
        let dir = tempfile::tempdir().unwrap();
        let src = dir.path().join("todo.src");
        let dst = dir.path().join("git-rebase-todo");
        std::fs::write(&src, "pick abc1234\nedit def5678\nexec cargo test\n").unwrap();

        run_sequence_editor(&src, &dst).unwrap();
        assert_eq!(
            std::fs::read_to_string(&dst).unwrap(),
            "pick abc1234\nedit def5678\nexec cargo test\n"
        );
    }

    #[test]
    fn message_editor_matches_reword_and_skips_conflicted_pick() {
        let dir = tempfile::tempdir().unwrap();
        let git_dir = dir.path();
        let rebase_merge = git_dir.join("rebase-merge");
        std::fs::create_dir_all(&rebase_merge).unwrap();

        let queue_file = write_queue(
            git_dir,
            vec![
                QueuedRebaseMessage {
                    kind: "reword".into(),
                    commit_id: "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb".into(),
                    message: "new subject\n\npreserved body".into(),
                    consumed: false,
                },
                QueuedRebaseMessage {
                    kind: "squash".into(),
                    commit_id: "cccccccccccccccccccccccccccccccccccccccc".into(),
                    message: "combined squash message".into(),
                    consumed: false,
                },
            ],
        )
        .unwrap()
        .unwrap();

        let target = git_dir.join("COMMIT_EDITMSG");
        std::fs::write(&target, "original pick message\n").unwrap();

        // Step 1: conflicted pick continuing — must NOT consume reword or squash.
        std::fs::write(
            rebase_merge.join("done"),
            "pick aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa\n",
        )
        .unwrap();
        run_message_editor(&queue_file, &target).unwrap();
        assert_eq!(
            std::fs::read_to_string(&target).unwrap(),
            "original pick message\n"
        );

        // Step 2: reword step — consumes reword entry.
        std::fs::write(
            rebase_merge.join("done"),
            "pick aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa\nreword bbbbbbbb\n",
        )
        .unwrap();
        run_message_editor(&queue_file, &target).unwrap();
        assert_eq!(
            std::fs::read_to_string(&target).unwrap(),
            "new subject\n\npreserved body\n"
        );

        // Step 3: squash step — consumes squash entry.
        std::fs::write(
            rebase_merge.join("done"),
            "pick aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa\nreword bbbbbbbb\nsquash cccccccc\n",
        )
        .unwrap();
        run_message_editor(&queue_file, &target).unwrap();
        assert_eq!(
            std::fs::read_to_string(&target).unwrap(),
            "combined squash message\n"
        );

        // Step 4: exhausted queue — exits 0 without touching target.
        std::fs::write(&target, "untouched\n").unwrap();
        run_message_editor(&queue_file, &target).unwrap();
        assert_eq!(std::fs::read_to_string(&target).unwrap(), "untouched\n");
    }

    #[test]
    fn message_editor_exits_ok_when_queue_file_is_missing() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("COMMIT_EDITMSG");
        std::fs::write(&target, "keep me\n").unwrap();
        run_message_editor(&dir.path().join("missing.json"), &target).unwrap();
        assert_eq!(std::fs::read_to_string(&target).unwrap(), "keep me\n");
    }
}
