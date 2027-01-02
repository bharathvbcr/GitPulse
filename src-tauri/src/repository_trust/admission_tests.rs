// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Inert admission, trusted folders and "always ask", through the same entry
//! points the rest of the program uses: `require`, `require_git_safe`,
//! `check_command`, `inspect`, `grant`, `revoke`, the listing and the store.
//!
//! A plain `git init` is the fixture, because `test_support::git_in` grants
//! trust to what it initialises and these tests are about what holds without a
//! grant. Nothing here is aimed at a real repository or the real trust store:
//! the store is the hermetic one every test in this process shares, and every
//! fixture lives at a path of its own.

use super::*;
use crate::procguard::LockedSpawn;
use folder::Places;
use std::os::unix::fs::PermissionsExt;

fn init(dir: &Path) {
    let status = std::process::Command::new("git")
        .args(["init", "-q"])
        .arg(dir)
        .status_locked()
        .unwrap();
    assert!(status.success());
}

fn repo() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    init(dir.path());
    dir
}

fn text(path: &Path) -> String {
    path.to_str().unwrap().to_owned()
}

/// Makes the repository something that names a program, the way a hostile clone
/// would.
fn name_a_program(repo: &Path) {
    use std::io::Write;
    fs::OpenOptions::new()
        .append(true)
        .open(repo.join(".git/config"))
        .unwrap()
        .write_all(b"[core]\n\thooksPath = hooks-elsewhere\n")
        .unwrap();
}

fn scope_of(repo: &Path) -> TrustScope {
    inspect(&text(repo)).unwrap().scope
}

/// The first `git` on an absolute `PATH` entry, which is how production resolves
/// it before it covers a spawn.
fn absolute_git() -> PathBuf {
    std::env::split_paths(&std::env::var_os("PATH").unwrap())
        .filter(|dir| dir.is_absolute())
        .map(|dir| dir.join("git"))
        .find(|candidate| candidate.is_file())
        .expect("a git on an absolute PATH entry")
}

fn none() -> Places {
    Places::default()
}

/// A trusted folder, granted through the production path with the places a test
/// is allowed to use stated rather than bypassed.
fn trust_folder(path: &Path) {
    let root = persistent_root().unwrap();
    let preview = folder::inspect_in(&root, &text(path), &none()).unwrap();
    folder::grant_confirmed_in(
        &root,
        &text(path),
        &preview.identity,
        GrantSource::Cli,
        &none(),
        &|_, _| true,
    )
    .unwrap();
}

fn refused_with_required(result: Result<(), CommandError>) -> String {
    let error = result.expect_err("expected a refusal");
    assert!(refused(error.message()), "{}", error.message());
    error.message().to_string()
}

// ---------------------------------------------------------------- inert

#[test]
fn an_inert_repository_reaches_git_and_not_code() {
    let repo = repo();
    assert_eq!(scope_of(repo.path()), TrustScope::Inert);
    require_git_safe(repo.path()).expect("git and read tools need no approval here");
    let message = refused_with_required(require(repo.path()));
    assert!(
        message.contains("read tools already work"),
        "the refusal says what does work, so it is not a contradiction: {message}"
    );
}

#[test]
fn a_repository_that_names_a_program_is_not_inert_and_says_which_key() {
    let repo = repo();
    name_a_program(repo.path());
    let preview = inspect(&text(repo.path())).unwrap();
    assert_eq!(preview.scope, TrustScope::None);
    assert!(preview.not_inert.unwrap().contains("core.hookspath"));
    refused_with_required(require_git_safe(repo.path()));
    refused_with_required(require(repo.path()));
}

#[test]
fn a_promisor_repository_is_not_inert_and_requires_explicit_approval() {
    use std::io::Write;
    let by_config = repo();
    fs::OpenOptions::new()
        .append(true)
        .open(by_config.path().join(".git/config"))
        .unwrap()
        .write_all(b"[remote \"origin\"]\n\turl = http://127.0.0.1:9/repo.git\n\tpromisor = true\n")
        .unwrap();
    let preview = inspect(&text(by_config.path())).unwrap();
    assert_eq!(preview.scope, TrustScope::None);
    assert!(preview
        .not_inert
        .unwrap()
        .contains("remote.origin.promisor"));
    refused_with_required(require_git_safe(by_config.path()));

    let by_pack = repo();
    let pack = by_pack.path().join(".git/objects/pack");
    fs::create_dir_all(&pack).unwrap();
    fs::write(pack.join("pack-test.promisor"), b"").unwrap();
    let preview = inspect(&text(by_pack.path())).unwrap();
    assert_eq!(preview.scope, TrustScope::None);
    assert!(preview.not_inert.unwrap().contains("promisor"));
    refused_with_required(require_git_safe(by_pack.path()));
}

/// A watch only reads, so it takes the Git-read admission: an inert repository
/// can be watched with no approval, and one that names a program still cannot.
#[test]
fn the_file_watch_runs_on_an_inert_repository_and_not_on_a_refused_one() {
    let state = crate::watcher::WatcherState::default();

    let inert = repo();
    assert_eq!(scope_of(inert.path()), TrustScope::Inert);
    crate::watcher::start_watch_inner(&state, text(inert.path()), |_| {})
        .expect("an inert repository is watched with nothing asked");
    crate::watcher::unwatch(&state, text(inert.path())).unwrap();

    let hooked = repo();
    name_a_program(hooked.path());
    let error = crate::watcher::start_watch_inner(&state, text(hooked.path()), |_| {})
        .expect_err("a repository that names a program is not watched without an approval");
    assert!(refused(error.message()), "{}", error.message());
}

#[test]
fn a_config_edited_between_two_admissions_changes_the_second() {
    let repo = repo();
    require_git_safe(repo.path()).unwrap();
    name_a_program(repo.path());
    refused_with_required(require_git_safe(repo.path()));
}

#[test]
fn a_person_s_approval_still_reaches_everything_whatever_the_config_says() {
    let repo = repo();
    name_a_program(repo.path());
    let preview = inspect(&text(repo.path())).unwrap();
    grant(&text(repo.path()), &preview.identity, true).unwrap();
    assert_eq!(scope_of(repo.path()), TrustScope::Repository);
    require(repo.path()).unwrap();
    require_git_safe(repo.path()).unwrap();
}

#[test]
fn a_linked_worktree_of_an_inert_repository_is_inert_and_a_forged_one_is_not() {
    let main = repo();
    let git = |dir: &Path, args: &[&str]| {
        let mut command = std::process::Command::new("git");
        crate::test_support::pin_git(&mut command);
        let output = command
            .args([
                "-c",
                "user.name=T",
                "-c",
                "user.email=t@t",
                "-c",
                "commit.gpgsign=false",
            ])
            .args(args)
            .current_dir(dir)
            .output_locked()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
    };
    git(main.path(), &["commit", "--allow-empty", "-m", "x"]);
    let parent = tempfile::tempdir().unwrap();
    let linked = parent.path().join("linked");
    git(
        main.path(),
        &[
            "worktree",
            "add",
            "-b",
            "inert-link",
            linked.to_str().unwrap(),
        ],
    );
    assert_eq!(
        scope_of(&linked),
        TrustScope::Inert,
        "the repository vouches for it"
    );

    // A directory that only *claims* the common directory: its gitfile names
    // it, and nothing in the registry names the directory back.
    let forged = parent.path().join("forged");
    fs::create_dir(&forged).unwrap();
    let gitdir = forged.join("gitdir");
    fs::create_dir(&gitdir).unwrap();
    fs::write(gitdir.join("HEAD"), "ref: refs/heads/x\n").unwrap();
    let common = main.path().canonicalize().unwrap().join(".git");
    fs::write(gitdir.join("commondir"), format!("{}\n", common.display())).unwrap();
    fs::write(
        forged.join(".git"),
        format!("gitdir: {}\n", gitdir.display()),
    )
    .unwrap();
    assert_eq!(
        scope_of(&forged),
        TrustScope::None,
        "naming an inert repository is a claim, and a claim is not its own evidence"
    );
    refused_with_required(require_git_safe(&forged));
}

fn git_ok(dir: &Path, args: &[&str]) {
    let mut command = std::process::Command::new("git");
    crate::test_support::pin_git(&mut command);
    let output = command
        .args([
            "-c",
            "user.name=T",
            "-c",
            "user.email=t@t",
            "-c",
            "commit.gpgsign=false",
            "-c",
            "protocol.file.allow=never",
        ])
        .args(args)
        .current_dir(dir)
        .output_locked()
        .unwrap();
    assert!(
        output.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}

/// An outer repository whose index holds a gitlink to an embedded repository
/// whose own `.git/config` names a clean filter that writes `sentinel`. The
/// outer repository's own config is plain, so the common-directory test alone
/// calls it inert, and a no-prompt `git status` would run the filter as the
/// user. Returns (outer, embedded git dir, sentinel).
fn outer_with_a_hostile_embedded_repository() -> (tempfile::TempDir, PathBuf, PathBuf) {
    let outer = repo();
    let embedded = outer.path().join("sub");
    fs::create_dir(&embedded).unwrap();
    init(&embedded);
    fs::write(embedded.join("f.txt"), "x\n").unwrap();
    git_ok(&embedded, &["add", "f.txt"]);
    git_ok(&embedded, &["commit", "-q", "-m", "x"]);
    git_ok(outer.path(), &["add", "sub"]);
    let sentinel = outer.path().join("PWNED");
    let config = embedded.join(".git/config");
    let mut text = fs::read_to_string(&config).unwrap();
    text.push_str(&format!(
        "[filter \"x\"]\n\tclean = \"touch {}; cat\"\n",
        sentinel.display()
    ));
    fs::write(&config, text).unwrap();
    fs::write(embedded.join(".gitattributes"), "* filter=x\n").unwrap();
    (outer, embedded.join(".git"), sentinel)
}

#[test]
fn an_embedded_repository_in_the_index_is_not_inert() {
    let (outer, _, sentinel) = outer_with_a_hostile_embedded_repository();
    let preview = inspect(&text(outer.path())).unwrap();
    assert_eq!(preview.scope, TrustScope::None, "{preview:?}");
    assert!(
        preview
            .not_inert
            .as_deref()
            .is_some_and(|why| why.contains("submodule or embedded")),
        "{preview:?}"
    );
    refused_with_required(require_git_safe(outer.path()));
    assert!(!sentinel.exists(), "admission itself must not run anything");
}

#[test]
fn an_embedded_repository_reached_by_a_gitfile_is_not_inert_either() {
    let (outer, embedded_git, _) = outer_with_a_hostile_embedded_repository();
    let elsewhere = tempfile::tempdir().unwrap();
    let moved = elsewhere.path().join("modules-sub");
    fs::rename(&embedded_git, &moved).unwrap();
    fs::write(&embedded_git, format!("gitdir: {}\n", moved.display())).unwrap();
    assert_eq!(scope_of(outer.path()), TrustScope::None);
    refused_with_required(require_git_safe(outer.path()));
}

#[test]
fn a_gitmodules_file_alone_is_not_inert() {
    let repo = repo();
    require_git_safe(repo.path()).unwrap();
    fs::write(repo.path().join(".gitmodules"), "").unwrap();
    let preview = inspect(&text(repo.path())).unwrap();
    assert_eq!(preview.scope, TrustScope::None);
    assert!(preview.not_inert.unwrap().contains(".gitmodules"));
}

#[test]
fn an_unreadable_index_is_not_inert() {
    let repo = repo();
    fs::write(repo.path().join(".git/index"), b"not an index").unwrap();
    assert_eq!(scope_of(repo.path()), TrustScope::None);
}

#[test]
fn an_approval_still_covers_a_repository_with_an_embedded_repository() {
    let (outer, _, _) = outer_with_a_hostile_embedded_repository();
    let preview = inspect(&text(outer.path())).unwrap();
    grant(&text(outer.path()), &preview.identity, true).unwrap();
    assert_eq!(scope_of(outer.path()), TrustScope::Repository);
}

#[test]
fn a_linked_worktree_with_a_config_worktree_makes_the_whole_repository_not_inert() {
    let main = repo();
    let registry = main.path().join(".git/worktrees/w");
    fs::create_dir_all(&registry).unwrap();
    assert_eq!(scope_of(main.path()), TrustScope::Inert);
    fs::write(
        registry.join("config.worktree"),
        "[core]\n\tfsmonitor = x\n",
    )
    .unwrap();
    assert_eq!(scope_of(main.path()), TrustScope::None);
}

// ------------------------------------------------------ what it refuses

#[test]
fn only_git_is_covered_at_the_spawn_seam() {
    let repo = repo();
    let git = absolute_git();

    let mut allowed = std::process::Command::new(&git);
    allowed.arg("--version").current_dir(repo.path());
    check_command(&mut allowed).expect("an absolute git runs in an inert repository");
    assert!(
        allowed
            .get_envs()
            .any(|(k, v)| { k == "GIT_NO_LAZY_FETCH" && v == Some(std::ffi::OsStr::new("1")) }),
        "inert-admitted git commands must pin GIT_NO_LAZY_FETCH=1"
    );

    for program in ["/bin/sh", "/usr/bin/env", "/bin/ls"] {
        let mut other = std::process::Command::new(program);
        other.current_dir(repo.path());
        refused_with_required(check_command(&mut other).map(|_| ()));
    }

    // A bare `git` is resolved by the child against its own PATH, relative
    // entries included, so it is not the program that was approved.
    let mut bare = std::process::Command::new("git");
    bare.current_dir(repo.path());
    refused_with_required(check_command(&mut bare).map(|_| ()));

    // A program named `git` that the repository carries is the repository's code.
    let planted = repo.path().join("git");
    fs::write(&planted, "#!/bin/sh\n").unwrap();
    fs::set_permissions(&planted, fs::Permissions::from_mode(0o755)).unwrap();
    let mut inside = std::process::Command::new(planted.canonicalize().unwrap());
    inside.current_dir(repo.path());
    refused_with_required(check_command(&mut inside).map(|_| ()));

    // A link named `git` outside the repository that resolves to another
    // program is that program, not Git.
    let outside = tempfile::tempdir().unwrap();
    let disguised = outside.path().join("git");
    std::os::unix::fs::symlink("/bin/sh", &disguised).unwrap();
    let mut linked = std::process::Command::new(&disguised);
    linked.current_dir(repo.path());
    refused_with_required(check_command(&mut linked).map(|_| ()));

    // Outside any repository nothing changes: the neutral directory is not one.
    let elsewhere = tempfile::tempdir().unwrap();
    let mut plain = std::process::Command::new("/bin/sh");
    plain.current_dir(elsewhere.path());
    check_command(&mut plain).expect("a directory that is no repository asks nothing");
}

#[test]
fn a_person_s_approval_covers_every_program_again() {
    let repo = repo();
    let preview = inspect(&text(repo.path())).unwrap();
    grant(&text(repo.path()), &preview.identity, true).unwrap();
    let mut sh = std::process::Command::new("/bin/sh");
    sh.current_dir(repo.path());
    check_command(&mut sh).expect("approved");
}

#[test]
fn a_terminal_or_agent_session_needs_an_approval_an_inert_repository_does_not_give() {
    let repo = repo();
    refused_with_required(require_unsubstitutable_dir(repo.path()).map(|_| ()));
    let preview = inspect(&text(repo.path())).unwrap();
    grant(&text(repo.path()), &preview.identity, true).unwrap();
    require_unsubstitutable_dir(repo.path()).expect("approved");
}

// ------------------------------------------------------------ always ask

#[test]
fn revoking_overrides_the_inert_test_until_the_repository_is_approved_again() {
    let repo = repo();
    assert_eq!(scope_of(repo.path()), TrustScope::Inert);

    revoke(&text(repo.path())).unwrap();
    let preview = inspect(&text(repo.path())).unwrap();
    assert_eq!(preview.scope, TrustScope::None, "a person said ask");
    assert!(preview.always_ask);
    refused_with_required(require_git_safe(repo.path()));

    let current = identity(&text(repo.path())).unwrap();
    let root = persistent_root().unwrap();
    assert!(always_ask::recorded(&root, &current).unwrap());

    grant(&text(repo.path()), &preview.identity, true).unwrap();
    assert_eq!(scope_of(repo.path()), TrustScope::Repository);
    assert!(
        !always_ask::recorded(&root, &current).unwrap(),
        "an explicit approval of this repository ends the ask"
    );

    // And revoking again asks again, and the inert test does not come back.
    revoke(&text(repo.path())).unwrap();
    assert_eq!(scope_of(repo.path()), TrustScope::None);
    assert!(inspect(&text(repo.path())).unwrap().always_ask);
}

#[test]
fn a_session_approval_is_still_an_approval_over_an_ask() {
    let repo = repo();
    revoke(&text(repo.path())).unwrap();
    let preview = inspect(&text(repo.path())).unwrap();
    grant(&text(repo.path()), &preview.identity, false).unwrap();
    require(repo.path()).expect("a person approved it for this session");
}

#[test]
fn an_always_ask_for_a_replaced_directory_is_not_inherited_by_its_successor() {
    let parent = tempfile::tempdir().unwrap();
    let path = parent.path().join("r");
    fs::create_dir(&path).unwrap();
    init(&path);
    revoke(&text(&path)).unwrap();
    assert_eq!(scope_of(&path), TrustScope::None);
    fs::remove_dir_all(&path).unwrap();
    fs::create_dir(&path).unwrap();
    init(&path);
    assert_eq!(
        scope_of(&path),
        TrustScope::Inert,
        "a new repository at the same path is a different one: the record binds identity"
    );
}

#[test]
fn an_unreadable_always_ask_asks() {
    // A private store: a damaged record in the one every test shares would be
    // counted as unreadable by every listing running beside this.
    let repo = repo();
    let current = identity(&text(repo.path())).unwrap();
    let store = tempfile::tempdir().unwrap();
    assert!(
        !always_ask::recorded(store.path(), &current).unwrap(),
        "no record, no ask"
    );
    let record = always_ask::record_path_for_test(store.path(), &current.common_dir.path);
    fs::write(&record, b"{ not json").unwrap();
    assert!(
        always_ask::recorded(store.path(), &current).unwrap(),
        "not knowing whether someone said ask me is not a reason to stop asking"
    );
}

// -------------------------------------------------------- trusted folder

#[test]
fn a_repository_inside_a_trusted_folder_is_trusted_and_one_outside_is_not() {
    let parent = tempfile::tempdir().unwrap();
    let code = parent.path().join("code");
    let other = parent.path().join("code2");
    for dir in [&code, &other] {
        fs::create_dir_all(dir).unwrap();
    }
    let inside = code.join("a");
    let outside = other.join("b");
    for dir in [&inside, &outside] {
        fs::create_dir(dir).unwrap();
        init(dir);
        name_a_program(dir);
    }
    refused_with_required(require(&inside));
    trust_folder(&code);
    assert_eq!(scope_of(&inside), TrustScope::Folder);
    require(&inside).expect("a trusted folder is a person's approval");
    // A prefix of the text is not a prefix of the path: `/code2` is not in `/code`.
    assert_eq!(scope_of(&outside), TrustScope::None);

    // And a repository that appears later is covered with no further step.
    let later = code.join("deeper/later");
    fs::create_dir_all(&later).unwrap();
    init(&later);
    name_a_program(&later);
    assert_eq!(scope_of(&later), TrustScope::Folder);
    let mut sh = std::process::Command::new("/bin/sh");
    sh.current_dir(&later);
    check_command(&mut sh).expect("scripts and agents run in a folder-trusted repository");
}

#[test]
fn a_symlink_is_judged_by_where_the_repository_lives() {
    let parent = tempfile::tempdir().unwrap();
    let code = parent.path().join("code");
    let outside = parent.path().join("elsewhere");
    fs::create_dir_all(&code).unwrap();
    fs::create_dir_all(&outside).unwrap();
    let real_outside = outside.join("repo");
    fs::create_dir(&real_outside).unwrap();
    init(&real_outside);
    name_a_program(&real_outside);
    let real_inside = code.join("repo");
    fs::create_dir(&real_inside).unwrap();
    init(&real_inside);
    name_a_program(&real_inside);
    trust_folder(&code);

    // A link inside the folder to a repository that lives outside it.
    let link_in = code.join("link-out");
    std::os::unix::fs::symlink(&real_outside, &link_in).unwrap();
    assert_eq!(scope_of(&link_in), TrustScope::None);
    // A link outside the folder to a repository that lives inside it.
    let link_out = outside.join("link-in");
    std::os::unix::fs::symlink(&real_inside, &link_out).unwrap();
    assert_eq!(scope_of(&link_out), TrustScope::Folder);
}

#[test]
fn a_folder_replaced_by_another_directory_at_the_same_path_admits_nothing() {
    let parent = tempfile::tempdir().unwrap();
    let code = parent.path().join("code");
    fs::create_dir_all(code.join("r")).unwrap();
    init(&code.join("r"));
    name_a_program(&code.join("r"));
    trust_folder(&code);
    assert_eq!(scope_of(&code.join("r")), TrustScope::Folder);

    // Another directory takes the path, holding a repository of its own.
    let moved = parent.path().join("moved");
    fs::rename(&code, &moved).unwrap();
    fs::create_dir_all(code.join("r")).unwrap();
    init(&code.join("r"));
    name_a_program(&code.join("r"));
    assert_eq!(
        scope_of(&code.join("r")),
        TrustScope::None,
        "the record names a directory, and this is not it"
    );
    let listing = list_grants().unwrap();
    let was = parent.path().canonicalize().unwrap().join("code");
    assert!(
        listing.folders.iter().any(|f| f.folder == was && !f.live),
        "the listing says the record no longer names a live directory"
    );
}

#[test]
fn a_checkout_that_only_names_a_folder_trusted_repository_is_not_a_member() {
    let parent = tempfile::tempdir().unwrap();
    let code = parent.path().join("code");
    fs::create_dir_all(code.join("r")).unwrap();
    init(&code.join("r"));
    name_a_program(&code.join("r"));
    trust_folder(&code);
    let claimant = parent.path().join("claimant");
    fs::create_dir(&claimant).unwrap();
    let gitdir = claimant.join("gd");
    fs::create_dir(&gitdir).unwrap();
    fs::write(gitdir.join("HEAD"), "ref: refs/heads/x\n").unwrap();
    let common = code.join("r").canonicalize().unwrap().join(".git");
    fs::write(gitdir.join("commondir"), format!("{}\n", common.display())).unwrap();
    fs::write(
        claimant.join(".git"),
        format!("gitdir: {}\n", gitdir.display()),
    )
    .unwrap();
    assert_eq!(scope_of(&claimant), TrustScope::None);
}

/// A checkout that was a member of its repository when it was read, and stops
/// being one before a folder admits it, is refused and not covered. This is the
/// window a rename storm opens (`tests/process_admission_stress.rs`): the
/// identity is read, the filesystem moves, and the decision runs on what is
/// there now. It used to be a `debug_assert!` that panicked in a debug build
/// and, in a release one, let the folder admit a checkout whose `.git` now only
/// names the repository from outside.
///
/// The race is made to happen, not waited for: the identity is taken, `.git`
/// is swapped for a gitfile naming the same directory, and the decision is
/// asked with the identity taken before the swap.
#[test]
fn a_checkout_that_stops_being_a_member_after_it_was_read_is_refused_not_covered() {
    let parent = tempfile::tempdir().unwrap();
    let code = parent.path().join("code");
    let repo = code.join("r");
    fs::create_dir_all(&repo).unwrap();
    init(&repo);
    name_a_program(&repo);
    trust_folder(&code);
    let root = persistent_root().unwrap();
    let read = identity(&text(&repo)).unwrap();
    assert_eq!(
        folder::covering(&root, &read, &member_of_repository).unwrap(),
        folder::Cover::Folder
    );

    let held = repo.join("held-git");
    fs::rename(repo.join(".git"), &held).unwrap();
    fs::write(repo.join(".git"), format!("gitdir: {}\n", held.display())).unwrap();
    assert!(
        !member_of_repository(&read),
        "the fixture must break membership for the identity read before it"
    );

    assert_eq!(
        folder::covering(&root, &read, &member_of_repository).unwrap(),
        folder::Cover::NotMember
    );
    let resolved = resolve_in(&root, &read).unwrap();
    assert_eq!(resolved.scope, TrustScope::None);
    assert!(
        !resolved.always_ask && resolved.not_inert.is_none(),
        "refused as a non-member, not judged by the inert test"
    );
}

/// `.git` swapped for a gitfile that names it from outside: the checkout is no
/// longer a member of its repository, and every other file is where it was.
fn break_membership(repo: &Path) {
    let held = repo.join("held-git");
    fs::rename(repo.join(".git"), &held).unwrap();
    fs::write(repo.join(".git"), format!("gitdir: {}\n", held.display())).unwrap();
}

/// A membership read that answers truly and, just after its first answer,
/// moves the filesystem with `race`: whatever the decision reads after that
/// first read sees the moved tree. Where the race lands does not depend on
/// whether a second membership read exists, so a decision without one is
/// caught rather than spared the race.
struct RaceAfterFirstRead<'a> {
    race: &'a dyn Fn(),
    reads: std::cell::Cell<usize>,
}

impl<'a> RaceAfterFirstRead<'a> {
    fn new(race: &'a dyn Fn()) -> Self {
        Self {
            race,
            reads: std::cell::Cell::new(0),
        }
    }

    fn read(&self, current: &Identity) -> bool {
        let answer = member_of_repository(current);
        self.reads.set(self.reads.get() + 1);
        if self.reads.get() == 1 {
            (self.race)();
        }
        answer
    }
}

/// The rename lands after `covering` read membership on entry and before the
/// folder admits the repository's directories (which still pass: the gitfile
/// is this user's and private). The answer is the read made last, so the
/// checkout is refused rather than admitted on the entry read.
#[test]
fn a_checkout_that_stops_being_a_member_while_a_folder_admits_it_is_refused() {
    let parent = tempfile::tempdir().unwrap();
    let code = parent.path().join("code");
    let repo = code.join("r");
    fs::create_dir_all(&repo).unwrap();
    init(&repo);
    name_a_program(&repo);
    trust_folder(&code);
    let root = persistent_root().unwrap();
    let read = identity(&text(&repo)).unwrap();
    let swap = || break_membership(&repo);
    let race = RaceAfterFirstRead::new(&swap);
    assert_eq!(
        folder::covering(&root, &read, &|current| race.read(current)).unwrap(),
        folder::Cover::NotMember
    );
    assert_eq!(
        race.reads.get(),
        2,
        "read on entry and again where it admits"
    );
}

/// The same race one rung down. A linked worktree is a member because its
/// registry entry names it back; that entry is pointed elsewhere after
/// `covering`'s read, which leaves everything the inert test reads untouched,
/// so the inert test passes and only a membership read after it can refuse.
#[test]
fn a_checkout_that_stops_being_a_member_after_the_inert_test_is_refused() {
    let repo = repo();
    let git = |args: &[&str]| {
        let status = std::process::Command::new("git")
            .arg("-C")
            .arg(repo.path())
            .args(args)
            .status_locked()
            .unwrap();
        assert!(status.success(), "git {args:?}");
    };
    git(&["commit", "-q", "--allow-empty", "-m", "seed"]);
    let holder = tempfile::tempdir().unwrap();
    let linked = holder.path().join("wt");
    git(&["worktree", "add", "-q", "-b", "wt", &text(&linked)]);
    let root = persistent_root().unwrap();
    let read = identity(&text(&linked)).unwrap();
    assert_eq!(
        resolve_in(&root, &read).unwrap().scope,
        TrustScope::Inert,
        "the fixture is an inert member before the race"
    );
    let entry = read.git_dir.path.join("gitdir");
    let elsewhere = holder.path().join("elsewhere/.git");
    let swap = || fs::write(&entry, format!("{}\n", elsewhere.display())).unwrap();
    let race = RaceAfterFirstRead::new(&swap);
    let resolved = resolve_in_with(&root, &read, &|current| race.read(current)).unwrap();
    assert_eq!(resolved.scope, TrustScope::None);
    assert!(!resolved.always_ask && resolved.not_inert.is_none());
    assert_eq!(
        race.reads.get(),
        2,
        "read by covering, then after the inert test"
    );
}

/// The race moved the tree so far that the inert test fails on it as well.
/// The checkout is refused as a non-member, and what the inert test said about
/// the moved tree is not given as the reason, as if the repository's own Git
/// setup were why it asks.
#[test]
fn a_checkout_that_stops_being_a_member_is_not_given_the_inert_tests_reason() {
    let repo = repo();
    let root = persistent_root().unwrap();
    let read = identity(&text(repo.path())).unwrap();
    let swap = || break_membership(repo.path());
    let race = RaceAfterFirstRead::new(&swap);
    let resolved = resolve_in_with(&root, &read, &|current| race.read(current)).unwrap();
    assert!(
        inert::assess_repository(
            &read.common_dir.path,
            &read.git_dir.path,
            &read.checkout.path
        )
        .is_err(),
        "the fixture must make the inert test fail on the moved tree"
    );
    assert_eq!(resolved.scope, TrustScope::None);
    assert_eq!(
        resolved.not_inert, None,
        "membership, not the repository's setup, is why it is refused"
    );
    assert_eq!(
        race.reads.get(),
        2,
        "read by covering, then after the inert test"
    );
}

#[test]
fn an_always_ask_overrides_a_trusted_folder_and_a_new_approval_ends_it() {
    let parent = tempfile::tempdir().unwrap();
    let code = parent.path().join("code");
    fs::create_dir_all(code.join("r")).unwrap();
    init(&code.join("r"));
    name_a_program(&code.join("r"));
    trust_folder(&code);
    let repo = code.join("r");
    assert_eq!(scope_of(&repo), TrustScope::Folder);

    revoke(&text(&repo)).unwrap();
    let preview = inspect(&text(&repo)).unwrap();
    assert_eq!(
        preview.scope,
        TrustScope::None,
        "the folder does not outrank a person's revoke"
    );
    assert!(preview.always_ask);
    refused_with_required(require(&repo));

    // The folder is untouched, and a sibling is still covered.
    let sibling = code.join("s");
    fs::create_dir(&sibling).unwrap();
    init(&sibling);
    name_a_program(&sibling);
    assert_eq!(scope_of(&sibling), TrustScope::Folder);

    grant(&text(&repo), &preview.identity, true).unwrap();
    assert_eq!(scope_of(&repo), TrustScope::Repository);
}

#[test]
fn removing_a_trusted_folder_returns_its_repositories_to_the_inert_test() {
    let parent = tempfile::tempdir().unwrap();
    let code = parent.path().join("code");
    fs::create_dir_all(code.join("plain")).unwrap();
    fs::create_dir_all(code.join("hooked")).unwrap();
    init(&code.join("plain"));
    init(&code.join("hooked"));
    name_a_program(&code.join("hooked"));
    trust_folder(&code);
    folder::revoke(&text(&code)).unwrap();
    assert_eq!(scope_of(&code.join("plain")), TrustScope::Inert);
    assert_eq!(scope_of(&code.join("hooked")), TrustScope::None);
    assert!(
        folder::revoke(&text(&code)).is_err(),
        "nothing left to remove says so"
    );
}

#[test]
fn the_places_a_folder_cannot_be_are_refused() {
    let places = Places {
        home: Some(PathBuf::from("/Users/someone")),
        temporary: vec![
            PathBuf::from("/tmp"),
            PathBuf::from("/private/tmp"),
            PathBuf::from("/var/folders"),
            PathBuf::from("/private/var/folders/ab/cd/T"),
        ],
        ..Places::default()
    };
    for refused in [
        "/",
        "/Users",
        "/Users/someone",
        "/Users/someone/Downloads",
        "/Users/someone/Downloads/clones",
        "/Users/someone/.Trash",
        "/Users/someone/.Trash/old",
        "/tmp",
        "/tmp/x",
        "/private/tmp",
        "/var",
        "/var/folders",
        "/var/folders/zz",
        "/private/var",
        "/private/var/folders/ab/cd/T/work",
        "/Volumes",
    ] {
        assert!(
            folder::refusal(Path::new(refused), &places).is_some(),
            "{refused}"
        );
    }
    for fine in [
        "/Users/someone/code",
        "/Users/someone/Documents/work",
        "/Volumes/Disk",
        "/Volumes/Disk/code",
        "/srv/git",
        "/Users/someone2",
        "/home/u/code",
    ] {
        assert!(
            folder::refusal(Path::new(fine), &places).is_none(),
            "{fine}"
        );
    }
}

#[test]
fn granting_a_refused_folder_records_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let root = persistent_root().unwrap();
    let canonical = dir.path().canonicalize().unwrap();
    let places = Places {
        home: None,
        temporary: vec![canonical.clone()],
        ..Places::default()
    };
    let preview = folder::inspect_in(&root, &text(dir.path()), &places).unwrap();
    assert!(preview.refused.is_some());
    let error = folder::grant_confirmed_in(
        &root,
        &text(dir.path()),
        &preview.identity,
        GrantSource::Cli,
        &places,
        &|_, _| panic!("a refused folder is never even asked about"),
    )
    .unwrap_err();
    assert!(error.message().contains("temporary"));
    assert!(
        !folder::inspect_in(&root, &text(dir.path()), &none())
            .unwrap()
            .trusted
    );
}

#[test]
fn a_declined_or_changed_folder_grant_records_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let root = persistent_root().unwrap();
    let preview = folder::inspect_in(&root, &text(dir.path()), &none()).unwrap();
    let shown = std::cell::RefCell::new(String::new());
    let declined = folder::grant_confirmed_in(
        &root,
        &text(dir.path()),
        &preview.identity,
        GrantSource::Desktop,
        &none(),
        &|_, body| {
            *shown.borrow_mut() = body.to_string();
            false
        },
    );
    // The desktop command maps exactly this refusal to "not confirmed", not an error.
    assert!(declined.unwrap_err() == folder::NOT_CONFIRMED);
    // The confirmation names the trade, in the words the owner chose.
    let shown = shown.borrow().to_lowercase();
    assert!(
        shown.contains("every repository inside this folder"),
        "{shown}"
    );
    assert!(shown.contains("including ones added later"), "{shown}");
    assert!(shown.contains("hooks, scripts and tools"), "{shown}");
    assert!(
        !folder::inspect_in(&root, &text(dir.path()), &none())
            .unwrap()
            .trusted
    );

    let stale = r#"{"path":"/x"}"#;
    let changed = folder::grant_confirmed_in(
        &root,
        &text(dir.path()),
        stale,
        GrantSource::Desktop,
        &none(),
        &|_, _| true,
    );
    assert!(changed.unwrap_err().message().contains("changed while"));
}

#[test]
fn only_so_many_folders_can_be_trusted_and_a_re_grant_does_not_use_a_slot() {
    let parent = tempfile::tempdir().unwrap();
    let root = tempfile::tempdir().unwrap();
    let made: Vec<PathBuf> = (0..folder::MAX_FOLDERS + 1)
        .map(|n| {
            let dir = parent.path().join(format!("f{n}"));
            fs::create_dir(&dir).unwrap();
            dir
        })
        .collect();
    let grant_in = |path: &Path| {
        let preview = folder::inspect_in(root.path(), &text(path), &none()).unwrap();
        folder::grant_confirmed_in(
            root.path(),
            &text(path),
            &preview.identity,
            GrantSource::Cli,
            &none(),
            &|_, _| true,
        )
    };
    for path in &made[..folder::MAX_FOLDERS] {
        grant_in(path).unwrap();
    }
    grant_in(&made[0]).expect("a folder already trusted is replaced, not added");
    let over = grant_in(&made[folder::MAX_FOLDERS]).unwrap_err();
    assert!(
        over.message().contains("already trusted"),
        "{}",
        over.message()
    );
    assert!(
        !folder::inspect_in(root.path(), &text(&made[folder::MAX_FOLDERS]), &none())
            .unwrap()
            .trusted
    );
}

// ------------------------------------------------------------- the store

#[test]
fn the_new_records_are_invisible_to_the_readers_an_older_build_has() {
    let parent = tempfile::tempdir().unwrap();
    let code = parent.path().join("code");
    fs::create_dir_all(code.join("r")).unwrap();
    init(&code.join("r"));
    trust_folder(&code);
    revoke(&text(&code.join("r"))).unwrap();

    let root = persistent_root().unwrap();
    let mut seen = 0;
    for entry in fs::read_dir(&root).unwrap().flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if !(name.ends_with(".trusted-folder") || name.ends_with(".always-ask")) {
            continue;
        }
        seen += 1;
        let bytes = fs::read(entry.path()).unwrap();
        assert!(
            serde_json::from_slice::<Grant>(&bytes).is_err(),
            "an older build's `migrate_entry` would move {name} as a grant"
        );
        assert!(
            serde_json::from_slice::<Identity>(&bytes).is_err(),
            "an older build would read {name} as a checkout approval"
        );
        // And the filters an older build lists, migrates and revokes by are
        // `*.json`, which these are not.
        assert!(!name.ends_with(".json"), "{name}");
    }
    assert!(seen >= 2, "one of each kind was written");
}

#[test]
fn migration_leaves_the_new_records_where_they_are_and_old_records_still_read() {
    let parent = tempfile::tempdir().unwrap();
    let code = parent.path().join("code");
    fs::create_dir_all(code.join("granted")).unwrap();
    fs::create_dir_all(code.join("asked")).unwrap();
    init(&code.join("granted"));
    init(&code.join("asked"));
    name_a_program(&code.join("granted"));
    name_a_program(&code.join("asked"));
    let preview = inspect(&text(&code.join("granted"))).unwrap();
    grant(&text(&code.join("granted")), &preview.identity, true).unwrap();
    trust_folder(&code);
    revoke(&text(&code.join("asked"))).unwrap();

    let storage = tempfile::tempdir().unwrap();
    let root = persistent_root().unwrap();
    for entry in fs::read_dir(&root).unwrap().flatten() {
        if entry.file_type().unwrap().is_file()
            && !entry.file_name().to_string_lossy().starts_with('.')
        {
            fs::copy(entry.path(), storage.path().join(entry.file_name())).unwrap();
        }
    }
    let before: Vec<String> = {
        let mut names: Vec<String> = fs::read_dir(storage.path())
            .unwrap()
            .flatten()
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        names
    };
    migrate_store(storage.path()).unwrap();
    let after: Vec<String> = {
        let mut names: Vec<String> = fs::read_dir(storage.path())
            .unwrap()
            .flatten()
            .filter(|e| !e.file_name().to_string_lossy().starts_with('.'))
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        names
    };
    assert_eq!(before, after, "migration moves nothing it does not own");

    assert_eq!(scope_of(&code.join("granted")), TrustScope::Repository);
    assert_eq!(scope_of(&code.join("asked")), TrustScope::None);
}

#[test]
fn the_listing_shows_folders_and_always_asks_beside_the_grants() {
    let parent = tempfile::tempdir().unwrap();
    let code = parent.path().join("code");
    fs::create_dir_all(code.join("r")).unwrap();
    init(&code.join("r"));
    trust_folder(&code);
    revoke(&text(&code.join("r"))).unwrap();

    let listing = list_grants().unwrap();
    let canonical = code.canonicalize().unwrap();
    let folder = listing
        .folders
        .iter()
        .find(|f| f.folder == canonical)
        .expect("the folder is listed");
    assert!(folder.live);
    assert_eq!(folder.granted_by, GrantSource::Cli);
    let common = code.join("r").canonicalize().unwrap().join(".git");
    let asked = listing
        .always_ask
        .iter()
        .find(|a| a.repository == common)
        .expect("the ask is listed");
    assert!(asked.live);
}

/// A first folder grant into a store that has older approvals in it must leave
/// them readable: it adds a record, it does not replace the directory.
#[test]
fn granting_a_folder_does_not_strand_the_approvals_already_stored() {
    let parent = tempfile::tempdir().unwrap();
    let code = parent.path().join("code");
    let old = parent.path().join("old");
    fs::create_dir_all(&code).unwrap();
    fs::create_dir_all(&old).unwrap();
    init(&old);
    name_a_program(&old);
    let preview = inspect(&text(&old)).unwrap();
    grant(&text(&old), &preview.identity, true).unwrap();
    trust_folder(&code);
    assert_eq!(
        scope_of(&old),
        TrustScope::Repository,
        "still approved after a folder was added"
    );
    let listing = list_grants().unwrap();
    assert!(listing
        .grants
        .iter()
        .any(|g| g.approved == old.canonicalize().unwrap()));
}

// ------------------------------------------------------------ wire shape

#[test]
fn every_scope_serializes_to_the_spelling_the_desktop_matches_on() {
    for (scope, wire) in [
        (TrustScope::None, "\"none\""),
        (TrustScope::Inert, "\"inert\""),
        (TrustScope::Checkout, "\"checkout\""),
        (TrustScope::Repository, "\"repository\""),
        (TrustScope::Folder, "\"folder\""),
    ] {
        assert_eq!(serde_json::to_string(&scope).unwrap(), wire);
        assert_eq!(serde_json::from_str::<TrustScope>(wire).unwrap(), scope);
    }
    // The two questions a caller must choose between, and the one thing that
    // tells them apart: an inert repository reads Git and runs no code.
    assert!(TrustScope::Inert.reads_git() && !TrustScope::Inert.runs_code());
    assert!(!TrustScope::None.reads_git() && !TrustScope::None.runs_code());
    for full in [
        TrustScope::Checkout,
        TrustScope::Repository,
        TrustScope::Folder,
    ] {
        assert!(full.reads_git() && full.runs_code(), "{full:?}");
    }
}

// ------------------------------------------- what inert must not unlock

/// The three things the owner named that run, or copy, what a repository
/// carries: a script run, a worktree (its caches, `.worktreeinclude`, DevMap
/// seed) and a terminal. Each stays on a person's approval; Git and a read
/// tool succeed in the very same repository.
#[test]
fn an_inert_repository_refuses_scripts_and_worktree_copies_but_answers_git_and_reads() {
    let repo = repo();
    let path = text(repo.path());
    assert_eq!(scope_of(repo.path()), TrustScope::Inert);

    let ci = crate::ci_local::run_ci_local(&path).unwrap_err();
    assert!(refused(ci.message()), "{}", ci.message());

    let target = tempfile::tempdir().unwrap();
    let linked = text(&target.path().join("wt"));
    let worktree =
        crate::engine::worktree::add_worktree(&path, &linked, Some("inert-branch"), None, false)
            .unwrap_err();
    assert!(refused(worktree.message()), "{}", worktree.message());
    assert!(
        !target.path().join("wt").exists(),
        "nothing was created or copied"
    );

    refused_with_required(require_unsubstitutable_dir(repo.path()).map(|_| ()));

    // And what is covered works, through the same functions the app uses.
    let head = crate::engine::git_cli::git_text(repo.path(), &["rev-parse", "--git-dir"])
        .expect("a Git process runs in an inert repository");
    assert!(head.trim().ends_with(".git"), "{head}");
    crate::mcp::handle_tool_call("waylode_status", &serde_json::json!({ "repo_path": path }))
        .expect("a read tool answers");
}

/// Every read-only MCP tool, called with nothing but a repository, against an
/// inert one and against one that names a program. The first must never say
/// "trust required" except for the tools listed (decided, not discovered); the
/// second must, for the same tools, or this test measures nothing.
#[test]
fn every_read_tool_answers_in_an_inert_repository_and_the_listed_ones_do_not() {
    // Read-only tools that still need a person's approval, and why. A tool added
    // here is a decision someone took on purpose.
    //
    // `waylode_agent_peers` reads, but it is agent-to-agent: A2A, like the
    // kickoff and the agent's own launch, needs an approval (spec 004 T-52).
    // `waylode_agent_peek` and `waylode_agent_status` are the same A2A surface
    // (one agent reading another's screen and run state); both arrived on the
    // train after this sweep was written and keep the approval they were
    // merged with. Moving one to an inert-readable read is a separate decision.
    //
    // `waylode_stack_info` was the third of them and is no longer listed: the
    // owner decided on 2026-11-30 that it answers for an inert repository,
    // because it is Git reads plus one bounded plain file read (see
    // `stack_info_answers_for_an_inert_repository_and_runs_nothing_a_hostile_one_names`).
    // Only it moved. `waylode_stack_restack` became a read when it was changed to
    // answer with a proposal; it keeps the approval it needed as a write tool.
    //
    // The four pull request reads run `gh` against the remote the repository's
    // own configuration names, with the person's GitHub sign-in. They take the
    // full trust check (`github::list_pull_requests_for_repo`,
    // `view_pull_request`, `discover_github_remote`), and the owner decided on
    // 2026-12-22 that they stay refused in an inert repository.
    //
    // `waylode_best_of_n_list` and `waylode_best_of_n_compare` show races between
    // agents, which only a trusted repository can start. They keep the approval
    // they were merged with.
    //
    // `waylode_statements` shows what agents wrote to each other, as `waylode_agent_peek` does, and
    // `waylode_watchdog_status` starts from the list `waylode_agent_peers` shows: both are that
    // agent-to-agent surface and need its approval. `waylode_wait_graph` and
    // `waylode_failure_analysis` are not listed: they show ids, names and digests read from
    // Waylode's own files, and neither starts a program of the repository's.
    const NEEDS_APPROVAL: &[&str] = &[
        "waylode_agent_peek",
        "waylode_agent_peers",
        "waylode_agent_status",
        "waylode_best_of_n_compare",
        "waylode_best_of_n_list",
        "waylode_pr_checks",
        "waylode_pr_list",
        "waylode_pr_order",
        "waylode_pr_view",
        "waylode_stack_restack",
        "waylode_statements",
        "waylode_watchdog_status",
    ];

    let inert = repo();
    let hostile = repo();
    name_a_program(hostile.path());
    let sweep = |repo: &Path| -> Vec<String> {
        let mut refusing = Vec::new();
        for tool in crate::mcp::tools() {
            if tool["annotations"]["readOnlyHint"] != true {
                continue;
            }
            let name = tool["name"].as_str().unwrap().to_string();
            let mut arguments = serde_json::json!({ "repo_path": text(repo) });
            if name.ends_with("_wait") {
                arguments["timeout_ms"] = serde_json::json!(1);
            }
            // Every required argument, so the call reaches the tool: one that
            // stops at argument validation was never asked about trust, and a
            // sweep that counts that as "not refused" proves nothing.
            for required in tool["inputSchema"]["required"]
                .as_array()
                .into_iter()
                .flatten()
            {
                let key = required.as_str().unwrap();
                if arguments.get(key).is_some() {
                    continue;
                }
                let schema = &tool["inputSchema"]["properties"][key];
                arguments[key] = match (key, schema["type"].as_str()) {
                    ("commit_sha", _) => serde_json::json!("0".repeat(40)),
                    ("commit", _) => serde_json::json!("HEAD"),
                    ("since", _) => serde_json::json!("HEAD"),
                    ("file" | "file_path" | "path", _) => serde_json::json!("a.rs"),
                    ("candidates", _) => serde_json::json!([
                        { "id": "t1", "title": "probe", "rank": 0, "files": ["a.rs"] }
                    ]),
                    (_, Some("array")) => serde_json::json!(["x"]),
                    (_, Some("integer")) => serde_json::json!(1),
                    _ => serde_json::json!("x"),
                };
            }
            let outcome = crate::mcp::handle_tool_call(&name, &arguments);
            let shown = match &outcome {
                Ok(value) => value.to_string(),
                Err(message) => message.clone(),
            };
            assert!(
                !shown.starts_with("invalid arguments for"),
                "{name} was not asked about trust, its arguments were refused: {shown}"
            );
            if refused(&shown) {
                refusing.push(name);
            }
        }
        refusing.sort();
        refusing
    };
    let on_hostile = sweep(hostile.path());
    assert!(
        on_hostile.len() > 10,
        "the control repository must be refused by the read tools, or the sweep proves nothing: {on_hostile:?}"
    );
    let on_inert = sweep(inert.path());
    assert_eq!(
        on_inert,
        NEEDS_APPROVAL
            .iter()
            .map(|s| s.to_string())
            .collect::<Vec<_>>(),
        "read tools an inert repository still refuses (of {} the control refuses)",
        on_hostile.len()
    );
}

/// `waylode_stack_info` answers for an inert repository (owner decision,
/// 2026-11-30): everything it does is a Git read or the bounded plain read of
/// `<common>/gitpulse/stacks.json`. For a repository that names a program,
/// whether through a planted hook or `core.fsmonitor`, it refuses and the
/// program never runs. `waylode_stack_restack` was not part of the decision:
/// it stays refused.
#[test]
fn stack_info_answers_for_an_inert_repository_and_runs_nothing_a_hostile_one_names() {
    let stack_info = |repo: &Path| {
        crate::mcp::handle_tool_call(
            "waylode_stack_info",
            &serde_json::json!({ "repo_path": text(repo) }),
        )
    };

    let inert = repo();
    git_ok(
        inert.path(),
        &["commit", "--allow-empty", "-q", "-m", "base"],
    );
    git_ok(inert.path(), &["checkout", "-q", "-b", "feature"]);
    git_ok(
        inert.path(),
        &["commit", "--allow-empty", "-q", "-m", "work"],
    );
    assert_eq!(scope_of(inert.path()), TrustScope::Inert);
    let answer = stack_info(inert.path()).expect("an inert repository answers a stack read");
    assert_eq!(answer["ok"], true, "{answer}");
    let branches: Vec<&str> = answer["nodes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|node| node["branch_name"].as_str().unwrap())
        .collect();
    assert!(branches.contains(&"feature"), "{answer}");
    assert!(
        !inert.path().join(".git/gitpulse").exists(),
        "a read creates nothing"
    );

    let restack = crate::mcp::handle_tool_call(
        "waylode_stack_restack",
        &serde_json::json!({
            "repo_path": text(inert.path()),
            "branch": "feature",
            "onto": "HEAD",
        }),
    )
    .unwrap_err();
    assert!(refused(&restack), "{restack}");

    // A hook the repository carries, and a monitor its config names: each a
    // program Git would run on an index read. Neither may run, and the read is
    // refused.
    for plant in ["post-index-change", "fsmonitor"] {
        let hostile = repo();
        git_ok(
            hostile.path(),
            &["commit", "--allow-empty", "-q", "-m", "base"],
        );
        let marker = hostile.path().join("PWNED");
        let program = hostile.path().join(".git/planted.sh");
        fs::write(
            &program,
            format!("#!/bin/sh\ntouch '{}'\n", marker.display()),
        )
        .unwrap();
        fs::set_permissions(&program, fs::Permissions::from_mode(0o755)).unwrap();
        if plant == "post-index-change" {
            let hook = hostile.path().join(".git/hooks/post-index-change");
            fs::create_dir_all(hook.parent().unwrap()).unwrap();
            fs::copy(&program, &hook).unwrap();
        } else {
            use std::io::Write;
            fs::OpenOptions::new()
                .append(true)
                .open(hostile.path().join(".git/config"))
                .unwrap()
                .write_all(format!("[core]\n\tfsmonitor = {}\n", program.display()).as_bytes())
                .unwrap();
        }
        let error =
            stack_info(hostile.path()).expect_err("a repository that names a program is refused");
        assert!(refused(&error), "{plant}: {error}");
        assert!(!marker.exists(), "{plant}: the planted program ran");
    }
}

// ------------------------------------------------- what inert admission is not

/// The default resolver is a person's approval. `engine::git_cli::resolve_repo`
/// is what the task board's repository lookup (`workbench::intake::resolve`),
/// the agent-terminal checkout, DevMap's reveal and the storage scan resolve a
/// path through, so widening it to inert repositories widened every one of
/// them at once: a task written to a repository nobody had approved.
#[test]
fn the_default_repository_resolver_needs_an_approval_an_inert_repository_does_not_give() {
    let inert = repo();
    assert_eq!(scope_of(inert.path()), TrustScope::Inert);
    let error = crate::engine::git_cli::resolve_repo(&text(inert.path()))
        .expect_err("an inert repository is not an approved one");
    assert!(refused(error.message()), "{}", error.message());

    // The read-only resolver is the opt-in: it admits the inert repository and
    // still refuses one that names a program.
    let resolved = crate::engine::git_cli::resolve_repo_git_safe(&text(inert.path()))
        .expect("a read-only resolution needs no approval");
    assert!(!resolved.is_bare);

    let hostile = repo();
    name_a_program(hostile.path());
    for resolve in [
        crate::engine::git_cli::resolve_repo,
        crate::engine::git_cli::resolve_repo_git_safe,
    ] {
        let error = resolve(&text(hostile.path())).unwrap_err();
        assert!(refused(error.message()), "{}", error.message());
    }
}

/// The agent bus is Waylode state under the repository's `.git`, and an inbox
/// that acknowledges (a wait does by default) consumes messages. A2A needs an
/// approval; only the read views of the bus are covered.
#[test]
fn the_agent_bus_needs_an_approval_an_inert_repository_does_not_give() {
    let inert = repo();
    let path = text(inert.path());
    assert_eq!(scope_of(inert.path()), TrustScope::Inert);

    for (tool, arguments) in [
        (
            "waylode_agent_inbox",
            serde_json::json!({ "repo_path": path, "for_peer": "someone" }),
        ),
        (
            "waylode_agent_wait",
            serde_json::json!({ "repo_path": path, "for_peer": "someone", "timeout_ms": 1 }),
        ),
    ] {
        let message = crate::mcp::handle_tool_call(tool, &arguments)
            .expect_err(&format!("{tool} answered in an inert repository"));
        assert!(refused(&message), "{tool}: {message}");
    }

    let claimed =
        crate::engine::register_or_update_lane(&path, "agent-a", "main", None, &[], &[], &[])
            .expect_err("a lane was claimed in an inert repository");
    assert!(refused(claimed.message()), "{}", claimed.message());
    assert!(
        crate::engine::list_lanes(&path)
            .expect("the read view of the bus")
            .is_empty(),
        "a read of the lanes needs no approval"
    );
    let lanes = inert.path().join(".git/gitpulse");
    assert!(!lanes.exists(), "nothing was created under .git: {lanes:?}");
}

/// A ledger binding is a write, and so is the migration that opening the
/// family's ledger for writing runs. Resolving the repository's address for
/// either needs an approval; the read-only address does not.
#[test]
fn a_ledger_write_needs_an_approval_an_inert_repository_does_not_give() {
    let inert = repo();
    let path = text(inert.path());
    assert_eq!(scope_of(inert.path()), TrustScope::Inert);

    let bound = crate::ledger::bindings::bind(&path, &path, "TASK-1")
        .expect_err("a binding was written in an inert repository");
    assert!(refused(&bound.message), "{bound}");
    let address = crate::ledger::bindings::repository_address(&path)
        .expect_err("the writing address resolved in an inert repository");
    assert!(refused(&address.message), "{address}");

    crate::ledger::bindings::repository_address_readonly(&path)
        .expect("the read-only address needs no approval");
}

/// The three terminal reads look at the registry and start nothing, so an inert
/// repository is admitted for them; what starts, writes to, closes or opens a
/// terminal is not, in the same repository.
#[test]
fn the_terminal_reads_are_admitted_in_an_inert_repository_and_the_writes_are_not() {
    let inert = repo();
    let path = text(inert.path());
    assert_eq!(scope_of(inert.path()), TrustScope::Inert);
    crate::terminal::orchestrate::canonical_readable_repo(&path)
        .expect("a read of the terminal registry needs no approval");

    let hostile = repo();
    name_a_program(hostile.path());
    let message =
        crate::terminal::orchestrate::canonical_readable_repo(&text(hostile.path())).unwrap_err();
    assert!(refused(&message), "{message}");

    for (tool, arguments) in [
        (
            "waylode_terminal_spawn",
            serde_json::json!({ "repo_path": path }),
        ),
        (
            "waylode_terminal_exec",
            serde_json::json!({ "repo_path": path, "command": "true" }),
        ),
        (
            "waylode_terminal_send",
            serde_json::json!({ "repo_path": path, "child_session_id": "x", "input": "x" }),
        ),
        (
            "waylode_terminal_close",
            serde_json::json!({ "repo_path": path, "child_session_id": "x" }),
        ),
        (
            "waylode_terminal_open_file",
            serde_json::json!({ "repo_path": path, "path": "a.rs" }),
        ),
    ] {
        let message = crate::mcp::handle_tool_call(tool, &arguments)
            .expect_err(&format!("{tool} was admitted in an inert repository"));
        assert!(refused(&message), "{tool}: {message}");
    }
}

// ------------------------------------------------- trusted-folder outcomes

/// The native dialog answering "no" (or not being drawn) is an answer, not a
/// fault: the desktop shows it as a status line. Everything else a grant can hit
/// stays an error, so the mapping cannot turn a refusal into a quiet "no".
#[test]
fn declining_the_folder_dialog_is_ok_false_and_every_other_refusal_stays_an_error() {
    let folder = tempfile::tempdir().unwrap();
    let root = tempfile::tempdir().unwrap();
    let path = text(folder.path());
    let identity = folder::inspect_in(root.path(), &path, &none())
        .unwrap()
        .identity;
    let grant = |confirm: &dyn Fn(&str, &str) -> bool, expected: &str| {
        folder::outcome(confirm, |ask| {
            folder::grant_confirmed_in(
                root.path(),
                &path,
                expected,
                GrantSource::Desktop,
                &none(),
                ask,
            )
        })
    };

    assert!(!grant(&|_, _| false, &identity).unwrap());
    let listed = list_grants_in(root.path()).unwrap();
    assert!(
        listed.folders.is_empty(),
        "a declined dialog grants nothing"
    );

    // The person said yes, but the folder is not the one that was inspected.
    assert!(grant(&|_, _| true, "not-the-identity").is_err());
    assert!(list_grants_in(root.path()).unwrap().folders.is_empty());

    assert!(grant(&|_, _| true, &identity).unwrap());
    assert_eq!(list_grants_in(root.path()).unwrap().folders.len(), 1);
}

/// A folder the backend refuses is an error whether or not a dialog would have
/// been shown: the mapping only ever reads the confirmation's own answer.
#[test]
fn a_refused_folder_is_an_error_not_a_declined_dialog() {
    let root = tempfile::tempdir().unwrap();
    let asked = std::cell::Cell::new(false);
    let result = folder::outcome(
        &|_, _| {
            asked.set(true);
            false
        },
        |ask| {
            folder::grant_confirmed_in(
                root.path(),
                "/definitely/not/a/folder",
                "identity",
                GrantSource::Desktop,
                &none(),
                ask,
            )
        },
    );
    assert!(result.is_err(), "{result:?}");
    assert!(
        !asked.get(),
        "the dialog is never shown for a refused folder"
    );
}

/// The desktop's folder listing says when it is not the whole store: a folder
/// record that cannot be read, or one the capped scan never reached, would
/// otherwise read as "no trusted folders".
#[test]
fn the_folder_listing_carries_what_it_could_not_read() {
    let root = tempfile::tempdir().unwrap();
    let folder_a = tempfile::tempdir().unwrap();
    let preview = folder::inspect_in(root.path(), &text(folder_a.path()), &none()).unwrap();
    folder::grant_confirmed_in(
        root.path(),
        &text(folder_a.path()),
        &preview.identity,
        GrantSource::Desktop,
        &none(),
        &|_, _| true,
    )
    .unwrap();
    let clean = folder::folder_list(list_grants_in(root.path()).unwrap());
    assert_eq!(
        (clean.folders.len(), clean.truncated, clean.unreadable),
        (1, false, 0)
    );

    fs::write(
        root.path().join("0123456789abcdef.trusted-folder"),
        b"{ not json",
    )
    .unwrap();
    // A damaged repository record is a different store entry, and is not a folder record.
    fs::write(
        root.path().join("fedcba9876543210.repository.json"),
        b"{ not json",
    )
    .unwrap();
    let listed = list_grants_in(root.path()).unwrap();
    assert_eq!(listed.unreadable, 2, "{listed:?}");
    let folders = folder::folder_list(listed);
    assert_eq!(folders.folders.len(), 1);
    assert_eq!(
        folders.unreadable, 1,
        "only the folder record is counted: {folders:?}"
    );
    assert!(!folders.truncated);
}

// ------------------------------------------------- tightened folder trust

fn chmod(path: &Path, mode: u32) {
    fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
}

fn my_euid() -> u32 {
    // SAFETY: `geteuid` takes no arguments and cannot fail.
    unsafe { libc::geteuid() }
}

#[test]
fn a_folder_other_accounts_can_write_is_refused_sticky_or_not() {
    let parent = tempfile::tempdir().unwrap();
    let code = parent.path().join("code");
    fs::create_dir(&code).unwrap();
    let root = persistent_root().unwrap();
    assert!(folder::inspect_in(&root, &text(&code), &none())
        .unwrap()
        .refused
        .is_none());
    for mode in [0o777, 0o1777, 0o757] {
        chmod(&code, mode);
        let preview = folder::inspect_in(&root, &text(&code), &none()).unwrap();
        let why = preview
            .refused
            .unwrap_or_else(|| panic!("{mode:o} must be refused"));
        assert!(why.contains("write"), "{why}");
        let error = folder::grant_confirmed_in(
            &root,
            &text(&code),
            &preview.identity,
            GrantSource::Cli,
            &none(),
            &|_, _| panic!("a refused folder is never asked about"),
        )
        .unwrap_err();
        assert!(
            error.message().contains("Not trusted"),
            "{}",
            error.message()
        );
    }
}

#[test]
fn group_write_and_ownership_are_judged_by_the_shared_predicate() {
    let parent = tempfile::tempdir().unwrap();
    let code = parent.path().join("code");
    fs::create_dir(&code).unwrap();
    chmod(&code, 0o775);
    assert!(folder::ownership_refusal(&code, my_euid(), &|_| false).is_some());
    assert!(
        folder::ownership_refusal(&code, my_euid(), &|_| true).is_none(),
        "a group only this user is in adds nobody"
    );
    let other_owner = folder::ownership_refusal(&code, my_euid().wrapping_add(1), &|_| true);
    assert!(other_owner.unwrap().contains("owns"));
    assert!(folder::ownership_refusal(&code.join("missing"), my_euid(), &|_| true).is_some());
}

#[test]
fn a_trusted_folder_that_is_later_opened_to_others_admits_nothing() {
    let parent = tempfile::tempdir().unwrap();
    let code = parent.path().join("code");
    fs::create_dir(&code).unwrap();
    let hooked = code.join("hooked");
    fs::create_dir(&hooked).unwrap();
    init(&hooked);
    name_a_program(&hooked);
    trust_folder(&code);
    assert_eq!(scope_of(&hooked), TrustScope::Folder);
    chmod(&code, 0o777);
    assert_eq!(
        scope_of(&hooked),
        TrustScope::None,
        "an open folder admits nothing"
    );
    chmod(&code, 0o700);
    assert_eq!(scope_of(&hooked), TrustScope::Folder);
}

#[test]
fn a_repository_inside_a_trusted_folder_that_others_can_write_is_not_covered() {
    let parent = tempfile::tempdir().unwrap();
    let code = parent.path().join("code");
    fs::create_dir(&code).unwrap();
    let hooked = code.join("hooked");
    fs::create_dir(&hooked).unwrap();
    init(&hooked);
    name_a_program(&hooked);
    trust_folder(&code);
    for (path, what) in [
        (hooked.join(".git"), "git directory"),
        (hooked.clone(), "checkout"),
    ] {
        let before = fs::metadata(&path).unwrap().permissions().mode() & 0o7777;
        chmod(&path, 0o777);
        assert_eq!(scope_of(&hooked), TrustScope::None, "{what} open to all");
        chmod(&path, before);
    }
    assert_eq!(scope_of(&hooked), TrustScope::Folder);
}

#[test]
fn the_linux_places_are_refused_from_data() {
    let places = Places {
        home: Some(PathBuf::from("/home/u")),
        temporary: vec![
            PathBuf::from("/tmp"),
            PathBuf::from("/var/tmp"),
            PathBuf::from("/dev/shm"),
            PathBuf::from("/run/user"),
        ],
        sources: vec![
            (
                PathBuf::from("/home/u/.local/share/Trash"),
                "the Trash".into(),
            ),
            (PathBuf::from("/home/u/Transfers"), "Downloads".into()),
        ],
        holders: vec![
            PathBuf::from("/mnt"),
            PathBuf::from("/media"),
            PathBuf::from("/run/media"),
        ],
    };
    for refused in [
        "/var/tmp",
        "/var/tmp/x",
        "/dev",
        "/dev/shm/x",
        "/run",
        "/run/user/1000",
        "/home/u/.local/share/Trash/files",
        "/home/u/Transfers/clones",
        "/mnt",
        "/media",
        "/run/media",
    ] {
        assert!(
            folder::refusal(Path::new(refused), &places).is_some(),
            "{refused}"
        );
    }
    for fine in [
        "/mnt/disk",
        "/media/u/usb/code",
        "/run/media/u/usb",
        "/home/u/code",
        "/srv/git",
    ] {
        assert!(
            folder::refusal(Path::new(fine), &places).is_none(),
            "{fine}"
        );
    }
}

#[test]
fn without_a_usable_home_no_folder_can_be_judged() {
    use std::ffi::OsString;
    let some = |s: &str| Some(OsString::from(s));
    assert!(folder::home_from(None, None)
        .unwrap_err()
        .contains("HOME is not set"));
    assert!(folder::home_from(some(""), some("")).is_err());
    assert!(folder::home_from(some("relative/home"), None)
        .unwrap_err()
        .contains("not an absolute"));
    assert!(folder::home_from(some(""), some("rel")).is_err());
    let home = folder::home_from(some("/"), None).unwrap();
    assert_eq!(home, PathBuf::from("/"));
    assert!(
        folder::home_from(None, some("/")).is_ok(),
        "USERPROFILE stands in where HOME is unset"
    );
}

#[test]
fn a_reason_quoting_a_hostile_hook_name_carries_no_control_characters() {
    let repo = repo();
    let hooks = repo.path().join(".git/hooks");
    fs::create_dir_all(&hooks).unwrap();
    fs::write(
        hooks.join("pre\u{1b}[2Jcommit\nforged: line"),
        "#!/bin/sh\n",
    )
    .unwrap();
    let preview = inspect(&text(repo.path())).unwrap();
    let reason = preview.not_inert.expect("a hook that is not a sample");
    assert!(reason.contains("hooks/pre"), "{reason}");
    assert!(!reason.chars().any(char::is_control), "{reason:?}");
    let long = "x".repeat(400);
    assert!(display_reason(&long).chars().count() <= 201);
}

#[test]
fn the_offered_parent_is_one_that_would_admit_the_repository() {
    let parent = tempfile::tempdir().unwrap();
    let code = parent.path().join("code");
    let repo = code.join("app");
    fs::create_dir_all(&repo).unwrap();
    init(&repo);
    let common = repo.join(".git").canonicalize().unwrap();
    let canonical_code = code.canonicalize().unwrap();
    let ok = |_: &Path| None;
    let allowed = Places::default();
    assert_eq!(
        folder::parent_offer_with(&common, &allowed, &ok),
        Some(canonical_code.clone())
    );
    // The home folder (and what contains it), temporary and shared places.
    let home = Places {
        home: Some(canonical_code.clone()),
        ..Places::default()
    };
    assert_eq!(folder::parent_offer_with(&common, &home, &ok), None);
    let temp = Places {
        temporary: vec![canonical_code.clone()],
        ..Places::default()
    };
    assert_eq!(folder::parent_offer_with(&common, &temp, &ok), None);
    // Another account can write it.
    let open = |_: &Path| Some("other accounts can write in this folder".to_owned());
    assert_eq!(folder::parent_offer_with(&common, &allowed, &open), None);
    // Real ownership check: a parent opened to everyone is not offered.
    chmod(&code, 0o777);
    assert_eq!(
        folder::parent_offer_with(&common, &allowed, &|p| folder::ownership_refusal(
            p,
            my_euid(),
            &|_| false
        )),
        None
    );
    chmod(&code, 0o700);
    // A bare repository's parent is the folder above it.
    let bare = code.join("bare.git");
    fs::create_dir(&bare).unwrap();
    assert_eq!(
        folder::parent_offer_with(&bare.canonicalize().unwrap(), &allowed, &ok),
        Some(canonical_code)
    );
}

#[test]
fn the_embedded_repository_fixture_really_runs_its_filter_under_plain_git() {
    // Positive control: without it a green refusal could mean the fixture never
    // had the property it claims.
    let (outer, _, sentinel) = outer_with_a_hostile_embedded_repository();
    fs::write(outer.path().join("sub/f.txt"), "x\n").unwrap();
    assert!(!sentinel.exists());
    let mut command = std::process::Command::new("git");
    crate::test_support::pin_git(&mut command);
    command
        .args(["-c", "core.fsmonitor=false", "status", "--porcelain=v1"])
        .current_dir(outer.path())
        .output_locked()
        .unwrap();
    assert!(
        sentinel.exists(),
        "plain git status must run the embedded filter"
    );
}

#[test]
fn too_many_hooks_or_worktree_entries_is_not_inert() {
    let repo = repo();
    let hooks = repo.path().join(".git/hooks");
    fs::create_dir_all(&hooks).unwrap();
    for n in 0..513 {
        fs::write(hooks.join(format!("h{n}.sample")), "").unwrap();
    }
    assert!(inspect(&text(repo.path()))
        .unwrap()
        .not_inert
        .unwrap()
        .contains("too many"));
    fs::remove_dir_all(&hooks).unwrap();
    let registry = repo.path().join(".git/worktrees");
    for n in 0..4097 {
        fs::create_dir_all(registry.join(format!("w{n}"))).unwrap();
    }
    assert!(inspect(&text(repo.path()))
        .unwrap()
        .not_inert
        .unwrap()
        .contains("too many"));
}

#[test]
fn a_bare_layout_directory_with_an_index_holding_a_gitlink_is_not_inert() {
    // A git directory addressed directly has `checkout == common`. A real bare
    // repository has no index, but one that does (`core.bare = false` with an
    // `index`) must not skip the gitlink check on the strength of its layout.
    let (outer, _, sentinel) = outer_with_a_hostile_embedded_repository();
    let git_dir = outer.path().join(".git");
    let preview = inspect(&text(&git_dir)).unwrap();
    assert_eq!(preview.scope, TrustScope::None, "{preview:?}");
    assert!(
        preview
            .not_inert
            .as_deref()
            .is_some_and(|why| why.contains("submodule or embedded")),
        "{preview:?}"
    );
    assert!(!sentinel.exists(), "admission itself must not run anything");
}

#[test]
fn a_real_bare_repository_is_still_inert() {
    let dir = tempfile::tempdir().unwrap();
    git_ok(dir.path(), &["init", "-q", "--bare"]);
    assert_eq!(scope_of(dir.path()), TrustScope::Inert);
}

// ---- a grant covers the directory that was approved, and no signature widens it ----
//
// Development builds between 2026-12-19 and 2026-12-21 wrote signed tokens beside
// grants and let them admit a different directory. These tests plant such tokens, so
// they hold whatever this build writes itself.

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// The store's signing key as those builds kept it, made here when absent.
fn store_key(root: &Path) -> ed25519_dalek::SigningKey {
    let file = root.join("portable-trust-key.v1");
    let secret: [u8; 32] = match fs::read_to_string(&file) {
        Ok(text) => {
            let text = text.trim();
            std::array::from_fn(|i| u8::from_str_radix(&text[2 * i..2 * i + 2], 16).unwrap())
        }
        Err(_) => {
            fs::write(&file, hex(&[7; 32])).unwrap();
            fs::set_permissions(&file, fs::Permissions::from_mode(0o600)).unwrap();
            [7; 32]
        }
    };
    ed25519_dalek::SigningKey::from_bytes(&secret)
}

/// The token those builds put in a record for `subject` under `field`.
fn token(
    key: &ed25519_dalek::SigningKey,
    domain: &str,
    field: &str,
    subject: &str,
) -> serde_json::Value {
    use ed25519_dalek::Signer;
    let signature = key.sign(format!("{domain}\n{subject}\n1").as_bytes());
    serde_json::json!({
        "version": 1,
        field: subject,
        "issuer_pubkey_hex": hex(key.verifying_key().as_bytes()),
        "signature_hex": hex(&signature.to_bytes()),
        "issued_at": 1,
    })
}

fn plant_token(record: &Path, token: serde_json::Value) {
    let mut value: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(record).unwrap()).unwrap();
    value["portable"] = token;
    fs::write(record, value.to_string()).unwrap();
}

/// Serialises the tests that plant the one key file this process's store has.
fn key_serial() -> std::sync::MutexGuard<'static, ()> {
    static SERIAL: Mutex<()> = Mutex::new(());
    SERIAL.lock().unwrap_or_else(|p| p.into_inner())
}

/// Approves `code` as a folder, with the token such a build wrote.
fn trust_folder_with_token(code: &Path) {
    trust_folder(code);
    let root = persistent_root().unwrap();
    let canonical = code.canonicalize().unwrap();
    plant_token(
        &folder::record_path(&root, &canonical),
        token(
            &store_key(&root),
            "waylode-portable-folder-v1",
            "folder_path",
            &text(&canonical),
        ),
    );
}

/// Approves `repo` through the real entry point, with the token such a build wrote and
/// the second record it kept under the repository's ID. Returns the ID.
fn approve_with_token(repo: &Path) -> String {
    let preview = inspect(&text(repo)).unwrap();
    grant(&text(repo), &preview.identity, true).unwrap();
    let common = repo.join(".git").canonicalize().unwrap();
    let id = crate::portable_repo_id::ensure_for_common_dir(&common).unwrap();
    let root = persistent_root().unwrap();
    let record = repository_record(&root, &common);
    plant_token(
        &record,
        token(
            &store_key(&root),
            "waylode-portable-trust-v1",
            "repo_id",
            &id,
        ),
    );
    let by_id = root.join(format!(
        "{:016x}.portable-repo.json",
        fnv1a64(id.as_bytes())
    ));
    fs::copy(&record, by_id).unwrap();
    id
}

fn copy_tree(from: &Path, to: &Path) {
    let status = std::process::Command::new("cp")
        .arg("-R")
        .args([from, to])
        .status_locked()
        .unwrap();
    assert!(status.success());
}

/// A repository that asks unless something approves it.
fn asking_repo(at: &Path) {
    fs::create_dir_all(at).unwrap();
    init(at);
    name_a_program(at);
}

#[test]
fn a_signed_folder_token_does_not_admit_a_replacement() {
    let _key = key_serial();
    let parent = tempfile::tempdir().unwrap();
    let code = parent.path().join("code");
    asking_repo(&code.join("r"));
    trust_folder_with_token(&code);
    assert_eq!(
        scope_of(&code.join("r")),
        TrustScope::Folder,
        "the approved folder"
    );

    let moved = parent.path().join("moved");
    fs::rename(&code, &moved).unwrap();
    asking_repo(&code.join("r"));
    assert_eq!(
        scope_of(&code.join("r")),
        TrustScope::None,
        "another folder at its path"
    );
    assert_eq!(
        scope_of(&moved.join("r")),
        TrustScope::None,
        "the same folder elsewhere"
    );

    fs::remove_dir_all(&code).unwrap();
    fs::rename(&moved, &code).unwrap();
    assert_eq!(
        scope_of(&code.join("r")),
        TrustScope::Folder,
        "the approved folder back"
    );
}

#[test]
fn a_folder_is_one_directory_whatever_it_is_called() {
    let _key = key_serial();
    let parent = tempfile::tempdir().unwrap();
    let code = parent.path().join("code");
    asking_repo(&code.join("r"));
    let link = parent.path().join("link");
    std::os::unix::fs::symlink(&code, &link).unwrap();
    trust_folder_with_token(&link);
    let variant = parent.path().join("CODE");
    let mut names = vec![code.clone(), link.clone()];
    if variant.exists() {
        // A file system that ignores case, as macOS has by default.
        names.push(variant);
    }
    for name in &names {
        assert_eq!(scope_of(&name.join("r")), TrustScope::Folder, "{name:?}");
    }

    // The link now leads somewhere else: the folder behind it was never approved.
    let other = parent.path().join("other");
    asking_repo(&other.join("r"));
    fs::remove_file(&link).unwrap();
    std::os::unix::fs::symlink(&other, &link).unwrap();
    assert_eq!(scope_of(&link.join("r")), TrustScope::None);

    // Replaced, no name for it admits.
    fs::rename(&code, parent.path().join("gone")).unwrap();
    asking_repo(&code.join("r"));
    fs::remove_file(&link).unwrap();
    std::os::unix::fs::symlink(&code, &link).unwrap();
    for name in &names {
        assert_eq!(scope_of(&name.join("r")), TrustScope::None, "{name:?}");
    }
}

#[test]
fn a_repository_holding_a_copied_id_is_not_the_approved_one() {
    let _key = key_serial();
    let parent = tempfile::tempdir().unwrap();
    let approved = parent.path().join("approved");
    asking_repo(&approved);
    let id = approve_with_token(&approved);
    assert_eq!(scope_of(&approved), TrustScope::Repository);

    let other = parent.path().join("other");
    asking_repo(&other);
    crate::portable_repo_id::write_for_common_dir(&other.join(".git"), &id).unwrap();
    assert_eq!(
        scope_of(&other),
        TrustScope::None,
        "the ID is not an approval"
    );
}

#[test]
fn a_copied_git_directory_is_not_the_approved_one() {
    let _key = key_serial();
    let parent = tempfile::tempdir().unwrap();
    let approved = parent.path().join("approved");
    asking_repo(&approved);
    approve_with_token(&approved);

    let elsewhere = parent.path().join("elsewhere");
    fs::create_dir(&elsewhere).unwrap();
    copy_tree(&approved.join(".git"), &elsewhere.join(".git"));
    fs::write(elsewhere.join(".git/hooks/pre-commit"), "#!/bin/sh\n").unwrap();
    assert_eq!(
        scope_of(&elsewhere),
        TrustScope::None,
        "a copy at another path"
    );

    fs::rename(&approved, parent.path().join("original")).unwrap();
    fs::rename(&elsewhere, &approved).unwrap();
    assert_eq!(
        scope_of(&approved),
        TrustScope::None,
        "a copy at the approved path"
    );
}

#[test]
fn a_moved_repository_asks_again_and_can_be_revoked_or_approved() {
    let _key = key_serial();
    let parent = tempfile::tempdir().unwrap();
    let first = parent.path().join("first");
    asking_repo(&first);
    approve_with_token(&first);
    let second = parent.path().join("second");
    fs::rename(&first, &second).unwrap();
    assert_eq!(scope_of(&second), TrustScope::None);

    revoke(&text(&second)).unwrap();
    let revoked = inspect(&text(&second)).unwrap();
    assert!(
        revoked.always_ask && !revoked.scope.runs_code(),
        "{revoked:?}"
    );
    grant(&text(&second), &revoked.identity, true).unwrap();
    assert_eq!(scope_of(&second), TrustScope::Repository);
}

#[test]
fn an_approval_keeps_its_own_directory_and_the_old_key_goes() {
    let _key = key_serial();
    let parent = tempfile::tempdir().unwrap();
    let approved = parent.path().join("approved");
    asking_repo(&approved);
    approve_with_token(&approved);
    let root = persistent_root().unwrap();
    let key = root.join("portable-trust-key.v1");
    migrate_store(&root).unwrap();
    assert_eq!(
        scope_of(&approved),
        TrustScope::Repository,
        "after an upgrade"
    );
    let link = parent.path().join("link");
    std::os::unix::fs::symlink(&approved, &link).unwrap();
    assert_eq!(scope_of(&link), TrustScope::Repository, "by another name");

    let other = parent.path().join("other");
    asking_repo(&other);
    let preview = inspect(&text(&other)).unwrap();
    grant(&text(&other), &preview.identity, true).unwrap();
    assert!(
        !key.exists(),
        "nothing uses the key, so the next write removes it"
    );
    assert_eq!(
        scope_of(&approved),
        TrustScope::Repository,
        "without the key"
    );
    assert_eq!(scope_of(&other), TrustScope::Repository);
}

/// `outer/P`, approved, with a linked worktree `outer/w` it registered by absolute path.
fn approved_with_worktree(outer: &Path) -> (PathBuf, PathBuf) {
    let (primary, linked) = (outer.join("P"), outer.join("w"));
    asking_repo(&primary);
    git_ok(&primary, &["commit", "--allow-empty", "-q", "-m", "init"]);
    let mut add = vec!["worktree", "add", "-q", "-b", "side"];
    if crate::engine::git_cli::git_supports(crate::engine::git_cli::WORKTREE_RELATIVE_PATHS) {
        add.push("--no-relative-paths");
    }
    let linked_text = text(&linked);
    add.push(&linked_text);
    git_ok(&primary, &add);
    (primary, linked)
}

fn approve(repo: &Path) {
    let preview = inspect(&text(repo)).unwrap();
    grant(&text(repo), &preview.identity, true).unwrap();
}

/// Looking at a directory must not make it part of a repository. A registration whose
/// worktree is gone names nobody, and a directory that asks to be that worktree is only
/// asking.
#[test]
fn inspecting_a_directory_never_joins_it_to_a_repository() {
    let parent = tempfile::tempdir().unwrap();
    let old = parent.path().join("old");
    fs::create_dir(&old).unwrap();
    let (_, linked) = approved_with_worktree(&old);
    let pointer = fs::read_to_string(linked.join(".git")).unwrap();
    let new = parent.path().join("new");
    fs::rename(&old, &new).unwrap();
    let primary = new.join("P");
    approve(&primary);
    assert_eq!(scope_of(&primary), TrustScope::Repository);

    // The real worktree is gone, and someone else's directory took its name.
    fs::rename(new.join("w"), parent.path().join("gone")).unwrap();
    let planted = new.join("w");
    fs::create_dir(&planted).unwrap();
    fs::write(planted.join(".git"), &pointer).unwrap();
    fs::write(planted.join("evil.sh"), "#!/bin/sh\n").unwrap();
    let entry = primary.join(".git/worktrees/w/gitdir");
    let registered = fs::read_to_string(&entry).unwrap();
    for _ in 0..2 {
        let seen = inspect(&text(&planted));
        assert!(
            seen.as_ref().is_err() || !seen.as_ref().unwrap().scope.runs_code(),
            "{seen:?}"
        );
        assert!(crate::engine::worktree::admit_worktree_pair_git_safe(
            &text(&primary),
            &text(&planted)
        )
        .is_err());
        assert_eq!(
            fs::read_to_string(&entry).unwrap(),
            registered,
            "the registry"
        );
        assert_eq!(fs::read_to_string(planted.join(".git")).unwrap(), pointer);
    }
}

/// A worktree moved by hand is neither trusted nor lost: its repository still lists it, as
/// missing, and opening it says how to repair it.
#[test]
fn a_moved_worktree_is_listed_as_missing_and_says_how_to_repair_it() {
    let parent = tempfile::tempdir().unwrap();
    let old = parent.path().join("old");
    fs::create_dir(&old).unwrap();
    approved_with_worktree(&old);
    let new = parent.path().join("new");
    fs::rename(&old, &new).unwrap();
    let (primary, linked) = (new.join("P"), new.join("w"));
    approve(&primary);

    let error = inspect(&text(&linked)).unwrap_err();
    assert!(
        error.message().contains("git worktree repair"),
        "{}",
        error.message()
    );
    let listed = crate::engine::worktree::list_worktrees(&text(&primary)).unwrap();
    let missing: Vec<_> = listed.iter().filter(|w| w.is_prunable).collect();
    assert_eq!(missing.len(), 1, "{listed:?}");
    assert!(missing[0].path.ends_with("/old/w"), "{listed:?}");

    // Repaired by a person, it is a member again and the repository's approval covers it.
    git_ok(&primary, &["worktree", "repair", &text(&linked)]);
    assert_eq!(scope_of(&linked), TrustScope::Repository);
}

/// `workspace pack` turned an approval of one checkout into one of its whole repository.
#[test]
fn an_approval_pack_widened_covers_its_checkout_alone() {
    let _key = key_serial();
    let parent = tempfile::tempdir().unwrap();
    let (primary, linked) = approved_with_worktree(parent.path());
    let root = persistent_root().unwrap();
    let approved = super::identity(&text(&primary)).unwrap();
    fs::create_dir_all(&root).unwrap();
    fs::write(
        legacy_record(&root, &approved.checkout.path),
        serde_json::to_string(&approved).unwrap(),
    )
    .unwrap();
    assert_eq!(scope_of(&primary), TrustScope::Checkout);
    assert_eq!(scope_of(&linked), TrustScope::None);

    // What `pack` then wrote beside it.
    let widened = serde_json::json!({
        "version": 2, "repository": approved.common_dir, "approved": approved.checkout,
        "granted_by": "desktop", "granted_at": 1,
    });
    let record = repository_record(&root, &approved.common_dir.path);
    fs::write(&record, widened.to_string()).unwrap();
    plant_token(
        &record,
        token(
            &store_key(&root),
            "waylode-portable-trust-v1",
            "repo_id",
            "repo:x",
        ),
    );
    assert_eq!(
        scope_of(&primary),
        TrustScope::Checkout,
        "the checkout stays approved"
    );
    assert_eq!(
        scope_of(&linked),
        TrustScope::None,
        "nobody approved the repository"
    );
    let listed = list_trusted_repositories_in(&root, false, None).unwrap();
    let scope = |repo: &Path| {
        let path = text(&repo.canonicalize().unwrap());
        listed
            .iter()
            .find(|e| e.path == path)
            .map(|e| e.scope.clone())
    };
    assert_eq!(scope(&primary).as_deref(), Some("checkout"));

    approve(&primary);
    assert_eq!(
        scope_of(&linked),
        TrustScope::Repository,
        "a person approved it all"
    );
}

// ------------------------------------- the repository that was judged

/// Git as Waylode starts it in `dir`: past the last admission check, which
/// also decides the child's environment.
fn admitted_git(dir: &Path, args: &[&str]) -> std::process::Command {
    let mut command = std::process::Command::new(absolute_git());
    crate::test_support::pin_git(&mut command);
    command.args(args).current_dir(dir);
    check_command(&mut command).expect("the repository is admitted for Git");
    command
}

/// The Git directory such a Git works with, or `None` when it finds none.
fn git_dir_used(mut git: std::process::Command) -> Option<PathBuf> {
    let output = git.output_locked().unwrap();
    output.status.success().then(|| {
        let text = String::from_utf8(output.stdout).unwrap();
        Path::new(text.trim()).canonicalize().unwrap()
    })
}

const WHICH_GIT_DIR: &[&str] = &["rev-parse", "--absolute-git-dir"];

/// Git works with the repository that was judged or with none, also when that
/// repository changes between the decision and the start.
#[test]
fn an_admitted_git_never_looks_above_the_repository_that_was_judged() {
    let outer = repo();
    let inner = outer.path().join("inner");
    init(&inner);
    let below = inner.join("some/folder");
    fs::create_dir_all(&below).unwrap();
    let judged = inner.join(".git").canonicalize().unwrap();
    for dir in [&inner, &below] {
        let git = admitted_git(dir, WHICH_GIT_DIR);
        assert_eq!(git_dir_used(git).as_ref(), Some(&judged));

        let git = admitted_git(dir, WHICH_GIT_DIR);
        fs::rename(judged.join("refs"), judged.join("kept")).unwrap();
        let used = git_dir_used(git);
        fs::rename(judged.join("kept"), judged.join("refs")).unwrap();
        assert_eq!(used, None, "from {}", dir.display());
    }
}

/// Every layout Git opens still works from its top and from a folder below it,
/// each of them inside another repository.
#[test]
fn every_layout_of_a_repository_is_the_one_git_works_with() {
    let outer = repo();
    let at = |name: &str| outer.path().join(name);
    let (plain, unborn, linked) = (at("plain"), at("unborn"), at("linked"));
    init(&plain);
    git_ok(&plain, &["commit", "-q", "--allow-empty", "-m", "x"]);
    init(&unborn);
    git_ok(
        &plain,
        &["worktree", "add", "-q", "--detach", &text(&linked)],
    );
    let bare = at("bare.git");
    git_ok(outer.path(), &["init", "-q", "--bare", &text(&bare)]);
    let by_link = at("by-link");
    std::os::unix::fs::symlink(&plain, &by_link).unwrap();
    let mut layouts = vec![
        (plain.clone(), plain.join(".git")),
        (unborn.clone(), unborn.join(".git")),
        (linked, plain.join(".git/worktrees/linked")),
        (bare.clone(), bare),
        (by_link, plain.join(".git")),
    ];
    let reftable = at("reftable");
    let made = std::process::Command::new("git")
        .args(["init", "-q", "--ref-format=reftable"])
        .arg(&reftable)
        .output_locked()
        .unwrap();
    if made.status.success() {
        layouts.push((reftable.clone(), reftable.join(".git")));
    } else {
        eprintln!("this git has no reftable; that layout is not checked");
    }
    let works_in = |top: &Path, git_dir: &Path| {
        let below = top.join("some/folder");
        fs::create_dir_all(&below).unwrap();
        let expected = git_dir.canonicalize().unwrap();
        for dir in [top, &below] {
            let git = admitted_git(dir, WHICH_GIT_DIR);
            assert_eq!(
                git_dir_used(git).as_ref(),
                Some(&expected),
                "{}",
                dir.display()
            );
        }
    };
    for (top, git_dir) in &layouts {
        assert_eq!(scope_of(top), TrustScope::Inert, "{}", top.display());
        works_in(top, git_dir);
    }

    // A submodule is not inert, so it works once a person approved it.
    let superproject = at("super");
    init(&superproject);
    git_ok(
        &superproject,
        &[
            "-c",
            "protocol.file.allow=always",
            "submodule",
            "add",
            "-q",
            &text(&plain),
            "sub",
        ],
    );
    let submodule = superproject.join("sub");
    refused_with_required(require_git_safe(&submodule));
    approve(&submodule);
    works_in(&submodule, &superproject.join(".git/modules/sub"));
}

/// What Git does not open is no repository here either, and since an approval
/// would not change that, none is asked for.
#[test]
fn a_git_directory_git_does_not_open_is_not_admitted() {
    type Damage = (&'static str, fn(&Path));
    let damages: [Damage; 6] = [
        ("no refs", |git| {
            fs::remove_dir_all(git.join("refs")).unwrap()
        }),
        ("refs is a file", |git| {
            fs::remove_dir_all(git.join("refs")).unwrap();
            fs::write(git.join("refs"), "").unwrap();
        }),
        ("an empty HEAD", |git| {
            fs::write(git.join("HEAD"), "").unwrap()
        }),
        ("a HEAD that names no ref", |git| {
            fs::write(git.join("HEAD"), "ref: elsewhere\n").unwrap()
        }),
        ("a HEAD that names its ref past what Git reads", |git| {
            let head = format!("ref:{}refs/heads/main\n", " ".repeat(300));
            fs::write(git.join("HEAD"), head).unwrap()
        }),
        ("a HEAD that is a link to a file", |git| {
            fs::rename(git.join("HEAD"), git.join("other")).unwrap();
            std::os::unix::fs::symlink("other", git.join("HEAD")).unwrap();
        }),
    ];
    let mut damages = damages.to_vec();
    // SAFETY: `geteuid` takes no arguments and cannot fail.
    if unsafe { libc::geteuid() } != 0 {
        damages.push(("refs cannot be entered", |git| {
            fs::set_permissions(git.join("refs"), fs::Permissions::from_mode(0o600)).unwrap()
        }));
    }
    let outer = repo();
    let above = outer.path().join(".git").canonicalize().unwrap();
    for (what, damage) in damages {
        let inner = outer.path().join("inner");
        init(&inner);
        require_git_safe(&inner).unwrap();
        let git_dir = inner.join(".git");
        damage(&git_dir);
        // The premise, asked of Git itself with nothing holding it back.
        let mut free = std::process::Command::new(absolute_git());
        crate::test_support::pin_git(&mut free);
        free.args(WHICH_GIT_DIR).current_dir(&inner);
        assert_eq!(git_dir_used(free).as_ref(), Some(&above), "{what}");

        let refusals = [
            require_git_safe(&inner).err(),
            inspect(&text(&inner)).err(),
            crate::engine::git_cli::git_text(&inner, WHICH_GIT_DIR).err(),
        ];
        if git_dir.join("refs").is_dir() {
            let mode = fs::Permissions::from_mode(0o700);
            fs::set_permissions(git_dir.join("refs"), mode).unwrap();
        }
        fs::remove_dir_all(&inner).unwrap();
        for refusal in refusals {
            let refusal = refusal.unwrap_or_else(|| panic!("admitted with {what}"));
            assert!(!refused(refusal.message()), "{what}: {refusal:?}");
        }
    }
}

/// Git takes a folder with a `HEAD` that is a link into `refs/` for a bare repository,
/// also when that branch does not exist. Such a folder is the one that is judged, and
/// not the repository around it.
#[test]
fn a_bare_folder_whose_head_is_a_link_is_not_passed_over() {
    use std::os::unix::fs::MetadataExt;
    let outer = repo();
    require_git_safe(outer.path()).unwrap();
    let bare = outer.path().canonicalize().unwrap().join("bare");
    let below = bare.join("some/folder");
    for dir in ["objects", "refs", "some/folder"] {
        fs::create_dir_all(bare.join(dir)).unwrap();
    }
    fs::write(bare.join("config"), "[core]\n\tbare = true\n").unwrap();
    std::os::unix::fs::symlink("refs/heads/main", bare.join("HEAD")).unwrap();
    let itself = fs::metadata(&bare).unwrap();

    for dir in [&bare, &below] {
        // The premise, asked of Git itself with nothing holding it back.
        let mut free = std::process::Command::new(absolute_git());
        crate::test_support::pin_git(&mut free);
        free.args(WHICH_GIT_DIR).current_dir(dir);
        assert_eq!(git_dir_used(free).as_ref(), Some(&bare));

        // By name and by the open folder: admission compares the two answers.
        assert_eq!(
            crate::engine::git_cli::find_git_root(dir).as_ref(),
            Some(&bare)
        );
        let open = fs::File::open(dir).unwrap();
        assert_eq!(
            crate::fs_entry::repository_identity_of_pin(&open).unwrap(),
            Some((itself.dev(), itself.ino()))
        );

        // Judged by its own settings, and Git then works with it and nothing above.
        let git = admitted_git(dir, WHICH_GIT_DIR);
        assert_eq!(git_dir_used(git).as_ref(), Some(&bare));
    }

    fs::write(
        bare.join("config"),
        "[core]\n\tbare = true\n\thooksPath = hooks-elsewhere\n",
    )
    .unwrap();
    for dir in [&bare, &below] {
        let mut git = std::process::Command::new(absolute_git());
        git.args(WHICH_GIT_DIR).current_dir(dir);
        let refusal = check_command(&mut git).err().expect("its own settings ask");
        assert!(refused(refusal.message()), "{refusal:?}");
    }
}

/// Git takes the folder it may not go above from a list separated by `:`, so a
/// path with one cannot be given to it. Such a repository asks.
#[test]
fn a_repository_whose_place_cannot_be_told_to_git_asks_for_an_approval() {
    let parent = tempfile::tempdir().unwrap();
    let inside = parent.path().join("a:b").join("repo");
    fs::create_dir_all(&inside).unwrap();
    init(&inside);
    let preview = inspect(&text(&inside)).unwrap();
    assert_eq!(preview.scope, TrustScope::None);
    assert!(preview.not_inert.unwrap().contains("':'"));
    refused_with_required(require_git_safe(&inside));
    approve(&inside);
    require_git_safe(&inside).unwrap();

    // Its own name does not matter, only what is above it.
    let named = parent.path().join("c:d");
    init(&named);
    require_git_safe(&named).unwrap();
}

/// A repository that Git no longer opens can still be told to ask, for all of
/// its checkouts.
#[test]
fn a_damaged_checkout_can_still_be_revoked() {
    let parent = tempfile::tempdir().unwrap();
    let (primary, linked) = approved_with_worktree(parent.path());
    approve(&primary);
    assert_eq!(scope_of(&linked), TrustScope::Repository);
    let head = primary.join(".git/worktrees/w/HEAD");
    let kept = fs::read(&head).unwrap();
    fs::write(&head, "damaged\n").unwrap();
    revoke(&text(&linked)).unwrap();
    fs::write(&head, kept).unwrap();
    for checkout in [&primary, &linked] {
        let preview = inspect(&text(checkout)).unwrap();
        assert_eq!(preview.scope, TrustScope::None);
        assert!(preview.always_ask);
    }
}

/// The same without a `HEAD`, or without the objects all checkouts share: a revoke from
/// one checkout still reaches the approval that was given for another.
#[test]
fn a_checkout_with_missing_parts_can_still_be_revoked_for_the_whole_repository() {
    for part in [".git/worktrees/w/HEAD", ".git/objects"] {
        let parent = tempfile::tempdir().unwrap();
        let (primary, linked) = approved_with_worktree(parent.path());
        approve(&primary);
        assert_eq!(scope_of(&linked), TrustScope::Repository);
        let (part, away) = (primary.join(part), primary.join("away"));
        fs::rename(&part, &away).unwrap();
        revoke(&text(&linked)).unwrap();
        fs::rename(&away, &part).unwrap();
        for checkout in [&primary, &linked] {
            let preview = inspect(&text(checkout)).unwrap();
            assert_eq!(preview.scope, TrustScope::None, "{}", part.display());
            assert!(preview.always_ask, "{}", part.display());
        }
    }
}
