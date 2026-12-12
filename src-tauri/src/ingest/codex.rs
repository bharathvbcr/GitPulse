//! Codex rollouts, read as a transcript source.
//!
//! Codex writes one JSONL file per thread under
//! `$CODEX_HOME/sessions/YYYY/MM/DD/rollout-<time>-<thread id>.jsonl` (`CODEX_HOME`
//! defaults to `~/.codex`). Every line is an envelope `{"timestamp", "ordinal",
//! "type", "payload"}`, as the Codex CLI `0.149.1` writes it (the rollouts on the
//! build machine); the tool-call payloads are Codex's protocol types. Read:
//!
//! * `session_meta` is the first line. Its payload carries the thread `id`, the
//!   `cwd` and the `cli_version`. Nothing else on a line says which thread or
//!   directory it belongs to, so the reader keeps them, and a read that starts
//!   mid-file (the cursor resumed) takes them by replaying the file's context
//!   lines from its start, under a byte budget (`CodexParser::recover`).
//! * `turn_context` carries the `cwd` of the turn that follows.
//! * A command or a file edit is a `response_item` tool call, in one of the
//!   structured shapes `scan_payload` lists, read from Codex's own protocol types
//!   (`function_call` `exec_command` / `shell`, `local_shell_call`,
//!   `custom_tool_call` `apply_patch`). A patch's edits are its `*** Add File:` /
//!   `*** Update File:` / `*** Delete File:` / `*** Move to:` header lines.
//! * `event_msg`, `compacted`, `world_state`, `inter_agent_communication_metadata`
//!   and every other `response_item` (messages, reasoning, tool outputs, calls to
//!   tools that change nothing) cannot hold a call.
//!
//! # Code mode is parsed, within bounds
//!
//! The Codex SDK's code mode writes a `custom_tool_call` named `exec` whose
//! `input` is a JavaScript program that calls `tools.exec_command(...)` and
//! `tools.apply_patch(...)`. An earlier hand-written reader of that text was wrong
//! both ways (real calls lost to a division it took for a regex, fake ones made of
//! a regex literal), so [`js`] reads the program with a real grammar instead.
//! Straight-line calls with literal arguments become rows exactly as the
//! structured shapes do; every other call, and every program too large, too slow
//! or too deep to read, is counted with a reason and never a row. `js` states the
//! whole contract.
//!
//! Anything else is counted too, never guessed at: a line that is not an envelope
//! of a known `type`, a call to a shell or patch tool in a shape this reader does
//! not know (a `shell_command`, an `exec_command` whose arguments do not parse, a
//! `local_shell_call` of another action). The format moves, and a count of what
//! was not read is what keeps a partial history from reading as a whole one.
//!
//! Like Claude's reader, only the commands and paths an agent executed are
//! extracted; prompts, reasoning and prose are never kept.

use std::borrow::Cow;
use std::path::{Path, PathBuf};

use serde::Deserialize;

use super::source::{Parsed, RecordParser, SourceRoot, SourceRoots, TranscriptSource};
use super::transcript::ToolCall;

mod js;

/// The variable that moves the Codex rollout directory, as
/// `GITPULSE_TRANSCRIPT_ROOT` moves Claude's. It wins over `CODEX_HOME`.
pub(crate) const ROOT_ENV: &str = "GITPULSE_CODEX_TRANSCRIPT_ROOT";

/// The most of one rollout replayed from its start, on a resume, to recover what
/// its `session_meta` and `turn_context` lines said. A rollout resumed past it
/// has its calls counted unread rather than placed by a directory that may be
/// stale; below it, the replay is paid for from the pass's budget
/// ([`super::source::RESUME_PASS_BYTES`]) and deferred, never dropped, when that runs out.
const RESUME_FILE_BYTES: u64 = 128 << 20;

/// The longest single line read on a resume (the `session_meta` line carries the
/// whole system prompt).
const RESUME_LINE_BYTES: u64 = 8 << 20;

pub(super) struct CodexSource;

impl TranscriptSource for CodexSource {
    fn name(&self) -> &'static str {
        "Codex"
    }

    fn actor_id(&self) -> &'static str {
        "codex"
    }

    fn roots(&self) -> SourceRoots {
        if let Some(path) = std::env::var_os(ROOT_ENV).filter(|p| !p.is_empty()) {
            return SourceRoots::one(Some(SourceRoot {
                path: PathBuf::from(path),
                explicit: true,
            }));
        }
        // Codex's own home: `CODEX_HOME`, else `~/.codex`; an empty value is
        // unset (`codex-rs/utils/home-dir/src/lib.rs`). Its sessions are below it.
        let home = std::env::var_os("CODEX_HOME")
            .filter(|p| !p.is_empty())
            .map(PathBuf::from)
            .or_else(|| super::dirs_home().map(|home| home.join(".codex")));
        SourceRoots::one(home.map(|home| SourceRoot {
            path: home.join("sessions"),
            explicit: false,
        }))
    }

    fn legacy_floor(&self) -> bool {
        false
    }

    fn reports_unwalkable_root(&self) -> bool {
        true
    }

    fn optional(&self) -> bool {
        true
    }

    fn open(&self, path: &Path, start: u64, budget: &mut u64) -> Option<Box<dyn RecordParser>> {
        let mut parser = CodexParser::default();
        if start > RESUME_FILE_BYTES {
            // Never replayable: what follows is counted, not placed.
            parser.lost = true;
        } else if start > 0 {
            if start > *budget {
                return None;
            }
            *budget -= start;
            parser.recover(path, start);
        }
        Some(Box::new(parser))
    }

    fn recognises(&self, path: &Path) -> bool {
        first_line_is_session_meta(path)
    }
}

/// Resolves Codex rollout session directories using the same precedence as
/// [`CodexSource::roots`]: `GITPULSE_CODEX_TRANSCRIPT_ROOT` wins over
/// `CODEX_HOME/sessions`, which falls back to `~/.codex/sessions`.
pub(crate) fn codex_session_roots() -> Vec<PathBuf> {
    if let Some(path) = std::env::var_os(ROOT_ENV).filter(|p| !p.is_empty()) {
        return vec![PathBuf::from(path)];
    }
    let home = std::env::var_os("CODEX_HOME")
        .filter(|p| !p.is_empty())
        .map(PathBuf::from)
        .or_else(|| super::dirs_home().map(|home| home.join(".codex")));
    home.into_iter().map(|h| h.join("sessions")).collect()
}

/// Maximum number of directories/files examined when probing Codex rollout
/// transcripts so a corrupted or huge directory tree fails closed as
/// `Transcript::Unknown` instead of hanging or falsely reporting `Absent`.
const MAX_CODEX_PROBE_ENTRIES: usize = 16_384;
/// Maximum recursion depth under `$CODEX_HOME/sessions` (`YYYY/MM/DD/<file>`).
const MAX_CODEX_PROBE_DEPTH: usize = 4;

/// Probes Codex rollout directories (`YYYY/MM/DD/rollout-<time>-<uuid>.jsonl`)
/// for a non-empty transcript belonging to canonical UUID `session_id` whose
/// first line is a valid Codex `session_meta` envelope.
pub(crate) fn search_codex_roots(
    roots: &[PathBuf],
    session_id: &str,
) -> crate::workbench::conversation::Transcript {
    use crate::workbench::conversation::Transcript;

    if roots.is_empty() {
        return Transcript::Unknown("Codex home directory could not be determined.".into());
    }
    let sid = session_id.trim().to_ascii_lowercase();
    let suffix_dash = format!("-{sid}.jsonl");
    let exact_name = format!("{sid}.jsonl");
    let mut visited = 0usize;
    let mut first_error: Option<String> = None;

    for root in roots {
        let mut stack: Vec<(PathBuf, usize)> = vec![(root.clone(), 0)];
        while let Some((dir, depth)) = stack.pop() {
            let entries = match std::fs::read_dir(&dir) {
                Ok(entries) => entries,
                Err(err) if err.kind() == std::io::ErrorKind::NotFound => continue,
                Err(err) => {
                    first_error
                        .get_or_insert_with(|| format!("cannot read {}: {err}", dir.display()));
                    continue;
                }
            };
            for entry in entries {
                visited += 1;
                if visited > MAX_CODEX_PROBE_ENTRIES {
                    first_error.get_or_insert_with(|| {
                        format!(
                            "Codex sessions directory exceeded {MAX_CODEX_PROBE_ENTRIES} entries while probing {sid}"
                        )
                    });
                    return Transcript::Unknown(first_error.unwrap());
                }
                let Ok(entry) = entry else {
                    first_error.get_or_insert_with(|| {
                        format!("could not read entry in {}", dir.display())
                    });
                    continue;
                };
                let ft = match entry.file_type() {
                    Ok(ft) => ft,
                    Err(err) => {
                        first_error.get_or_insert_with(|| {
                            format!("could not inspect entry in {}: {err}", dir.display())
                        });
                        continue;
                    }
                };
                let path = entry.path();
                if ft.is_dir() {
                    if depth < MAX_CODEX_PROBE_DEPTH {
                        stack.push((path, depth + 1));
                    } else {
                        first_error.get_or_insert_with(|| {
                            format!(
                                "Codex sessions directory exceeded max depth {MAX_CODEX_PROBE_DEPTH} at {}",
                                path.display()
                            )
                        });
                    }
                    continue;
                }
                if !ft.is_file() {
                    continue;
                }
                let Some(name) = entry.file_name().to_str().map(str::to_ascii_lowercase) else {
                    continue;
                };
                if name == exact_name || name.ends_with(&suffix_dash) {
                    let meta = match entry.metadata() {
                        Ok(meta) => meta,
                        Err(err) => {
                            first_error.get_or_insert_with(|| {
                                format!("could not stat {}: {err}", path.display())
                            });
                            continue;
                        }
                    };
                    if meta.len() > 0 {
                        match check_first_line_is_session_meta(&path) {
                            Ok(true) => return Transcript::Found,
                            Ok(false) => {}
                            Err(err) => {
                                first_error.get_or_insert_with(|| {
                                    format!("could not read {}: {err}", path.display())
                                });
                            }
                        }
                    }
                }
            }
        }
    }

    if let Some(why) = first_error {
        Transcript::Unknown(why)
    } else {
        Transcript::Absent
    }
}

/// Fallible check for whether `path`'s first non-blank line is a Codex
/// `session_meta` envelope. Distinguishes I/O open/read errors (returned as
/// `Err`) from readable non-Codex files (returned as `Ok(false)`).
fn check_first_line_is_session_meta(path: &Path) -> std::io::Result<bool> {
    use std::io::{BufRead, Read};
    let file = std::fs::File::open(path)?;
    let mut reader = std::io::BufReader::new(file.take(RESUME_LINE_BYTES));
    let mut line = Vec::new();
    // Blank lines first, as the main reader skips them.
    loop {
        line.clear();
        match reader.read_until(b'\n', &mut line)? {
            0 => return Ok(false),
            _ if line.iter().all(u8::is_ascii_whitespace) => continue,
            _ => break,
        }
    }
    let Ok(text) = std::str::from_utf8(&line) else {
        return Ok(false);
    };
    Ok(serde_json::from_str::<Head<'_>>(text)
        .is_ok_and(|head| head.kind.as_deref() == Some("session_meta") && head.payload.is_some()))
}

/// Whether the file's first line is a Codex `session_meta` envelope: the one
/// thing no Claude transcript starts with.
pub(crate) fn first_line_is_session_meta(path: &Path) -> bool {
    check_first_line_is_session_meta(path).unwrap_or(false)
}

/// What a rollout's earlier lines said about the ones after them.
#[derive(Default)]
struct CodexParser {
    thread: String,
    cwd: String,
    version: String,
    /// A resume could not recover the context it needs (the rollout's start was
    /// not read in full), so no call after it can be placed.
    lost: bool,
}

/// The envelope, read without building the payload.
#[derive(Deserialize)]
struct Head<'a> {
    #[serde(borrow, rename = "type")]
    kind: Option<Cow<'a, str>>,
    #[serde(borrow)]
    timestamp: Option<Cow<'a, str>>,
    payload: Option<serde::de::IgnoredAny>,
}

/// Envelope `type`s that cannot hold a tool call.
const INERT: [&str; 4] = [
    "event_msg",
    "compacted",
    "world_state",
    "inter_agent_communication_metadata",
];

/// Payload `type`s of a `response_item` that can be a tool call, matched as the
/// quoted JSON string so the common line is not parsed at all.
const CALL_NEEDLES: [&str; 3] = [
    "\"custom_tool_call\"",
    "\"function_call\"",
    "\"local_shell_call\"",
];

impl RecordParser for CodexParser {
    fn parse(&mut self, line: &str) -> Parsed {
        let Ok(head) = serde_json::from_str::<Head<'_>>(line) else {
            return Parsed::skipped();
        };
        let (Some(kind), Some(_)) = (head.kind.as_deref(), head.payload.as_ref()) else {
            return Parsed::skipped();
        };
        match kind {
            "session_meta" | "turn_context" => {
                if let Some(record) = parse_value(line) {
                    self.note_context(kind, &record["payload"]);
                    return Parsed::nothing();
                }
                Parsed::skipped()
            }
            "response_item" => {
                if !CALL_NEEDLES.iter().any(|needle| line.contains(needle)) {
                    return Parsed::nothing();
                }
                let Some(record) = parse_value(line) else {
                    return Parsed::skipped();
                };
                self.calls_in(&record["payload"], head.timestamp.as_deref())
            }
            "token_usage_record" => {
                let Some(record) = parse_value(line) else {
                    return Parsed::skipped();
                };
                self.usage_in(&record["payload"], head.timestamp.as_deref())
            }
            other if INERT.contains(&other) => Parsed::nothing(),
            _ => Parsed::skipped(),
        }
    }
}

fn parse_value(line: &str) -> Option<serde_json::Value> {
    serde_json::from_str(line).ok()
}

impl CodexParser {
    /// Replays the context lines of the first `start` bytes, which a resumed read
    /// does not see: `session_meta` names the thread, and each `turn_context`
    /// moves the directory, so the one in force at `start` is the last before it.
    ///
    /// A line past [`RESUME_LINE_BYTES`] is skipped as the main reader skips it
    /// (it is a big tool output, counted when first read), unless its head says it
    /// is a context line: then the context is `lost`, as it is when the file
    /// cannot be read up to `start`.
    fn recover(&mut self, path: &Path, start: u64) {
        use std::io::{BufRead, Read};
        let Ok(file) = std::fs::File::open(path) else {
            self.lost = true;
            return;
        };
        let mut reader = std::io::BufReader::new(file.take(start));
        let mut line = Vec::new();
        let mut read = 0u64;
        while read < start {
            line.clear();
            let Ok(n) = reader
                .by_ref()
                .take(RESUME_LINE_BYTES)
                .read_until(b'\n', &mut line)
            else {
                break;
            };
            if n == 0 {
                break;
            }
            read += n as u64;
            if line.last() != Some(&b'\n') && n as u64 >= RESUME_LINE_BYTES {
                let head = &line[..line.len().min(512)];
                let head = String::from_utf8_lossy(head);
                if head.contains("\"session_meta\"") || head.contains("\"turn_context\"") {
                    self.lost = true;
                    return;
                }
                // Skip the rest of the line without keeping it.
                let mut rest = Vec::new();
                loop {
                    rest.clear();
                    let Ok(m) = reader.by_ref().take(1 << 20).read_until(b'\n', &mut rest) else {
                        break;
                    };
                    read += m as u64;
                    if m == 0 || rest.last() == Some(&b'\n') {
                        break;
                    }
                }
                continue;
            }
            let Ok(text) = std::str::from_utf8(&line) else {
                continue;
            };
            if text.contains("\"session_meta\"") || text.contains("\"turn_context\"") {
                self.parse(text.trim_end_matches(['\n', '\r']));
            }
        }
        self.lost = self.lost || read < start;
    }

    fn note_context(&mut self, kind: &str, payload: &serde_json::Value) {
        if kind == "session_meta" {
            let thread = payload["id"]
                .as_str()
                .or_else(|| payload["session_id"].as_str());
            if let Some(thread) = thread {
                self.thread = thread.to_string();
            }
            if let Some(version) = payload["cli_version"].as_str() {
                self.version = version.to_string();
            }
        }
        if let Some(cwd) = payload["cwd"].as_str() {
            self.cwd = cwd.to_string();
        }
    }

    /// One model response's token counts, from a `token_usage_record` envelope.
    ///
    /// Codex writes one per response, with the response's own `usage` beside the
    /// turn's and the thread's running totals; the `event_msg` `token_count`
    /// that follows each repeats the same counts and is not read, so a response
    /// is counted once. Only the numbers are taken. Codex's `input_tokens`
    /// includes the cached tokens, so the cached ones are taken out of `input`
    /// and reported as `cache_read`, which is how Claude's counts are shaped.
    /// A record that cannot be placed (no response id, thread, directory or
    /// time, or counts that are not numbers) is counted unread, not guessed at.
    fn usage_in(&self, payload: &serde_json::Value, timestamp: Option<&str>) -> Parsed {
        let usage = &payload["usage"];
        let count = |key: &str| usage[key].as_u64();
        let response = payload["response_id"].as_str().filter(|id| !id.is_empty());
        let (Some(input), Some(output), Some(response), Some(ts_utc)) = (
            count("input_tokens"),
            count("output_tokens"),
            response,
            timestamp.filter(|ts| !ts.is_empty()),
        ) else {
            return Parsed::skipped();
        };
        if self.thread.is_empty() || self.cwd.is_empty() || self.lost {
            return Parsed::skipped();
        }
        let cached = count("cached_input_tokens").unwrap_or(0);
        Parsed {
            calls: vec![ToolCall {
                session_id: self.thread.clone(),
                ts_utc: ts_utc.to_string(),
                version: self.version.clone(),
                cwd: self.cwd.clone(),
                tool: super::transcript::USAGE_TOOL.to_string(),
                message_id: Some(response.to_string()),
                usage: Some(super::transcript::TokenUsage {
                    input: input.saturating_sub(cached),
                    output,
                    cache_read: cached,
                    cache_creation: count("cache_write_input_tokens").unwrap_or(0),
                }),
                ..ToolCall::default()
            }],
            skipped: 0,
        }
    }

    fn calls_in(&self, payload: &serde_json::Value, timestamp: Option<&str>) -> Parsed {
        let Some(found) = scan_payload(payload) else {
            return Parsed::nothing();
        };
        if found.commands.is_empty() && found.patched.is_empty() && found.unread == 0 {
            return Parsed::nothing();
        }
        let mut parsed = Parsed {
            calls: Vec::new(),
            skipped: i64::try_from(found.unread).unwrap_or(i64::MAX),
        };
        let (Some(ts_utc), false, false) = (
            timestamp.filter(|ts| !ts.is_empty()),
            self.thread.is_empty() || self.lost,
            self.cwd.is_empty() || self.lost,
        ) else {
            // Without a time, a thread or a directory a call cannot be placed:
            // counted, as a Claude record without them is.
            parsed.skipped +=
                i64::try_from(found.commands.len() + found.patched.len()).unwrap_or(i64::MAX);
            return parsed;
        };
        let call =
            |tool: &str, cwd: &str, file_path: Option<String>, command: Option<String>| ToolCall {
                session_id: self.thread.clone(),
                ts_utc: ts_utc.to_string(),
                version: self.version.clone(),
                cwd: cwd.to_string(),
                git_branch: None,
                tool: tool.to_string(),
                file_path,
                command,
                ..ToolCall::default()
            };
        for command in found.commands {
            // A relative workdir is relative to the turn's directory.
            let cwd = match command.workdir {
                Some(dir) if super::transcript::is_absolute_text(&dir) => dir,
                Some(dir) => format!("{}/{dir}", self.cwd.trim_end_matches('/')),
                None => self.cwd.clone(),
            };
            parsed
                .calls
                .push(call("Bash", &cwd, None, Some(command.cmd)));
        }
        for path in found.patched {
            let absolute = if super::transcript::is_absolute_text(&path) {
                path
            } else {
                format!("{}/{path}", self.cwd.trim_end_matches('/'))
            };
            parsed
                .calls
                .push(call("Edit", &self.cwd, Some(absolute), None));
        }
        parsed
    }
}

/// What a tool-call payload of a `response_item` holds; `None` for one that
/// cannot change anything.
///
/// The shapes are Codex's own (`codex-rs/protocol/src/models.rs`):
/// * `function_call` `exec_command`, `arguments` a JSON string
///   `{cmd, workdir?}` (`core/src/tools/handlers/unified_exec`, `shell_spec.rs`);
/// * `function_call` `shell`, `arguments` `{command: [argv], workdir?}`
///   (`ShellToolCallParams`);
/// * `local_shell_call`, `action` `{type: "exec", command: [argv],
///   working_directory?}` (`LocalShellExecAction`);
/// * `custom_tool_call` `apply_patch`, `input` the raw patch text
///   (`core/src/tools/handlers/apply_patch.rs`);
/// * `custom_tool_call` `exec`, code mode, `input` JavaScript: the calls [`js`]
///   reads, and one counted skip for each it cannot.
///
/// A call to a shell or patch tool in any other shape (or one of these that does
/// not parse) is counted unread. A call to a tool that changes nothing is not.
fn scan_payload(payload: &serde_json::Value) -> Option<Scanned> {
    let kind = payload["type"].as_str().unwrap_or_default();
    let name = payload["name"].as_str().unwrap_or_default();
    let unread = || Scanned {
        unread: 1,
        ..Scanned::default()
    };
    let one = |command: Option<Command>| match command {
        Some(command) => Scanned {
            commands: vec![command],
            ..Scanned::default()
        },
        None => unread(),
    };
    match (kind, name) {
        ("custom_tool_call", "exec") => Some(match payload["input"].as_str() {
            Some(input) => {
                let program = js::scan(input, &js::LIMITS);
                for reason in &program.skips {
                    log::debug!("codex rollout: {reason}");
                }
                Scanned {
                    commands: program.commands,
                    patched: program.patched,
                    unread: program.skips.len(),
                }
            }
            None => unread(),
        }),
        ("custom_tool_call", "apply_patch") => Some(match payload["input"].as_str() {
            Some(input) => {
                let patched = patch_paths(input);
                let unread = usize::from(patched.is_empty());
                Scanned {
                    patched,
                    unread,
                    ..Scanned::default()
                }
            }
            None => unread(),
        }),
        ("function_call", "exec_command") => {
            let args = arguments(payload);
            let cmd = args.as_ref().and_then(|a| a["cmd"].as_str());
            Some(one(cmd.map(|cmd| Command {
                cmd: cmd.to_string(),
                workdir: args.as_ref().and_then(|a| text(&a["workdir"])),
            })))
        }
        ("function_call", "shell") => {
            let args = arguments(payload);
            let argv = args.as_ref().and_then(|a| argv(&a["command"]));
            Some(one(argv.map(|argv| Command {
                cmd: argv,
                workdir: args.as_ref().and_then(|a| text(&a["workdir"])),
            })))
        }
        ("local_shell_call", _) => {
            let action = &payload["action"];
            let exec = action["type"].as_str() == Some("exec");
            let argv = exec.then(|| argv(&action["command"])).flatten();
            Some(one(argv.map(|argv| Command {
                cmd: argv,
                workdir: text(&action["working_directory"]),
            })))
        }
        ("custom_tool_call" | "function_call", _)
            if ["exec_command", "shell", "apply_patch"]
                .iter()
                .any(|tool| name.contains(tool)) =>
        {
            Some(unread())
        }
        _ => None,
    }
}

/// The JSON a `function_call` carries in its `arguments` string.
fn arguments(payload: &serde_json::Value) -> Option<serde_json::Value> {
    serde_json::from_str(payload["arguments"].as_str()?).ok()
}

fn text(value: &serde_json::Value) -> Option<String> {
    value.as_str().filter(|s| !s.is_empty()).map(str::to_string)
}

/// An argv as the command line it ran: the script of a `bash -lc <script>`
/// style wrapper, otherwise the words joined by spaces. `None` unless it is a
/// non-empty array of strings.
fn argv(value: &serde_json::Value) -> Option<String> {
    let words: Vec<&str> = value
        .as_array()?
        .iter()
        .map(serde_json::Value::as_str)
        .collect::<Option<_>>()?;
    match words.as_slice() {
        [] => None,
        [_, flag, script] if matches!(*flag, "-c" | "-lc") => Some((*script).to_string()),
        words => Some(words.join(" ")),
    }
}

/// What one tool-call payload holds.
#[derive(Default)]
struct Scanned {
    commands: Vec<Command>,
    /// Paths named by patch headers, as written.
    patched: Vec<String>,
    /// Calls this build did not read, each counted once in `skipped_lines`.
    unread: usize,
}

#[derive(Debug)]
struct Command {
    cmd: String,
    workdir: Option<String>,
}

/// The files a freeform patch names: its `*** Add File:` / `*** Update File:` /
/// `*** Delete File:` / `*** Move to:` header lines.
fn patch_paths(input: &str) -> Vec<String> {
    const HEADERS: [&str; 4] = [
        "*** Add File: ",
        "*** Update File: ",
        "*** Delete File: ",
        "*** Move to: ",
    ];
    input
        .split('\n')
        .filter_map(|line| {
            // Column 0: an indented ` *** Update File:` is a context line of the
            // patch (a line that already held those words), and `+*** …` an
            // added one.
            let rest = HEADERS.iter().find_map(|h| line.strip_prefix(h))?;
            let path = rest.trim();
            (!path.is_empty()).then(|| path.to_string())
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn patch_headers_are_the_lines_that_start_with_them() {
        let patch = "*** Begin Patch\n*** Add File: a.rs\n+x\n*** Update File: /abs/b.rs\n*** Move to: c.rs\n *** Update File: context.rs\n+*** Add File: text.rs\n*** End Patch";
        assert_eq!(patch_paths(patch), vec!["a.rs", "/abs/b.rs", "c.rs"]);
    }

    fn exec_scanned(input: &str) -> Scanned {
        scan_payload(&serde_json::json!({
            "type": "custom_tool_call", "name": "exec", "input": input
        }))
        .unwrap()
    }

    #[test]
    fn a_code_mode_exec_yields_its_straight_line_literal_calls() {
        let scanned = exec_scanned(
            "await tools.exec_command({cmd:'ls', workdir:'sub'}); await tools.exec_command({cmd:'pwd'})",
        );
        let cmds: Vec<_> = scanned
            .commands
            .iter()
            .map(|c| (c.cmd.as_str(), c.workdir.as_deref()))
            .collect();
        assert_eq!(cmds, vec![("ls", Some("sub")), ("pwd", None)]);
        assert_eq!(scanned.unread, 0);
    }

    #[test]
    fn a_code_mode_exec_that_is_not_text_is_one_counted_skip() {
        let payload = serde_json::json!({"type": "custom_tool_call", "name": "exec", "input": 7});
        assert_eq!(scan_payload(&payload).unwrap().unread, 1);
    }

    const META: &str = r#"{"timestamp":"2026-09-01T12:00:00.000Z","type":"session_meta","payload":{"id":"T1","cwd":"/repo","cli_version":"0.149.1"}}"#;

    fn token_record(response: &str, usage: &str) -> String {
        format!(
            r#"{{"timestamp":"2026-09-01T12:00:05.000Z","ordinal":5,"type":"token_usage_record","payload":{{"thread_id":"T1","response_id":"{response}","usage":{usage}}}}}"#
        )
    }

    const USAGE: &str = r#"{"input_tokens":28589,"cached_input_tokens":5888,"cache_write_input_tokens":3,"output_tokens":1259,"reasoning_output_tokens":86,"total_tokens":29848}"#;

    fn started() -> CodexParser {
        let mut parser = CodexParser::default();
        assert!(parser.parse(META).calls.is_empty());
        parser
    }

    #[test]
    fn a_response_is_one_usage_row_shaped_like_claudes_counts() {
        let parsed = started().parse(&token_record("resp_1", USAGE));
        assert_eq!(parsed.skipped, 0);
        assert_eq!(parsed.calls.len(), 1);
        let call = &parsed.calls[0];
        assert_eq!(call.action(), "session.usage");
        assert_eq!(call.session_id, "T1");
        assert_eq!(call.cwd, "/repo");
        assert_eq!(call.message_id.as_deref(), Some("resp_1"));
        // Codex's input includes the cached tokens; they are reported apart.
        assert_eq!(
            call.usage,
            Some(super::super::transcript::TokenUsage {
                input: 28589 - 5888,
                output: 1259,
                cache_read: 5888,
                cache_creation: 3,
            })
        );
    }

    #[test]
    fn the_event_that_repeats_a_responses_counts_is_not_counted_again() {
        let repeat = r#"{"timestamp":"2026-09-01T12:00:05.000Z","ordinal":6,"type":"event_msg","payload":{"type":"token_count","info":{"total_token_usage":{"input_tokens":28589,"output_tokens":1259},"last_token_usage":{"input_tokens":28589,"output_tokens":1259}}}}"#;
        let parsed = started().parse(repeat);
        assert!(parsed.calls.is_empty());
        assert_eq!(parsed.skipped, 0);
    }

    #[test]
    fn a_usage_record_that_cannot_be_placed_or_read_is_counted_and_never_guessed() {
        // Before any session_meta: no thread or directory to place it by.
        let unplaced = CodexParser::default().parse(&token_record("resp_1", USAGE));
        assert!(unplaced.calls.is_empty());
        assert_eq!(unplaced.skipped, 1);
        let mut parser = started();
        for bad in [
            token_record("resp_1", r#"{"input_tokens":"many","output_tokens":1}"#),
            token_record("resp_1", r#"{"output_tokens":1}"#),
            token_record("", USAGE),
        ] {
            let parsed = parser.parse(&bad);
            assert!(parsed.calls.is_empty(), "{bad}");
            assert_eq!(parsed.skipped, 1, "{bad}");
        }
    }

    #[test]
    fn search_codex_roots_returns_unknown_when_depth_limit_truncates_search() {
        use crate::workbench::conversation::Transcript;

        let dir = tempfile::tempdir().unwrap();
        let sid = "6f0a6d1e-1111-4222-8333-444455556677";
        // depth 0: root, 1: a, 2: b, 3: c, 4: d, 5: e (truncated at MAX_CODEX_PROBE_DEPTH = 4)
        let deep = dir.path().join("a").join("b").join("c").join("d").join("e");
        std::fs::create_dir_all(&deep).unwrap();
        std::fs::write(deep.join(format!("{sid}.jsonl")), format!("{META}\n")).unwrap();

        let result = search_codex_roots(&[dir.path().to_path_buf()], sid);
        assert!(
            matches!(result, Transcript::Unknown(ref msg) if msg.contains("max depth")),
            "expected Unknown on depth truncation, got {result:?}"
        );

        // If a valid matching rollout exists within the depth bound, it still returns Found.
        let shallow = dir.path().join("2026").join("12").join("11");
        std::fs::create_dir_all(&shallow).unwrap();
        std::fs::write(
            shallow.join(format!("rollout-2026-12-11-{sid}.jsonl")),
            format!("{META}\n"),
        )
        .unwrap();
        assert_eq!(
            search_codex_roots(&[dir.path().to_path_buf()], sid),
            Transcript::Found
        );
    }

    #[test]
    fn search_codex_roots_treats_readable_non_codex_file_as_absent() {
        use crate::workbench::conversation::Transcript;

        let dir = tempfile::tempdir().unwrap();
        let sid = "6f0a6d1e-1111-4222-8333-444455556688";
        let day = dir.path().join("2026").join("12").join("11");
        std::fs::create_dir_all(&day).unwrap();
        std::fs::write(day.join(format!("{sid}.jsonl")), r#"{"type":"other"}"#).unwrap();

        assert_eq!(
            search_codex_roots(&[dir.path().to_path_buf()], sid),
            Transcript::Absent
        );
    }

    #[cfg(unix)]
    #[test]
    fn search_codex_roots_returns_unknown_when_matching_file_is_unreadable() {
        use crate::workbench::conversation::Transcript;
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::tempdir().unwrap();
        let sid = "6f0a6d1e-1111-4222-8333-444455556699";
        let day = dir.path().join("2026").join("12").join("11");
        std::fs::create_dir_all(&day).unwrap();
        let file = day.join(format!("{sid}.jsonl"));
        std::fs::write(&file, format!("{META}\n")).unwrap();
        std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o000)).unwrap();

        let result = search_codex_roots(&[dir.path().to_path_buf()], sid);
        // Restore permissions so tempdir cleanup succeeds reliably.
        let _ = std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o644));

        // Root user in some containers bypasses 0o000; only assert Unknown when read actually failed.
        if std::fs::File::open(&file).is_ok() {
            // If running as non-root, the probe saw EACCES and must fail closed as Unknown.
            if nix_euid_is_nonzero() {
                assert!(
                    matches!(result, Transcript::Unknown(ref msg) if msg.contains("could not read")),
                    "expected Unknown on unreadable rollout, got {result:?}"
                );
            }
        }
    }

    #[cfg(unix)]
    fn nix_euid_is_nonzero() -> bool {
        // Avoid adding a libc/nix dependency: check /proc/self/status Uid line on Linux,
        // defaulting to true on other Unix platforms.
        std::fs::read_to_string("/proc/self/status")
            .ok()
            .and_then(|s| {
                s.lines()
                    .find(|l| l.starts_with("Uid:"))
                    .and_then(|l| l.split_whitespace().nth(2))
                    .map(|euid| euid != "0")
            })
            .unwrap_or(true)
    }
}
