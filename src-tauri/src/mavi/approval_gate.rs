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
    /// Why there is nothing to judge.
    Unreadable(&'static str),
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
    match asked(tool, input) {
        Asked::Command(command) => {
            judge_where_it_runs(root, &cwd, |dir| judge_command_for_approval(dir, &command))
        }
        // Judged for the thread's own checkout, wherever the files are.
        Asked::Files(files) => {
            let started = Instant::now();
            judge_files(&files, |file| {
                (started.elapsed() < FILES_BUDGET)
                    .then(|| judge_write_for_approval(root, &cwd.join(file)))
            })
        }
        Asked::Unreadable(why) => ApprovalVerdict::Noted(why.to_owned()),
    }
}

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

fn asked(tool: &str, input: &Value) -> Asked {
    let raw = input.get("raw_input");
    let command = [
        input.get("command"),
        raw.and_then(|raw| raw.get("command")),
        raw.and_then(|raw| raw.get("cmd")),
    ]
    .into_iter()
    .flatten()
    .find_map(command_line);
    let files = match tool {
        "Edit" => files_named(input),
        _ => Vec::new(),
    };
    if let Some(command) = command {
        // An editing tool can call its action `command` (`str_replace`). That
        // is one word, and the files say what it does.
        if files.is_empty() || command.contains(char::is_whitespace) {
            return Asked::Command(command);
        }
    }
    match tool {
        "Bash" => Asked::Unreadable(
            "The agent did not say which command it wants to run, so Waylode could not check it.",
        ),
        "Edit" => {
            if files.is_empty() {
                Asked::Unreadable(
                    "The agent did not name the files it wants to change, so Waylode could not \
                     check them.",
                )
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
fn files_named(input: &Value) -> Vec<String> {
    const PATH_KEYS: [&str; 5] = ["file_path", "filePath", "path", "abs_path", "notebook_path"];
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
            for key in PATH_KEYS {
                if let Some(path) = entry.get(key).and_then(Value::as_str) {
                    add(path);
                }
            }
        }
    }
    files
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
            Asked::Command("sed -i s/a/b/ a".into())
        );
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
}
