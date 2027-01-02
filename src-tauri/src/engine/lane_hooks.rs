// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Which of the repository's Git settings decide whether Waylode runs or
//! commits in an agent's lane by itself.
//!
//! Everything here only reads (`rev-parse`, `config`, the file system), and what
//! cannot be determined counts against the repository.

use crate::engine::git_cli::{git_captured, git_text};
use std::path::{Path, PathBuf};

/// Hooks that `status`, `add`, `commit` or `worktree add` can start. Git 2.54
/// also reads hooks from `hook.*` configuration, checked beside these.
const UNATTENDED_HOOKS: [&str; 8] = [
    "pre-commit",
    "prepare-commit-msg",
    "commit-msg",
    "post-commit",
    "post-checkout",
    "post-index-change",
    "reference-transaction",
    "pre-auto-gc",
];

/// The one of them Git starts when it writes the index.
const ON_INDEX_WRITE: &str = "post-index-change";

/// Settings that name a program `status`, `add`, `merge` or a signed commit
/// runs. The others that would (`core.fsmonitor`, `diff.external`, textconv)
/// are turned off for every Git process of Waylode where its command is built
/// (`git_cli::git_command_with_env`).
///
/// Git LFS starts more of them itself: `lfs.extension.<name>.clean` and
/// `.smudge`, and `lfs.customtransfer.<name>.path` with `.args`
/// (git-lfs-config(5)). Git's credential helper, `core.askPass` and
/// `core.sshCommand` count when they name a path into the worktree.
const PROGRAM_KEYS: &str = r"^(filter\..*\.(clean|smudge|process)|merge\..*\.driver|gpg\.program|gpg\..*\.program|gpg\.ssh\.defaultkeycommand|lfs\..*\.(clean|smudge|path|args)|core\.(askpass|sshcommand)|credential\..*helper)$";

/// Not given where [`edit_refusal`] says so.
///
/// Lets a Claude Code session that a person consented to edit files under its
/// working directory, its own worktree, without asking; it stays in `dontAsk`,
/// so commands are judged as before. `acceptEdits` would also approve `rm`,
/// `mv`, `sed` and other shell commands.
///
/// As Claude Code documents its rules (code.claude.com/docs/en/permissions):
/// `Edit` rules cover every built-in tool that edits files; in a rule given on
/// the command line `/` anchors at the session's primary working directory
/// (`./` follows the current one); an allow rule holds only when the path asked for and the
/// one it resolves to both match; deny rules from any source are judged first.
/// Claude Code refuses writes to its protected paths in `dontAsk`
/// (code.claude.com/docs/en/permission-modes, "Protected paths"), among them
/// `.git`, `.claude` and `.mcp.json`. The deny rules add what that list does
/// not name:
/// - `.git` as a bare name, which matches at any depth, file or folder: the
///   `.git` *file* of a linked worktree. The shared git folder is outside the
///   worktree, where the allow rule does not reach.
/// - `.devcouncil`, and the hook, grant and policy files under `.waylode` and
///   `.gitpulse`: settings a later session or check would act on.
///   `.waylode/ci.toml` stays editable, as ordinary work changes it; a change to
///   it is refused where it would be landed by itself
///   (`ci_local::redefined_checks`).
pub(crate) const WORKTREE_EDIT_ARGS: [&str; 11] = [
    "--allowedTools",
    "Edit(/**)",
    "--disallowedTools",
    "Edit(.git)",
    "Edit(.devcouncil)",
    "Edit(/.waylode/hooks.*)",
    "Edit(/.waylode/capability-grants.json)",
    "Edit(/.waylode/*-policy.json)",
    "Edit(/.gitpulse/hooks.*)",
    "Edit(/.gitpulse/capability-grants.json)",
    "Edit(/.gitpulse/*-policy.json)",
];

/// Programs and shells that are judged by more than their words.
const TAKES_CODE: [&str; 31] = [
    "bash",
    "bun",
    "bundle",
    "bunx",
    "cargo",
    "cmd",
    "composer",
    "deno",
    "dotnet",
    "env",
    "go",
    "gradle",
    "gradlew",
    "just",
    "make",
    "gmake",
    "mvn",
    "npm",
    "npx",
    "pipenv",
    "pnpm",
    "poetry",
    "powershell",
    "pwsh",
    "rake",
    "sh",
    "task",
    "uv",
    "uvx",
    "yarn",
    "zsh",
];

/// Whether `word`, a program or an argument, names code of the worktree at
/// `dir`: a relative path, something in the worktree, or a path into it.
fn names_worktree(dir: &Path, word: &str) -> bool {
    if word.is_empty() {
        return false;
    }
    let path = Path::new(word);
    if word.starts_with("~/") {
        return false;
    }
    if path.is_absolute() || word.starts_with('/') {
        return path.starts_with(dir);
    }
    word.contains('/') || word.contains('\\') || dir.join(path).symlink_metadata().is_ok()
}

/// The words of `command` as a shell splits them, or nothing when that cannot
/// be read for certain: operators, variables, substitutions, patterns.
pub(crate) fn plain_words(command: &str) -> Option<Vec<String>> {
    if command.contains([
        '$', '`', ';', '&', '|', '<', '>', '(', ')', '{', '}', '*', '?', '[', ']', '\n', '\r', '#',
        '!', '^', '\\',
    ]) {
        return None;
    }
    let mut words = Vec::new();
    let mut word = String::new();
    let mut started = false;
    let mut quote = None;
    for c in command.chars() {
        match (quote, c) {
            (Some(open), _) if c == open => quote = None,
            (Some(_), _) => word.push(c),
            (None, '\'' | '"') => {
                quote = Some(c);
                started = true;
            }
            (None, c) if c.is_whitespace() => {
                if started {
                    words.push(std::mem::take(&mut word));
                    started = false;
                }
            }
            (None, c) => {
                word.push(c);
                started = true;
            }
        }
    }
    if quote.is_some() {
        return None;
    }
    if started {
        words.push(word);
    }
    Some(words)
}

/// Whether `gpg.ssh.defaultKeyCommand`, run in `dir`, could run code of it.
fn takes_code_from(dir: &Path, command: &str) -> bool {
    let Some(words) = plain_words(command) else {
        return true;
    };
    let Some(program) = words.first() else {
        return false;
    };
    let name = program.rsplit('/').next().unwrap_or(program);
    let name = name.strip_suffix(".exe").unwrap_or(name);
    if TAKES_CODE.contains(&name) {
        return true;
    }
    let interpreter = name.starts_with("python") || ["node", "perl", "ruby"].contains(&name);
    let mut module = false;
    words.iter().enumerate().any(|(index, word)| {
        if interpreter && matches!(word.as_str(), "-c" | "-e" | "-r") {
            return true;
        }
        if std::mem::replace(&mut module, word == "-m") {
            let top = word.split('.').next().unwrap_or(word);
            return names_worktree(dir, top) || names_worktree(dir, &format!("{top}.py"));
        }
        if index > 0 && word.starts_with('-') {
            return match word.split_once('=') {
                Some((_, value)) => names_worktree(dir, value),
                None => word.contains('/') || word.contains('\\'),
            };
        }
        // Git's own placeholders for the file's name and contents.
        !(word.len() == 2 && word.starts_with('%')) && names_worktree(dir, word)
    })
}

/// The only filters and merge drivers an agent is run beside: Git LFS and
/// git-crypt by their plain names, as they set themselves up.
pub(crate) fn known_not_to_take_code(command: &str) -> bool {
    let Some(words) = plain_words(command) else {
        return false;
    };
    let words: Vec<&str> = words.iter().map(String::as_str).collect();
    let key_name = |word: &str| {
        word.strip_prefix("--key-name=").is_some_and(|name| {
            !name.is_empty()
                && name
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
        })
    };
    match words.as_slice() {
        // What `git lfs install` writes, `--skip-smudge` included, and the
        // earlier forms it upgrades (git-lfs, lfs/attribute.go).
        ["git-lfs", "clean" | "smudge", "--", "%f"]
        | ["git-lfs", "clean" | "smudge", "%f"]
        | ["git-lfs", "smudge", "--skip", "--", "%f"]
        | ["git-lfs", "smudge", "--skip", "%f"]
        | ["git-lfs", "filter-process" | "filter"]
        | ["git-lfs", "filter-process" | "filter", "--skip"]
        // The merge driver as git-lfs-merge-driver(1) gives it.
        | ["git", "lfs", "merge-driver", "--ancestor", "%O", "--current", "%A", "--other", "%B", "--marker-size", "%L", "--output", "%A"]
        // git-crypt's configure_git_filters (commands.cpp): its own name in
        // quotes when it was found on PATH.
        | ["git-crypt", "clean" | "smudge"] => true,
        ["git-crypt", "clean" | "smudge", key] => key_name(key),
        _ => false,
    }
}

/// Whether a command Git starts by name or path names one inside the worktree.
/// A bare name is looked for on PATH.
fn path_into_worktree(dir: &Path, command: &str) -> bool {
    command
        .trim_start_matches('!')
        .split_whitespace()
        .map(|word| word.trim_matches(['"', '\'']))
        .any(|word| word.contains(['/', '\\']) && names_worktree(dir, word))
}

fn find_program_refusal(dir: &Path) -> Result<Option<String>, String> {
    let found = settings(dir, PROGRAM_KEYS)?
        .into_iter()
        .find(|(key, value)| {
            if key.starts_with("lfs.") {
                // Git LFS's own: none is known not to take code.
                true
            } else if key.starts_with("core.") || key.starts_with("credential.") {
                path_into_worktree(dir, value)
            } else if key.starts_with("gpg.") && key.ends_with("program") {
                // Git starts `gpg.program` itself; its whole value is the program.
                names_worktree(dir, value)
            } else if key.starts_with("gpg.") {
                takes_code_from(dir, value)
            } else {
                !known_not_to_take_code(value)
            }
        });
    Ok(found.map(|(key, value)| {
        format!("No agent is run where Git is set to run this program ({key} = {value})")
    }))
}

/// Why no agent is run in `dir`, from its Git settings.
pub(crate) fn program_refusal(dir: &Path) -> Option<String> {
    find_program_refusal(dir).unwrap_or_else(|e| {
        Some(format!(
            "what Git would run here couldn't be determined ({e})"
        ))
    })
}

/// Larger than any hook a person writes; a longer one is not searched.
const MAX_HOOK_BYTES: usize = 256 * 1024;

fn hooks_dir(dir: &Path) -> Result<PathBuf, String> {
    let out = git_text(dir, &["rev-parse", "--git-path", "hooks"]).map_err(|e| e.into_message())?;
    let path = out.trim_end_matches(['\n', '\r']);
    if path.is_empty() {
        return Err("Git named no hooks folder".to_string());
    }
    // A relative `core.hooksPath` is relative to the checkout the hook runs in.
    Ok(dir.join(path))
}

fn runs(path: &Path) -> Result<bool, String> {
    match std::fs::metadata(path) {
        Ok(meta) => {
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                Ok(meta.is_file() && meta.permissions().mode() & 0o111 != 0)
            }
            #[cfg(not(unix))]
            {
                Ok(meta.is_file())
            }
        }
        Err(e)
            if matches!(
                e.kind(),
                std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory
            ) =>
        {
            Ok(false)
        }
        Err(e) => Err(format!("{} couldn't be inspected: {e}", path.display())),
    }
}

/// `(key, value)` for every effective setting whose key matches `pattern`.
fn settings(dir: &Path, pattern: &str) -> Result<Vec<(String, String)>, String> {
    let run = git_captured(dir, &["config", "--null", "--get-regexp", pattern])
        .map_err(|e| e.into_message())?;
    if run.incomplete.is_some() {
        return Err("the Git configuration couldn't be read in full".to_string());
    }
    // Git's status for "no such setting".
    if run.status_code == 1 && run.stdout.is_empty() {
        return Ok(Vec::new());
    }
    if !run.success {
        return Err("the Git configuration couldn't be read".to_string());
    }
    Ok(String::from_utf8_lossy(&run.stdout)
        .split('\0')
        .filter(|entry| !entry.is_empty())
        .map(|entry| {
            let (key, value) = entry.split_once('\n').unwrap_or((entry, "true"));
            (key.to_string(), value.to_string())
        })
        .collect())
}

fn find_hooks(dir: &Path) -> Result<Vec<String>, String> {
    let hooks = hooks_dir(dir)?;
    let mut found = Vec::new();
    for name in UNATTENDED_HOOKS {
        if runs(&hooks.join(name))? {
            found.push(name.to_string());
        }
    }
    found.extend(settings(dir, r"^hook\.")?.into_iter().map(|(key, _)| key));
    Ok(found)
}

/// The hooks Git would run for Waylode's own calls in `dir`.
pub(crate) fn unattended_hooks(dir: &Path) -> Vec<String> {
    find_hooks(dir).unwrap_or_else(|e| vec![format!("hooks that couldn't be determined ({e})")])
}

/// Why nothing may write an index of `dir`, a throwaway one included.
pub(crate) fn index_write_refusal(dir: &Path) -> Option<String> {
    match hooks_dir(dir).and_then(|hooks| runs(&hooks.join(ON_INDEX_WRITE))) {
        Ok(false) => None,
        Ok(true) => Some(format!("this repository has a {ON_INDEX_WRITE} hook")),
        Err(e) => Some(format!(
            "whether a hook would run here couldn't be determined ({e})"
        )),
    }
}

fn find_edit_refusal(dir: &Path) -> Result<Option<String>, String> {
    if runs(&hooks_dir(dir)?.join(ON_INDEX_WRITE))? {
        return Ok(Some(format!("this repository has a {ON_INDEX_WRITE} hook")));
    }
    Ok(program_refusal(dir))
}

/// Why an agent in `dir` is not given the permission to edit without asking.
/// `None` when nothing Git would run by itself stands against it.
pub(crate) fn edit_refusal(dir: &Path) -> Option<String> {
    find_edit_refusal(dir).unwrap_or_else(|e| {
        Some(format!(
            "what Git would run here couldn't be determined ({e})"
        ))
    })
}

/// Which of the `changed` files (repository-relative) the project's hooks run or
/// read, as far as can be seen without running them: the hooks themselves, the
/// usual hook managers' files, scripts, and any file a hook names. Empty when
/// the repository has no hook.
pub(crate) fn hook_files_changed(root: &Path, changed: &[String]) -> Vec<String> {
    let hooks = hooks_dir(root);
    let mut texts = Vec::new();
    let mut any = !settings(root, r"^hook\.").is_ok_and(|s| s.is_empty());
    if let Ok(hooks) = &hooks {
        for name in UNATTENDED_HOOKS.into_iter().chain([
            "pre-merge-commit",
            "post-merge",
            "pre-push",
            "post-rewrite",
        ]) {
            let path = hooks.join(name);
            if runs(&path).unwrap_or(true) {
                any = true;
                if let Ok(raw) = crate::fs_entry::read_bounded_regular(&path, MAX_HOOK_BYTES) {
                    texts.push(String::from_utf8_lossy(&raw).into_owned());
                }
            }
        }
    }
    if !any && hooks.is_ok() {
        return Vec::new();
    }
    let in_tree = hooks
        .ok()
        .and_then(|h| h.strip_prefix(root).ok().map(Path::to_path_buf))
        .map(|h| format!("{}/", h.to_string_lossy().replace('\\', "/")));
    changed
        .iter()
        .filter(|path| {
            let lower = path.to_lowercase();
            let name = lower.rsplit('/').next().unwrap_or_default();
            in_tree
                .as_ref()
                .is_some_and(|dir| !dir.starts_with(".git/") && path.starts_with(dir))
                || lower.starts_with(".husky/")
                || lower.starts_with(".githooks/")
                || name.starts_with("lefthook")
                || name.starts_with(".lefthook")
                || name == ".pre-commit-config.yaml"
                || matches!(name, "package.json" | "makefile" | "justfile")
                || texts.iter().any(|text| text.contains(path.as_str()))
        })
        .cloned()
        .collect()
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use crate::test_support::git_in;
    use std::os::unix::fs::PermissionsExt;

    fn repo() -> (tempfile::TempDir, PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let root = std::fs::canonicalize(dir.path()).unwrap();
        git_in(&root, &["init", "-q", "-b", "main"]);
        crate::test_support::trust_repo(&root);
        (dir, root)
    }

    fn script(path: &Path, text: &str) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
    }

    #[test]
    fn hooks_are_found_where_git_looks_for_them() {
        let (_dir, root) = repo();
        assert!(unattended_hooks(&root).is_empty());
        script(&root.join(".git/hooks/pre-push"), "#!/bin/sh\n");
        assert!(unattended_hooks(&root).is_empty(), "a push is a person's");
        std::fs::write(root.join(".git/hooks/pre-commit"), "#!/bin/sh\n").unwrap();
        assert!(unattended_hooks(&root).is_empty(), "Git skips this one");
        script(&root.join(".git/hooks/pre-commit"), "#!/bin/sh\n");
        assert_eq!(unattended_hooks(&root), ["pre-commit"]);
        git_in(&root, &["config", "core.hooksPath", "tools/hooks"]);
        assert!(unattended_hooks(&root).is_empty());
        script(&root.join("tools/hooks/commit-msg"), "#!/bin/sh\n");
        assert_eq!(unattended_hooks(&root), ["commit-msg"]);
        git_in(&root, &["config", "hook.x.command", "true"]);
        assert!(unattended_hooks(&root).contains(&"hook.x.command".to_string()));
        assert!(!unattended_hooks(&root.join("nowhere")).is_empty());
    }

    #[test]
    fn a_program_counts_when_it_can_take_code_from_the_worktree() {
        let (_dir, root) = repo();
        std::fs::create_dir_all(root.join("tools")).unwrap();
        std::fs::write(root.join("tools/x.py"), "").unwrap();
        for command in [
            "./tools/fmt",
            "tools/fmt %f",
            "python3 tools/x.py",
            "python3 -m tools.x",
            "python3 -c 'import fmt'",
            "fmt --config=tools/fmt.toml",
            "npm run fmt",
            "fmt | cat",
            "fmt $HOME",
            "sh -c fmt",
        ] {
            assert!(takes_code_from(&root, command), "{command}");
        }
        let inside = root.join("tools/x.py").to_string_lossy().into_owned();
        assert!(takes_code_from(&root, &inside));
        for command in ["\"/usr/local/bin/agent-key\"", "ssh-add -L"] {
            assert!(!takes_code_from(&root, command), "{command}");
        }
    }

    #[test]
    fn only_git_lfs_and_git_crypt_are_run_beside_an_agent() {
        for command in [
            // As `git lfs install` and `git-crypt init` store them.
            "git-lfs clean -- %f",
            "git-lfs smudge -- %f",
            "git-lfs filter-process",
            "git-lfs smudge --skip -- %f",
            "git-lfs filter-process --skip",
            "git-lfs clean %f",
            "git-lfs smudge --skip %f",
            "git lfs merge-driver --ancestor %O --current %A --other %B --marker-size %L --output %A",
            "\"git-crypt\" smudge",
            "\"git-crypt\" clean",
            "\"git-crypt\" smudge --key-name=ci_1",
            "\"git-crypt\" clean --key-name=ci-1",
        ] {
            assert!(known_not_to_take_code(command), "{command}");
        }
        for command in [
            "./tools/fmt",
            "prettier --stdin-filepath %f",
            "\"/usr/bin/python3\" -m nbstripout",
            "python3 -mfmt",
            "git fmt",
            "cat",
            "/usr/local/bin/git-lfs clean -- %f",
            "git-lfs clean -- %f; ./x",
            "git lfs merge-driver --ancestor %O --current %A --other %B --marker-size %L --output %A --program ./m",
            "git-crypt clean --key-name=../x",
        ] {
            assert!(!known_not_to_take_code(command), "{command}");
        }
    }

    #[test]
    fn what_git_lfs_starts_itself_counts() {
        for (key, value) in [
            ("lfs.extension.foo.clean", "foo clean %f"),
            ("lfs.extension.foo.smudge", "./foo"),
            ("lfs.customtransfer.x.path", "xfer"),
            ("lfs.customTransfer.myAdapter.args", "--fast"),
            ("core.sshCommand", "sh tools/ssh"),
            ("credential.helper", "!./tools/helper"),
            ("credential.https://example.com.helper", "tools/helper"),
        ] {
            let (_dir, root) = repo();
            git_in(&root, &["config", key, value]);
            assert!(program_refusal(&root).is_some(), "{key}");
        }
        let (_dir, root) = repo();
        std::fs::create_dir_all(root.join("store")).unwrap();
        git_in(&root, &["config", "credential.helper", "store"]);
        git_in(
            &root,
            &["config", "--add", "credential.helper", "osxkeychain"],
        );
        git_in(
            &root,
            &[
                "config",
                "credential.https://example.com.helper",
                "!/usr/local/bin/gh auth git-credential",
            ],
        );
        git_in(&root, &["config", "core.sshCommand", "ssh -i ~/.ssh/key"]);
        git_in(&root, &["config", "lfs.url", "https://example.com/lfs"]);
        assert_eq!(program_refusal(&root), None);
    }

    #[test]
    fn a_setting_that_runs_worktree_code_is_named() {
        for (key, value) in [
            ("filter.fmt.clean", "./tools/fmt"),
            ("merge.x.driver", "mergiraf merge --git %O %A %B"),
            ("filter.nb.clean", "python3 -m nbstripout"),
            ("gpg.program", "tools/gpg"),
            ("gpg.ssh.program", "./sign"),
            ("gpg.ssh.defaultKeyCommand", "sh tools/key"),
        ] {
            let (_dir, root) = repo();
            git_in(&root, &["config", key, value]);
            let why = program_refusal(&root).unwrap_or_else(|| panic!("{key}"));
            assert!(why.to_lowercase().contains(&key.to_lowercase()), "{why}");
            assert_eq!(edit_refusal(&root), Some(why));
        }
        let (_dir, root) = repo();
        // Turned off for Waylode's own calls, so no reason to refuse.
        git_in(&root, &["config", "core.fsmonitor", "tools/watch"]);
        git_in(&root, &["config", "diff.external", "./difft"]);
        git_in(
            &root,
            &["config", "filter.lfs.clean", "git-lfs clean -- %f"],
        );
        assert_eq!(edit_refusal(&root), None);
        script(&root.join(".git/hooks/post-index-change"), "#!/bin/sh\n");
        assert!(edit_refusal(&root).unwrap().contains("post-index-change"));
        assert_eq!(program_refusal(&root), None);
    }

    /// A status read and the index hook.
    #[test]
    fn waylodes_own_reads_do_not_run_a_post_index_change_hook() {
        let (_dir, root) = repo();
        git_in(&root, &["config", "user.name", "Test"]);
        git_in(&root, &["config", "user.email", "test@example.com"]);
        std::fs::write(root.join("a.txt"), "a\n").unwrap();
        git_in(&root, &["add", "a.txt"]);
        git_in(&root, &["commit", "-q", "-m", "a"]);
        let outside = tempfile::tempdir().unwrap();
        let marker = outside.path().join("ran");
        git_in(&root, &["config", "core.hooksPath", "hooks"]);
        script(
            &root.join("hooks/post-index-change"),
            &format!("#!/bin/sh\ntouch '{}'\n", marker.display()),
        );
        std::fs::write(root.join("a.txt"), "a\n").unwrap();
        let path = root.to_string_lossy();
        crate::engine::worktree::user_changed_paths_before_removal(&path).expect("status");
        crate::engine::index_notes::index_notes(&root).expect("index");
        assert!(!marker.exists());
    }

    #[test]
    fn a_change_to_what_the_hooks_run_is_named() {
        let (_dir, root) = repo();
        let changed: Vec<String> = ["src/a.rs", ".husky/pre-commit", "tools/lint.sh"]
            .map(str::to_string)
            .to_vec();
        assert!(hook_files_changed(&root, &changed).is_empty(), "no hooks");
        script(
            &root.join(".git/hooks/pre-commit"),
            "#!/bin/sh\nexec tools/lint.sh\n",
        );
        assert_eq!(
            hook_files_changed(&root, &changed),
            [".husky/pre-commit", "tools/lint.sh"]
        );
    }
}
