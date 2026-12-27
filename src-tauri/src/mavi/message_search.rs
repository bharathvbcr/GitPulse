// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Words in the messages of threads the page has not loaded, looked for in the
//! transcripts Claude Code already keeps.
//!
//! Only when the person asks, and nothing is written: no index and no copy.
//! What is matched and shown went through the redaction every timeline line
//! goes through ([`super::history::convert`]).

use super::history;
use crate::ipc_error::CommandError;
use crate::workbench::conversation::{claude_config_dirs, ClaudeConfigDirs};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::VecDeque;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

const MIN_QUERY_CHARS: usize = 2;
const MAX_QUERY_CHARS: usize = 200;
const MAX_THREADS: usize = 60;
const MAX_HITS_PER_THREAD: usize = 3;
const MAX_HITS: usize = 50;
/// Checked between two transcripts, so one that is being read is finished.
const TIME_LIMIT: Duration = Duration::from_secs(5);
const MAX_READ_BYTES: usize = 128 * 1024 * 1024;
/// How much of the message is shown on each side of the match.
const CONTEXT_CHARS: usize = 70;

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct MessageSearchRequest {
    pub query: String,
    pub threads: Vec<MessageSearchThread>,
}

/// A local Claude Code thread, as the page knows it.
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct MessageSearchThread {
    pub key: String,
    pub repo_path: String,
    pub conversation_id: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct MaviMessageHit {
    pub key: String,
    pub turn: u32,
    /// Who wrote it: `user` or `assistant`.
    pub role: String,
    /// When its turn was sent (Unix ms).
    pub at: Option<u64>,
    pub before: String,
    pub matched: String,
    pub after: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct MaviUnreadThread {
    pub key: String,
    pub reason: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct MaviMessageSearch {
    /// Newest first.
    pub hits: Vec<MaviMessageHit>,
    pub searched: usize,
    pub unread: Vec<MaviUnreadThread>,
    /// Not every message of the threads that could be read was searched.
    pub partial: bool,
}

/// Runs one search. A later one ends it: `newest` counts them, and only the
/// page's last search has a reader.
pub(super) fn search(
    request: MessageSearchRequest,
    newest: &AtomicU64,
) -> Result<MaviMessageSearch, CommandError> {
    let request = checked(request)?;
    let mine = newest.fetch_add(1, Ordering::AcqRel) + 1;
    let until = Instant::now() + TIME_LIMIT;
    Ok(run(
        &request,
        &claude_config_dirs(),
        MAX_READ_BYTES,
        &|| Instant::now() < until && newest.load(Ordering::Acquire) == mine,
    ))
}

fn checked(mut request: MessageSearchRequest) -> Result<MessageSearchRequest, CommandError> {
    request.query = request.query.trim().to_owned();
    if !(MIN_QUERY_CHARS..=MAX_QUERY_CHARS).contains(&request.query.chars().count()) {
        return Err(CommandError::plain(format!(
            "Search for {MIN_QUERY_CHARS} to {MAX_QUERY_CHARS} characters."
        )));
    }
    if request.threads.len() > MAX_THREADS {
        return Err(CommandError::plain(format!(
            "At most {MAX_THREADS} threads are searched at once."
        )));
    }
    for thread in &mut request.threads {
        thread.conversation_id = thread.conversation_id.trim().to_ascii_lowercase();
        if !super::ssh::is_uuid(&thread.conversation_id) {
            return Err(CommandError::plain("A conversation id is a UUID."));
        }
    }
    Ok(request)
}

/// `go_on` is asked before each transcript.
fn run(
    request: &MessageSearchRequest,
    dirs: &ClaudeConfigDirs,
    max_bytes: usize,
    go_on: &dyn Fn() -> bool,
) -> MaviMessageSearch {
    let needle = lowered(&request.query);
    let mut found = MaviMessageSearch::default();
    let mut read = 0usize;
    for thread in &request.threads {
        if read >= max_bytes || !go_on() {
            found.partial = true;
            break;
        }
        match transcript(dirs, thread) {
            Ok((text, cut)) => {
                read = read.saturating_add(text.len());
                let history = history::convert(&text, cut);
                found.partial |= history.truncated;
                found.searched += 1;
                found
                    .hits
                    .extend(hits_in(&history.lines, &needle, &thread.key));
            }
            Err(reason) => found.unread.push(MaviUnreadThread {
                key: thread.key.clone(),
                reason,
            }),
        }
    }
    // Stable, so a thread's hits of one turn stay in order.
    found
        .hits
        .sort_by_key(|hit| std::cmp::Reverse(hit.at.unwrap_or(0)));
    found.hits.truncate(MAX_HITS);
    found
}

fn transcript(
    dirs: &ClaudeConfigDirs,
    thread: &MessageSearchThread,
) -> Result<(String, bool), String> {
    let root = super::worktree_root(&thread.repo_path)?;
    // The spelling the agent ran in, which its transcript is filed under.
    let root = crate::engine::process::plain_path_text(&root.to_string_lossy());
    history::read_in(dirs, Path::new(&root), &thread.conversation_id)
}

/// The newest messages in `lines` that hold `needle`, newest first. Only what
/// the person wrote and what the agent answered.
fn hits_in(lines: &[String], needle: &str, key: &str) -> Vec<MaviMessageHit> {
    let mut hits: VecDeque<MaviMessageHit> = VecDeque::new();
    let mut turn = 0u32;
    let mut at = None;
    for line in lines {
        let Ok(line) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        let (role, texts): (&str, Vec<&str>) = match line.get("type").and_then(Value::as_str) {
            Some("mavi_user") => {
                turn = line
                    .get("turn")
                    .and_then(Value::as_u64)
                    .and_then(|turn| u32::try_from(turn).ok())
                    .unwrap_or(turn);
                at = line.get("at").and_then(Value::as_u64);
                // A turn the host or the agent began holds nobody's words.
                if line.get("origin").is_some() || line.get("automatic").is_some() {
                    continue;
                }
                (
                    "user",
                    line.get("text")
                        .and_then(Value::as_str)
                        .into_iter()
                        .collect(),
                )
            }
            Some("assistant") => ("assistant", spoken(&line)),
            _ => continue,
        };
        for text in texts {
            if let Some((before, matched, after)) = excerpt(text, needle) {
                hits.push_front(MaviMessageHit {
                    key: key.to_owned(),
                    turn,
                    role: role.to_owned(),
                    at,
                    before,
                    matched,
                    after,
                });
                hits.truncate(MAX_HITS_PER_THREAD);
            }
        }
    }
    hits.into()
}

/// The text blocks of an assistant message: not its thinking or its tools.
fn spoken(line: &Value) -> Vec<&str> {
    line.pointer("/message/content")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter(|block| block.get("type").and_then(Value::as_str) == Some("text"))
        .filter_map(|block| block.get("text").and_then(Value::as_str))
        .collect()
}

fn lowered(text: &str) -> String {
    text.chars().flat_map(char::to_lowercase).collect()
}

/// The first match of `needle` (already [`lowered`]) in `text`, with the words
/// around it on one line.
fn excerpt(text: &str, needle: &str) -> Option<(String, String, String)> {
    let start = lowered(text).find(needle)?;
    let end = start + needle.len();
    // Lower case can be longer or shorter than what it stands for, so the
    // match is taken back to `text` one character at a time.
    let (mut from, mut to, mut low) = (None, text.len(), 0);
    for (at, ch) in text.char_indices() {
        let next = low + ch.to_lowercase().map(char::len_utf8).sum::<usize>();
        if from.is_none() && next > start {
            from = Some(at);
        }
        if next >= end {
            to = at + ch.len_utf8();
            break;
        }
        low = next;
    }
    let from = from?;
    let (head, rest) = text.split_at(from);
    let (matched, tail) = rest.split_at(to - from);
    let first = head
        .char_indices()
        .rev()
        .nth(CONTEXT_CHARS - 1)
        .map_or(0, |(at, _)| at);
    let before = head.split_at(first).1;
    let after: String = tail.chars().take(CONTEXT_CHARS).collect();
    Some((one_line(before), one_line(matched), one_line(&after)))
}

fn one_line(text: &str) -> String {
    text.chars()
        .map(|ch| {
            if ch.is_whitespace() || ch.is_control() {
                ' '
            } else {
                ch
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::workbench::conversation::{claude_project_dir_name, config_dirs_in};
    use serde_json::json;
    use std::path::PathBuf;

    const ID: &str = "0d235a3d-03cf-44a9-ad04-effb59321456";

    /// A checkout and a Claude Code folder with one transcript for it.
    struct Saved {
        _dir: tempfile::TempDir,
        root: PathBuf,
        config: PathBuf,
    }

    impl Saved {
        fn new(entries: &[Value]) -> Self {
            let dir = tempfile::tempdir().unwrap();
            let root = std::fs::canonicalize(dir.path()).unwrap().join("repo");
            std::fs::create_dir_all(root.join(".git")).unwrap();
            let config = dir.path().join("claude");
            let spelled = crate::engine::process::plain_path_text(&root.to_string_lossy());
            let project = config
                .join("projects")
                .join(claude_project_dir_name(Path::new(&spelled)));
            std::fs::create_dir_all(&project).unwrap();
            let text: String = entries.iter().map(|entry| format!("{entry}\n")).collect();
            std::fs::write(project.join(format!("{ID}.jsonl")), text).unwrap();
            Self {
                _dir: dir,
                root,
                config,
            }
        }

        fn thread(&self, key: &str, id: &str) -> MessageSearchThread {
            MessageSearchThread {
                key: key.into(),
                repo_path: self.root.to_string_lossy().into_owned(),
                conversation_id: id.into(),
            }
        }

        fn find(&self, query: &str) -> MaviMessageSearch {
            self.run(query, vec![self.thread("k", ID)], &|| true)
        }

        fn run(
            &self,
            query: &str,
            threads: Vec<MessageSearchThread>,
            go_on: &dyn Fn() -> bool,
        ) -> MaviMessageSearch {
            let request = checked(MessageSearchRequest {
                query: query.into(),
                threads,
            })
            .unwrap();
            let dirs = config_dirs_in(Some(self.config.clone()), None, None, None);
            run(&request, &dirs, MAX_READ_BYTES, go_on)
        }
    }

    fn prompt(text: &str, second: u32) -> Value {
        json!({"type": "user", "timestamp": format!("2026-11-23T06:33:{second:02}.000Z"),
            "message": {"role": "user", "content": text}})
    }

    fn reply(blocks: Value) -> Value {
        json!({"type": "assistant", "message": {"id": "m", "content": blocks}})
    }

    #[test]
    fn it_finds_what_was_written_and_answered_and_nothing_else() {
        let saved = Saved::new(&[
            prompt("Why does the GATEWAY\ntime out?", 1),
            reply(json!([
                {"type": "thinking", "thinking": "gateway in my thoughts"},
                {"type": "text", "text": "The gateway waits 30 s."},
                {"type": "tool_use", "id": "t", "name": "Bash", "input": {"command": "grep gateway"}}
            ])),
            json!({"type": "user", "message": {"role": "user", "content": [
                {"type": "tool_result", "tool_use_id": "t", "content": "gateway.rs"}
            ]}}),
            json!({"type": "user", "promptSource": "system", "message": {"role": "user", "content": "gateway task done"}}),
        ]);
        let found = saved.find("  gateway ");
        assert_eq!((found.searched, found.partial), (1, false));
        let said: Vec<_> = found
            .hits
            .iter()
            .map(|hit| (hit.role.as_str(), hit.turn, hit.matched.as_str()))
            .collect();
        assert_eq!(said, [("assistant", 1, "gateway"), ("user", 1, "GATEWAY")]);
        assert_eq!(found.hits[1].before, "Why does the ");
        assert_eq!(found.hits[1].after, " time out?");
        assert!(found.hits[1].at.is_some());
        assert_eq!(
            saved.find("nothing like it"),
            MaviMessageSearch {
                searched: 1,
                ..MaviMessageSearch::default()
            }
        );
    }

    #[test]
    fn hits_are_the_newest_and_carry_no_credential() {
        let token = format!("ghp_{}", "A1b2C3d4E5f6G7h8I9j0K1l2M3n4O5p6Q7r8");
        let mut entries: Vec<_> = (1..=8).map(|n| prompt(&format!("needle {n}"), n)).collect();
        entries.push(prompt(&format!("needle {token}"), 9));
        let saved = Saved::new(&entries);
        let found = saved.find("needle");
        let turns: Vec<_> = found.hits.iter().map(|hit| hit.turn).collect();
        assert_eq!(turns, [9, 8, 7]);
        let shown = serde_json::to_string(&found).unwrap();
        assert!(!shown.contains(&token), "a credential was shown");
        assert!(
            saved.find(&token).hits.is_empty(),
            "a credential was matched"
        );
    }

    #[test]
    fn it_says_what_it_did_not_read_and_when_it_stopped_early() {
        let saved = Saved::new(&[prompt("needle", 1)]);
        let gone = "11111111-2222-4333-8444-555555555555";
        let mut elsewhere = saved.thread("moved", ID);
        elsewhere.repo_path = saved.root.join("gone").to_string_lossy().into_owned();
        let threads = vec![
            saved.thread("k", ID),
            saved.thread("absent", gone),
            elsewhere,
        ];
        let found = saved.run("needle", threads.clone(), &|| true);
        assert_eq!((found.searched, found.hits.len()), (1, 1));
        let unread: Vec<_> = found.unread.iter().map(|t| t.key.as_str()).collect();
        assert_eq!(unread, ["absent", "moved"]);
        assert!(found.unread.iter().all(|t| !t.reason.is_empty()));

        let stopped = saved.run("needle", threads, &|| false);
        assert_eq!((stopped.searched, stopped.partial), (0, true));
    }

    #[test]
    fn a_search_writes_nothing() {
        fn files(dir: &Path, into: &mut Vec<(PathBuf, u64)>) {
            for entry in std::fs::read_dir(dir).unwrap() {
                let entry = entry.unwrap();
                let meta = entry.metadata().unwrap();
                into.push((entry.path(), meta.len()));
                if meta.is_dir() {
                    files(&entry.path(), into);
                }
            }
        }
        let saved = Saved::new(&[prompt("needle", 1)]);
        let all = || {
            let mut found = Vec::new();
            files(saved._dir.path(), &mut found);
            found.sort();
            found
        };
        let before = all();
        assert_eq!(saved.find("needle").hits.len(), 1);
        assert_eq!(all(), before);
    }

    #[test]
    fn a_request_is_checked_before_anything_is_read() {
        let thread = MessageSearchThread {
            key: "k".into(),
            repo_path: "/repo".into(),
            conversation_id: ID.into(),
        };
        let ask = |query: &str, threads: Vec<MessageSearchThread>| {
            checked(MessageSearchRequest {
                query: query.into(),
                threads,
            })
            .is_ok()
        };
        assert!(ask("ab", vec![thread.clone(); MAX_THREADS]));
        assert!(!ask(" a ", vec![thread.clone()]));
        assert!(!ask(&"a".repeat(MAX_QUERY_CHARS + 1), vec![thread.clone()]));
        assert!(!ask("ab", vec![thread.clone(); MAX_THREADS + 1]));
        let other = MessageSearchThread {
            conversation_id: "../../etc/passwd".into(),
            ..thread
        };
        assert!(!ask("ab", vec![other]));
    }

    #[test]
    fn a_match_is_cut_out_of_any_text() {
        let cut = |text: &str, query: &str| excerpt(text, &lowered(query));
        let told = |b: &str, m: &str, a: &str| Some((b.to_owned(), m.to_owned(), a.to_owned()));
        assert_eq!(
            cut("İstanbul ÉTÉ now", "été"),
            told("İstanbul ", "ÉTÉ", " now")
        );
        assert_eq!(cut("İstanbul", "i"), told("", "İ", "stanbul"));
        assert_eq!(cut("ab", "ab"), told("", "ab", ""));
        assert_eq!(cut("ab", "abc"), None);
        let long = "é".repeat(200);
        let (before, matched, after) = cut(&format!("{long}x{long}"), "X").unwrap();
        assert_eq!(matched, "x");
        assert_eq!(before.chars().count(), CONTEXT_CHARS);
        assert_eq!(after.chars().count(), CONTEXT_CHARS);
    }
}
