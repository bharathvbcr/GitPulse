// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Git's output format and environment are pinned, whatever the developer's
//! own configuration and shell say.
//!
//! Each case sets a user-level setting that changes what git prints or what a
//! pathspec matches, runs the real engine against a real repository, and checks
//! what the parsers would have read. The settings live in the repository's own
//! config or in this process's environment, which is exactly where a developer
//! (or a CI image) puts them.

mod common;
use common::{run_git, trust_repo};
use std::path::Path;
use std::process::Command;
#[cfg(unix)]
use waylode_lib::engine::git_writer::MergeMode;
use waylode_lib::engine::{GitReader, GitWriter};
use waylode_lib::graph::RefScope;
use waylode_lib::procguard::LockedSpawn;

fn repo() -> tempfile::TempDir {
    common::unmetered_spawns();
    let dir = tempfile::tempdir().expect("tempdir");
    run_git(dir.path(), &["init", "-q", "-b", "main"]);
    run_git(dir.path(), &["config", "commit.gpgsign", "false"]);
    dir
}

fn commit_file(dir: &Path, name: &str, body: &str) {
    std::fs::write(dir.join(name), body).expect("write fixture");
    run_git(dir, &["add", "--", name]);
    run_git(dir, &["commit", "-q", "-m", name]);
}

fn head(dir: &Path) -> String {
    let out = Command::new("git")
        .args(["rev-parse", "HEAD"])
        .current_dir(dir)
        .output_locked()
        .expect("git rev-parse");
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

fn is_oid(id: &str) -> bool {
    matches!(id.len(), 40 | 64) && id.bytes().all(|b| b.is_ascii_hexdigit())
}

/// `log.showSignature=true` prints "No signature" (or the verification result)
/// ahead of the id of a signed commit, so a node id became
/// "No signature\n<sha>" and every child dangled. An SSH key keeps the signed
/// commit hermetic: no gpg, no keyring.
#[test]
fn log_showsignature_never_reaches_a_commit_id() {
    // Every test takes the environment turn: a spawned child inherits an edit.
    let _serial = common::env::env_serial();
    let dir = repo();
    let key = dir.path().join("signing-key");
    let keygen = Command::new("ssh-keygen")
        .args(["-q", "-t", "ed25519", "-N", ""])
        .arg("-f")
        .arg(&key)
        .output_locked()
        .expect("ssh-keygen is required to sign the fixture commit");
    assert!(keygen.status.success(), "ssh-keygen failed");
    run_git(dir.path(), &["config", "gpg.format", "ssh"]);
    run_git(
        dir.path(),
        &[
            "config",
            "user.signingkey",
            &format!("{}.pub", key.display()),
        ],
    );
    std::fs::write(dir.path().join("a.txt"), "a").unwrap();
    run_git(dir.path(), &["add", "--", "a.txt"]);
    run_git(dir.path(), &["commit", "-q", "-S", "-m", "signed"]);
    commit_file(dir.path(), "b.txt", "b");
    run_git(dir.path(), &["config", "log.showSignature", "true"]);
    trust_repo(dir.path());
    let path = dir.path().to_str().unwrap();

    let page = GitReader::read_commit_history_paged(path, 0, 50, None, None, RefScope::Named)
        .expect("history page");
    assert!(page.len() >= 2, "expected both commits, got {}", page.len());
    for node in &page {
        assert!(
            is_oid(&node.id),
            "node id is not an object id: {:?}",
            node.id
        );
        assert!(
            node.parent_ids.iter().all(|parent| is_oid(parent)),
            "parent ids are not object ids: {:?}",
            node.parent_ids
        );
    }
    let details = GitReader::get_commit_details(path, &head(dir.path())).expect("details");
    assert!(is_oid(&details.id), "details id: {:?}", details.id);
}

/// `color.ui=always` put ANSI escapes in the diff viewer and `diff.external`
/// replaced git's diff with a program's output.
#[test]
fn colour_and_external_diff_settings_do_not_reach_the_diff() {
    // Every test takes the environment turn: a spawned child inherits an edit.
    let _serial = common::env::env_serial();
    let dir = repo();
    commit_file(dir.path(), "a.txt", "one\n");
    std::fs::write(dir.path().join("a.txt"), "two\n").unwrap();
    for (key, value) in [
        ("color.ui", "always"),
        ("color.diff", "always"),
        ("diff.external", "/usr/bin/false"),
        ("diff.noprefix", "true"),
    ] {
        run_git(dir.path(), &["config", key, value]);
    }
    trust_repo(dir.path());
    let path = dir.path().to_str().unwrap();

    let unstaged = GitReader::get_file_diff(path, "a.txt", false, false).expect("diff");
    assert!(
        unstaged.text.starts_with("diff --git a/a.txt b/a.txt"),
        "diff did not start with git's own header: {:?}",
        unstaged.text.lines().next()
    );
    assert!(!unstaged.text.contains('\x1b'), "ANSI escapes in the diff");

    let committed = GitReader::get_commit_diff(path, &head(dir.path())).expect("commit diff");
    assert!(
        !committed.text.contains('\x1b'),
        "ANSI escapes in a commit diff"
    );
    assert!(
        committed.text.contains("diff --git a/a.txt b/a.txt"),
        "external diff or prefix settings changed the commit diff: {:?}",
        committed.text.lines().next()
    );
}

/// `GIT_LITERAL_PATHSPECS=1` in the parent turns the `:(literal)` magic the
/// writers prepend into literal text, so staging `f*.txt` failed or matched
/// something other than the file named.
#[test]
fn ambient_pathspec_switches_do_not_retarget_stage() {
    // Every test takes the environment turn: a spawned child inherits an edit.
    let serial = common::env::env_serial();
    let dir = repo();
    commit_file(dir.path(), "base.txt", "base");
    // `*` is not a legal Windows NTFS filename character; `[a]` is legal on
    // Windows and is still a glob metacharacter to git that would match
    // `fa.txt` if literal pathspecs or the ambient pathspec strips broke.
    let glob_name = if cfg!(windows) { "f[a].txt" } else { "f*.txt" };
    std::fs::write(dir.path().join(glob_name), "star").unwrap();
    std::fs::write(dir.path().join("fa.txt"), "other").unwrap();
    trust_repo(dir.path());
    let path = dir.path().to_str().unwrap();

    let names = [
        "GIT_LITERAL_PATHSPECS",
        "GIT_GLOB_PATHSPECS",
        "GIT_ICASE_PATHSPECS",
    ];
    let mut pins = common::env::bind_env(&serial);
    for name in names {
        pins = pins.set(name, "1");
    }
    let staged = GitWriter::stage_file(path, glob_name);
    drop(pins);
    staged.expect("stage the one glob-named file literally");

    let cached = Command::new("git")
        .args(["diff", "--cached", "--name-only", "-z"])
        .current_dir(dir.path())
        .output_locked()
        .expect("git diff --cached");
    assert_eq!(
        String::from_utf8_lossy(&cached.stdout).trim_end_matches('\0'),
        glob_name,
        "staging touched something other than the file named"
    );
}

/// `%ad` honours `log.date`; a developer's `relative` would freeze "2 minutes
/// ago" into the commit panel.
#[test]
fn log_date_does_not_change_the_commit_dates() {
    // Every test takes the environment turn: a spawned child inherits an edit.
    let _serial = common::env::env_serial();
    let dir = repo();
    commit_file(dir.path(), "a.txt", "a");
    run_git(dir.path(), &["config", "log.date", "relative"]);
    trust_repo(dir.path());

    let details = GitReader::get_commit_details(dir.path().to_str().unwrap(), &head(dir.path()))
        .expect("details");
    assert!(
        !details.author_date.contains("ago") && !details.committer_date.contains("ago"),
        "log.date reached the dates: {:?} / {:?}",
        details.author_date,
        details.committer_date
    );
}

/// Forward-slash path spelling usable inside `#!/bin/sh` Git hooks and
/// `textconv` scripts on both Unix and Git for Windows's MSYS2 `sh`.
fn sh_path(path: &Path) -> String {
    let text = path.to_string_lossy();
    let plain = match text.strip_prefix(r"\\?\") {
        Some(rest) => match rest.strip_prefix(r"UNC\") {
            Some(unc) => format!(r"\\{unc}"),
            None => rest.to_string(),
        },
        None => text.into_owned(),
    };
    plain.replace('\\', "/")
}

/// Single-quoted POSIX shell token so temp directories with spaces or
/// apostrophes never split inside `#!/bin/sh` hooks or `diff.<driver>.textconv`.
fn sh_quote(path: &Path) -> String {
    format!("'{}'", sh_path(path).replace('\'', "'\\''"))
}

/// Executable `body` (a `/bin/sh` script) written at `path`.
fn write_script(path: &Path, body: &str) {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).expect("create script parent");
    }
    std::fs::write(path, body).expect("write script");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).expect("chmod");
    }
}

/// A user's `diff.<driver>.textconv` ran on repository bytes for `diff`, `show`,
/// `log -p` and `blame`: the converter's text came back as the "patch" and as
/// the blamed lines. The converter here writes a marker file when it runs, so
/// the test sees both that it did not run and that git's own output came back.
#[test]
fn textconv_drivers_never_run_for_diffs_or_blame() {
    // Every test takes the environment turn: a spawned child inherits an edit.
    let _serial = common::env::env_serial();
    let dir = repo();
    let tools = tempfile::tempdir().expect("tools dir");
    let marker = tools.path().join("textconv-ran");
    let converter = tools.path().join("convert.sh");
    write_script(
        &converter,
        &format!(
            "#!/bin/sh\n: > {}\necho CONVERTED-BY-TEXTCONV\n",
            sh_quote(&marker)
        ),
    );
    run_git(
        dir.path(),
        &["config", "diff.x.textconv", &sh_quote(&converter)],
    );
    std::fs::write(dir.path().join(".gitattributes"), "*.bin diff=x\n").unwrap();
    run_git(dir.path(), &["add", "--", ".gitattributes"]);
    run_git(dir.path(), &["commit", "-q", "-m", "attributes"]);
    commit_file(dir.path(), "a.bin", "one\n");
    let first = head(dir.path());
    commit_file(dir.path(), "a.bin", "one\ntwo\n");
    let second = head(dir.path());
    std::fs::write(dir.path().join("a.bin"), "one\ntwo\nthree\n").unwrap();
    trust_repo(dir.path());
    let path = dir.path().to_str().unwrap();

    let worktree = GitReader::get_file_diff(path, "a.bin", false, false).expect("file diff");
    let commit = GitReader::get_commit_file_diff(path, &second, "a.bin").expect("commit file diff");
    let range = GitReader::get_range_diff(path, &first, &second).expect("range diff");
    let blame = GitReader::get_file_blame(path, "a.bin", None).expect("blame");
    let blame_at = GitReader::get_file_blame(path, "a.bin", Some(&second)).expect("blame at");

    assert!(!marker.exists(), "the textconv driver ran");
    for (label, text) in [
        ("working-tree diff", &worktree.text),
        ("commit file diff", &commit.text),
        ("range diff", &range.text),
    ] {
        assert!(
            !text.contains("CONVERTED-BY-TEXTCONV"),
            "{label} is converter text: {text:?}"
        );
        assert!(text.contains("@@"), "{label} is not a patch: {text:?}");
    }
    assert!(worktree.text.contains("+three"), "{:?}", worktree.text);
    assert!(commit.text.contains("+two"), "{:?}", commit.text);
    for lines in [&blame, &blame_at] {
        assert!(
            lines.iter().any(|l| l.content == "two"),
            "blame did not return the file's own lines: {lines:?}"
        );
        assert!(lines.iter().all(|l| l.content != "CONVERTED-BY-TEXTCONV"));
    }
}

/// The contents of the environment variables a hook saw, one `NAME=value` line
/// each (`<unset>` for a name the hook did not inherit).
fn commit_and_record_hook_locale(dir: &Path) -> String {
    let record = dir.join(".git").join("hook-locale.txt");
    write_script(
        &dir.join(".git").join("hooks").join("pre-commit"),
        &format!(
            "#!/bin/sh\nprintf 'LC_ALL=%s\\nLC_CTYPE=%s\\nLANG=%s\\nLC_MESSAGES=%s\\nLANGUAGE=%s\\n' \
             \"${{LC_ALL-<unset>}}\" \"${{LC_CTYPE-<unset>}}\" \"${{LANG-<unset>}}\" \
             \"${{LC_MESSAGES-<unset>}}\" \"${{LANGUAGE-<unset>}}\" > {}\n",
            sh_quote(&record)
        ),
    );
    run_git(dir, &["config", "user.name", "Test User"]);
    run_git(dir, &["config", "user.email", "test@example.com"]);
    std::fs::write(dir.join("hooked.txt"), "x\n").unwrap();
    run_git(dir, &["add", "--", "hooked.txt"]);
    trust_repo(dir);
    GitWriter::commit(dir.to_str().unwrap(), "from gitpulse", false).expect("commit");
    std::fs::read_to_string(&record)
        .expect("the pre-commit hook ran and recorded its env")
        .replace("\r\n", "\n")
}

/// A hook run from GitPulse's commit path sees the user's `LANG`, not
/// `LC_ALL=C` (which Ruby reads as US-ASCII), while git's messages are pinned
/// to English by `LC_MESSAGES` and `LANGUAGE`.
#[test]
fn a_hook_sees_the_users_lang_and_no_lc_all() {
    let serial = common::env::env_serial();
    let dir = repo();
    let _env = common::env::bind_env(&serial)
        .set("LANG", "en_US.UTF-8")
        .remove("LC_ALL")
        .remove("LC_CTYPE");
    let seen = commit_and_record_hook_locale(dir.path());
    assert!(seen.contains("LC_ALL=<unset>\n"), "{seen}");
    assert!(seen.contains("LANG=en_US.UTF-8\n"), "{seen}");
    assert!(seen.contains("LC_CTYPE=<unset>\n"), "{seen}");
    assert!(seen.contains("LC_MESSAGES=C\n"), "{seen}");
    assert!(seen.contains("LANGUAGE=C\n"), "{seen}");
}

/// A parent `LC_ALL` with no `LANG`/`LC_CTYPE` is the user's only statement of
/// an encoding: it moves to `LC_CTYPE` (and `LC_ALL` goes) so the hook keeps it.
/// Messages stay English through `LC_MESSAGES`/`LANGUAGE`, which the hook sees.
#[test]
fn an_lc_all_only_parent_reaches_the_hook_as_lc_ctype() {
    let serial = common::env::env_serial();
    let dir = repo();
    let _env = common::env::bind_env(&serial)
        .set("LC_ALL", "de_DE.UTF-8")
        .remove("LANG")
        .remove("LC_CTYPE");
    let seen = commit_and_record_hook_locale(dir.path());
    assert!(seen.contains("LC_ALL=<unset>\n"), "{seen}");
    assert!(seen.contains("LC_CTYPE=de_DE.UTF-8\n"), "{seen}");
    assert!(seen.contains("LC_MESSAGES=C\n"), "{seen}");
    assert!(seen.contains("LANGUAGE=C\n"), "{seen}");
}

/// [`repo`] with a configured identity, for the tests that commit through git
/// itself (merge, stash) or that read the identity back.
fn repo_with_identity() -> tempfile::TempDir {
    let dir = repo();
    run_git(dir.path(), &["config", "user.name", "Test User"]);
    run_git(dir.path(), &["config", "user.email", "test@example.com"]);
    dir
}

#[cfg(unix)]
const BREW_GIT_DIR: &str = "/opt/homebrew/bin";

/// The PATH that puts a gettext-enabled git with a German catalog first, or
/// `None` when this machine has none (English is then inferred, not verified).
#[cfg(unix)]
fn translating_git_path() -> Option<String> {
    let git = Path::new(BREW_GIT_DIR).join("git");
    if !git.exists() {
        return None;
    }
    let probe = tempfile::tempdir().ok()?;
    let out = Command::new(&git)
        .arg("status")
        .current_dir(probe.path())
        .env_remove("LC_ALL")
        .env("GIT_CEILING_DIRECTORIES", probe.path().parent()?)
        .env("LANG", "de_DE.UTF-8")
        .env("LC_MESSAGES", "de_DE.UTF-8")
        .env("LANGUAGE", "de")
        .output_locked()
        .ok()?;
    let text = String::from_utf8_lossy(&out.stderr);
    (!text.contains("not a git repository")).then(|| {
        format!(
            "{BREW_GIT_DIR}:{}",
            std::env::var("PATH").unwrap_or_default()
        )
    })
}

/// With the parent speaking German (LANG, LC_MESSAGES and LANGUAGE all set), the
/// parsers must still read English: a conflict is reported as `CONFLICT`, and an
/// unborn HEAD reads as an empty history rather than an error.
#[cfg(unix)]
#[test]
fn parsers_read_english_under_a_german_parent() {
    let serial = common::env::env_serial();
    let Some(path) = translating_git_path() else {
        // A check that could not run must not read as one that passed: CI sets
        // the variable where a translating git is installed, and a missing one
        // is then a failure.
        assert!(
            std::env::var("GITPULSE_REQUIRE_LOCALIZED_GIT").as_deref() != Ok("1"),
            "GITPULSE_REQUIRE_LOCALIZED_GIT=1 but no gettext-enabled git with a de catalog was found"
        );
        eprintln!("SKIPPED: no gettext-enabled git with a de/fr catalog found");
        return;
    };
    let dir = repo_with_identity();
    let _env = common::env::bind_env(&serial)
        .set("PATH", &path)
        .set("LANG", "de_DE.UTF-8")
        .set("LC_MESSAGES", "de_DE.UTF-8")
        .set("LANGUAGE", "de")
        .remove("LC_ALL");
    let p = dir.path().to_str().unwrap();
    trust_repo(dir.path());

    let unborn = GitReader::read_commit_history_paged(p, 0, 10, None, None, RefScope::Named);
    assert!(
        unborn.as_ref().is_ok_and(|v| v.is_empty()),
        "unborn HEAD was not recognised under a German parent: {unborn:?}"
    );

    commit_file(dir.path(), "a.txt", "base\n");
    run_git(dir.path(), &["checkout", "-q", "-b", "side"]);
    commit_file(dir.path(), "a.txt", "side\n");
    run_git(dir.path(), &["checkout", "-q", "main"]);
    commit_file(dir.path(), "a.txt", "main\n");
    let err = GitWriter::merge_branch(p, "side", MergeMode::Default, &mut |_| Ok(()))
        .expect_err("conflicting merge");
    assert!(
        err.message().contains("CONFLICT"),
        "merge conflict text was not English: {}",
        err.message()
    );
}

/// `git stash show -p` prints a patch through the same diff machinery, so a
/// `diff.<driver>.textconv` runs on it unless `--no-textconv` is passed.
#[test]
fn stash_show_never_runs_a_textconv_driver() {
    let _serial = common::env::env_serial();
    let dir = repo_with_identity();
    let tools = tempfile::tempdir().expect("tools");
    let marker = tools.path().join("ran");
    let converter = tools.path().join("convert.sh");
    write_script(
        &converter,
        &format!("#!/bin/sh\n: > {}\necho CONVERTED\n", sh_quote(&marker)),
    );
    run_git(
        dir.path(),
        &["config", "diff.x.textconv", &sh_quote(&converter)],
    );
    std::fs::write(dir.path().join(".gitattributes"), "*.bin diff=x\n").unwrap();
    run_git(dir.path(), &["add", "--", ".gitattributes"]);
    run_git(dir.path(), &["commit", "-q", "-m", "attrs"]);
    commit_file(dir.path(), "a.bin", "one\n");
    std::fs::write(dir.path().join("a.bin"), "one\ntwo\n").unwrap();
    run_git(dir.path(), &["stash", "push", "-q"]);
    let oid = Command::new("git")
        .args(["rev-parse", "refs/stash"])
        .current_dir(dir.path())
        .output_locked()
        .expect("rev-parse");
    let oid = String::from_utf8_lossy(&oid.stdout).trim().to_string();
    trust_repo(dir.path());

    let shown =
        waylode_lib::engine::stash::show(dir.path().to_str().unwrap(), &oid).expect("stash show");
    assert!(!marker.exists(), "the textconv driver ran for stash show");
    assert!(
        !shown.text.contains("CONVERTED") && shown.text.contains("+two"),
        "stash patch is converter text: {:?}",
        shown.text
    );
}

fn git_var_author(dir: &Path, env: &[(&str, &str)]) -> (bool, String) {
    let mut cmd = Command::new("git");
    cmd.args(["var", "GIT_AUTHOR_IDENT"])
        .current_dir(dir)
        .env_remove("EMAIL")
        .env_remove("GIT_COMMITTER_NAME")
        .env_remove("GIT_COMMITTER_EMAIL")
        .env_remove("GIT_AUTHOR_NAME")
        .env_remove("GIT_AUTHOR_EMAIL");
    for (k, v) in env {
        cmd.env(k, v);
    }
    let out = cmd.output_locked().expect("git var");
    (
        out.status.success(),
        String::from_utf8_lossy(&out.stdout).trim().to_string(),
    )
}

/// git >= 2.22 resolves `author.name` / `author.email` ahead of `user.*` for the
/// author ident.
#[test]
fn identity_honours_author_config_keys_like_git_var() {
    let serial = common::env::env_serial();
    let dir = repo_with_identity();
    let _env = common::env::bind_env(&serial)
        .remove("EMAIL")
        .remove("GIT_AUTHOR_NAME")
        .remove("GIT_AUTHOR_EMAIL")
        .remove("GIT_COMMITTER_NAME")
        .remove("GIT_COMMITTER_EMAIL");
    run_git(dir.path(), &["config", "author.name", "Author Cfg"]);
    run_git(
        dir.path(),
        &["config", "author.email", "author@example.com"],
    );
    trust_repo(dir.path());
    let (ok, line) = git_var_author(dir.path(), &[]);
    assert!(
        ok && line.starts_with("Author Cfg <author@example.com>"),
        "{line}"
    );
    let id = GitWriter::identity(dir.path().to_str().unwrap()).expect("identity");
    assert_eq!(
        id.name.as_deref(),
        Some("Author Cfg"),
        "git var said: {line}"
    );
    assert_eq!(
        id.email.as_deref(),
        Some("author@example.com"),
        "git var said: {line}"
    );
}

/// An empty `GIT_AUTHOR_NAME` makes `git var` (and `git commit`) refuse, even
/// with `user.name` set; `identity()` must not report a complete identity for a
/// state in which git would not record a commit.
#[test]
fn identity_is_incomplete_when_git_refuses_an_empty_author_name() {
    let serial = common::env::env_serial();
    let dir = repo_with_identity();
    let _env = common::env::bind_env(&serial)
        .remove("EMAIL")
        .set("GIT_AUTHOR_NAME", "")
        .remove("GIT_AUTHOR_EMAIL")
        .remove("GIT_COMMITTER_NAME")
        .remove("GIT_COMMITTER_EMAIL");
    trust_repo(dir.path());
    let (ok, line) = git_var_author(dir.path(), &[("GIT_AUTHOR_NAME", "")]);
    assert!(!ok, "git var unexpectedly accepted an empty name: {line}");
    let id = GitWriter::identity(dir.path().to_str().unwrap()).expect("identity");
    assert!(
        !id.is_complete(),
        "identity() is complete ({id:?}) where `git var` refuses"
    );
}

/// Every Git network subprocess (`fetch`, `pull`, `push`, `clone`) must strip
/// inherited `SSH_ASKPASS`, force `SSH_ASKPASS_REQUIRE=never`, inject
/// `-c core.sshCommand=ssh -o BatchMode=yes` (while leaving `git config --list`
/// untouched), fail fast without prompting, and classify OpenSSH auth and
/// host-key errors with actionable remediation guidance.
#[cfg(unix)]
#[test]
fn non_interactive_ssh_guards_and_error_classification_across_remote_ops() {
    use std::os::unix::fs::PermissionsExt;
    use std::time::{Duration, Instant};
    use waylode_lib::engine::git_cli::{git_text, should_pin_non_interactive_ssh};

    let serial = common::env::env_serial();
    let bin_dir = tempfile::tempdir().expect("bin tempdir");
    let mode_file = bin_dir.path().join("mode");
    let fake_ssh = bin_dir.path().join("ssh");
    let script = format!(
        "#!/bin/sh\n\
         has_batch=0\n\
         for a in \"$@\"; do\n\
           if [ \"$a\" = \"BatchMode=yes\" ]; then\n\
             has_batch=1\n\
           fi\n\
         done\n\
         if [ \"$has_batch\" != \"1\" ]; then\n\
           echo 'FAKE_SSH_ERROR: missing BatchMode=yes' >&2\n\
           exit 99\n\
         fi\n\
         if [ -n \"${{SSH_ASKPASS:-}}\" ]; then\n\
           echo 'FAKE_SSH_ERROR: SSH_ASKPASS leaked' >&2\n\
           exit 98\n\
         fi\n\
         if [ \"${{SSH_ASKPASS_REQUIRE:-}}\" != \"never\" ]; then\n\
           echo 'FAKE_SSH_ERROR: SSH_ASKPASS_REQUIRE not never' >&2\n\
           exit 97\n\
         fi\n\
         mode=$(cat '{0}' 2>/dev/null || echo auth)\n\
         case \"$mode\" in\n\
           changed)\n\
             echo 'WARNING: REMOTE HOST IDENTIFICATION HAS CHANGED!' >&2\n\
             echo 'Offending ED25519 key in /home/u/.ssh/known_hosts:12' >&2\n\
             echo 'Host key verification failed.' >&2\n\
             ;;\n\
           algo)\n\
             echo 'Unable to negotiate with 10.0.0.1 port 22: no matching host key type found.' >&2\n\
             ;;\n\
           hostkey)\n\
             echo 'Host key verification failed.' >&2\n\
             ;;\n\
           *)\n\
             echo 'git@example.test: Permission denied (publickey).' >&2\n\
             ;;\n\
         esac\n\
         exit 255\n",
        mode_file.display()
    );
    waylode_lib::procguard::with_inheritance_lock(|| {
        std::fs::write(&fake_ssh, script).expect("write fake ssh");
        std::fs::set_permissions(&fake_ssh, std::fs::Permissions::from_mode(0o755))
            .expect("chmod fake ssh");
    });

    let dir = repo_with_identity();
    commit_file(dir.path(), "README.md", "hello\n");
    run_git(
        dir.path(),
        &["remote", "add", "origin", "git@example.test:org/repo.git"],
    );
    trust_repo(dir.path());

    // Confirm predicate exclusions and inclusions.
    assert!(should_pin_non_interactive_ssh(&["fetch", "origin"]));
    assert!(should_pin_non_interactive_ssh(&["pull", "--ff-only"]));
    assert!(should_pin_non_interactive_ssh(&["push", "origin", "main"]));
    assert!(should_pin_non_interactive_ssh(&["clone", "u", "d"]));
    assert!(!should_pin_non_interactive_ssh(&["config", "--list"]));
    assert!(!should_pin_non_interactive_ssh(&["version"]));
    assert!(!should_pin_non_interactive_ssh(&["--version"]));

    let base_path = std::env::var_os("PATH").unwrap_or_default();
    let with_fake_ssh = std::env::join_paths(
        std::iter::once(bin_dir.path().to_path_buf()).chain(std::env::split_paths(&base_path)),
    )
    .expect("join PATH");
    let _env = common::env::bind_env(&serial)
        .set("PATH", with_fake_ssh)
        .set("SSH_ASKPASS", "/usr/bin/false")
        .set("SSH_ASKPASS_REQUIRE", "force");

    // `git config --list` must not leak our injected core.sshCommand pin.
    let cfg_list = git_text(dir.path(), &["config", "--list"]).expect("git config --list");
    assert!(
        !cfg_list
            .to_ascii_lowercase()
            .contains("core.sshcommand=ssh -o batchmode=yes"),
        "git config --list must not expose injected core.sshCommand: {cfg_list}"
    );

    for (mode, expected_hint) in [
        ("auth", "ssh-add"),
        ("hostkey", "known_hosts"),
        ("changed", "has changed"),
        ("algo", "HostKeyAlgorithms"),
    ] {
        std::fs::write(&mode_file, mode).expect("write mode");
        for args in [
            &["fetch", "origin"][..],
            &["pull", "origin", "main"][..],
            &["push", "origin", "main"][..],
        ] {
            let started = Instant::now();
            let err =
                git_text(dir.path(), args).expect_err(&format!("{args:?} ({mode}) must fail"));
            let elapsed = started.elapsed();
            assert!(
                elapsed < Duration::from_secs(2),
                "{args:?} ({mode}) took {elapsed:?}, expected < 2s"
            );
            let msg = err.message();
            assert!(
                !msg.contains("FAKE_SSH_ERROR"),
                "{args:?} ({mode}) failed guard check: {msg}"
            );
            assert!(
                msg.contains(expected_hint),
                "{args:?} ({mode}) missing {expected_hint} guidance: {msg}"
            );
        }

        let clone_parent = tempfile::tempdir().expect("clone parent");
        let clone_dst = clone_parent.path().join("cloned");
        let started = Instant::now();
        let err = GitWriter::clone_repo(
            "git@example.test:org/repo.git",
            &clone_dst.to_string_lossy(),
        )
        .expect_err(&format!("clone ({mode}) must fail"));
        let elapsed = started.elapsed();
        assert!(
            elapsed < Duration::from_secs(2),
            "clone ({mode}) took {elapsed:?}, expected < 2s"
        );
        let msg = err.message();
        assert!(
            !msg.contains("FAKE_SSH_ERROR"),
            "clone ({mode}) failed guard check: {msg}"
        );
        assert!(
            msg.contains(expected_hint),
            "clone ({mode}) missing {expected_hint} guidance: {msg}"
        );
    }

    // Repeated-run verification: 5 runs must all fail fast well under 2 seconds.
    std::fs::write(&mode_file, "auth").expect("write auth mode");
    let mut fetch_ms = Vec::with_capacity(5);
    let mut clone_ms = Vec::with_capacity(5);
    for run in 0..5 {
        let t0 = Instant::now();
        let err = git_text(dir.path(), &["fetch", "origin"]).expect_err("fetch must fail");
        let dt = t0.elapsed();
        assert!(err.message().contains("ssh-add"));
        assert!(dt < Duration::from_secs(2), "run {run} fetch took {dt:?}");
        fetch_ms.push(dt.as_millis());

        let clone_parent = tempfile::tempdir().expect("clone parent");
        let clone_dst = clone_parent.path().join("cloned");
        let t1 = Instant::now();
        let err = GitWriter::clone_repo(
            "git@example.test:org/repo.git",
            &clone_dst.to_string_lossy(),
        )
        .expect_err("clone must fail");
        let dt = t1.elapsed();
        assert!(err.message().contains("ssh-add"));
        assert!(dt < Duration::from_secs(2), "run {run} clone took {dt:?}");
        clone_ms.push(dt.as_millis());
    }
    eprintln!("repeated-run SSH failure timings (ms): fetch={fetch_ms:?} clone={clone_ms:?}");
}

/// A fetch and a clone that OpenSSH refuses say why, in front of what it wrote.
#[cfg(unix)]
#[test]
fn a_fetch_and_a_clone_that_ssh_refuses_say_why() {
    use std::os::unix::fs::PermissionsExt;

    let serial = common::env::env_serial();
    let bin_dir = tempfile::tempdir().expect("bin tempdir");
    let said = bin_dir.path().join("said");
    let fake_ssh = bin_dir.path().join("ssh");
    let script = format!("#!/bin/sh\ncat '{}' >&2\nexit 255\n", said.display());
    waylode_lib::procguard::with_inheritance_lock(|| {
        std::fs::write(&fake_ssh, script).expect("write fake ssh");
        std::fs::set_permissions(&fake_ssh, std::fs::Permissions::from_mode(0o755))
            .expect("chmod fake ssh");
    });

    let dir = repo_with_identity();
    commit_file(dir.path(), "README.md", "hello\n");
    let url = "git@example.test:org/repo.git";
    run_git(dir.path(), &["remote", "add", "origin", url]);
    trust_repo(dir.path());

    let base_path = std::env::var_os("PATH").unwrap_or_default();
    let with_fake_ssh = std::env::join_paths(
        std::iter::once(bin_dir.path().to_path_buf()).chain(std::env::split_paths(&base_path)),
    )
    .expect("join PATH");
    let _env = common::env::bind_env(&serial).set("PATH", with_fake_ssh);

    for (stderr, why) in [
        (
            "git@example.test: Permission denied (publickey).\n",
            "The remote refused your credentials.",
        ),
        (
            "Host key verification failed.\n",
            "This computer does not trust the remote's SSH host key yet.",
        ),
        (
            "@    WARNING: REMOTE HOST IDENTIFICATION HAS CHANGED!     @\nHost key verification failed.\n",
            "The remote's SSH host key is not the one this computer has on record.",
        ),
        (
            "Unable to negotiate with 10.0.0.1 port 22: no matching host key type found. Their offer: ssh-rsa\n",
            "SSH and the remote share no host key algorithm",
        ),
    ] {
        std::fs::write(&said, stderr).expect("write what ssh says");
        let fetched = GitWriter::fetch(&dir.path().to_string_lossy(), Some("origin"))
            .expect_err("the fetch must fail");
        assert!(fetched.message().starts_with(why), "fetch: {fetched:?}");

        let parent = tempfile::tempdir().expect("clone parent");
        let cloned = GitWriter::clone_repo(url, &parent.path().join("cloned").to_string_lossy())
            .expect_err("the clone must fail");
        assert!(cloned.message().contains(why), "clone: {cloned:?}");
    }
}
