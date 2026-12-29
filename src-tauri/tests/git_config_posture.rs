// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! GitPulse writes no configuration to a user's repository, with narrow,
//! owner-approved exceptions: the user-clicked, previewed, gated tuning apply,
//! two changes git makes itself, and one command a person runs.
//!
//! Owner decision (ft-7450105d, 2026-10-12): `core.untrackedCache` and
//! `core.fsmonitor` were the user's to enable, and nothing in GitPulse wrote
//! repo config:
//!
//! - every git child runs with `GIT_OPTIONAL_LOCKS=0`, which stops `git status`
//!   from refreshing the index, and the untracked cache is a feature of the
//!   index, so `-c core.untrackedCache=true` could neither help nor persist;
//! - `-c core.fsmonitor=true` starts a long-lived `git fsmonitor--daemon` per
//!   repository that nothing in GitPulse owns, supervises or stops, and that
//!   outlives the application.
//!
//! Owner decision (ft-6b68be32, 2026-11-06), "apply recommended git tuning too,
//! approved": GitPulse may APPLY recommended tuning, but only through a
//! user-clicked, previewed action behind the command gate. That reverses the
//! rule for that action alone, and this test is narrowed to exactly it, not
//! removed:
//!
//! - the one file that may build a config-writing argv is `storage/repo_tuning/advice.rs`, and the one file
//!   besides it that may name the tuning keys (to read them) is
//!   `storage/repo_tuning.rs`;
//! - in that file every `git config` argv is `git config --local <key> true`
//!   for `core.untrackedCache` or `core.fsmonitor` (never `core.splitIndex`,
//!   never `--global` or `--system`, never another value) or the undo
//!   `git config --local --unset <key>`; the only other commands are
//!   `git maintenance start|unregister`, `git fsmonitor--daemon stop` and the
//!   undo `git update-index --no-untracked-cache`;
//! - every other production file still builds no `git config` write (but for
//!   the sites in [`APPROVED_WRITES`]) and sets neither key to anything but `false` (`storage/mod.rs` passes
//!   `core.fsmonitor=false` so a read cannot start the daemon).
//!
//! The watcher already treats the daemon's cookie writes as noise when the user
//! (or the apply) has enabled it. These properties are of the *source*, so they
//! are asserted over the source (the way `tests/spawn_seam.rs` asserts the spawn
//! seam). Reachability of the apply is pinned by `tests/tuning_apply_reach.rs`.
//!
//! Two changes are allowed, and only as git's own side effects; GitPulse still
//! builds no `git config` write for either:
//!
//! - `extensions.worktreeConfig = true` (owner, 2026-11-03). A sparse worktree
//!   needs its cone kept per worktree, and `git sparse-checkout init` in a linked
//!   worktree writes that key to the shared config itself;
//! - `extensions.relativeWorktrees = true` with `core.repositoryformatversion = 1`
//!   (owner, 2026-12-21). `git worktree add` and `git worktree repair` write both
//!   when given `--relative-paths`, which GitPulse passes to git 2.48 or newer.
//!
//! The engine test `a_sparse_creation_changes_the_shared_config_by_worktree_config_only`
//! holds the shared config to exactly those changes.
//!
//! Owner decision, 2026-12-21: `waylode-hook install-pre-push` may set
//! `core.hooksPath` in the repository's local config, and
//! `waylode-hook uninstall-pre-push` may restore or unset it. Only a person
//! running that command gets there
//! (`only_the_hook_command_reaches_the_pre_push_installer`), and the three writes
//! are the `hooks/pre_push.rs` rows of [`APPROVED_WRITES`]. The same key written
//! anywhere else still fails.
//!
//! Owner decision, 2026-12-22: clearing a remote's separate push address may remove
//! `remote.<name>.pushurl` from the repository's config, because git has no other
//! command for it. A person asks for it in the remotes panel and the command gate
//! judges it. It is the `engine/remotes.rs` row of [`APPROVED_WRITES`], which holds
//! the key as well: the same command for any other key still fails.
//!
//! The repository settings panel sets and removes the keys of
//! `GitWriter::REPO_CONFIG_EDITABLE` that a person types there, behind the command
//! gate. It is older than this test's rows: the scan did not see it while the words
//! were built with `"config".to_string()`, a form it reads now. Its two writes are
//! the `engine/git_writer.rs` rows of [`APPROVED_WRITES`], and
//! `the_settings_panel_writes_only_the_keys_it_offers` holds them to those keys.

mod common;

use std::path::{Path, PathBuf};

const KEYS: [&str; 3] = ["core.untrackedcache", "core.fsmonitor", "feature.manyfiles"];

/// The file that builds the apply's argv, and the one that reads the keys.
const TUNING_ARGV_FILE: &str = "storage/repo_tuning/advice.rs";
const TUNING_READ_FILE: &str = "storage/repo_tuning.rs";

/// The keys the apply may write, and the two `git maintenance start` writes
/// that its undo removes.
const WRITE_KEYS: [&str; 2] = ["core.untrackedCache", "core.fsmonitor"];
const UNSET_KEYS: [&str; 4] = [
    "core.untrackedCache",
    "core.fsmonitor",
    "maintenance.auto",
    "maintenance.strategy",
];

/// One `git config` write a production file may make: this argv, passed to this
/// call, in this function, once.
struct ApprovedWrite {
    file: &'static str,
    function: &'static str,
    /// The call up to the argv, whitespace removed.
    call: &'static str,
    /// The argv after `"config",`, whitespace removed.
    argv: &'static str,
    /// What follows the argv, whitespace removed: the rest of a command that is built
    /// word by word. Empty where the argv is all of it.
    after: &'static str,
}

/// The installer a person runs (owner decision, 2026-12-21, above).
const INSTALLER: &str = "git_captured_with_stdin_timeout(repo_root,&[";

/// Git in the clone `prepare_isolated_shallow_clone` has just made for a
/// container lane. It is Waylode's own directory, never the user's repository:
/// the function refuses a path that already exists, creates it with
/// `git clone`, and runs these with `-C <clone>` and inherited `GIT_*` names
/// scrubbed. The engine test
/// `prepare_isolated_shallow_clone_propagates_git_identity_and_blocks_push`
/// shows the user's config byte-identical and an existing repository refused.
const OWN_CLONE: &str = "git_in_clone(clone_dir,&[";

const APPROVED_WRITES: [ApprovedWrite; 10] = [
    ApprovedWrite {
        file: "engine/git_writer.rs",
        function: "set_repo_config_argv",
        call: "HostCommand::git([",
        argv: r#""--local""#,
        after: "]).setting(key).setting(value)}",
    },
    ApprovedWrite {
        file: "engine/git_writer.rs",
        function: "unset_repo_config_argv",
        call: "HostCommand::git([",
        argv: r#""--local","--unset-all""#,
        after: "]).setting(key)}",
    },
    ApprovedWrite {
        file: "engine/remotes.rs",
        function: "argv",
        call: "RemoteChange::ClearPushUrl{name}=>{HostCommand::git([",
        argv: r#""--unset-all""#,
        after: "]).remote_pushurl_key(name)}",
    },
    ApprovedWrite {
        file: "hooks/pre_push.rs",
        function: "install_pre_push_hook_with_options",
        call: "git_captured_with_stdin_timeout(trusted.path(),&[",
        argv: r#""--local","core.hooksPath",&shim_str"#,
        after: "",
    },
    ApprovedWrite {
        file: "hooks/pre_push.rs",
        function: "uninstall_pre_push_hook",
        call: INSTALLER,
        argv: r#""--local","core.hooksPath",previous"#,
        after: "",
    },
    ApprovedWrite {
        file: "hooks/pre_push.rs",
        function: "uninstall_pre_push_hook",
        call: INSTALLER,
        argv: r#""--local","--unset","core.hooksPath""#,
        after: "",
    },
    ApprovedWrite {
        file: "isolation/git_boundary.rs",
        function: "prepare_isolated_shallow_clone",
        call: OWN_CLONE,
        argv: r#""--local","remote.origin.pushurl","no_push""#,
        after: "",
    },
    ApprovedWrite {
        file: "isolation/git_boundary.rs",
        function: "prepare_isolated_shallow_clone",
        call: OWN_CLONE,
        argv: r#""--local","commit.gpgsign","false""#,
        after: "",
    },
    ApprovedWrite {
        file: "isolation/git_boundary.rs",
        function: "prepare_isolated_shallow_clone",
        call: OWN_CLONE,
        argv: r#""--local","user.name",name"#,
        after: "",
    },
    ApprovedWrite {
        file: "isolation/git_boundary.rs",
        function: "prepare_isolated_shallow_clone",
        call: OWN_CLONE,
        argv: r#""--local","user.email",email"#,
        after: "",
    },
];

fn compact(text: &str) -> String {
    text.chars().filter(|c| !c.is_whitespace()).collect()
}

/// The name of the last `fn` declared in `before`.
fn enclosing_function(before: &str) -> &str {
    let Some(at) = before.rfind("fn ") else {
        return "";
    };
    let name = &before[at + "fn ".len()..];
    let end = name
        .find(|c: char| !c.is_alphanumeric() && c != '_')
        .unwrap_or(name.len());
    &name[..end]
}

/// Read-only forms of `git config`, old flags and the `get` / `list`
/// subcommands. Anything else after `"config"` writes. (`npm config get cache`
/// shares the shape and is a read too.)
const READ_FLAGS: [&str; 5] = ["--get", "--list", "\"-l\"", "\"get\"", "\"list\""];

fn rust_files(dir: &Path, out: &mut Vec<PathBuf>) {
    for entry in std::fs::read_dir(dir).expect("read src") {
        let path = entry.expect("entry").path();
        if path.is_dir() {
            rust_files(&path, out);
        } else if path.extension().is_some_and(|ext| ext == "rs") {
            out.push(path);
        }
    }
}

fn is_test_file(rel: &str) -> bool {
    let name = rel.rsplit('/').next().unwrap_or(rel);
    name == "tests.rs"
        || name.ends_with("_tests.rs")
        || name == "test_support.rs"
        || rel.starts_with("test_support/")
        || rel.contains("/tests/")
        || rel.starts_with("tests/")
        || rel == "alerts/stress.rs"
        || rel == "watcher/registration_timing.rs"
}

/// The production part of a file: up to its test module, without comment lines.
///
/// A test module other test modules share is `pub(crate) mod tests {`. It ends
/// the production part only as an inline module directly under `#[cfg(test)]`,
/// so no shipped `pub mod` can hide what follows it.
fn production_text(text: &str) -> String {
    let mut out = String::new();
    let mut previous = "";
    for line in text.lines() {
        let trimmed = line.trim_start();
        if trimmed.starts_with("mod ") && trimmed.contains("test") {
            break;
        }
        if trimmed == "pub(crate) mod tests {" && previous == "#[cfg(test)]" {
            break;
        }
        previous = trimmed;
        if trimmed.starts_with("//") {
            out.push('\n');
            continue;
        }
        out.push_str(line);
        out.push('\n');
    }
    out
}

fn line_of(text: &str, byte: usize) -> usize {
    text[..byte].bytes().filter(|b| *b == b'\n').count() + 1
}

/// What in `production` breaks the posture, one message per finding, with no
/// approved write.
fn violations(production: &str) -> Vec<String> {
    violations_in("", production).0
}

/// What in the file `rel` breaks the posture, and which rows of
/// [`APPROVED_WRITES`] it used.
fn violations_in(rel: &str, production: &str) -> (Vec<String>, Vec<usize>) {
    let mut used = Vec::new();
    let lower = production.to_ascii_lowercase();
    let mut found = Vec::new();

    for key in KEYS {
        for (at, _) in lower.match_indices(key) {
            if !lower[at + key.len()..].starts_with("=false") {
                found.push(format!(
                    "line {}: `{key}` is set to something other than `=false`",
                    line_of(production, at)
                ));
            }
        }
    }

    for needle in [
        "\"config\",",
        "\"config\")",
        "\"config\".to_string(),",
        "\"config\".into(),",
    ] {
        for (at, _) in production.match_indices(needle) {
            let rest = &production[at + needle.len()..];
            let before = production[..at].trim_end();
            // `config` as an argv: the first element of an array
            // (`["config", ..]`) or `.arg("config")`. A path segment
            // (`.join("config")`), a lookup (`.get("config")`) and a table
            // row (`("config", Kind)`) are not.
            let is_argv = if needle.ends_with(',') {
                // `["config", "config.worktree"]` lists the git-dir files the
                // watcher classifies; it is a list of file names.
                (before.ends_with('[')
                    || ["\"git\",", "\"git\".to_string(),", "\"git\".into(),"]
                        .iter()
                        .any(|git| before.ends_with(git)))
                    && !rest.trim_start().starts_with("\"config.worktree\"")
            } else {
                before.ends_with(".arg(")
            };
            if !is_argv {
                continue;
            }
            let end = rest.find([']', ';']).unwrap_or(rest.len());
            let span = &rest[..end];
            if !READ_FLAGS.iter().any(|flag| span.contains(flag)) {
                let argv = compact(span);
                let argv = argv.strip_suffix(',').unwrap_or(&argv);
                let approved = APPROVED_WRITES.iter().position(|write| {
                    write.file == rel
                        && write.argv == argv
                        && write.function == enclosing_function(before)
                        && compact(before).ends_with(write.call)
                        && compact(&rest[end..]).starts_with(write.after)
                });
                // Each row covers one write: a second one like it is flagged.
                if let Some(row) = approved.filter(|row| !used.contains(row)) {
                    used.push(row);
                    continue;
                }
                found.push(format!(
                    "line {}: `git config` argv that is not a read (--get*, --list)",
                    line_of(production, at)
                ));
            }
        }
    }
    (found, used)
}

/// How the tuning module starts an argv, and the word each start puts before it.
const ARGV_STARTS: [(&str, Option<&str>); 2] =
    [("strings(&[", None), ("HostCommand::git([", Some("git"))];

/// The string literals of every argv in `production` that is built in one of the
/// ways of [`ARGV_STARTS`]. Words added to a finished one count as one more word.
fn argv_literals(production: &str) -> Vec<Vec<String>> {
    let mut out = Vec::new();
    for (start, first) in ARGV_STARTS {
        for (at, _) in production.match_indices(start) {
            let rest = &production[at + start.len()..];
            let end = rest.find("])").unwrap_or(rest.len());
            let mut tokens: Vec<String> = first.map(str::to_string).into_iter().collect();
            tokens.extend(
                rest[..end]
                    .split('"')
                    .enumerate()
                    .filter(|(i, _)| i % 2 == 1)
                    .map(|(_, part)| part.to_string()),
            );
            let after = rest.get(end + "])".len()..).unwrap_or_default();
            if after.trim_start().starts_with('.') {
                tokens.push("(words added afterwards)".to_string());
            }
            out.push(tokens);
        }
    }
    out
}

/// What in the tuning module's `production` text breaks the narrowed posture.
fn tuning_violations(production: &str) -> Vec<String> {
    let mut found = Vec::new();
    for flag in [
        "\"--global\"",
        "\"--system\"",
        "\"--add\"",
        "\"--replace-all\"",
        "\"--unset-all\"",
        "\"--file\"",
        "\"-f\"",
    ] {
        if production.contains(flag) {
            found.push(format!("names the forbidden flag {flag}"));
        }
    }
    for argv in argv_literals(production) {
        let words: Vec<&str> = argv.iter().map(String::as_str).collect();
        match words.as_slice() {
            ["git", "config", "--local", key, "true"] if WRITE_KEYS.contains(key) => {}
            ["git", "config", "--local", "--unset", key] if UNSET_KEYS.contains(key) => {}
            ["git", "maintenance", "start" | "unregister"] => {}
            ["git", "fsmonitor--daemon", "stop"] => {}
            // The undo that takes the untracked cache out of the index; shown
            // in the preview, never run.
            ["git", "update-index", "--no-untracked-cache"] => {}
            other => found.push(format!("argv outside the narrowed set: {other:?}")),
        }
    }
    // `git config` must not be built any other way in this file.
    for needle in ["\"config\",", "\"config\")"] {
        for (at, _) in production.match_indices(needle) {
            let before = production[..at].trim_end();
            let window_start = production[..at]
                .char_indices()
                .rev()
                .nth(80)
                .map_or(0, |(i, _)| i);
            let in_strings = ARGV_STARTS
                .iter()
                .any(|(start, _)| production[window_start..at].contains(start));
            let as_argv =
                before.ends_with('[') || before.ends_with(".arg(") || before.ends_with("\"git\",");
            if as_argv && !in_strings {
                found.push(format!(
                    "line {}: a `config` argv not built by strings(&[..]) or HostCommand::git([..])",
                    line_of(production, at)
                ));
            }
        }
    }
    found
}

/// Files that name `core.fsmonitor` with a `true` that is not a git call a test
/// makes: the apply's own argv (covered by `tuning_violations`), two tables of
/// fixture config entries, and this file's scanner samples.
///
/// `advice_tests.rs` writes `Some("true")` into an in-memory
/// `RepoTuningReport` key slot (its `key` helper) to check the advice the
/// report produces; it runs no git and creates no repository, so no daemon
/// can start.
const FSMONITOR_TRUE_NOT_A_GIT_CALL: [&str; 4] = [
    TUNING_ARGV_FILE,
    "storage/repo_tuning/detector_tests.rs",
    "storage/repo_tuning/advice_tests.rs",
    "git_config_posture.rs",
];

/// The guard that owns the built-in daemon's lifetime for a test repository.
const FSMONITOR_GUARD: &str = "FsmonitorDaemon";

/// Whether `text` turns the built-in fsmonitor daemon on and does not own it.
///
/// `core.fsmonitor=true` starts a detached `git fsmonitor--daemon` the first
/// time git reads the repository, and it outlives the test and its tempdir
/// (two orphans ran for hours and one held the cargo build-slot lock). A test
/// that enables it takes `FsmonitorDaemon`, which turns the setting back off
/// and stops the daemon; a bare `fsmonitor--daemon stop` is not enough, because
/// a read still in flight starts another one after it.
fn enables_the_daemon_without_owning_it(text: &str) -> bool {
    let code: String = text
        .lines()
        .filter(|line| !line.trim_start().starts_with("//"))
        .collect::<Vec<_>>()
        .join("\n");
    let enables = code.match_indices("core.fsmonitor").any(|(at, key)| {
        let rest = &code[at + key.len()..];
        let window: String = rest.chars().take(40).take_while(|c| *c != ';').collect();
        window.contains("true")
    });
    enables && !code.contains(FSMONITOR_GUARD)
}

#[test]
fn every_test_that_enables_the_fsmonitor_daemon_owns_it() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let mut files = Vec::new();
    rust_files(&root.join("src"), &mut files);
    rust_files(&root.join("tests"), &mut files);
    assert!(files.len() > 100, "found only {} sources", files.len());
    let mut unowned = Vec::new();
    for path in files {
        let rel = path
            .strip_prefix(root)
            .unwrap()
            .to_string_lossy()
            .replace('\\', "/");
        let rel = rel.strip_prefix("src/").unwrap_or(&rel);
        if FSMONITOR_TRUE_NOT_A_GIT_CALL.contains(&rel) || rel.ends_with("git_config_posture.rs") {
            continue;
        }
        let text = std::fs::read_to_string(&path).expect("read source");
        if enables_the_daemon_without_owning_it(&text) {
            unowned.push(rel.to_string());
        }
    }
    assert!(
        unowned.is_empty(),
        "these sources set core.fsmonitor to true without `{FSMONITOR_GUARD}` \
         (test_support::fsmonitor), so the daemon they start outlives the test:\n{}",
        unowned.join("\n")
    );
}

#[test]
fn the_daemon_ownership_scan_flags_a_test_that_only_stops_it_once() {
    let bare_stop = r#"
        git(&root, &["config", "core.fsmonitor", "true"]);
        let _stop = DropGuard::new(root, |r| git(&r, &["fsmonitor--daemon", "stop"]));
    "#;
    assert!(enables_the_daemon_without_owning_it(bare_stop));
    let owned = format!("{bare_stop}\nlet _d = {FSMONITOR_GUARD}::new(&root);");
    assert!(!enables_the_daemon_without_owning_it(&owned));
    // A hook path or `false` starts no daemon, and a comment is not a call.
    assert!(!enables_the_daemon_without_owning_it(
        r#"git(&["config", "core.fsmonitor", "false"]);"#
    ));
    assert!(!enables_the_daemon_without_owning_it(
        "// `core.fsmonitor=true` starts a daemon"
    ));
}

#[test]
fn no_production_code_writes_repo_config_outside_the_tuning_apply() {
    let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let mut files = Vec::new();
    rust_files(&src, &mut files);
    assert!(files.len() > 100, "found only {} source files", files.len());

    let mut scanned = 0;
    let mut report = Vec::new();
    let mut approved = Vec::new();
    for path in files {
        let rel = path
            .strip_prefix(&src)
            .unwrap()
            .to_string_lossy()
            .replace('\\', "/");
        if is_test_file(&rel) {
            continue;
        }
        scanned += 1;
        let text = std::fs::read_to_string(&path).expect("read source");
        let production = production_text(&text);
        if rel == TUNING_ARGV_FILE {
            // The owner-approved apply: the one file that builds its argv.
            for finding in tuning_violations(&production) {
                report.push(format!("{rel}: {finding}"));
            }
            continue;
        }
        if rel == TUNING_READ_FILE {
            // Names the keys to READ them from git's config list. It builds no
            // argv at all.
            for finding in violations(&production)
                .into_iter()
                .filter(|f| !f.contains("is set to something other than `=false`"))
            {
                report.push(format!("{rel}: {finding}"));
            }
            continue;
        }
        let (findings, used) = violations_in(&rel, &production);
        approved.extend(used);
        for finding in findings {
            report.push(format!("{rel}: {finding}"));
        }
    }
    approved.sort_unstable();
    assert_eq!(
        approved,
        (0..APPROVED_WRITES.len()).collect::<Vec<_>>(),
        "an approved write is gone or moved: remove or correct its row"
    );
    assert!(scanned > 100, "scanned only {scanned} production files");
    assert!(
        report.is_empty(),
        "GitPulse must not write repo config or set core.untrackedCache / core.fsmonitor / \
         feature.manyFiles outside the owner-approved exceptions at the top of this file:\n{}",
        report.join("\n")
    );
}

/// The scanner is only worth its green if it goes red on the real shapes.
#[test]
fn the_scan_flags_each_way_of_setting_these_keys_and_writing_config() {
    let flagged = [
        r#"git(&["-c", "core.untrackedCache=true", "status"]);"#,
        r#"git(&["-c", "core.fsmonitor=true", "status"]);"#,
        r#"git(&["-c", "core.fsmonitor=/hook/path", "status"]);"#,
        r#"git(&["config", "core.untrackedCache", "true"]);"#,
        r#"cmd.arg("-c").arg("core.fsmonitor").arg("true");"#,
        r#"git(&["config", "user.name", "x"]);"#,
        r#"git(&["config", "--unset", "core.hooksPath"]);"#,
        r#"git(&["config", "--global", "core.editor", "vim"]);"#,
        "git(&[\n    \"config\",\n    \"--add\",\n    \"remote.origin.fetch\",\n    spec,\n]);",
        r#"cmd.arg("config").arg("alias.x").arg("!sh");"#,
        // The program-first spelling the tuning apply uses: outside its own
        // file it is a config write like any other.
        r#"strings(&["git", "config", "--local", "core.hooksPath", "/evil"]);"#,
        r#"let argv = vec!["git", "config", "--global", "user.name", "x"];"#,
        r#"vec!["git".to_string(), "config".to_string(), "--local".to_string(), key];"#,
        r#"vec!["git".into(), "config".into(), "--local".into(), key];"#,
        r#"HostCommand::git(["config", "--local"]).setting(key).setting(value)"#,
    ];
    for source in flagged {
        assert!(!violations(source).is_empty(), "not flagged: {source}");
    }
}

/// An approved write is approved in its own file, function, call and argv, once.
#[test]
fn an_approved_write_anywhere_else_or_changed_is_still_flagged() {
    for write in &APPROVED_WRITES {
        let ending = |after: &str| match after {
            "" => "],\n    );\n}\n".to_string(),
            after => format!("{after}\n"),
        };
        let source = |function: &str, call: &str, argv: &str| {
            let end = ending(write.after);
            format!("pub fn {function}() {{\n    {call}\n        \"config\", {argv}{end}")
        };
        let real = source(write.function, write.call, write.argv);
        let (found, used) = violations_in(write.file, &real);
        assert_eq!((found, used.len()), (Vec::new(), 1), "{real}");
        let global = if write.argv.contains("--local") {
            write.argv.replace("--local", "--global")
        } else {
            format!(r#""--global",{}"#, write.argv)
        };
        let mut planted = vec![
            ("hooks/mod.rs", real.clone()),
            ("terminal/mod.rs", real.clone()),
            (write.file, source("session_start", write.call, write.argv)),
            (
                write.file,
                source(write.function, "git_captured(repo,&[", write.argv),
            ),
            (
                write.file,
                source(
                    write.function,
                    write.call,
                    r#""--local", "core.sshCommand", x"#,
                ),
            ),
            (write.file, source(write.function, write.call, &global)),
            // The approved write itself, a second time.
            (write.file, format!("{real}{real}")),
        ];
        // The same start with another key, or with more words after it.
        if !write.after.is_empty() {
            for after in [
                "]).setting(name)}",
                "]).remote_pushurl_key(name).setting(name)}",
            ] {
                let changed = real.replace(&ending(write.after), &ending(after));
                assert_ne!(changed, real);
                planted.push((write.file, changed));
            }
        }
        for (file, text) in planted {
            assert_eq!(violations_in(file, &text).0.len(), 1, "{file}:\n{text}");
        }
    }
}

/// The rows of the settings panel approve a key that is only known at run time, so
/// what keeps it to the offered ones is held here: the list itself, the three callers,
/// and that each of them asks for the key's canonical name before it builds the words.
#[test]
fn the_settings_panel_writes_only_the_keys_it_offers() {
    let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let read = |rel: &str| std::fs::read_to_string(src.join(rel)).expect("read source");
    let writer = production_text(&read("engine/git_writer.rs"));
    let list = writer
        .split_once("REPO_CONFIG_EDITABLE: &[(&str, Option<&[&str]>)] = &[")
        .and_then(|(_, rest)| rest.split_once("];"))
        .expect("the list of offered keys")
        .0;
    let offered: Vec<&str> = list
        .split('"')
        .skip(1)
        .step_by(2)
        .filter(|word| word.contains('.'))
        .collect();
    assert_eq!(
        offered,
        [
            "pull.rebase",
            "fetch.prune",
            "core.autocrlf",
            "rerere.enabled",
            "user.name",
            "user.email",
            "waylode.provenanceTrailers",
            "waylode.provenanceNotesSync",
        ]
    );
    let mut files = Vec::new();
    rust_files(&src, &mut files);
    let mut callers = Vec::new();
    for path in files {
        let rel = path.strip_prefix(&src).unwrap().to_string_lossy();
        let rel = rel.replace('\\', "/");
        if is_test_file(&rel) {
            continue;
        }
        let text = production_text(&std::fs::read_to_string(&path).expect("read source"));
        for call in [
            "::set_repo_config_argv(&key",
            "::unset_repo_config_argv(&key",
        ] {
            for (at, _) in text.match_indices(call) {
                let function = &text[text[..at].rfind("fn ").expect("in a function")..at];
                assert!(
                    function.contains("let key = ")
                        && function.contains("validate_repo_config_key("),
                    "{rel}: {call} without validate_repo_config_key"
                );
                callers.push(rel.clone());
            }
        }
        let named = text.matches("set_repo_config_argv(").count();
        let known = text.matches("set_repo_config_argv(&key").count()
            + text.matches("set_repo_config_argv(key: &str").count();
        assert_eq!(
            named, known,
            "{rel}: another way to build the panel's words"
        );
    }
    callers.sort();
    callers.dedup();
    assert_eq!(
        callers,
        [
            "cli/provenance.rs",
            "commands/remote.rs",
            "engine/git_writer.rs"
        ]
    );
}

/// The owner approved a command a person runs. Nothing else in the shipped code
/// calls the installer, and no plugin hook, script, workflow or setup step runs
/// the command.
#[test]
fn only_the_hook_command_reaches_the_pre_push_installer() {
    const COMMAND_FILE: &str = "src-tauri/src/bin/waylode-hook.rs";
    const INSTALLER_FILE: &str = "src-tauri/src/hooks/pre_push.rs";
    let root = Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("repo");
    let mut files = vec![root.join("package.json")];
    for dir in [
        ".githooks",
        ".github",
        "crates",
        "distribution",
        "plugins",
        "scripts",
        "src",
        "src-tauri/src",
    ] {
        every_file(&root.join(dir), &mut files);
    }
    assert!(files.len() > 500, "found only {} files", files.len());
    let (mut command_seen, mut others) = (false, Vec::new());
    for path in files {
        let rel = path.strip_prefix(root).unwrap().to_string_lossy();
        let rel = rel.replace('\\', "/");
        let text = String::from_utf8_lossy(&std::fs::read(&path).expect("read")).into_owned();
        let names = text.contains("install_pre_push_hook") || text.contains("install-pre-push");
        if rel == COMMAND_FILE {
            command_seen = names;
        } else if names && rel != INSTALLER_FILE {
            others.push(rel);
        }
    }
    assert!(command_seen, "{COMMAND_FILE} no longer has the command");
    assert_eq!(others, Vec::<String>::new());
}

fn every_file(dir: &Path, out: &mut Vec<PathBuf>) {
    for entry in std::fs::read_dir(dir).expect("read dir") {
        let entry = entry.expect("entry");
        let kind = entry.file_type().expect("file type");
        let name = entry.file_name();
        if kind.is_dir() && name != "node_modules" && name != "target" {
            every_file(&entry.path(), out);
        } else if kind.is_file() {
            out.push(entry.path());
        }
    }
}

#[test]
fn the_scan_allows_the_reads_the_app_makes_and_the_off_switch() {
    for source in [
        r#"git_text(repo, &["config", "--get-regexp", "-z", "^remote\\..*"]);"#,
        r#"git_text(repo, &["config", "-f", ".gitmodules", "--list", "-z"]);"#,
        "git_text(\n    repo,\n    &[\n        \"config\",\n        \"--get\",\n        \"remote.origin.url\",\n    ],\n);",
        r#"let mut argv = vec!["-c", "core.fsmonitor=false", "ls-files", "-z"];"#,
        r#"Some("config" | "config.worktree") => ChangeKind::Config,"#,
        r#"("config", ChangeKind::Config),"#,
        "/// `-c core.fsmonitor=true` starts a daemon\n// core.untrackedCache=true\nfn f() {}",
    ] {
        let production = production_text(source);
        assert_eq!(violations(&production), Vec::<String>::new(), "{source}");
    }
}

#[test]
fn the_scan_stops_at_the_test_module() {
    let text = "fn real() {}\n#[cfg(test)]\nmod tests {\n    fn t() { git(&[\"config\", \"core.fsmonitor\", \"true\"]); }\n}\n";
    assert!(violations(&production_text(text)).is_empty());

    let write = "    fn t() { git(&[\"config\", \"user.name\", \"x\"]); }\n}\n";
    let shared = format!("#[cfg(test)]\npub(crate) mod tests {{\n{write}");
    assert!(violations(&production_text(&shared)).is_empty());
    // A shipped module, or a declaration in the middle of a file, hides nothing.
    for shipped in [
        format!("pub(crate) mod tests {{\n{write}"),
        format!("#[cfg(test)]\npub(crate) mod test_support;\nmod real {{\n{write}"),
        format!("#[cfg(test)]\npub mod tests_api {{\n{write}"),
    ] {
        assert_eq!(violations(&production_text(&shipped)).len(), 1, "{shipped}");
    }
}

/// The narrowed check is only worth its green if it goes red on every way of
/// widening the apply.
#[test]
fn the_tuning_check_flags_each_way_of_widening_the_apply() {
    let flagged = [
        r#"strings(&["git", "config", "--local", "core.splitIndex", "true"])"#,
        r#"strings(&["git", "config", "--global", "core.untrackedCache", "true"])"#,
        r#"strings(&["git", "config", "--local", "core.untrackedCache", "false"])"#,
        // feature.manyFiles is detected, never written.
        r#"strings(&["git", "config", "--local", "feature.manyFiles", "true"])"#,
        r#"strings(&["git", "update-index", "--untracked-cache"])"#,
        r#"strings(&["git", "update-index", "--split-index"])"#,
        r#"strings(&["git", "config", "--local", "core.fsmonitor", "/evil/hook"])"#,
        r#"strings(&["git", "config", "--local", "core.hooksPath", "/evil"])"#,
        r#"strings(&["git", "config", "--local", "--unset", "core.hooksPath"])"#,
        r#"strings(&["git", "maintenance", "stop"])"#,
        r#"strings(&["git", "config", "--local", "core.untrackedCache", "true", "x"])"#,
        r#"let args = ["--add"];"#,
        r#"HostCommand::git(["config", "--local", "core.splitIndex", "true"])"#,
        r#"HostCommand::git(["config", "--global", "core.fsmonitor", "true"])"#,
        r#"HostCommand::git(["config", "--local", "core.fsmonitor", "/evil/hook"])"#,
        r#"HostCommand::git(["config", "--local", "core.fsmonitor", "true"]).setting(x)"#,
        r#"HostCommand::git(["config", "--local"]).setting("core.hooksPath")"#,
        r#"HostCommand::git(["maintenance", "stop"])"#,
        r#"git(&["config", "--local", "core.fsmonitor", "true"]);"#,
    ];
    for source in flagged {
        assert!(
            !tuning_violations(source).is_empty(),
            "not flagged: {source}"
        );
    }
}

#[test]
fn the_tuning_check_allows_exactly_the_apply_and_its_undo() {
    for source in [
        r#"strings(&["git", "config", "--local", "core.untrackedCache", "true"])"#,
        r#"strings(&["git", "config", "--local", "core.fsmonitor", "true"])"#,
        r#"strings(&["git", "update-index", "--no-untracked-cache"])"#,
        r#"strings(&["git", "maintenance", "start"])"#,
        r#"HostCommand::git(["config", "--local", "core.untrackedCache", "true"])"#,
        r#"HostCommand::git(["config", "--local", "core.fsmonitor", "true"])"#,
        r#"HostCommand::git(["maintenance", "start"])"#,
        r#"strings(&["git", "maintenance", "unregister"])"#,
        r#"strings(&["git", "fsmonitor--daemon", "stop"])"#,
        r#"strings(&["git", "config", "--local", "--unset", "maintenance.auto"])"#,
    ] {
        assert_eq!(tuning_violations(source), Vec::<String>::new(), "{source}");
    }
}

/// The real file, not a fixture: every key the apply writes is in the owner's
/// list, and `core.splitIndex` is never an argv element anywhere in it.
#[test]
fn the_real_tuning_file_passes_its_own_narrowed_check() {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("src")
        .join(TUNING_ARGV_FILE);
    let text = std::fs::read_to_string(&path).expect("tuning advice source");
    let production = production_text(&text);
    assert_eq!(tuning_violations(&production), Vec::<String>::new());
    let argvs = argv_literals(&production);
    assert!(argvs.len() >= 5, "found only {} argv builders", argvs.len());
    assert!(
        !argvs
            .iter()
            .flatten()
            .any(|w| w.to_ascii_lowercase().contains("splitindex")),
        "core.splitIndex must never be an argv element"
    );
}
