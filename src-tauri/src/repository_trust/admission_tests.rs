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
        None,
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
    };
    let preview = folder::inspect_in(&root, &text(dir.path()), &places).unwrap();
    assert!(preview.refused.is_some());
    let error = folder::grant_confirmed_in(
        &root,
        None,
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
        None,
        &text(dir.path()),
        &preview.identity,
        GrantSource::Desktop,
        &none(),
        &|_, body| {
            *shown.borrow_mut() = body.to_string();
            false
        },
    );
    assert!(declined.unwrap_err().message().contains("not confirmed"));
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
        None,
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
            None,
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
    // (one agent reading another's screen and run state) and `waylode_stack_info`
    // validates the repository with the full approval; all three arrived on the
    // train after this sweep was written and keep the approval they were
    // merged with. Moving one to an inert-readable read is a separate decision.
    const NEEDS_APPROVAL: &[&str] = &[
        "waylode_agent_peek",
        "waylode_agent_peers",
        "waylode_agent_status",
        "waylode_stack_info",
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
                None,
                &path,
                expected,
                GrantSource::Desktop,
                &none(),
                ask,
            )
        })
    };

    assert_eq!(grant(&|_, _| false, &identity).unwrap(), false);
    let listed = list_grants_in(root.path()).unwrap();
    assert!(
        listed.folders.is_empty(),
        "a declined dialog grants nothing"
    );

    // The person said yes, but the folder is not the one that was inspected.
    assert!(grant(&|_, _| true, "not-the-identity").is_err());
    assert!(list_grants_in(root.path()).unwrap().folders.is_empty());

    assert_eq!(grant(&|_, _| true, &identity).unwrap(), true);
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
                None,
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
        None,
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
