//! Repository-defined commands require explicit trust before automatic reads.

// The hermetic test environment: a per-process home, git config and trust
// store, rewritten before `main`. See `src/test_support/env.rs`.
#[path = "../src/test_support/env.rs"]
mod hermetic_env;

#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::Command;
use waylode_lib::engine::git_reader::GitReader;
use waylode_lib::procguard::LockedSpawn;
use waylode_lib::{
    engine::{git_cli, process},
    repository_trust,
};

fn git(repo: &Path, args: &[&str]) {
    // This suite is about trust admission, which is decided before the spawn
    // gate; a loaded parallel run must not defer a fixture's read at the gate
    // and fail it for a reason that is not trust.
    process::run_process_with_unlimited_spawn_rate();
    let output = Command::new("git")
        .args(args)
        .current_dir(repo)
        .output_locked()
        .expect("spawn fixture git");
    assert!(
        output.status.success(),
        "fixture git failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}

fn fixture() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    git(dir.path(), &["init", "-q", "-b", "main"]);
    dir
}

/// Makes a repository one whose own Git config names a program (a hooks path),
/// the way a hostile clone would. A plain `git init` is *inert* and is admitted
/// for Git and read tools without an approval (spec 004 T-52), so a test about
/// what an approval is for needs this shape. A bare repository keeps its config
/// at its root.
fn name_a_program(repo: &Path) {
    use std::io::Write;
    let config = if repo.join(".git").exists() {
        repo.join(".git/config")
    } else {
        repo.join("config")
    };
    std::fs::OpenOptions::new()
        .append(true)
        .open(config)
        .expect("the repository's config")
        .write_all(b"[core]\n\thooksPath = hooks-elsewhere\n")
        .expect("append a hooks path");
}

/// [`fixture`] that names a program: only an approval admits it.
fn hostile_fixture() -> tempfile::TempDir {
    let dir = fixture();
    name_a_program(dir.path());
    dir
}

/// `git worktree add` needs a commit to check out.
fn commit(repo: &Path) {
    git(
        repo,
        &[
            "-c",
            "user.name=test",
            "-c",
            "user.email=test@example.com",
            "-c",
            "commit.gpgsign=false",
            "commit",
            "--allow-empty",
            "-m",
            "fixture",
        ],
    );
}

fn approve(repo: &Path) {
    let path = repo.to_str().unwrap();
    let view = repository_trust::inspect(path).unwrap();
    repository_trust::grant(path, &view.identity, false).unwrap();
}

#[cfg(unix)]
#[test]
fn global_probes_do_not_inherit_repository_configuration() {
    let dir = fixture();
    let nested = dir.path().join("nested");
    std::fs::create_dir(&nested).unwrap();
    let output = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "global_probe_subprocess", "--ignored"])
        .current_dir(&nested)
        .output_locked()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stdout)
    );
}

#[cfg(unix)]
#[test]
#[ignore = "fixture helper invoked explicitly with a repository working directory"]
fn global_probe_subprocess() {
    let inherited = std::env::current_dir().unwrap();
    assert!(git_cli::find_git_root(&inherited).is_some());
    let output =
        process::capture_command("pwd", &[], None, std::time::Duration::from_secs(2), &[]).unwrap();
    assert!(output.success);
    let actual = String::from_utf8_lossy(&output.stdout);
    assert_eq!(
        actual.trim(),
        "/",
        "global probes must have an explicit neutral working directory"
    );
    assert!(process::capture_command(
        "pwd",
        &[],
        Some(&inherited),
        std::time::Duration::from_secs(2),
        &[]
    )
    .unwrap_err()
    .contains(repository_trust::REQUIRED));
    let source = inherited.join("relative-source");
    std::fs::create_dir(&source).unwrap();
    git(&source, &["init", "-q"]);
    let destination = inherited.join("relative-clone");
    waylode_lib::engine::GitWriter::clone_repo("relative-source", destination.to_str().unwrap())
        .expect("relative local clone must retain the caller's path interpretation");
    assert!(destination.join(".git").is_dir());
}

#[test]
fn direct_git_and_captured_tools_cannot_bypass_admission() {
    let dir = hostile_fixture();
    let repo = dir.path();
    assert!(git_cli::git(repo, &["status"])
        .unwrap_err()
        .contains(repository_trust::REQUIRED));
    assert!(git_cli::git_text_partial(repo, &["status"]).is_err());
    assert!(git_cli::git_text_capped(repo, &["status"], 100).is_err());
    assert!(git_cli::git_with_stdin(repo, &["status"], b"").is_err());
    let subdir = repo.join("nested");
    std::fs::create_dir(&subdir).unwrap();
    #[cfg(unix)]
    let (probe_prog, probe_args): (&str, &[&str]) = ("sh", &["-c", "touch sentinel"]);
    #[cfg(not(unix))]
    let (probe_prog, probe_args): (&str, &[&str]) = ("cmd", &["/C", "type nul > sentinel"]);
    let run = process::capture_command(
        probe_prog,
        probe_args,
        Some(&subdir),
        std::time::Duration::from_secs(2),
        &[],
    );
    assert!(run.unwrap_err().contains(repository_trust::REQUIRED));
    assert!(!subdir.join("sentinel").exists());
    approve(repo);
    assert!(git_cli::git(repo, &["status", "--porcelain"]).is_ok());
    assert!(
        process::capture_command(
            probe_prog,
            probe_args,
            Some(&subdir),
            std::time::Duration::from_secs(2),
            &[]
        )
        .unwrap()
        .success
    );
    assert!(subdir.join("sentinel").exists());
}

#[cfg(unix)]
#[test]
fn symlink_aliases_match_but_replacements_and_stale_approvals_do_not() {
    let dir = tempfile::tempdir().unwrap();
    let repo = dir.path().join("repo");
    std::fs::create_dir(&repo).unwrap();
    git(&repo, &["init", "-q"]);
    let alias = dir.path().join("alias");
    std::os::unix::fs::symlink(&repo, &alias).unwrap();
    let preview = repository_trust::inspect(repo.to_str().unwrap()).unwrap();
    approve(&repo);
    repository_trust::require(&alias).unwrap();
    std::fs::rename(&repo, dir.path().join("old")).unwrap();
    std::fs::create_dir(&repo).unwrap();
    git(&repo, &["init", "-q"]);
    assert!(repository_trust::require(&repo).is_err());
    assert!(
        repository_trust::grant(repo.to_str().unwrap(), &preview.identity, false)
            .unwrap_err()
            .contains("changed")
    );
}

/// What a worktree adds is a second *working tree*, not a second repository:
/// the configuration, the hooks and the object database a trust decision is
/// actually about are one shared common directory. So one approval covers the
/// family, in whichever order its members are opened, including members that
/// did not exist when the human approved.
#[test]
fn one_approval_covers_every_working_tree_of_that_repository() {
    let repo = fixture();
    commit(repo.path());
    approve(repo.path());

    // Added *after* the approval: the grant names the repository, so there is
    // no moment at which this checkout is a stranger to it.
    let parent = tempfile::tempdir().unwrap();
    let linked = parent.path().join("linked");
    git(
        repo.path(),
        &["worktree", "add", "--detach", linked.to_str().unwrap()],
    );
    repository_trust::require(&linked).expect("a worktree of an approved repository");
    git_cli::git(&linked, &["status"]).unwrap();

    let sibling = parent.path().join("sibling");
    git(
        repo.path(),
        &["worktree", "add", "--detach", sibling.to_str().unwrap()],
    );
    repository_trust::require(&sibling).expect("a second worktree of the same repository");

    // The shape agents actually produce: a worktree *inside* the checkout it
    // was made from, as `.claude/worktrees/<branch>`. Being nested is not what
    // makes it a member and must not be what admits it either — the registry
    // entry is, exactly as for one parked in a temporary directory.
    let nested = repo.path().join(".claude/worktrees/agent");
    std::fs::create_dir_all(nested.parent().unwrap()).unwrap();
    git(
        repo.path(),
        &["worktree", "add", "--detach", nested.to_str().unwrap()],
    );
    repository_trust::require(&nested).expect("a worktree nested inside its own repository");
    git_cli::git(&nested, &["status"]).unwrap();

    // And in the other direction, because which member a human happened to
    // open first is not a security property: approving the worktree alone
    // covers the checkout the repository lives in.
    repository_trust::revoke(repo.path().to_str().unwrap()).unwrap();
    assert!(repository_trust::require(&linked).is_err());
    assert!(repository_trust::require(repo.path()).is_err());
    approve(&linked);
    repository_trust::require(repo.path()).expect("the main checkout of an approved worktree");
    repository_trust::require(&sibling).expect("a sibling of an approved worktree");
}

/// Revocation is family-wide for the same reason the grant is: leaving one
/// member trusted would make "revoked" mean "mostly revoked".
#[test]
fn revoking_any_member_revokes_the_whole_repository() {
    let repo = fixture();
    commit(repo.path());
    let parent = tempfile::tempdir().unwrap();
    let linked = parent.path().join("linked");
    git(
        repo.path(),
        &["worktree", "add", "--detach", linked.to_str().unwrap()],
    );
    approve(repo.path());
    approve(&linked);
    repository_trust::revoke(linked.to_str().unwrap()).unwrap();
    assert!(repository_trust::require(&linked).is_err());
    assert!(
        repository_trust::require(repo.path()).is_err(),
        "the main checkout kept an approval that was revoked through its worktree"
    );
}

/// A separate repository is separate however much it resembles one already
/// approved, and a bare repository is its own family of exactly one.
#[test]
fn a_bare_repository_needs_its_own_approval() {
    let repo = hostile_fixture();
    approve(repo.path());
    let bare = tempfile::tempdir().unwrap();
    git(bare.path(), &["init", "--bare", "-q"]);
    name_a_program(bare.path());
    assert!(git_cli::resolve_repo(bare.path().to_str().unwrap()).is_err());
    approve(bare.path());
    assert!(
        git_cli::resolve_repo(bare.path().to_str().unwrap())
            .unwrap()
            .is_bare
    );
}

/// THE CLASS the family grant could have opened: a directory naming a trusted
/// common directory is making a *claim*, and a claim must never be its own
/// evidence. Membership is read out of the approved repository's own records,
/// so forging it costs write access to that repository's Git directory —
/// where a `core.fsmonitor` would already run, so nothing is gained.
///
/// Each arm below is a different way to point at the trusted repository from
/// outside it. All four must be refused, and the fabricated git directory is
/// the one that survives every check except containment.
#[test]
fn claiming_a_trusted_repository_does_not_make_a_directory_a_member() {
    let repo = fixture();
    commit(repo.path());
    let parent = tempfile::tempdir().unwrap();
    let linked = parent.path().join("linked");
    git(
        repo.path(),
        &["worktree", "add", "--detach", linked.to_str().unwrap()],
    );
    approve(repo.path());
    repository_trust::require(&linked).unwrap();

    let common = repo.path().join(".git");
    let outsider = parent.path().join("outsider");

    // A gitfile naming the trusted repository's own git directory: this is the
    // shape of a main working tree, but possession is what makes one, and this
    // directory does not hold the repository, it only names it.
    std::fs::create_dir(&outsider).unwrap();
    std::fs::write(
        outsider.join(".git"),
        format!("gitdir: {}\n", common.display()),
    )
    .unwrap();
    assert!(repository_trust::require(&outsider).is_err());

    // The same claim made by a symlink rather than a gitfile.
    #[cfg(unix)]
    {
        std::fs::remove_file(outsider.join(".git")).unwrap();
        std::os::unix::fs::symlink(&common, outsider.join(".git")).unwrap();
        assert!(repository_trust::require(&outsider).is_err());
    }

    // A git directory the claimant builds itself, outside the repository, whose
    // `commondir` names the trusted one and whose `gitdir` points back here. It
    // satisfies the back-pointer; only refusing to look outside
    // `<common>/worktrees/` refuses it.
    let forged = parent.path().join("forged.git");
    std::fs::create_dir(&forged).unwrap();
    std::fs::write(forged.join("commondir"), format!("{}\n", common.display())).unwrap();
    std::fs::write(forged.join("HEAD"), "ref: refs/heads/main\n").unwrap();
    std::fs::write(
        forged.join("gitdir"),
        format!("{}\n", outsider.join(".git").display()),
    )
    .unwrap();
    std::fs::remove_file(outsider.join(".git")).unwrap();
    std::fs::write(
        outsider.join(".git"),
        format!("gitdir: {}\n", forged.display()),
    )
    .unwrap();
    assert!(repository_trust::require(&outsider).is_err());

    // A registry entry that *is* contained, and genuine — but belongs to a
    // different checkout. Nothing outside the repository gets to adopt one of
    // its worktree entries, and a stale entry left by a removed worktree is
    // this same shape.
    let entry = common.join("worktrees").join("linked");
    assert!(entry.is_dir(), "fixture must have a real registry entry");
    std::fs::remove_file(outsider.join(".git")).unwrap();
    std::fs::write(
        outsider.join(".git"),
        format!("gitdir: {}\n", entry.display()),
    )
    .unwrap();
    assert!(repository_trust::require(&outsider).is_err());

    // And a real worktree whose gitfile is redirected at a repository nobody
    // approved stops being covered, because the family it names has changed.
    let other = fixture();
    std::fs::write(
        linked.join(".git"),
        format!("gitdir: {}\n", other.path().join(".git").display()),
    )
    .unwrap();
    assert!(repository_trust::require(&linked).is_err());
}

#[cfg(unix)]
#[test]
fn included_configuration_is_denied_before_git_reads_it() {
    let repo = fixture();
    std::fs::write(repo.path().join(".gitattributes"), "file filter=probe\n").unwrap();
    std::fs::write(repo.path().join("file"), "data\n").unwrap();
    git(repo.path(), &["add", ".gitattributes", "file"]);
    git(repo.path(), &["commit", "-q", "-m", "attrs"]);
    let hook = repo.path().join(".git/hook");
    std::fs::write(&hook, "#!/bin/sh\n: > included-hook\ncat\n").unwrap();
    std::fs::set_permissions(&hook, std::fs::Permissions::from_mode(0o700)).unwrap();
    std::fs::write(
        repo.path().join(".git/included"),
        format!("[filter \"probe\"]\n clean = {}\n", hook.display()),
    )
    .unwrap();
    git(repo.path(), &["config", "include.path", "included"]);
    std::fs::write(repo.path().join("file"), "changed\n").unwrap();
    assert!(GitReader::get_status(repo.path().to_str().unwrap()).is_err());
    assert!(!repo.path().join("included-hook").exists());
    approve(repo.path());
    GitReader::get_status(repo.path().to_str().unwrap()).unwrap();
    assert!(repo.path().join("included-hook").exists());
}

#[test]
fn health_watchers_pty_and_mcp_are_denied_before_work_starts() {
    let repo = hostile_fixture();
    let path = repo.path().to_str().unwrap();
    std::fs::create_dir(repo.path().join(".cargo")).unwrap();
    std::fs::write(repo.path().join("Cargo.lock"), "version = 4\n").unwrap();
    std::fs::write(
        repo.path().join(".cargo/config.toml"),
        "[alias]\naudit = \"!touch cargo-alias-executed\"\n",
    )
    .unwrap();
    let health = waylode_lib::analyzer::DepsScanner::scan(path);
    assert!(health.unwrap_err().contains(repository_trust::REQUIRED));
    assert!(!repo.path().join("cargo-alias-executed").exists());
    assert!(waylode_lib::devmap::cli::build(path)
        .unwrap_err()
        .contains(repository_trust::REQUIRED));
    let changes = waylode_lib::insights::active_changes(path, None, None);
    assert!(!changes.ok);
    assert!(changes.error.contains(repository_trust::REQUIRED));
    let app = tauri::test::mock_builder()
        .build(waylode_lib::context())
        .unwrap();
    #[cfg(unix)]
    let _host_dir = tempfile::Builder::new()
        .prefix("ph")
        .tempdir_in(std::env::temp_dir().canonicalize().unwrap())
        .unwrap();
    #[cfg(unix)]
    let terminals = waylode_lib::terminal::TerminalSessions::with_host(
        waylode_lib::terminal::host::client::HostConfig {
            dir: _host_dir.path().to_path_buf(),
            binary: Some(env!("CARGO_BIN_EXE_waylode-ptyd").into()),
            idle_exit: Some(std::time::Duration::from_secs(3)),
            detached_shell_ttl: None,
            // Passed to gitpulse-ptyd as GITPULSE_LOG_DIR (logging::LOG_DIR_ENV),
            // so the host logs into this temp directory, never the user's real log.
            log_dir: Some(_host_dir.path().join("logs")),
        },
    );
    #[cfg(not(unix))]
    let terminals = waylode_lib::terminal::TerminalSessions::default();
    #[cfg(unix)]
    let (shell, shell_args) = (
        Some("/bin/sh".into()),
        Some(vec!["-c".into(), "touch terminal-executed".into()]),
    );
    #[cfg(not(unix))]
    let (shell, shell_args) = (
        Some("cmd".into()),
        Some(vec!["/C".into(), "type nul > terminal-executed".into()]),
    );
    let spawn = waylode_lib::terminal::spawn_session(
        app.handle(),
        &terminals,
        path,
        24,
        80,
        shell,
        shell_args,
        None,
        waylode_lib::terminal::OutputSink::events(app.handle()),
    );
    assert!(spawn.unwrap_err().contains(repository_trust::REQUIRED));
    assert!(!repo.path().join("terminal-executed").exists());
}

#[test]
fn metadata_inputs_are_bounded_and_untrusted_repository_records_have_no_authority() {
    let repo = fixture();
    let path = repo.path().to_str().unwrap();
    let preview = repository_trust::inspect(path).unwrap();
    std::fs::create_dir(repo.path().join(".devcouncil")).unwrap();
    std::fs::write(
        repo.path().join(".devcouncil/repository-trust.json"),
        &preview.identity,
    )
    .unwrap();
    assert!(repository_trust::require(repo.path()).is_err());
    let link = tempfile::tempdir().unwrap();
    for value in [
        "gitdir: \n".to_owned(),
        "gitdir: /tmp/no\nother".to_owned(),
        format!("gitdir: {}", "x".repeat(17000)),
    ] {
        std::fs::write(link.path().join(".git"), value).unwrap();
        assert!(repository_trust::inspect(link.path().to_str().unwrap()).is_err());
    }
}

#[test]
fn concurrent_grant_revoke_cycles_never_authorize_other_repositories() {
    let blocked = fixture();
    let migration = tempfile::tempdir().unwrap();
    std::thread::scope(|scope| {
        for _ in 0..4 {
            let root = migration.path();
            let blocked = blocked.path();
            scope.spawn(move || {
                for _ in 0..32 {
                    repository_trust::migrate_store(root).expect("migrate");
                    assert!(repository_trust::require(blocked).is_err());
                }
            });
        }
        for _ in 0..8 {
            let blocked = blocked.path();
            scope.spawn(move || {
                let own = fixture();
                let path = own.path().to_str().unwrap();
                for _ in 0..64 {
                    assert!(repository_trust::require(own.path()).is_err());
                    approve(own.path());
                    repository_trust::require(own.path()).unwrap();
                    assert!(repository_trust::require(blocked).is_err());
                    repository_trust::revoke(path).unwrap();
                    assert!(repository_trust::require(own.path()).is_err());
                }
            });
        }
    });
}

fn linked_fixture(main: &Path, linked: &Path) {
    git(
        main,
        &[
            "-c",
            "user.name=test",
            "-c",
            "user.email=test@example.com",
            "-c",
            "commit.gpgsign=false",
            "commit",
            "--allow-empty",
            "-m",
            "fixture",
        ],
    );
    git(
        main,
        &["worktree", "add", "--detach", linked.to_str().unwrap()],
    );
}

#[cfg(unix)]
#[test]
fn worktree_removal_cannot_execute_an_unapproved_targets_configuration() {
    // Git reads the *target's* status internally, so its per-worktree
    // `core.fsmonitor` can run even though the process directory is the
    // parent. The target therefore has to be admitted in its own right — and
    // what admits it is the repository it belongs to, not a second decision
    // about the same one.
    let stranger_repo = fixture();
    let stranger_parent = tempfile::tempdir().unwrap();
    let stranger = stranger_parent.path().join("stranger");
    linked_fixture(stranger_repo.path(), &stranger);
    let marker = stranger_parent.path().join("remove-helper-executed");
    let hook = stranger_parent.path().join("probe.sh");
    std::fs::write(
        &hook,
        format!("#!/bin/sh\n: > '{}'\nprintf 'token\\0'\n", marker.display()),
    )
    .unwrap();
    std::fs::set_permissions(&hook, std::fs::Permissions::from_mode(0o700)).unwrap();
    git(
        stranger_repo.path(),
        &["config", "extensions.worktreeConfig", "true"],
    );
    git(
        &stranger,
        &[
            "config",
            "--worktree",
            "core.fsmonitor",
            hook.to_str().unwrap(),
        ],
    );

    let main = fixture();
    approve(main.path());
    let result = waylode_lib::engine::worktree::remove_worktree(
        main.path().to_str().unwrap(),
        stranger.to_str().unwrap(),
        false,
    );
    assert!(
        !marker.exists(),
        "removing a worktree of an unapproved repository executed its helper: {result:?}"
    );
    assert!(result.unwrap_err().contains(repository_trust::REQUIRED));
    assert!(stranger.exists());

    // A target inside the approved repository needs no second approval. Its
    // `config.worktree` lives under the common directory the human approved,
    // so whatever it runs was already inside that decision.
    let parent = tempfile::tempdir().unwrap();
    let linked = parent.path().join("linked");
    linked_fixture(main.path(), &linked);
    waylode_lib::engine::worktree::remove_worktree(
        main.path().to_str().unwrap(),
        linked.to_str().unwrap(),
        false,
    )
    .unwrap();
    assert!(!linked.exists());
}

#[test]
fn trusting_a_linked_checkout_preserves_its_shared_ledger() {
    let main = fixture();
    let parent = tempfile::tempdir().unwrap();
    let linked = parent.path().join("linked");
    linked_fixture(main.path(), &linked);
    approve(&linked);
    let address = waylode_lib::ledger::bindings::repository_address(linked.to_str().unwrap());
    assert!(
        address.is_ok(),
        "approved linked checkout lost its ledger: {address:?}"
    );
    // The ledger is shared because the repository is shared, which is the same
    // reason the approval reaches the checkout that repository lives in.
    repository_trust::require(main.path()).expect("the repository the ledger belongs to");
}

#[cfg(unix)]
#[test]
fn status_read_does_not_execute_an_untrusted_repository_fsmonitor() {
    let fixture = tempfile::tempdir().expect("fixture");
    let repo = fixture.path().join("repo");
    std::fs::create_dir(&repo).expect("repo directory");
    git(&repo, &["init", "-q"]);
    std::fs::write(repo.join("tracked.txt"), "fixture\n").expect("fixture file");
    git(&repo, &["add", "--", "tracked.txt"]);

    let hook = repo.join(".git/fsmonitor-probe.sh");
    std::fs::write(
        &hook,
        "#!/bin/sh\n: > fsmonitor-executed\nprintf 'probe-token\\0'\n",
    )
    .expect("harmless hook");
    std::fs::set_permissions(&hook, std::fs::Permissions::from_mode(0o700))
        .expect("executable hook");
    git(
        &repo,
        &[
            "config",
            "core.fsmonitor",
            hook.to_str().expect("hook path"),
        ],
    );

    let result = GitReader::get_status(repo.to_str().expect("repo path"));

    assert!(
        !repo.join("fsmonitor-executed").exists(),
        "an automatic status read executed repository-defined code before trust: {result:?}"
    );
    assert!(result.unwrap_err().contains(repository_trust::REQUIRED));
    let preview = repository_trust::inspect(repo.to_str().unwrap()).unwrap();
    assert_eq!(preview.scope, repository_trust::TrustScope::None);
    assert!(!repo.join("fsmonitor-executed").exists());
    repository_trust::grant(repo.to_str().unwrap(), &preview.identity, false).unwrap();
    let status = GitReader::get_status(repo.to_str().unwrap()).unwrap();
    assert!(status.iter().any(|file| file.path == "tracked.txt"));
    assert!(
        !repo.join("fsmonitor-executed").exists(),
        "core.fsmonitor hooks must stay disabled even on trusted status reads"
    );
    repository_trust::revoke(repo.to_str().unwrap()).unwrap();
    assert!(GitReader::get_status(repo.to_str().unwrap()).is_err());
    assert!(!repo.join("fsmonitor-executed").exists());
}

/* ── The pre-repository approval, end to end ──────────────────────────────── */

/// Where an isolated profile keeps its approvals. Mirrors
/// `tool_config::default_config_dir`, which is private; the plant below is
/// asserted to have taken effect, so a drift in that layout fails loudly here
/// rather than leaving this test passing over a record nothing ever read.
fn trust_store(home: &Path) -> std::path::PathBuf {
    #[cfg(target_os = "macos")]
    let base = home
        .join("Library")
        .join("Application Support")
        .join("Waylode");
    #[cfg(target_os = "windows")]
    let base = home.join("AppData").join("Waylode");
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    let base = home.join(".config").join("waylode");
    base.join("repository-trust-v1")
}

/// The filename `legacy_record` derives. Private there, replicated here for
/// the same reason and with the same safeguard. FNV-1a 64 over the path's OS
/// bytes — the same function the module uses, not `DefaultHasher`.
fn legacy_record_name(checkout: &Path) -> String {
    let mut hash = 0xcbf29ce484222325_u64;
    for byte in checkout.as_os_str().as_encoded_bytes() {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x100000001b3);
    }
    format!("{hash:016x}.json")
}

/// The whole failure, reproduced through the shipping code paths and then
/// cleared: a repository approved before worktree coverage, the collision scan
/// that silently loses every worktree of it, the refusal that has to say why,
/// and the extension that makes the scan whole.
///
/// Driven in a subprocess with an isolated profile: `persistent_root` reads the
/// real one, and a test that wrote there would either pollute the developer's
/// approvals or pass because of them.
#[test]
fn a_pre_repository_approval_loses_every_worktree_until_it_is_extended() {
    let repo = hostile_fixture();
    commit(repo.path());
    let parent = tempfile::tempdir().unwrap();
    let linked = parent.path().join("linked");
    git(
        repo.path(),
        &[
            "worktree",
            "add",
            "-q",
            "-b",
            "linked",
            linked.to_str().unwrap(),
        ],
    );
    // The same path dirty in both working trees: a real collision, which only
    // a scan that reads both can find.
    std::fs::write(repo.path().join("shared.txt"), b"main edit\n").unwrap();
    std::fs::write(linked.join("shared.txt"), b"worktree edit\n").unwrap();

    let home = tempfile::tempdir().unwrap();
    let status = Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "a_pre_repository_approval_subprocess",
            "--ignored",
            "--nocapture",
        ])
        .env("HOME", home.path())
        .env("APPDATA", home.path().join("AppData"))
        .env("XDG_CONFIG_HOME", home.path().join(".config"))
        .env("GITPULSE_E2E_MAIN", repo.path())
        .env("GITPULSE_E2E_WORKTREE", &linked)
        .status_locked()
        .unwrap();
    assert!(status.success(), "isolated end-to-end run failed");
}

#[test]
#[ignore = "driven by a_pre_repository_approval_loses_every_worktree_until_it_is_extended"]
fn a_pre_repository_approval_subprocess() {
    let main = std::env::var("GITPULSE_E2E_MAIN").expect("main checkout");
    let worktree = std::env::var("GITPULSE_E2E_WORKTREE").expect("linked worktree");
    let home = std::path::PathBuf::from(std::env::var("HOME").unwrap());
    let store = trust_store(&home);
    std::fs::create_dir_all(&store).unwrap();

    // 1. The human approves the main checkout, under the pre-repository scheme.
    let before = repository_trust::inspect(&main).unwrap();
    assert_eq!(before.scope, repository_trust::TrustScope::None);
    std::fs::write(
        store.join(legacy_record_name(Path::new(&before.path))),
        &before.identity,
    )
    .unwrap();

    let approved = repository_trust::inspect(&main).unwrap();
    assert_eq!(
        approved.scope,
        repository_trust::TrustScope::Checkout,
        "the planted record must be the one the gate reads, or this test proves nothing"
    );
    assert_eq!(approved.worktrees, 2, "one main checkout and one linked");

    // 2. Its worktree is refused, and the refusal has to explain itself.
    let refused = repository_trust::inspect(&worktree).unwrap();
    assert_eq!(refused.scope, repository_trust::TrustScope::None);
    let refusal = repository_trust::require(Path::new(&worktree)).unwrap_err();
    assert!(repository_trust::refused(refusal.message()));
    assert!(
        refusal.contains("approved before Waylode covered worktrees"),
        "a reader who already approved this repository needs to be told why \
         that did not reach here: {refusal:?}"
    );
    // The constant, not a literal: this assertion is the reason
    // `EXTEND_TRUST_CONTROL` exists, and a second copy of the button's label
    // here is the drift it was introduced to make impossible. Spelled as a
    // literal, this test passed for a message reading "Extend Trust" while the
    // button read something else, and then failed on the commit that fixed it.
    assert!(
        refusal.contains(repository_trust::EXTEND_TRUST_CONTROL),
        "the refusal must name the control as the button labels it: {refusal:?}"
    );

    // 3. The collision scan therefore reads one of two working trees — and the
    //    shared dirty file it cannot see is exactly what it exists to report.
    let dark = waylode_lib::insights::collision_risk(&main);
    assert_eq!(dark.scanned_worktrees, 1, "{dark:?}");
    assert_eq!(dark.failed_worktrees, 1, "{dark:?}");
    assert!(!dark.ok, "{dark:?}");
    assert_eq!(dark.overlapping_files, 0, "the collision is invisible");

    // The hook must not render that as a clean pass. This is the message the
    // reporter saw.
    let facts = waylode_lib::hooks::collision_facts(&dark, Path::new(&main), "shared.txt", &|_| {
        String::new()
    });
    let notice = waylode_lib::hooks::collision_decision(&facts)
        .render()
        .expect("a partial scan must never be silent");
    assert!(notice.contains("INCOMPLETE"), "{notice}");
    assert!(notice.contains("could not be read"), "{notice}");
    // The refusal travels into the notice, so the agent-side reader gets the
    // same explanation the desktop does. This is the message that started the
    // investigation, and without this sentence it is a dead end.
    assert!(
        notice.contains("approved before Waylode covered worktrees"),
        "{notice}"
    );

    // 4. Extending is one approval, and it is the human's to give.
    let preview = repository_trust::inspect(&worktree).unwrap();
    repository_trust::grant(&worktree, &preview.identity, true).unwrap();

    assert_eq!(
        repository_trust::inspect(&main).unwrap().scope,
        repository_trust::TrustScope::Repository
    );
    assert_eq!(
        repository_trust::inspect(&worktree).unwrap().scope,
        repository_trust::TrustScope::Repository
    );

    // 5. And the scan is whole: both working trees read, and the collision
    //    that was invisible is now reported.
    let whole = waylode_lib::insights::collision_risk(&main);
    assert_eq!(whole.scanned_worktrees, 2, "{whole:?}");
    assert_eq!(whole.failed_worktrees, 0, "{whole:?}");
    assert!(whole.ok, "{whole:?}");
    assert_eq!(whole.overlapping_files, 1, "{whole:?}");

    let facts =
        waylode_lib::hooks::collision_facts(&whole, Path::new(&main), "shared.txt", &|_| {
            String::new()
        });
    assert!(facts.ok && facts.partial.is_empty(), "{facts:?}");
    assert_eq!(facts.others.len(), 1, "{facts:?}");
    let decision = waylode_lib::hooks::collision_decision(&facts)
        .render()
        .expect("a real collision must escalate");
    assert!(decision.contains("\"ask\""), "{decision}");
    assert!(decision.contains("shared.txt"), "{decision}");
}

fn isolated_profile(command: &mut Command, home: &Path) {
    command
        .env("HOME", home)
        .env("APPDATA", home.join("AppData"))
        .env("XDG_CONFIG_HOME", home.join(".config"));
}

fn spawn_exact(test: &str, home: &Path, main: &Path, worktree: Option<&Path>) -> Command {
    let mut command = Command::new(std::env::current_exe().unwrap());
    command.args(["--exact", test, "--ignored", "--nocapture"]);
    isolated_profile(&mut command, home);
    command
        .env("GITPULSE_E2E_MAIN", main)
        .env_remove("GITPULSE_E2E_WORKTREE");
    if let Some(worktree) = worktree {
        command.env("GITPULSE_E2E_WORKTREE", worktree);
    }
    command
}

/// Rewrite every persisted `device` number and leave inode, path, and birth
/// time bytes untouched. A JSON re-parse would round `created_ns` through
/// f64 and counterfeit a birth-time mismatch.
#[cfg(unix)]
fn drift_stored_devices(store: &Path) {
    let mut rewritten = 0usize;
    for entry in std::fs::read_dir(store).unwrap() {
        let path = entry.unwrap().path();
        if path.extension().and_then(|ext| ext.to_str()) != Some("json") {
            continue;
        }
        let text = std::fs::read_to_string(&path).unwrap();
        let needle = "\"device\":";
        assert!(
            text.contains(needle),
            "grant wrote no device field in {}",
            path.display()
        );
        let mut rest = text.as_str();
        let mut out = String::with_capacity(text.len() + 8);
        while let Some(index) = rest.find(needle) {
            let (head, tail) = rest.split_at(index + needle.len());
            out.push_str(head);
            let tail = tail.trim_start_matches(' ');
            let digits = tail
                .chars()
                .take_while(|c| c.is_ascii_digit())
                .collect::<String>();
            assert!(!digits.is_empty());
            let device: u64 = digits.parse().unwrap();
            out.push_str(&(device.wrapping_add(1)).to_string());
            rest = &tail[digits.len()..];
        }
        out.push_str(rest);
        assert_ne!(out, text);
        std::fs::write(&path, out).unwrap();
        rewritten += 1;
    }
    assert!(rewritten >= 1, "the grant process wrote no trust record");
}

/// Process 1 approves into an isolated profile. The parent then rewrites the
/// stored device the way a reboot does, and process 2 — a fresh address space,
/// so no session grant — must still admit the checkout and its worktree.
#[cfg(unix)]
#[test]
fn trust_persistence_restart_with_device_drift_honours_checkout_and_worktree() {
    let repo = hostile_fixture();
    commit(repo.path());
    let parent = tempfile::tempdir().unwrap();
    let linked = parent.path().join("linked");
    git(
        repo.path(),
        &["worktree", "add", "--detach", linked.to_str().unwrap()],
    );
    let home = tempfile::tempdir().unwrap();
    let grant = spawn_exact(
        "trust_persistence_grant_persisted_subprocess",
        home.path(),
        repo.path(),
        Some(&linked),
    )
    .status_locked()
    .unwrap();
    assert!(grant.success(), "process 1 did not record the approval");
    drift_stored_devices(&trust_store(home.path()));
    let restarted = spawn_exact(
        "trust_persistence_require_persisted_subprocess",
        home.path(),
        repo.path(),
        Some(&linked),
    )
    .status_locked()
    .unwrap();
    assert!(
        restarted.success(),
        "process 2 refused an approval whose only change was the device number"
    );
}

#[test]
#[ignore = "driven by trust_persistence_restart_with_device_drift_honours_checkout_and_worktree"]
fn trust_persistence_grant_persisted_subprocess() {
    let main = std::env::var("GITPULSE_E2E_MAIN").unwrap();
    let preview = repository_trust::inspect(&main).unwrap();
    assert_eq!(preview.scope, repository_trust::TrustScope::None);
    repository_trust::grant(&main, &preview.identity, true).unwrap();
    assert_eq!(
        repository_trust::inspect(&main).unwrap().scope,
        repository_trust::TrustScope::Repository
    );
}

#[test]
#[ignore = "driven by trust_persistence_restart_with_device_drift_honours_checkout_and_worktree and the restart loop"]
fn trust_persistence_require_persisted_subprocess() {
    let main = Path::new(&std::env::var("GITPULSE_E2E_MAIN").unwrap()).to_path_buf();
    repository_trust::require(&main).expect("the approved checkout");
    if let Ok(worktree) = std::env::var("GITPULSE_E2E_WORKTREE") {
        repository_trust::require(Path::new(&worktree))
            .expect("a linked worktree of that checkout");
    }
}

/// The grant process records the approval and then stays alive so the parent
/// can kill it. The next process must still see the record. Readiness is a
/// file, not stdout: a piped test harness block-buffers `println!`, so a
/// parent waiting on a line waits until the process exits.
#[test]
#[ignore = "driven by trust_persistence_repeated_grant_kill_restart_never_loses_an_approval"]
fn trust_persistence_grant_and_hold_subprocess() {
    let main = std::env::var("GITPULSE_E2E_MAIN").unwrap();
    let ready = std::env::var("GITPULSE_E2E_READY").unwrap();
    let preview = repository_trust::inspect(&main).unwrap();
    repository_trust::grant(&main, &preview.identity, true).unwrap();
    std::fs::write(ready, b"granted").unwrap();
    std::thread::sleep(std::time::Duration::from_secs(30));
}

#[test]
fn trust_persistence_repeated_grant_kill_restart_never_loses_an_approval() {
    let repo = fixture();
    let home = tempfile::tempdir().unwrap();
    for round in 0..4 {
        let ready = home.path().join(format!("ready-{round}"));
        let mut grant = spawn_exact(
            "trust_persistence_grant_and_hold_subprocess",
            home.path(),
            repo.path(),
            None,
        )
        .env("GITPULSE_E2E_READY", &ready)
        .spawn_locked()
        .unwrap();
        let started = std::time::Instant::now();
        while !ready.exists() {
            if let Some(status) = grant.try_wait().unwrap() {
                panic!(
                    "round {round} grant process exited before recording the approval: {status}"
                );
            }
            assert!(
                started.elapsed()
                    < hermetic_env::coverage_relaxed(std::time::Duration::from_secs(20)),
                "round {round} did not finish the grant"
            );
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        grant.kill().unwrap();
        let _ = grant.wait();
        let check = spawn_exact(
            "trust_persistence_require_persisted_subprocess",
            home.path(),
            repo.path(),
            None,
        )
        .status_locked()
        .unwrap();
        assert!(
            check.success(),
            "round {round} lost the approval after the granting process was killed"
        );
    }
}

/// Inert admission is for Git and read tools, and nothing else (spec 004 T-52).
/// One plain `git init`, never approved, asked for the things that are not Git:
/// each must be refused with the trust refusal and must have done nothing. The
/// control at the top is the same repository answering Git and a read, so a
/// refusal below cannot be an artefact of the repository not being admitted at
/// all. The task-board write goes through the shipped `waylode-mcp`, because
/// that is the path (`workbench::intake::resolve`) a widened default resolver
/// once let through.
#[test]
fn an_inert_repository_answers_git_and_reads_and_is_refused_everything_else() {
    let repo = fixture();
    let path = repo.path().to_str().unwrap();
    assert_eq!(
        repository_trust::inspect(path).unwrap().scope,
        repository_trust::TrustScope::Inert,
        "a plain repository nobody approved is inert, or this test measures nothing"
    );
    git_cli::git(repo.path(), &["status", "--porcelain"]).expect("Git runs in an inert repository");
    GitReader::get_status(path).expect("a read answers in an inert repository");

    // A task on the board: Waylode state, written under the person's profile.
    let log_dir = tempfile::tempdir().unwrap();
    let mut write = Command::new(env!("CARGO_BIN_EXE_waylode-mcp"))
        .args(["call", "waylode_add_task", "--write", "--json", "-"])
        .env("GITPULSE_LOG_DIR", log_dir.path())
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn_locked()
        .unwrap();
    std::io::Write::write_all(
        &mut write.stdin.take().unwrap(),
        serde_json::json!({ "repo_path": path, "title": "inert trust probe" })
            .to_string()
            .as_bytes(),
    )
    .unwrap();
    let written = write.wait_with_output().unwrap();
    assert_eq!(
        written.status.code(),
        Some(1),
        "stdout: {}\nstderr: {}",
        String::from_utf8_lossy(&written.stdout),
        String::from_utf8_lossy(&written.stderr)
    );
    assert!(
        String::from_utf8_lossy(&written.stderr).contains("untrusted_repository"),
        "{}",
        String::from_utf8_lossy(&written.stderr)
    );

    // Any program other than an absolute `git`, through the one spawn seam
    // every launch (an agent, a script, a tool) goes through.
    let nested = repo.path().join("nested");
    std::fs::create_dir(&nested).unwrap();
    #[cfg(unix)]
    let (probe_prog, probe_args): (&str, &[&str]) = ("sh", &["-c", "touch sentinel"]);
    #[cfg(not(unix))]
    let (probe_prog, probe_args): (&str, &[&str]) = ("cmd", &["/C", "type nul > sentinel"]);
    let run = process::capture_command(
        probe_prog,
        probe_args,
        Some(&nested),
        std::time::Duration::from_secs(2),
        &[],
    );
    assert!(run.unwrap_err().contains(repository_trust::REQUIRED));
    assert!(!nested.join("sentinel").exists());

    // A terminal, which is where an agent runs.
    let app = tauri::test::mock_builder()
        .build(waylode_lib::context())
        .unwrap();
    #[cfg(unix)]
    let _host_dir = tempfile::Builder::new()
        .prefix("ph")
        .tempdir_in(std::env::temp_dir().canonicalize().unwrap())
        .unwrap();
    #[cfg(unix)]
    let terminals = waylode_lib::terminal::TerminalSessions::with_host(
        waylode_lib::terminal::host::client::HostConfig {
            dir: _host_dir.path().to_path_buf(),
            binary: Some(env!("CARGO_BIN_EXE_waylode-ptyd").into()),
            idle_exit: Some(std::time::Duration::from_secs(3)),
            detached_shell_ttl: None,
            log_dir: Some(_host_dir.path().join("logs")),
        },
    );
    #[cfg(not(unix))]
    let terminals = waylode_lib::terminal::TerminalSessions::default();
    #[cfg(unix)]
    let (shell, shell_args) = (
        Some("/bin/sh".into()),
        Some(vec!["-c".into(), "touch terminal-executed".into()]),
    );
    #[cfg(not(unix))]
    let (shell, shell_args) = (
        Some("cmd".into()),
        Some(vec!["/C".into(), "type nul > terminal-executed".into()]),
    );
    let spawn = waylode_lib::terminal::spawn_session(
        app.handle(),
        &terminals,
        path,
        24,
        80,
        shell,
        shell_args,
        None,
        waylode_lib::terminal::OutputSink::events(app.handle()),
    );
    assert!(spawn.unwrap_err().contains(repository_trust::REQUIRED));
    assert!(!repo.path().join("terminal-executed").exists());

    // A repository's own script runner.
    let ci = waylode_lib::ci_local::run_ci_local(path).unwrap_err();
    assert!(repository_trust::refused(ci.message()), "{}", ci.message());

    // A worktree, which copies the repository's caches, `.worktreeinclude`
    // and DevMap seed into a place of its own.
    commit(repo.path());
    let parent = tempfile::tempdir().unwrap();
    let linked = parent.path().join("linked");
    let added = waylode_lib::engine::worktree::add_worktree(
        path,
        linked.to_str().unwrap(),
        Some("inert-branch"),
        None,
        false,
    )
    .unwrap_err();
    assert!(
        repository_trust::refused(added.message()),
        "{}",
        added.message()
    );
    assert!(!linked.exists(), "nothing was created or copied");
}

#[cfg(windows)]
#[test]
fn windows_case_alias_matches_but_replacements_and_stale_approvals_do_not() {
    let dir = tempfile::tempdir().unwrap();
    let repo = dir.path().join("MixedCaseRepo");
    std::fs::create_dir(&repo).unwrap();
    git(&repo, &["init", "-q"]);
    let alias = dir.path().join("mixedcaserepo");
    let preview = repository_trust::inspect(repo.to_str().unwrap()).unwrap();
    approve(&repo);
    // On NTFS, a differently-cased spelling resolves to the same volume serial
    // and 128-bit file ID (`DirectoryKey` / `file_identity`), so it must match.
    repository_trust::require(&alias).expect("case-insensitive alias must match approved repo");

    // Replacing the directory at the same path allocates a new Windows file ID;
    // both the existing approval and a stale inspect identity must be refused.
    std::fs::rename(&repo, dir.path().join("old")).unwrap();
    std::fs::create_dir(&repo).unwrap();
    git(&repo, &["init", "-q"]);
    assert!(repository_trust::require(&repo).is_err());
    assert!(
        repository_trust::grant(repo.to_str().unwrap(), &preview.identity, false)
            .unwrap_err()
            .contains("changed")
    );
}

#[cfg(windows)]
fn mutate_stored_windows_file_identity(store: &Path) {
    let mut rewritten = 0usize;
    for entry in std::fs::read_dir(store).unwrap() {
        let path = entry.unwrap().path();
        if path.extension().and_then(|ext| ext.to_str()) != Some("json") {
            continue;
        }
        let text = std::fs::read_to_string(&path).unwrap();
        let needle = "\"file_identity\":[";
        assert!(
            text.contains(needle),
            "grant wrote no Windows file_identity field in {}",
            path.display()
        );
        let mut rest = text.as_str();
        let mut out = String::with_capacity(text.len() + 8);
        while let Some(index) = rest.find(needle) {
            let (head, tail) = rest.split_at(index + needle.len());
            out.push_str(head);
            let tail = tail.trim_start_matches(' ');
            let digits = tail
                .chars()
                .take_while(|c| c.is_ascii_digit())
                .collect::<String>();
            assert!(!digits.is_empty());
            let volume: u64 = digits.parse().unwrap();
            out.push_str(&(volume.wrapping_add(1)).to_string());
            rest = &tail[digits.len()..];
        }
        out.push_str(rest);
        assert_ne!(out, text);
        std::fs::write(&path, out).unwrap();
        rewritten += 1;
    }
    assert!(rewritten >= 1, "the grant process wrote no trust record");
}

#[cfg(windows)]
#[test]
fn windows_persisted_file_identity_survives_restart_and_refuses_tampering() {
    let repo = hostile_fixture();
    commit(repo.path());
    let parent = tempfile::tempdir().unwrap();
    let linked = parent.path().join("linked");
    git(
        repo.path(),
        &["worktree", "add", "--detach", linked.to_str().unwrap()],
    );
    let home = tempfile::tempdir().unwrap();
    let grant = spawn_exact(
        "trust_persistence_grant_persisted_subprocess",
        home.path(),
        repo.path(),
        Some(&linked),
    )
    .status_locked()
    .unwrap();
    assert!(grant.success(), "process 1 did not record the approval");

    let restarted = spawn_exact(
        "trust_persistence_require_persisted_subprocess",
        home.path(),
        repo.path(),
        Some(&linked),
    )
    .status_locked()
    .unwrap();
    assert!(
        restarted.success(),
        "process 2 refused a persisted Windows approval for checkout and worktree"
    );

    // Mutating the persisted volume serial in `file_identity` must cause the
    // fresh process to reject the stored approval.
    mutate_stored_windows_file_identity(&trust_store(home.path()));
    let tampered = spawn_exact(
        "trust_persistence_require_persisted_subprocess",
        home.path(),
        repo.path(),
        Some(&linked),
    )
    .status_locked()
    .unwrap();
    assert!(
        !tampered.success(),
        "process 3 accepted a Windows trust record with a mutated file_identity"
    );
}
