// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! What Waylode's own checks say of a permission request from an agent that
//! runs no hook of ours.
//!
//! A Claude thread is started with the command gate, which has judged a command
//! before the request reaches the person. Codex and ACP have no such step, so
//! their requests are judged here, by the hooks' own code
//! ([`crate::hooks::judge_command_for_approval`]): the same line gets the same
//! answer whichever agent asks. Nothing here runs for a Claude thread.
//!
//! Only what the agent said it will do is judged, never a title or a summary: a
//! request that names no command and no file is reported as unchecked.

use crate::hooks::{judge_command_for_approval, judge_write_for_approval, ApprovalVerdict};
use serde_json::Value;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

/// When the files of one request stop being judged; the rest are named as
/// unchecked. One file's own wait is bounded by the hooks.
const FILES_BUDGET: Duration = Duration::from_secs(10);

/// What a request asks to do, as far as it says.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Asked {
    Command(String),
    Files(Vec<String>),
    /// An editing request that also names a command line: both are judged.
    Both {
        command: String,
        files: Vec<String>,
    },
    /// Part of the request could not be read. What could is judged, for a
    /// refusal only.
    Partly {
        lines: Vec<String>,
        files: Vec<String>,
    },
    /// A file the edit is for is not named readably. What is named is judged
    /// for a refusal only.
    Unnamed(Box<Asked>),
    /// A second command line the request names, judged beside the rest.
    Also(String, Box<Asked>),
    /// Why there is nothing to judge.
    Unreadable(&'static str),
}

/// All a request asks for, when it was read whole.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Plain {
    Command(String),
    Files(Vec<String>),
}

/// `None` for a request that asks for more than one of these, or that was read
/// only in part.
pub(crate) fn plain(tool: &str, input: &Value) -> Option<Plain> {
    match asked(tool, input) {
        Asked::Command(line) => Some(Plain::Command(line)),
        Asked::Files(files) => Some(Plain::Files(files)),
        _ => None,
    }
}

/// Judges one request by a local agent working in `root`. Blocks for as long as
/// the hooks' budgets allow.
pub(crate) fn judge(root: &str, tool: &str, input: &Value) -> ApprovalVerdict {
    // Where the agent says it will run, when it says.
    let cwd = [Some(input), input.get("raw_input")]
        .into_iter()
        .flatten()
        .find_map(|from| from.get("cwd").and_then(Value::as_str))
        .map_or_else(|| PathBuf::from(root), |cwd| Path::new(root).join(cwd));
    answer(
        asked(tool, input),
        &|line| judge_where_it_runs(root, &cwd, |dir| judge_command_for_approval(dir, line)),
        &|files| judge_named_files(root, &cwd, files),
    )
}

/// What `asked` comes to, under the judge of a command line and of the files.
fn answer(
    asked: Asked,
    command: &dyn Fn(&str) -> ApprovalVerdict,
    files: &dyn Fn(&[String]) -> ApprovalVerdict,
) -> ApprovalVerdict {
    answer_with_policy(
        asked,
        command,
        files,
        crate::tool_config::command_gate_fail_closed(),
    )
}

/// [`answer`] parameterized on `fail_closed` so callers and unit tests can
/// exercise strict fail-closed handling of unreadable payloads deterministically.
fn answer_with_policy(
    asked: Asked,
    command: &dyn Fn(&str) -> ApprovalVerdict,
    files: &dyn Fn(&[String]) -> ApprovalVerdict,
    fail_closed: bool,
) -> ApprovalVerdict {
    match asked {
        Asked::Command(line) => command(&line),
        Asked::Files(named) => files(&named),
        Asked::Both {
            command: line,
            files: named,
        } => combined(Vec::new(), [command(&line), files(&named)]),
        Asked::Partly {
            lines,
            files: named,
        } => {
            let mut verdicts: Vec<ApprovalVerdict> =
                lines.iter().map(|line| command(line)).collect();
            if !named.is_empty() {
                verdicts.push(files(&named));
            }
            never_passed(verdicts)
        }
        Asked::Unnamed(rest) => combined(
            vec![UNNAMED_FILES.to_owned()],
            [answer_with_policy(*rest, command, files, fail_closed)],
        ),
        Asked::Also(line, rest) => combined(
            Vec::new(),
            [
                command(&line),
                answer_with_policy(*rest, command, files, fail_closed),
            ],
        ),
        Asked::Unreadable(why) if fail_closed => ApprovalVerdict::Refused(why.to_owned()),
        Asked::Unreadable(why) => ApprovalVerdict::Noted(why.to_owned()),
    }
}

/// Judged for the thread's own checkout, wherever the files are.
fn judge_named_files(root: &str, cwd: &Path, files: &[String]) -> ApprovalVerdict {
    let started = Instant::now();
    judge_files(files, |file| {
        (started.elapsed() < FILES_BUDGET).then(|| judge_write_for_approval(root, &cwd.join(file)))
    })
}

/// One answer for several judgements: a refusal of any stands, else `notes`
/// and everything noted, each once.
fn combined(
    mut notes: Vec<String>,
    verdicts: impl IntoIterator<Item = ApprovalVerdict>,
) -> ApprovalVerdict {
    for verdict in verdicts {
        match verdict {
            refused @ ApprovalVerdict::Refused(_) => return refused,
            ApprovalVerdict::Noted(note) => {
                if !notes.contains(&note) {
                    notes.push(note);
                }
            }
            ApprovalVerdict::Passed => {}
        }
    }
    if notes.is_empty() {
        ApprovalVerdict::Passed
    } else {
        ApprovalVerdict::Noted(notes.join("\n"))
    }
}

/// The answer for a request that was not read whole: a refusal of what was
/// read stands, and nothing else reads as passed.
fn never_passed(verdicts: Vec<ApprovalVerdict>) -> ApprovalVerdict {
    combined(vec![UNREAD_ARGUMENTS.to_owned()], verdicts)
}

const UNNAMED_FILES: &str = "The agent did not name the files it wants to change, so Waylode \
                             could not check them.";

const UNREAD_ARGUMENTS: &str = "The agent gave this command's arguments in a form Waylode cannot \
                                read in full, so Waylode could not check all of it.";

/// Judges a command where it will run. One the agent says will run outside the
/// thread's checkout is also judged in it, so that naming another folder does
/// not leave a bound task's scope behind.
fn judge_where_it_runs(
    root: &str,
    cwd: &Path,
    judge: impl Fn(&str) -> ApprovalVerdict,
) -> ApprovalVerdict {
    let verdict = judge(&cwd.to_string_lossy());
    let inside = match (std::fs::canonicalize(root), std::fs::canonicalize(cwd)) {
        (Ok(root), Ok(cwd)) => cwd.starts_with(root),
        _ => cwd == Path::new(root),
    };
    if inside || matches!(verdict, ApprovalVerdict::Refused(_)) {
        return verdict;
    }
    match judge(root) {
        refused @ ApprovalVerdict::Refused(_) => refused,
        _ => verdict,
    }
}

/// One answer for every file: the first refusal, else what was noted of any.
/// `judge` answers `None` once it is out of time.
fn judge_files(
    files: &[String],
    mut judge: impl FnMut(&str) -> Option<ApprovalVerdict>,
) -> ApprovalVerdict {
    let mut notes: Vec<String> = Vec::new();
    for (at, file) in files.iter().enumerate() {
        match judge(file) {
            Some(ApprovalVerdict::Passed) => {}
            Some(ApprovalVerdict::Noted(note)) => notes.push(note),
            Some(refused @ ApprovalVerdict::Refused(_)) => return refused,
            None => {
                notes.push(format!(
                    "{} of its {} files were not checked in time.",
                    files.len() - at,
                    files.len()
                ));
                break;
            }
        }
    }
    if notes.is_empty() {
        ApprovalVerdict::Passed
    } else {
        ApprovalVerdict::Noted(notes.join("\n"))
    }
}

/// The names a request may give a command's arguments under, apart from the
/// command itself.
const ARGUMENT_KEYS: [&str; 3] = ["args", "argv", "arguments"];

/// What a request says it would run.
struct Named {
    /// Every line that can be read out of it, the fullest reading included.
    lines: Vec<String>,
    /// The one line is all of it.
    whole: bool,
    /// The command field is one word and no arguments came with it.
    action: bool,
    /// Other command lines the request names.
    others: Vec<String>,
}

/// `None` when a request names no command. A program and its `args` list are
/// one line, read whole. Arguments given any other way are not guessed at: the
/// command and each reading of them are kept, to be judged for a refusal.
fn named_command(input: &Value) -> Option<Named> {
    let raw = input.get("raw_input");
    let mut found = [(Some(input), "command"), (raw, "command"), (raw, "cmd")]
        .into_iter()
        .filter_map(|(from, key)| {
            let from = from?;
            let value = from.get(key)?;
            Some((from, value, command_line(value)?))
        });
    let (from, value, line) = found.next()?;
    let unread = [Some(input), raw]
        .into_iter()
        .flatten()
        .flat_map(|from| {
            ["command", "cmd"]
                .into_iter()
                .filter_map(move |key| from.get(key))
        })
        .any(|given| {
            !(given.is_null()
                || given.as_str().is_some_and(|t| t.trim().is_empty())
                || given.as_array().is_some_and(Vec::is_empty)
                || command_line(given).is_some())
        });
    let mut others: Vec<String> = Vec::new();
    for (_, _, other) in found {
        if other != line && !others.contains(&other) {
            others.push(other);
        }
    }
    let apart: Vec<(&Value, &str, &Value)> = [Some(input), raw]
        .into_iter()
        .flatten()
        .flat_map(|holder| {
            ARGUMENT_KEYS.iter().filter_map(move |key| {
                let given = holder.get(*key)?;
                let none = given.is_null() || given.as_array().is_some_and(Vec::is_empty);
                (!none).then_some((holder, *key, given))
            })
        })
        .collect();
    // The program, when it is one word: a line with spaces in it could be a
    // path or a command with arguments of its own.
    let program = value
        .as_str()
        .map(str::trim)
        .filter(|program| !program.contains(char::is_whitespace));
    let action = apart.is_empty() && program.is_some();
    if apart.is_empty() {
        return Some(Named {
            lines: vec![line],
            whole: !unread,
            action,
            others,
        });
    }
    let joined = |list: &[&str]| -> Option<String> {
        match program {
            Some(program) => {
                let argv = std::iter::once(&program)
                    .chain(list)
                    .map(|word| Value::from(*word));
                command_line(&Value::Array(argv.collect()))
            }
            None => (!list.is_empty())
                .then(|| format!("{line} {}", crate::harness::policy::render_command(list))),
        }
    };
    if let [(holder, "args", Value::Array(list))] = apart.as_slice() {
        let words: Option<Vec<&str>> = list.iter().map(Value::as_str).collect();
        if let Some(words) = words.filter(|_| std::ptr::eq(*holder, from) && program.is_some()) {
            return Some(Named {
                lines: joined(&words).into_iter().collect(),
                whole: !unread,
                action,
                others,
            });
        }
    }
    let mut lines = vec![line.clone()];
    for (_, _, given) in apart {
        let reading = match given {
            Value::Array(list) => {
                joined(&list.iter().filter_map(Value::as_str).collect::<Vec<_>>())
            }
            Value::String(rest) => Some(format!("{line} {rest}")),
            _ => None,
        };
        if let Some(reading) = reading.filter(|reading| !lines.contains(reading)) {
            lines.push(reading);
        }
    }
    Some(Named {
        lines,
        whole: false,
        action,
        others,
    })
}

fn asked(tool: &str, input: &Value) -> Asked {
    let (files, missed) = match tool {
        "Edit" => files_named(input),
        _ => (Vec::new(), false),
    };
    let mut named = named_command(input);
    let others = named
        .as_mut()
        .map_or_else(Vec::new, |named| std::mem::take(&mut named.others));
    let mut asked = first_asked(tool, input, files, named);
    if missed {
        asked = Asked::Unnamed(Box::new(asked));
    }
    for line in others {
        asked = Asked::Also(line, Box::new(asked));
    }
    asked
}

/// Whether a request has something under a command's or its arguments' names.
fn says_a_command(input: &Value) -> bool {
    [Some(input), input.get("raw_input")]
        .into_iter()
        .flatten()
        .flat_map(|from| {
            ["command", "cmd"]
                .into_iter()
                .chain(ARGUMENT_KEYS)
                .filter_map(move |key| from.get(key))
        })
        .any(|given| {
            !(given.is_null()
                || given.as_str().is_some_and(|text| text.trim().is_empty())
                || given.as_array().is_some_and(Vec::is_empty))
        })
}

fn first_asked(tool: &str, input: &Value, files: Vec<String>, named: Option<Named>) -> Asked {
    if let Some(Named {
        mut lines,
        whole,
        action,
        ..
    }) = named
    {
        // An editing tool can call its action `command` (`str_replace`). That
        // is a single word with no arguments, and the files say what it does.
        // Anything more may be a program (`rm`), so it is judged too.
        if !files.is_empty() && action {
            lines.clear();
        }
        if !whole {
            return Asked::Partly { lines, files };
        }
        if let Some(command) = lines.pop() {
            return match files.is_empty() {
                false => Asked::Both { command, files },
                true if tool == "Edit" && action => {
                    Asked::Unnamed(Box::new(Asked::Command(command)))
                }
                true => Asked::Command(command),
            };
        }
    } else if !files.is_empty() && says_a_command(input) {
        return Asked::Partly {
            lines: Vec::new(),
            files,
        };
    }
    match tool {
        "Bash" => Asked::Unreadable(
            "The agent did not say which command it wants to run, so Waylode could not check it.",
        ),
        "Edit" => {
            if files.is_empty() {
                Asked::Unreadable(UNNAMED_FILES)
            } else {
                Asked::Files(files)
            }
        }
        _ => Asked::Unreadable("Waylode has no check for this kind of request."),
    }
}

/// The line a shell would run, from a string or an argument list. A shell
/// started only to run one script is judged by the script, as the same command
/// is when Claude Code sends it.
fn command_line(value: &Value) -> Option<String> {
    if let Some(line) = value.as_str() {
        let line = line.trim();
        return (!line.is_empty()).then(|| shell_script(line).unwrap_or_else(|| line.to_owned()));
    }
    let argv: Vec<&str> = value
        .as_array()?
        .iter()
        .map(Value::as_str)
        .collect::<Option<_>>()?;
    match argv.as_slice() {
        [] => None,
        [shell, "-c" | "-lc", script] if is_system_shell(shell) => Some((*script).to_owned()),
        argv => Some(crate::harness::policy::render_command(argv)),
    }
}

/// `git status` out of `/bin/zsh -lc 'git status'`, which is how Codex spells a
/// command. `None` for anything else, including a script this cannot read as
/// exactly one quoted word; the whole line is then judged.
fn shell_script(line: &str) -> Option<String> {
    // Spaces only: a line break here would end the command.
    let (shell, rest) = line.split_once(' ')?;
    let (flag, word) = rest.trim_start_matches(' ').split_once(' ')?;
    let word = word.trim_start_matches(' ');
    if !is_system_shell(shell) || !matches!(flag, "-c" | "-lc") {
        return None;
    }
    one_shell_word(word)
}

/// A shell by a bare name or from a system folder. One at any other path could
/// be a program of that name, and its script says nothing about what it does.
fn is_system_shell(program: &str) -> bool {
    let name = [
        "/bin/",
        "/usr/bin/",
        "/usr/local/bin/",
        "/opt/homebrew/bin/",
    ]
    .iter()
    .find_map(|dir| program.strip_prefix(dir))
    .unwrap_or(program);
    matches!(name, "sh" | "bash" | "zsh")
}

/// The value of `text` when all of it is one POSIX shell word with nothing in
/// it a shell would expand.
fn one_shell_word(text: &str) -> Option<String> {
    let mut out = String::new();
    let mut chars = text.chars();
    while let Some(c) = chars.next() {
        match c {
            '\'' => loop {
                match chars.next()? {
                    '\'' => break,
                    inside => out.push(inside),
                }
            },
            '"' => loop {
                match chars.next()? {
                    '"' => break,
                    '$' | '`' => return None,
                    '\\' => match chars.next()? {
                        escaped @ ('"' | '\\' | '$' | '`') => out.push(escaped),
                        '\n' => {}
                        other => out.extend(['\\', other]),
                    },
                    inside => out.push(inside),
                }
            },
            '\\' => match chars.next()? {
                '\n' => {}
                escaped => out.push(escaped),
            },
            c if c.is_ascii_alphanumeric()
                || matches!(c, '-' | '_' | '.' | '/' | '=' | ':' | '@' | '+' | ',') =>
            {
                out.push(c)
            }
            _ => return None,
        }
    }
    (!out.trim().is_empty()).then_some(out)
}

/// Every file an edit names: its own fields, the changes it lists (an array of
/// entries, or an object keyed by path), and the places ACP says it touches.
/// The flag says a file is named in a form that cannot be read.
fn files_named(input: &Value) -> (Vec<String>, bool) {
    const PATH_KEYS: [&str; 6] = [
        "file_path",
        "filePath",
        "path",
        "abs_path",
        "notebook_path",
        "new_path",
    ];
    let mut missed = false;
    let mut files: Vec<String> = Vec::new();
    let mut add = |path: &str| {
        if !path.trim().is_empty() && !files.iter().any(|known| known == path) {
            files.push(path.to_owned());
        }
    };
    for from in [Some(input), input.get("raw_input")].into_iter().flatten() {
        let mut entries: Vec<&Value> = vec![from];
        for listed in [from.get("changes"), from.get("locations")] {
            match listed {
                Some(Value::Array(list)) => entries.extend(list),
                Some(Value::Object(by_path)) => by_path.keys().for_each(|path| add(path)),
                _ => {}
            }
        }
        for entry in entries {
            missed |= !entry.is_object() && !entry.is_null();
            for key in PATH_KEYS {
                match entry.get(key) {
                    Some(Value::String(path)) => add(path),
                    Some(Value::Null) | None => {}
                    Some(_) => missed = true,
                }
            }
        }
    }
    (files, missed)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn command(input: Value) -> Option<String> {
        match asked("Bash", &input) {
            Asked::Command(line) => Some(line),
            _ => None,
        }
    }

    #[test]
    fn the_command_judged_is_the_one_the_agent_will_run() {
        for (input, line) in [
            (json!({"command": "git push --force"}), "git push --force"),
            (
                json!({"command": ["git", "commit", "-m", "a; b"]}),
                "git commit -m 'a; b'",
            ),
            (
                json!({"command": ["bash", "-lc", "git push --force"]}),
                "git push --force",
            ),
            (
                json!({"command": "/bin/zsh -lc 'git push --force'"}),
                "git push --force",
            ),
            (
                json!({"command": "/bin/bash   -lc   'git push --force'"}),
                "git push --force",
            ),
            (
                json!({"command": "/bin/bash -lc \"echo 'a b' && ls\""}),
                "echo 'a b' && ls",
            ),
            (json!({"raw_input": {"command": "make all"}}), "make all"),
            (json!({"raw_input": {"cmd": ["make", "all"]}}), "make all"),
        ] {
            assert_eq!(command(input.clone()).as_deref(), Some(line), "{input}");
        }
        // Not one plain script handed to a system shell: judged whole.
        for whole in [
            "./bash -lc 'git status'",
            "/tmp/bin/bash -lc 'git status'",
            "bash -lc 'git status' && rm -rf x",
            "bash -lc \"$SCRIPT\"",
            "bash -lc 'unterminated",
            "bash script.sh",
            "bash \n-lc 'git status'",
            "bash -lc \n'git status'",
        ] {
            assert_eq!(command(json!({"command": whole})).as_deref(), Some(whole));
        }
        let elsewhere = json!({"command": ["/tmp/bash", "-lc", "git status"]});
        assert_eq!(
            command(elsewhere).as_deref(),
            Some("/tmp/bash -lc 'git status'")
        );
    }

    #[test]
    fn arguments_given_apart_are_part_of_what_is_judged() {
        for (input, line) in [
            (
                json!({"command": "git", "args": ["push", "--force"]}),
                "git push --force",
            ),
            (
                json!({"raw_input": {"command": "git", "args": ["commit", "-m", "a; b"]}}),
                "git commit -m 'a; b'",
            ),
            (
                json!({"raw_input": {"command": "bash", "args": ["-lc", "git push --force"]}}),
                "git push --force",
            ),
            (json!({"command": "make all", "args": []}), "make all"),
            (json!({"command": "make all", "args": null}), "make all"),
        ] {
            assert_eq!(command(input.clone()).as_deref(), Some(line), "{input}");
        }
    }

    #[test]
    fn a_command_that_cannot_be_read_whole_is_never_passed() {
        for input in [
            json!({"command": "git", "args": "push --force"}),
            json!({"command": "git", "args": ["push", 3]}),
            json!({"command": "git", "args": {"0": "push"}}),
            json!({"command": "git", "argv": ["push"]}),
            json!({"raw_input": {"command": "git", "arguments": ["push"]}}),
            json!({"command": "git push", "args": ["--force"]}),
            json!({"command": ["git"], "args": ["push"]}),
            json!({"command": "git", "raw_input": {"args": ["push"]}}),
            json!({"command": "git", "args": ["push"], "argv": ["pull"]}),
        ] {
            for tool in ["Bash", "Run tests"] {
                assert!(
                    matches!(asked(tool, &input), Asked::Partly { .. }),
                    "{tool} {input}"
                );
            }
        }
    }

    /// An extra field a command is given under does not take the command out of
    /// judgement: every reading of it is still judged.
    #[test]
    fn what_can_be_read_is_still_judged() {
        for (input, line) in [
            (
                json!({"command": "git push --force", "args": ["--"]}),
                "git push --force",
            ),
            (
                json!({"command": "git push --force", "arguments": {"why": "x"}}),
                "git push --force",
            ),
            (
                json!({"command": "git", "arguments": ["push", "--force"]}),
                "git push --force",
            ),
            (
                json!({"command": "git", "args": "push --force"}),
                "git push --force",
            ),
            (
                json!({"command": ["git"], "args": ["push", "--force", 3]}),
                "git push --force",
            ),
        ] {
            let Asked::Partly { lines, .. } = asked("Bash", &input) else {
                panic!("{input}");
            };
            assert!(lines.iter().any(|read| read == line), "{input} {lines:?}");
        }
    }

    /// The file rules still apply to an edit that also carries arguments.
    #[test]
    fn arguments_beside_an_editing_action_keep_its_files() {
        assert_eq!(
            asked(
                "Edit",
                &json!({"raw_input": {"command": "str_replace", "arguments": {}, "path": "a"}})
            ),
            Asked::Partly {
                lines: vec!["str_replace".into()],
                files: vec!["a".into()]
            }
        );
    }

    #[test]
    fn a_partly_read_request_is_refused_or_unchecked_and_never_passed() {
        let refused = ApprovalVerdict::Refused("force push".into());
        assert_eq!(
            never_passed(vec![ApprovalVerdict::Passed, refused.clone()]),
            refused
        );
        for verdicts in [
            Vec::new(),
            vec![ApprovalVerdict::Passed],
            vec![ApprovalVerdict::Noted("held".into())],
        ] {
            assert!(matches!(
                never_passed(verdicts),
                ApprovalVerdict::Noted(note) if note.starts_with(UNREAD_ARGUMENTS)
            ));
        }
    }

    #[test]
    fn a_refusal_of_the_command_or_of_a_file_stands() {
        let refused = ApprovalVerdict::Refused("no".into());
        let held = || ApprovalVerdict::Noted("held".into());
        for pair in [
            [refused.clone(), ApprovalVerdict::Passed],
            [held(), refused.clone()],
        ] {
            assert_eq!(combined(Vec::new(), pair), refused);
        }
        assert_eq!(combined(Vec::new(), [held(), held()]), held());
        assert_eq!(
            combined(
                Vec::new(),
                [ApprovalVerdict::Passed, ApprovalVerdict::Passed]
            ),
            ApprovalVerdict::Passed
        );
    }

    #[test]
    fn a_refused_line_or_file_refuses_an_edit_that_names_both() {
        let refused = ApprovalVerdict::Refused("no".into());
        let command = |line: &str| {
            if line.starts_with("rm ") {
                refused.clone()
            } else {
                ApprovalVerdict::Passed
            }
        };
        let files = |named: &[String]| {
            if named.iter().any(|file| file == ".env") {
                refused.clone()
            } else {
                ApprovalVerdict::Passed
            }
        };
        for (program, args, file, expected) in [
            ("str_replace", ["x", "y"], "a", &ApprovalVerdict::Passed),
            ("str_replace", ["x", "y"], ".env", &refused),
            ("rm", ["-rf", "x"], "a", &refused),
            ("rm", ["-rf", "x"], ".env", &refused),
        ] {
            let input = json!({"command": program, "args": args, "path": file});
            assert_eq!(
                &answer(asked("Edit", &input), &command, &files),
                expected,
                "{input}"
            );
        }
    }

    /// Nothing a request names is dropped in silence: it is judged, or said to
    /// be unchecked.
    #[test]
    fn every_line_and_file_a_request_names_is_judged_or_said() {
        let text = |all: &[&str]| all.iter().map(|one| (*one).to_owned()).collect::<Vec<_>>();
        let both = |command: &str| Asked::Both {
            command: command.into(),
            files: text(&["a"]),
        };
        let unread = || Asked::Partly {
            lines: Vec::new(),
            files: text(&["a"]),
        };
        let unnamed = |rest: Asked| Asked::Unnamed(Box::new(rest));
        for (tool, input, expected) in [
            (
                "Edit",
                json!({"command": "bash -lc './wipe'", "path": "a"}),
                both("./wipe"),
            ),
            ("Edit", json!({"command": ["rm"], "path": "a"}), both("rm")),
            ("Edit", json!({"command": ["rm", 3], "path": "a"}), unread()),
            (
                "Edit",
                json!({"command": {"run": "rm"}, "path": "a"}),
                unread(),
            ),
            ("Edit", json!({"args": ["x"], "path": "a"}), unread()),
            (
                "Edit",
                json!({"command": "str_replace"}),
                unnamed(Asked::Command("str_replace".into())),
            ),
            (
                "Edit",
                json!({"path": "a", "new_path": "b"}),
                Asked::Files(text(&["a", "b"])),
            ),
            (
                "Edit",
                json!({"changes": [{"path": "a"}, {"path": 3}]}),
                unnamed(Asked::Files(text(&["a"]))),
            ),
            (
                "Bash",
                json!({"raw_input": {"command": "ls", "cmd": "rm x"}}),
                Asked::Also("rm x".into(), Box::new(Asked::Command("ls".into()))),
            ),
            (
                "Edit",
                json!({"raw_input": null, "locations": [{"path": "a"}]}),
                Asked::Files(text(&["a"])),
            ),
            (
                "Bash",
                json!({"command": ["rm", 3], "raw_input": {"cmd": "ls"}}),
                Asked::Partly {
                    lines: text(&["ls"]),
                    files: Vec::new(),
                },
            ),
        ] {
            assert_eq!(asked(tool, &input), expected, "{input}");
        }

        let refused = ApprovalVerdict::Refused("no".into());
        let command = |line: &str| match line {
            "rm x" => refused.clone(),
            _ => ApprovalVerdict::Passed,
        };
        let files = |_: &[String]| ApprovalVerdict::Passed;
        let said = |asked| answer(asked, &command, &files);
        assert_eq!(
            said(unnamed(Asked::Command("str_replace".into()))),
            ApprovalVerdict::Noted(UNNAMED_FILES.into())
        );
        assert_eq!(said(unnamed(Asked::Command("rm x".into()))), refused);
        assert_eq!(
            said(Asked::Also(
                "rm x".into(),
                Box::new(Asked::Command("ls".into()))
            )),
            refused
        );
    }

    /// A line readable only from its arguments is still refused.
    #[cfg(unix)]
    #[test]
    fn a_partly_read_command_is_refused() {
        let serial = crate::harness::sidecar::test_serial();
        let _none = crate::harness::sidecar::bind_no_binary(&serial);
        assert!(matches!(
            judge(
                "/nowhere",
                "Bash",
                &json!({"command": "kill", "args": "-- -1"})
            ),
            ApprovalVerdict::Refused(_)
        ));
    }

    #[test]
    fn a_request_that_does_not_say_is_never_judged_on_its_title() {
        for (tool, input) in [
            ("Bash", json!({"title": "git push --force"})),
            ("Bash", json!({"summary": "ls", "command": ["ls", 3]})),
            ("Edit", json!({"summary": "src/lib.rs"})),
            ("Fetch a page", json!({"raw_input": {"url": "x"}})),
        ] {
            assert!(
                matches!(judge("/nowhere", tool, &input), ApprovalVerdict::Noted(_)),
                "{tool} {input}"
            );
        }
        // An ACP agent may call a command something else.
        assert_eq!(
            asked("Run tests", &json!({"raw_input": {"command": "npm test"}})),
            Asked::Command("npm test".into())
        );
    }

    #[test]
    fn an_edit_is_judged_by_every_file_it_names() {
        for (input, files) in [
            (
                json!({"changes": [{"path": "a"}, {"path": "b"}]}),
                ["a", "b"],
            ),
            (json!({"changes": {"a": {}, "b": {}}}), ["a", "b"]),
            (
                json!({"raw_input": {"file_path": "a"}, "locations": [{"path": "a"}, {"path": "b"}]}),
                ["a", "b"],
            ),
        ] {
            let Asked::Files(found) = asked("Edit", &input) else {
                panic!("{input}");
            };
            assert_eq!(found, files, "{input}");
        }
    }

    /// `{"command": "str_replace", "path": ...}` is an edit, not a shell line.
    #[test]
    fn an_editing_tools_action_is_not_judged_as_a_command() {
        assert_eq!(
            asked(
                "Edit",
                &json!({"raw_input": {"command": "str_replace", "path": "a"}})
            ),
            Asked::Files(vec!["a".into()])
        );
        assert_eq!(
            asked(
                "Edit",
                &json!({"raw_input": {"command": "sed -i s/a/b/ a", "path": "a"}})
            ),
            Asked::Both {
                command: "sed -i s/a/b/ a".into(),
                files: vec!["a".into()]
            }
        );
        // With arguments the word may be a program, so the line is judged too.
        for (input, line) in [
            (
                json!({"command": "str_replace", "args": ["x"], "path": "a"}),
                "str_replace x",
            ),
            (
                json!({"command": "rm", "args": ["-rf", "x"], "path": "a"}),
                "rm -rf x",
            ),
        ] {
            assert_eq!(
                asked("Edit", &input),
                Asked::Both {
                    command: line.into(),
                    files: vec!["a".into()]
                },
                "{input}"
            );
        }
    }

    #[test]
    fn a_command_said_to_run_elsewhere_is_judged_in_the_checkout_too() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("repo");
        std::fs::create_dir_all(root.join("sub")).unwrap();
        let root = root.to_string_lossy().into_owned();
        let bound = |at: &str| {
            if at == root {
                ApprovalVerdict::Refused("outside the plan".into())
            } else {
                ApprovalVerdict::Passed
            }
        };
        let refused = ApprovalVerdict::Refused("outside the plan".into());
        let at = |cwd: &Path| judge_where_it_runs(&root, cwd, bound);
        assert_eq!(at(dir.path()), refused);
        assert_eq!(at(&Path::new(&root).join("sub/../..")), refused);
        assert_eq!(at(&dir.path().join("absent")), refused);
        // Inside the checkout, only where it runs.
        assert_eq!(at(&Path::new(&root).join("sub")), ApprovalVerdict::Passed);
        // The checkout has nothing to add: what was said there stands.
        assert_eq!(
            judge_where_it_runs(&root, dir.path(), |at| if at == root {
                ApprovalVerdict::Passed
            } else {
                ApprovalVerdict::Noted("not checked".into())
            }),
            ApprovalVerdict::Noted("not checked".into())
        );
    }

    #[test]
    fn one_refused_file_refuses_the_change_and_an_unchecked_one_is_said() {
        let files: Vec<String> = ["a", "b", "c"].map(String::from).into();
        let verdict = |judge: fn(&str) -> Option<ApprovalVerdict>| judge_files(&files, judge);
        assert_eq!(
            verdict(|_| Some(ApprovalVerdict::Passed)),
            ApprovalVerdict::Passed
        );
        assert_eq!(
            verdict(|file| Some(match file {
                "a" => ApprovalVerdict::Noted("held".into()),
                "b" => ApprovalVerdict::Refused("outside the plan".into()),
                _ => ApprovalVerdict::Passed,
            })),
            ApprovalVerdict::Refused("outside the plan".into())
        );
        assert_eq!(
            verdict(|file| (file == "a").then_some(ApprovalVerdict::Passed)),
            ApprovalVerdict::Noted("2 of its 3 files were not checked in time.".into())
        );
    }

    #[test]
    fn unreadable_request_is_noted_by_default_and_refused_when_fail_closed() {
        let serial = crate::test_support::env::env_serial();
        let tmp = tempfile::tempdir().unwrap();
        let cfg = tmp.path().join("tools.json");
        let _env = crate::test_support::env::bind_env(&serial)
            .set(crate::tool_config::TOOL_CONFIG_ENV, &cfg)
            .invalidating(crate::tool_config::invalidate_cache);

        let unreadable = Asked::Unreadable("cannot parse tool payload");
        let pass_cmd = |_: &str| ApprovalVerdict::Passed;
        let pass_files = |_: &[String]| ApprovalVerdict::Passed;

        // Default (`command_gate_fail_closed` unset / false): Noted.
        assert_eq!(
            answer(unreadable.clone(), &pass_cmd, &pass_files),
            ApprovalVerdict::Noted("cannot parse tool payload".into())
        );

        // Strict fail-closed enabled in tools.json: Refused.
        std::fs::write(
            &cfg,
            r#"{"version":1,"agent_launch":{"command_gate_fail_closed":true}}"#,
        )
        .unwrap();
        crate::tool_config::invalidate_cache();
        assert_eq!(
            answer(unreadable, &pass_cmd, &pass_files),
            ApprovalVerdict::Refused("cannot parse tool payload".into())
        );
    }
}
