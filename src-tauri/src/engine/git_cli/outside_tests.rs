// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Which git a command starts, and what that git starts by name. The rule itself has its
//! case table in `engine/process/outside_tests.rs`; here it is asked through the builder.

use super::*;
use crate::repository_trust::TrustScope;

const LEFT_OUT: RepositoryFolders = RepositoryFolders::LeftOut;

/// A repository and folders beside it, named without links.
struct Project {
    _dir: tempfile::TempDir,
    base: PathBuf,
}

impl Project {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let base = crate::engine::process::canonicalize_plain(dir.path()).unwrap();
        let project = Self { _dir: dir, base };
        project.write("repo/.git/HEAD", "ref: refs/heads/main\n");
        for part in ["objects", "refs"] {
            std::fs::create_dir_all(project.at("repo/.git").join(part)).unwrap();
        }
        project
    }

    fn at(&self, name: &str) -> PathBuf {
        name.split('/')
            .fold(self.base.clone(), |path, part| path.join(part))
    }

    fn write(&self, name: &str, text: &str) {
        let path = self.at(name);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }

    /// A program that leaves the file `ran-<its name>` in its folder, then runs `then`.
    fn program(&self, name: &str, then: &str) {
        self.script(
            name,
            &format!("#!/bin/sh\n: > \"${{0%/*}}/ran-${{0##*/}}\"\n{then}\n"),
        );
    }

    fn script(&self, name: &str, text: &str) {
        self.write(name, text);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::Permissions::from_mode(0o755);
            std::fs::set_permissions(self.at(name), mode).unwrap();
        }
    }

    fn path(&self, folders: &[&str]) -> std::ffi::OsString {
        std::env::join_paths(folders.iter().map(|name| self.at(name))).unwrap()
    }

    /// A home folder with nothing in it, so that no folder Waylode adds has a git but the
    /// two fixed ones of a package manager.
    fn home(&self) -> std::ffi::OsString {
        self.at("home").into_os_string()
    }
}

fn git_file() -> &'static str {
    if cfg!(windows) {
        "git.exe"
    } else {
        "git"
    }
}

fn child_path(cmd: &Command) -> Vec<PathBuf> {
    cmd.get_envs()
        .find(|(name, _)| *name == "PATH")
        .and_then(|(_, value)| value)
        .map(|path| std::env::split_paths(path).collect())
        .unwrap_or_default()
}

/// Started for real through the runner every git goes through.
#[cfg(unix)]
#[test]
fn the_git_further_back_is_started_and_the_one_inside_is_not() {
    let project = Project::new();
    project.program("repo/tools/git", "");
    project.program("usr/bin/git", "echo git version 9.9.9");
    let path = project.path(&["repo/tools", "usr/bin"]);
    let repo = project.at("repo");
    for args in [&["version"][..], &["status"][..]] {
        let cmd = git_command_with_env(
            Some(&repo),
            args,
            Some(&path),
            Some(&project.home()),
            LEFT_OUT,
        );
        assert_eq!(cmd.get_program(), project.at("usr/bin/git"));
        assert!(!child_path(&cmd).contains(&project.at("repo/tools")));
        let mut cmd = cmd;
        cmd.current_dir(&project.base);
        let run = run_bounded(cmd, "git", Duration::from_secs(20), None).unwrap();
        assert_eq!(run.stdout, b"git version 9.9.9\n");
    }
    assert!(project.at("usr/bin/ran-git").exists());
    assert!(!project.at("repo/tools/ran-git").exists());
}

/// A git that is a script names its interpreter by `env`, which looks on the `PATH` git is
/// given. That holds for the question about its version too.
#[cfg(unix)]
#[test]
fn a_git_that_is_a_script_gets_its_interpreter_from_outside() {
    let project = Project::new();
    project.program("repo/tools/tool-shell", "exec /bin/sh \"$@\"");
    project.program("usr/bin/tool-shell", "exec /bin/sh \"$@\"");
    project.script(
        "usr/bin/git",
        "#!/usr/bin/env tool-shell\necho git version 9.9.9\n",
    );
    let path = project.path(&["repo/tools", "usr/bin"]);
    let repo = project.at("repo");
    let mut cmd = git_command_with_env(
        Some(&repo),
        &["version"],
        Some(&path),
        Some(&project.home()),
        LEFT_OUT,
    );
    cmd.current_dir(&project.base);
    let run = run_bounded(cmd, "git", Duration::from_secs(20), None).unwrap();
    assert_eq!(run.stdout, b"git version 9.9.9\n");
    assert!(project.at("usr/bin/ran-tool-shell").exists());
    assert!(!project.at("repo/tools/ran-tool-shell").exists());
}

/// A linked worktree, its repository, and what git's own options name.
#[test]
fn the_folders_a_command_is_about_all_count() {
    crate::engine::process::forget_damaged_repositories();
    let project = Project::new();
    let record = project.at("repo/.git/worktrees/lane");
    project.write("repo/.git/worktrees/lane/commondir", "../..\n");
    project.write(
        "repo/.git/worktrees/lane/gitdir",
        &format!("{}\n", project.at("lane/.git").display()),
    );
    project.write("lane/.git", &format!("gitdir: {}\n", record.display()));
    for name in ["repo/tools", "lane/tools", "usr/bin"] {
        project.program(&format!("{name}/{}", git_file()), "");
    }
    let path = project.path(&["repo/tools", "lane/tools", "usr/bin"]);
    let (repo, lane) = (project.at("repo"), project.at("lane"));
    let (dir, git_dir) = (
        repo.to_str().unwrap(),
        format!("--git-dir={}", project.at("repo/.git").display()),
    );
    let (elsewhere, base) = (project.at("empty"), project.base.to_str().unwrap());
    std::fs::create_dir_all(&elsewhere).unwrap();
    let empty = elsewhere.to_str().unwrap();
    for (at, args) in [
        (Some(&*repo), &["status"][..]),
        (Some(&*lane), &["status"][..]),
        (None, &["-C", dir, "status"][..]),
        (Some(&*elsewhere), &["-C", dir, "status"][..]),
        (None, &["-C", base, "-C", "repo", "status"][..]),
        (None, &[&*git_dir, "log"][..]),
        // Read from where git ends up, also when it is named first.
        (None, &["--git-dir", "../repo/.git", "-C", empty, "log"][..]),
        (None, &["--work-tree", dir, "status"][..]),
    ] {
        let cmd = git_command_with_env(at, args, Some(&path), Some(&project.home()), LEFT_OUT);
        assert_eq!(
            cmd.get_program(),
            project.at("usr/bin").join(git_file()),
            "{at:?} {args:?}"
        );
    }
    // What follows the subcommand is not an option of git's: it can be a message.
    let cmd = git_command_with_env(
        None,
        &["log", "-C", dir],
        Some(&path),
        Some(&project.home()),
        LEFT_OUT,
    );
    assert_eq!(cmd.get_program(), project.at("repo/tools").join(git_file()));
}

/// The folder that is judged is the one git ends up in: a `..` behind a link goes up from
/// where the link leads, and git gets every folder as it was written.
#[cfg(unix)]
#[test]
fn a_step_up_behind_a_link_is_judged_as_git_takes_it() {
    use std::os::unix::fs::symlink;
    let project = Project::new();
    std::fs::create_dir_all(project.at("repo/inner/deep")).unwrap();
    std::fs::create_dir_all(project.at("start")).unwrap();
    symlink(project.at("repo/inner/deep"), project.at("start/link")).unwrap();
    symlink(project.at("repo/.git/objects"), project.at("start/store")).unwrap();
    project.program("repo/tools/git", "");
    project.program("usr/bin/git", "");
    let path = project.path(&["repo/tools", "usr/bin"]);
    let up = project.at("start/link/..");
    let (dir, store) = (up.to_str().unwrap(), project.at("start/store/.."));
    let store = store.to_str().unwrap();
    let (tree_is, store_is) = (format!("--work-tree={dir}"), format!("--git-dir={store}"));
    for (at, args) in [
        (Some(&*up), &["status"][..]),
        (None, &["-C", dir, "status"][..]),
        (None, &["-C", dir, "-C", "deep/..", "status"][..]),
        (None, &["--work-tree", dir, "status"][..]),
        (None, &[&*tree_is, "status"][..]),
        (None, &["--git-dir", store, "log"][..]),
        (None, &[&*store_is, "log"][..]),
    ] {
        let cmd = git_command_with_env(at, args, Some(&path), Some(&project.home()), LEFT_OUT);
        assert_eq!(
            cmd.get_program(),
            project.at("usr/bin/git"),
            "{at:?} {args:?}"
        );
        assert_eq!(cmd.get_current_dir(), at, "{args:?}");
        // Some subcommands get options of Waylode's behind them, never before.
        let given: Vec<_> = cmd.get_args().collect();
        let written: Vec<_> = args.iter().map(std::ffi::OsStr::new).collect();
        assert!(
            given.windows(written.len()).any(|part| part == written),
            "{given:?}"
        );
    }
}

/// A `PATH` with relative folders, or too long for Waylode to add to, is searched as well.
#[cfg(unix)]
#[test]
fn every_path_gives_an_absolute_git() {
    let project = Project::new();
    project.program("repo/tools/git", "");
    project.program("usr/bin/git", "");
    let repo = project.at("repo");
    let mut long = project.path(&["repo/tools", "usr/bin"]);
    let filler = format!(":{}", project.at("filler").display());
    while long.len() < 70 * 1024 {
        long.push(&filler);
    }
    let mut relative = std::ffi::OsString::from("tools:.::");
    relative.push(project.path(&["repo/tools", "usr/bin"]));
    for path in [long, relative] {
        let cmd = git_command_with_env(
            Some(&repo),
            &["status"],
            Some(&path),
            Some(&project.home()),
            LEFT_OUT,
        );
        assert_eq!(cmd.get_program(), project.at("usr/bin/git"));
        let folders = child_path(&cmd);
        assert!(folders.contains(&project.at("usr/bin")));
        assert!(folders.iter().all(|folder| folder.is_absolute()));
        assert!(!folders.contains(&project.at("repo/tools")));
    }
}

/// A clone is about no repository, but the ones that are open are still no place to take a
/// program from: neither git itself nor what it starts by name.
#[test]
fn a_git_without_a_repository_uses_nothing_from_an_open_one() {
    let project = Project::new();
    for name in ["repo/tools", "usr/bin"] {
        project.program(&format!("{name}/{}", git_file()), "");
    }
    crate::engine::process::note_repository(&project.at("repo"));
    let path = project.path(&["repo/tools", "usr/bin"]);
    let args = ["clone", "https://example.com/a.git"];
    let home = project.home();
    let cmd = git_command_with_env(None, &args, Some(&path), Some(&home), LEFT_OUT);
    assert_eq!(cmd.get_program(), project.at("usr/bin").join(git_file()));
    let folders = child_path(&cmd);
    assert!(folders.contains(&project.at("usr/bin")), "{folders:?}");
    assert!(!folders.contains(&project.at("repo/tools")), "{folders:?}");
}

/// The program is looked for each time, so one that is replaced or removed is noticed.
#[test]
fn a_git_that_went_away_is_not_named_again() {
    let project = Project::new();
    for name in ["first", "second"] {
        project.program(&format!("{name}/{}", git_file()), "");
    }
    let path = project.path(&["first", "second"]);
    let program = || {
        let repo = project.at("repo");
        let home = project.home();
        let cmd =
            git_command_with_env(Some(&repo), &["status"], Some(&path), Some(&home), LEFT_OUT);
        PathBuf::from(cmd.get_program())
    };
    assert_eq!(program(), project.at("first").join(git_file()));
    std::fs::remove_file(project.at("first").join(git_file())).unwrap();
    assert_eq!(program(), project.at("second").join(git_file()));
}

/// Hooks of a repository a person approved keep the folders the repository brings along;
/// nothing else does, and git itself never comes from there.
#[test]
fn only_commands_that_run_an_approved_repositorys_hooks_keep_its_folders() {
    let project = Project::new();
    for name in ["repo/node_modules/.bin", "usr/bin"] {
        project.program(&format!("{name}/{}", git_file()), "");
    }
    let bin = project.at("repo/node_modules/.bin");
    let repo = project.at("repo");
    let path = project.path(&["repo/node_modules/.bin", "usr/bin"]);
    let keeps = |args: &[&str], scope: TrustScope| {
        with_test_git_path(&path, || {
            let cmd = git_command_for_scope(Some(&repo), args, Some(scope));
            assert_eq!(
                cmd.get_program(),
                project.at("usr/bin").join(git_file()),
                "{args:?} {scope:?}"
            );
            child_path(&cmd).contains(&bin)
        })
    };
    let hooks = [
        "commit",
        "merge",
        "pull",
        "rebase",
        "cherry-pick",
        "revert",
        "am",
        "push",
        "checkout",
        "switch",
        "worktree",
    ];
    for sub in hooks {
        for scope in [
            TrustScope::Repository,
            TrustScope::Folder,
            TrustScope::Checkout,
        ] {
            assert!(keeps(&[sub], scope), "{sub} {scope:?}");
        }
        assert!(!keeps(&[sub], TrustScope::Inert), "{sub} without approval");
    }
    for sub in ["status", "diff", "log", "fetch", "add", "version"] {
        assert!(!keeps(&[sub], TrustScope::Repository), "{sub}");
    }
}

/// On Windows the current folder comes before `PATH` unless a variable says otherwise. Git
/// gets it, except for commands whose hooks may use what the repository brings along.
#[test]
fn git_does_not_look_in_the_current_folder_first() {
    let project = Project::new();
    project.program(&format!("usr/bin/{}", git_file()), "");
    let path = project.path(&["usr/bin"]);
    let told = |sub: &str| {
        with_test_git_path(&path, || {
            let repo = project.at("repo");
            let cmd = git_command_for_scope(Some(&repo), &[sub], Some(TrustScope::Repository));
            let wanted = crate::engine::process::NOT_IN_CURRENT_FOLDER;
            let mut set = cmd.get_envs();
            set.any(|(name, value)| name == wanted && value.is_some())
        })
    };
    assert_eq!(told("status"), cfg!(windows));
    assert!(!told("commit"));
}

/// A real hook of an approved repository finds a program the repository brings along.
#[cfg(unix)]
#[test]
fn a_hook_finds_what_is_in_node_modules() {
    let repo = tempfile::tempdir().unwrap();
    crate::test_support::git_in(repo.path(), &["init", "-b", "main"]);
    crate::test_support::trust_repo(repo.path());
    let bin = repo.path().join("node_modules/.bin");
    std::fs::create_dir_all(&bin).unwrap();
    let script = |path: &Path, text: &str| {
        use std::os::unix::fs::PermissionsExt;
        std::fs::write(path, text).unwrap();
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
    };
    script(&bin.join("only-here"), "#!/bin/sh\n: > hook-ran\n");
    let hooks = repo.path().join(".git/hooks");
    std::fs::create_dir_all(&hooks).unwrap();
    script(&hooks.join("pre-commit"), "#!/bin/sh\nexec only-here\n");
    let mut path = bin.clone().into_os_string();
    path.push(":/usr/bin:/bin:/usr/sbin:/sbin");
    let args = ["commit", "--allow-empty", "-m", "hook must run"];
    let mut cmd = with_test_git_path(&path, || {
        git_command_for_scope(Some(repo.path()), &args, Some(TrustScope::Repository))
    });
    crate::test_support::pin_git(&mut cmd);
    let run = run_bounded(cmd, "git commit", Duration::from_secs(60), None).unwrap();
    assert!(run.success, "{}", String::from_utf8_lossy(&run.stderr));
    assert!(repo.path().join("hook-ran").exists());
}
