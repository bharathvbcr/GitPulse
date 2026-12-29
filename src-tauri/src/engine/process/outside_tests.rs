// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! The case table of the rule in `outside.rs`, the same as in DevCouncil's
//! `proc/searchoutside_test.go`, and the cases only Waylode has.
//!
//! The repositories here are written as the files Git makes, so nothing is started to
//! prepare them and no hook is written.

use super::env::{
    build_capture_command_in, find_external_tool_with, not_startable, program_outside,
    program_to_start, refused_program_message, PathSource,
};
use super::outside::{
    is_outside, known_repositories, note_repository, on_new_repository, only_verbatim, search,
    with_working_folder, NotFound, Searched,
};
use super::{env::default_child_path_with_env, outside::disk};
use std::path::{Path, PathBuf};
use std::time::Duration;

const TOOL: &str = "tool-under-test";

fn tool_file() -> String {
    if cfg!(windows) {
        format!("{TOOL}.exe")
    } else {
        TOOL.to_string()
    }
}

fn write(path: &Path, text: &str) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, text).unwrap();
}

/// The tool in `dir`. Started, it leaves a file `ran` beside itself.
fn tool_in(dir: &Path) {
    let file = dir.join(tool_file());
    write(&file, "#!/bin/sh\n: > \"${0%/*}/ran\"\n");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
}

fn main_checkout(dir: &Path) {
    write(&dir.join(".git").join("HEAD"), "ref: refs/heads/main\n");
}

fn git_dir(dir: &Path) {
    write(&dir.join("HEAD"), "ref: refs/heads/main\n");
    for part in ["objects", "refs"] {
        std::fs::create_dir_all(dir.join(part)).unwrap();
    }
}

/// What `git worktree add` writes. `names` is the `.git` the record says, `says` the
/// text of the checkout's own.
fn linked_checkout(shared: &Path, dir: &Path, names: Option<&str>, says: Option<String>) {
    let record = shared.join("worktrees").join(dir.file_name().unwrap());
    write(&record.join("commondir"), "../..\n");
    if let Some(names) = names {
        write(&record.join("gitdir"), &format!("{names}\n"));
    }
    let says = says.unwrap_or_else(|| format!("gitdir: {}", record.display()));
    write(&dir.join(".git"), &format!("{says}\n"));
}

struct Disk {
    _dir: tempfile::TempDir,
    base: PathBuf,
}

impl Disk {
    /// An empty folder, named without links, so that a found path can be compared.
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let base = crate::engine::process::canonicalize_plain(dir.path()).unwrap();
        Self { _dir: dir, base }
    }

    /// One repository with its checkouts, and two others.
    fn with_repositories() -> Self {
        let disk = Self::new();
        let at = |name: &str| disk.at(name);
        for name in ["repo", "repo/sub/vendor", "foreign"] {
            main_checkout(&at(name));
        }
        let shared = at("repo/.git");
        let own = |name: &str| at(name).join(".git").display().to_string();
        linked_checkout(&shared, &at("linked"), Some(&own("linked")), None);
        linked_checkout(
            &shared,
            &at("relative"),
            Some("../../../../relative/.git"),
            Some("gitdir: ../repo/.git/worktrees/relative".into()),
        );
        linked_checkout(&shared, &at("unrecorded"), None, None);
        linked_checkout(
            &shared,
            &at("disguised"),
            Some(&own("disguised")),
            Some(format!("gitdir: {}", own("foreign"))),
        );
        main_checkout(&at("linked/sub/other"));
        write(&at("unreadable/.git"), "nothing git writes\n");
        disk
    }

    fn at(&self, name: &str) -> PathBuf {
        name.split('/')
            .fold(self.base.clone(), |path, part| path.join(part))
    }
}

/// `home` is a folder that is not there, as on a machine whose home is elsewhere.
fn find_from(root: &Path, dirs: &[PathBuf], home: Option<&Path>) -> Searched {
    search(
        dirs,
        &[vec![tool_file()]],
        &[root.to_path_buf()],
        home.map(|home| home.as_os_str()),
        Path::is_file,
    )
}

fn find(root: &Path, dirs: &[PathBuf]) -> Searched {
    find_from(root, dirs, None)
}

#[track_caller]
fn assert_found(searched: &Searched, dir: &Path, folders: &[PathBuf]) {
    assert_eq!(searched.program, Ok(dir.join(tool_file())));
    assert_eq!(searched.folders, folders, "the PATH for what it starts");
}

#[test]
fn a_search_goes_on_past_the_repository() {
    for inside in [
        "repo/bin",             // the checkout
        "repo/sub/vendor/bin",  // another repository inside it
        "repo/.git/bin",        // its Git directory
        "linked/bin",           // another checkout of the same repository
        "linked/sub/other/bin", // another repository inside that one
        "relative/bin",         // one recorded with relative paths
        "unrecorded/bin",       // one that only says so itself
        "disguised/bin",        // one that says otherwise
        "unreadable/bin",       // nobody knows whose
    ] {
        for from in ["repo/sub", "linked"] {
            let disk = Disk::with_repositories();
            let (local, foreign, outside) =
                (disk.at(inside), disk.at("foreign/bin"), disk.at("usr/bin"));
            for dir in [&local, &foreign, &outside] {
                tool_in(dir);
            }
            let root = disk.at(from);
            let case = format!("{inside} from {from}");

            let found = find(&root, &[local.clone(), outside.clone()]);
            assert_eq!(found.program, Ok(outside.join(tool_file())), "{case}");
            assert_eq!(found.folders, std::slice::from_ref(&outside), "{case}");

            // A checkout of another repository is an installation like any other.
            let found = find(&root, &[local.clone(), foreign.clone(), outside.clone()]);
            assert_eq!(found.program, Ok(foreign.join(tool_file())), "{case}");
            assert_eq!(found.folders, [foreign, outside], "{case}");

            let found = find(&root, std::slice::from_ref(&local));
            assert_eq!(
                found.program,
                Err(NotFound::OnlyInside(local.clone())),
                "{case}"
            );
            assert!(found.folders.is_empty(), "{case}");
        }
    }
}

#[test]
fn without_an_answer_about_the_root_no_checkout_is_trusted() {
    let disk = Disk::with_repositories();
    let (foreign, outside) = (disk.at("foreign/bin"), disk.at("usr/bin"));
    tool_in(&foreign);
    tool_in(&outside);
    let found = find(&disk.at("unreadable"), &[foreign.clone(), outside.clone()]);
    assert_found(&found, &outside, std::slice::from_ref(&outside));

    // The same when one record of the repository cannot be read.
    write(&disk.at("repo/.git/worktrees/broken/gitdir"), "\n");
    let found = find(&disk.at("repo"), &[foreign, outside.clone()]);
    assert_found(&found, &outside, std::slice::from_ref(&outside));
}

/// A bare repository has no checkout of its own, and worktrees all the same.
#[test]
fn the_worktrees_of_a_bare_repository_are_known() {
    let disk = Disk::new();
    git_dir(&disk.at("bare.git"));
    for dir in ["bare.git/hooks", "alone"] {
        std::fs::create_dir_all(disk.at(dir)).unwrap();
    }
    let own = disk.at("recorded/.git").display().to_string();
    linked_checkout(&disk.at("bare.git"), &disk.at("recorded"), Some(&own), None);
    linked_checkout(&disk.at("bare.git"), &disk.at("unrecorded"), None, None);
    let outside = disk.at("usr/bin");
    let inside = ["bare.git/bin", "recorded/bin", "unrecorded/bin"].map(|name| disk.at(name));
    for dir in inside.iter().chain([&outside]) {
        tool_in(dir);
    }
    for root in ["bare.git", "bare.git/hooks", "recorded"] {
        for local in &inside {
            let found = find(&disk.at(root), &[local.clone(), outside.clone()]);
            assert_found(&found, &outside, std::slice::from_ref(&outside));
        }
    }
    let dirs = [inside[1].clone(), outside];
    let found = find(&disk.at("alone"), &dirs);
    assert_found(&found, &dirs[0], &dirs);
}

/// The record of a linked worktree is no repository of its own, also when it does not say
/// whose it is.
#[test]
fn a_worktree_whose_record_names_no_repository_trusts_no_checkout() {
    for (shared, lost) in [
        ("repo/.git", &["commondir"][..]),
        ("repo/.git", &["commondir", "gitdir"]),
        ("bare.git", &["commondir"]),
        ("bare.git", &["commondir", "gitdir"]),
        ("super/.git/modules/sub", &["commondir", "gitdir"]),
    ] {
        let disk = Disk::new();
        let shared = disk.at(shared);
        git_dir(&shared);
        for name in ["linked", "sibling"] {
            let own = disk.at(name).join(".git").display().to_string();
            linked_checkout(&shared, &disk.at(name), Some(&own), None);
        }
        let record = shared.join("worktrees/linked");
        write(&record.join("HEAD"), "ref: refs/heads/linked\n");
        for file in lost {
            std::fs::remove_file(record.join(file)).unwrap();
        }
        let outside = disk.at("usr/bin");
        tool_in(&outside);
        // The first is the main checkout, where there is one.
        let main = shared.parent().unwrap().join("bin");
        for (root, inside) in [
            ("linked", main.clone()),
            ("linked", disk.at("sibling/bin")),
            ("linked", disk.at("linked/bin")),
            // From the others, the damaged one still counts as theirs.
            ("sibling", disk.at("linked/bin")),
        ] {
            if inside == main && !shared.ends_with(".git") {
                continue;
            }
            tool_in(&inside);
            let case = format!("{} from {root} without {lost:?}", inside.display());
            let found = find(&disk.at(root), &[inside.clone(), outside.clone()]);
            assert_eq!(found.program, Ok(outside.join(tool_file())), "{case}");
            assert_eq!(found.folders, std::slice::from_ref(&outside), "{case}");
            let found = find(&disk.at(root), std::slice::from_ref(&inside));
            assert_eq!(found.program, Err(NotFound::OnlyInside(inside)), "{case}");
        }
    }
}

/// These have no `commondir` either, and are whole: another repository beside them is an
/// installation like any other.
#[test]
fn a_repository_of_its_own_needs_no_other_to_name() {
    let disk = Disk::new();
    for dir in [
        "main/.git",
        "bare.git",
        "apart.git",
        "super/.git",
        "super/.git/modules/sub",
        // A submodule of a linked worktree, and one whose name looks like a record.
        "super/.git/worktrees/tree/modules/sub",
        "super/.git/modules/worktrees/sub",
        "worktrees/plain/.git",
        "foreign/.git",
    ] {
        git_dir(&disk.at(dir));
    }
    let own = disk.at("tree/.git").display().to_string();
    linked_checkout(&disk.at("super/.git"), &disk.at("tree"), Some(&own), None);
    for (checkout, git_dir) in [
        ("apart", "apart.git"),
        ("super/sub", "super/.git/modules/sub"),
        ("super/worktrees/sub", "super/.git/modules/worktrees/sub"),
        ("tree/sub", "super/.git/worktrees/tree/modules/sub"),
    ] {
        let says = format!("gitdir: {}\n", disk.at(git_dir).display());
        write(&disk.at(checkout).join(".git"), &says);
    }
    let foreign = disk.at("foreign/bin");
    tool_in(&foreign);
    let outside = disk.at("usr/bin");
    tool_in(&outside);
    for root in [
        "main",
        "bare.git",
        "apart",
        "apart.git",
        "super",
        "super/sub",
        "super/worktrees/sub",
        "tree",
        "tree/sub",
        "worktrees/plain",
    ] {
        let local = disk.at(root).join("bin");
        tool_in(&local);
        let found = find(&disk.at(root), &[local, foreign.clone(), outside.clone()]);
        assert_eq!(found.program, Ok(foreign.join(tool_file())), "{root}");
        assert_eq!(found.folders, [foreign.clone(), outside.clone()], "{root}");
    }
}

/// The Git directory of a checkout can lie apart from it, and a submodule's in its
/// superproject's.
#[test]
fn from_a_git_directory_its_checkouts_are_known() {
    let disk = Disk::new();
    for dir in ["apart.git", "super/.git", "super/.git/modules/sub"] {
        git_dir(&disk.at(dir));
    }
    let apart = format!("gitdir: {}\n", disk.at("apart.git").display());
    write(&disk.at("apart/.git"), &apart);
    write(&disk.at("super/sub/.git"), "gitdir: ../.git/modules/sub\n");
    let own = disk.at("subtree/.git").display().to_string();
    let sub = disk.at("super/.git/modules/sub");
    linked_checkout(&sub, &disk.at("subtree"), Some(&own), None);
    let outside = disk.at("usr/bin");
    tool_in(&outside);
    for (root, inside) in [
        ("apart.git", "apart/bin"),
        ("apart", "apart/bin"),
        ("super/.git/modules/sub", "subtree/bin"),
        ("super/.git/modules/sub", "super/sub/bin"),
        ("super/.git/modules/sub", "super/bin"),
        ("super/sub", "subtree/bin"),
        // Only here: the private folder Git keeps for one worktree.
        ("super/.git/modules/sub/worktrees/subtree", "super/sub/bin"),
    ] {
        let inside = disk.at(inside);
        tool_in(&inside);
        let found = find(&disk.at(root), &[inside.clone(), outside.clone()]);
        let case = format!("{} from {root}", inside.display());
        assert_eq!(found.program, Ok(outside.join(tool_file())), "{case}");
        assert_eq!(found.folders, std::slice::from_ref(&outside), "{case}");
    }
}

/// A question about no folder at all is a mistake of the caller, not a free pass.
#[test]
fn a_search_needs_a_root() {
    let disk = Disk::new();
    let dir = disk.at("bin");
    tool_in(&dir);
    let dirs = std::slice::from_ref(&dir);
    let found = search(dirs, &[vec![tool_file()]], &[], None, Path::is_file);
    assert!(matches!(found.program, Err(NotFound::Unreadable(_))));
    assert!(found.folders.is_empty());
    assert!(!is_outside(&dir, &[], None));
}

/// Started for real: the tool that was found leaves its mark, the one inside does not.
#[cfg(unix)]
#[test]
fn every_link_on_the_way_is_judged() {
    use crate::procguard::LockedSpawn;
    use std::os::unix::fs::symlink;
    let disk = Disk::new();
    main_checkout(&disk.at("repo"));
    for dir in ["repo/bin", "elsewhere", "usr/bin"] {
        tool_in(&disk.at(dir));
    }
    std::fs::create_dir_all(disk.at("home")).unwrap();
    for (link, target) in [
        ("into", disk.at("repo/bin")),
        (
            "home/tool-under-test",
            PathBuf::from("../repo/bin/tool-under-test"),
        ),
        ("repo/out", disk.at("elsewhere")),
        ("twice", disk.at("repo/out")),
        ("fine", disk.at("usr/bin")),
        ("repo/bin/up", PathBuf::from("../../elsewhere")),
    ] {
        symlink(target, disk.at(link)).unwrap();
    }
    let fine = disk.at("fine");
    let mut dirs: Vec<PathBuf> = ["into", "home", "repo/out", "twice", "repo/bin/up"]
        .map(|name| disk.at(name))
        .into();
    dirs.push(disk.at("repo/bin").join("..").join("bin"));
    for dir in dirs {
        let first = dir.join(TOOL);
        assert!(first.is_file(), "an ordinary search finds {first:?}");
        let found = find(&disk.at("repo"), &[dir, fine.clone()]);
        // Named as on PATH, not as the file it leads to.
        assert_found(&found, &fine, std::slice::from_ref(&fine));
        let program = found.program.unwrap();
        let ended = std::process::Command::new(program).status_locked();
        assert!(ended.unwrap().success());
        assert!(disk.at("fine/ran").exists());
        std::fs::remove_file(disk.at("fine/ran")).unwrap();
        for inside in ["repo/bin/ran", "elsewhere/ran"] {
            assert!(!disk.at(inside).exists(), "{inside}");
        }
    }
}

/// A path that goes into the repository and comes out again by `..` depends on what is
/// in there: whoever writes in the repository can put a link in its place.
#[cfg(unix)]
#[test]
fn a_path_that_only_passes_through_is_inside() {
    use std::os::unix::fs::symlink;
    let disk = Disk::new();
    main_checkout(&disk.at("repo"));
    for dir in ["tools", "usr/bin"] {
        tool_in(&disk.at(dir));
    }
    std::fs::create_dir_all(disk.at("repo/scripts/x")).unwrap();
    std::fs::create_dir_all(disk.at("links")).unwrap();
    let through = disk.at("repo/scripts/x").join("../../../tools");
    let entry = disk.at("repo/scripts").join("../../tools");
    symlink(through.join(TOOL), disk.at("links").join(TOOL)).unwrap();
    symlink(&through, disk.at("folder")).unwrap();
    let outside = disk.at("usr/bin");
    for dir in [entry, through, disk.at("links"), disk.at("folder")] {
        assert!(dir.join(TOOL).is_file(), "an ordinary search finds it");
        let found = find(&disk.at("repo"), &[dir.clone(), outside.clone()]);
        assert_found(&found, &outside, std::slice::from_ref(&outside));
        let found = find(&disk.at("repo"), std::slice::from_ref(&dir));
        assert_eq!(found.program, Err(NotFound::OnlyInside(dir)));
    }

    // Outside, `..` is a step like any other.
    let around = disk.at("usr/bin").join("..").join("bin");
    let found = find(&disk.at("repo"), std::slice::from_ref(&around));
    assert_found(&found, &around, std::slice::from_ref(&around));
}

/// Nothing remembered lets a path through that has changed since.
#[cfg(unix)]
#[test]
fn a_path_that_changes_is_judged_as_it_is_now() {
    use std::os::unix::fs::symlink;
    let disk = Disk::new();
    main_checkout(&disk.at("repo"));
    for dir in ["repo/bin", "good", "usr/bin"] {
        tool_in(&disk.at(dir));
    }
    let (tools, outside) = (disk.at("tools"), disk.at("usr/bin"));
    let dirs = [tools.clone(), outside.clone()];

    // Not there yet: it stays on the child's PATH.
    let found = find(&disk.at("repo"), &dirs);
    assert_found(&found, &outside, &dirs);

    symlink(disk.at("good"), &tools).unwrap();
    let found = find(&disk.at("repo"), &dirs);
    assert_found(&found, &tools, &dirs);

    std::fs::remove_file(&tools).unwrap();
    symlink(disk.at("repo/bin"), &tools).unwrap();
    let found = find(&disk.at("repo"), &dirs);
    assert_found(&found, &outside, std::slice::from_ref(&outside));

    // A path that is not there inside the repository is inside.
    let absent = disk.at("repo/.venv/bin");
    let found = find(&disk.at("repo"), &[absent, outside.clone()]);
    assert_found(&found, &outside, std::slice::from_ref(&outside));
}

/// A `..` behind a link goes up from where the link leads, for the root and for a folder
/// of `PATH`. Taken out of the text it would be another folder.
#[cfg(unix)]
#[test]
fn a_step_up_behind_a_link_goes_up_from_its_target() {
    use std::os::unix::fs::symlink;
    let disk = Disk::new();
    main_checkout(&disk.at("repo"));
    std::fs::create_dir_all(disk.at("repo/inner/deep")).unwrap();
    std::fs::create_dir_all(disk.at("start")).unwrap();
    for dir in ["repo/inner/tools", "start/tools", "usr/bin"] {
        tool_in(&disk.at(dir));
    }
    symlink(disk.at("repo/inner/deep"), disk.at("start/link")).unwrap();
    let (inside, outside) = (disk.at("repo/inner/tools"), disk.at("usr/bin"));
    let up = disk.at("start/link/..");

    let dirs = [inside, outside.clone()];
    assert_found(&find(&up, &dirs), &outside, std::slice::from_ref(&outside));
    let dirs = [disk.at("start/link/../tools"), outside.clone()];
    let found = find(&disk.at("repo"), &dirs);
    assert_found(&found, &outside, std::slice::from_ref(&outside));

    // One that ends outside all the way is kept, and as it is written.
    std::fs::create_dir_all(disk.at("else/deep")).unwrap();
    tool_in(&disk.at("else/tools"));
    symlink(disk.at("else/deep"), disk.at("start/away")).unwrap();
    let written = disk.at("start/away/../tools");
    let dirs = [written.clone(), outside.clone()];
    assert_found(&find(&disk.at("repo"), &dirs), &written, &dirs);

    // The root's link leads elsewhere from now on: nothing remembered answers for it.
    let own = [disk.at("start/tools"), outside.clone()];
    assert_found(&find(&up, &own), &own[0], &own);
    std::fs::remove_file(disk.at("start/link")).unwrap();
    std::fs::create_dir_all(disk.at("start/tools/deep")).unwrap();
    symlink(disk.at("start/tools/deep"), disk.at("start/link")).unwrap();
    assert_found(&find(&up, &own), &outside, std::slice::from_ref(&outside));
}

/// The same for a folder that takes the place of one that was judged before.
#[test]
fn a_folder_that_takes_anothers_place_is_judged_anew() {
    let disk = Disk::new();
    let (tools, outside) = (disk.at("tools/bin"), disk.at("usr/bin"));
    for dir in ["project/bin", "tools/bin", "usr/bin"] {
        tool_in(&disk.at(dir));
    }
    let dirs = [tools.clone(), outside.clone()];
    assert_found(&find(&disk.at("project"), &dirs), &tools, &dirs);
    std::fs::rename(disk.at("tools"), disk.at("old")).unwrap();
    std::fs::rename(disk.at("project"), disk.at("tools")).unwrap();
    let found = find(&disk.at("project"), &dirs);
    assert_found(&found, &outside, std::slice::from_ref(&outside));
    // Asked from where it is now, it is inside on every system.
    let found = find(&disk.at("tools"), &dirs);
    assert_found(&found, &outside, std::slice::from_ref(&outside));
}

/// On Windows also where the times do not tell the two apart, and however the root is
/// spelled: once it is gone, the system no longer says that both spellings are one.
#[cfg(windows)]
#[test]
fn a_folder_that_takes_anothers_place_is_known_by_its_number() {
    use std::os::windows::fs::{FileTimesExt, OpenOptionsExt};
    let verbatim = |path: PathBuf| PathBuf::from(format!(r"\\?\{}", path.display()));
    for (first, then) in [(false, false), (false, true), (true, false), (true, true)] {
        let disk = Disk::new();
        let (tools, outside) = (disk.at("tools/bin"), disk.at("usr/bin"));
        for dir in ["project/bin", "tools/bin", "usr/bin"] {
            tool_in(&disk.at(dir));
        }
        let time = std::time::SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000);
        for dir in ["project/bin", "project", "tools/bin", "tools"] {
            std::fs::OpenOptions::new()
                .write(true)
                .custom_flags(0x0200_0000) // FILE_FLAG_BACKUP_SEMANTICS
                .open(disk.at(dir))
                .unwrap()
                .set_times(
                    std::fs::FileTimes::new()
                        .set_created(time)
                        .set_modified(time),
                )
                .unwrap();
        }
        let root = |spelled| match spelled {
            true => verbatim(disk.at("project")),
            false => disk.at("project"),
        };
        let dirs = [tools.clone(), outside.clone()];
        assert_found(&find(&root(first), &dirs), &tools, &dirs);
        std::fs::rename(disk.at("tools"), disk.at("old")).unwrap();
        std::fs::rename(disk.at("project"), disk.at("tools")).unwrap();
        let found = find(&root(then), &dirs);
        assert_found(&found, &outside, std::slice::from_ref(&outside));
    }
}

/// A root that was moved is known again where the question is asked for a folder inside it.
#[test]
fn a_folder_moved_with_the_root_in_it_is_still_inside() {
    let disk = Disk::new();
    let (tools, outside) = (disk.at("tools/bin"), disk.at("usr/bin"));
    std::fs::create_dir_all(disk.at("project/.devcouncil")).unwrap();
    std::fs::create_dir_all(disk.at("project/sub/deep")).unwrap();
    for dir in ["project/bin", "usr/bin"] {
        tool_in(&disk.at(dir));
    }
    let dirs = [tools, outside.clone()];
    let ask = || find(&disk.at("project/sub/deep"), &dirs);
    assert_found(&ask(), &outside, &dirs);
    std::fs::rename(disk.at("project"), disk.at("tools")).unwrap();
    assert_found(&ask(), &outside, std::slice::from_ref(&outside));
}

/// A folder made where a root in no repository was is that root from the next question on,
/// not only when what was read about the old one has aged.
#[test]
fn a_root_that_is_made_again_is_inside_at_once() {
    let disk = Disk::new();
    let (inside, outside) = (disk.at("project/bin"), disk.at("usr/bin"));
    tool_in(&inside);
    tool_in(&outside);
    let dirs = [inside.clone(), outside.clone()];
    let ask = || find(&disk.at("project"), &dirs);
    assert_found(&ask(), &outside, std::slice::from_ref(&outside));
    // Moved and not deleted, so that the new folder cannot get the old one's number.
    std::fs::rename(disk.at("project"), disk.at("old")).unwrap();
    tool_in(&inside);
    assert_found(&ask(), &outside, std::slice::from_ref(&outside));
}

/// And the one that was moved away stays inside, wherever it is put on `PATH`: taking in
/// the new folder does not forget the old one. That holds until all is read again, at most
/// `BOUNDARY_AGE` later, which knows only what is at the root then.
#[test]
fn a_root_that_was_moved_away_stays_inside() {
    let disk = Disk::new();
    let (moved, outside) = (disk.at("old/bin"), disk.at("usr/bin"));
    tool_in(&disk.at("project/bin"));
    tool_in(&outside);
    let ask = |dirs: &[PathBuf]| find(&disk.at("project"), dirs);
    assert_found(
        &ask(std::slice::from_ref(&outside)),
        &outside,
        std::slice::from_ref(&outside),
    );
    std::fs::rename(disk.at("project"), disk.at("old")).unwrap();
    std::fs::create_dir(disk.at("project")).unwrap();
    for _ in 0..2 {
        let dirs = [moved.clone(), outside.clone()];
        assert_found(&ask(&dirs), &outside, std::slice::from_ref(&outside));
    }
}

/// Nor when the path of the root can no longer be looked at: reading it all again could
/// not place the root either, and would forget the folder that was moved.
#[cfg(unix)]
#[test]
fn a_root_behind_a_file_does_not_forget_the_folder_that_was_there() {
    let disk = Disk::new();
    let (moved, outside) = (disk.at("old/bin"), disk.at("usr/bin"));
    tool_in(&disk.at("work/project/bin"));
    tool_in(&outside);
    let ask = |dirs: &[PathBuf]| find(&disk.at("work/project"), dirs);
    assert_found(
        &ask(std::slice::from_ref(&outside)),
        &outside,
        std::slice::from_ref(&outside),
    );
    std::fs::rename(disk.at("work/project"), disk.at("old")).unwrap();
    std::fs::remove_dir(disk.at("work")).unwrap();
    write(&disk.at("work"), "");
    let dirs = [moved, outside.clone()];
    assert_found(&ask(&dirs), &outside, std::slice::from_ref(&outside));
}

/// A folder judged outside and then made the root is judged anew when it has left again.
#[cfg(unix)]
#[test]
fn a_folder_that_became_the_root_is_judged_anew() {
    let disk = Disk::new();
    let (spare, outside) = (disk.at("spare/bin"), disk.at("usr/bin"));
    tool_in(&spare);
    tool_in(&outside);
    std::fs::create_dir(disk.at("project")).unwrap();
    let dirs = [spare.clone(), outside.clone()];
    let ask = || find(&disk.at("project"), &dirs);
    assert_found(&ask(), &spare, &dirs);
    std::fs::rename(disk.at("project"), disk.at("old")).unwrap();
    std::fs::rename(disk.at("spare"), disk.at("project")).unwrap();
    // Nothing is at `spare` now, so it stays on the `PATH` as a folder that is not there.
    assert_found(&ask(), &outside, &dirs);
    std::fs::rename(disk.at("project"), disk.at("spare")).unwrap();
    std::fs::create_dir(disk.at("project")).unwrap();
    assert_found(&ask(), &outside, std::slice::from_ref(&outside));
}

/// Looking whether a root in no repository was replaced costs one access.
#[cfg(unix)]
#[test]
fn a_second_question_looks_once_at_a_root_in_no_repository() {
    let disk = Disk::new();
    let outside = disk.at("usr/bin");
    tool_in(&outside);
    std::fs::create_dir(disk.at("project")).unwrap();
    let ask = || find(&disk.at("project"), std::slice::from_ref(&outside));
    ask();
    let (second, found) = disk::counted(&disk.base, ask);
    assert_found(&found, &outside, std::slice::from_ref(&outside));
    // The root's name, its missing `.git`, the root itself, one for each part of the
    // folder's path from the test's own on, and two for the program in it.
    let own = outside
        .ancestors()
        .filter(|dir| dir.starts_with(&disk.base));
    let parts = own.count();
    assert_eq!(second, 3 + parts + 2);
}

/// A checkout added after the first question counts at once, and so does a `.git` that
/// is there only since then.
#[test]
fn a_repository_that_changes_is_read_again() {
    let disk = Disk::new();
    main_checkout(&disk.at("repo"));
    let (side, outside) = (disk.at("side/bin"), disk.at("usr/bin"));
    tool_in(&side);
    tool_in(&outside);
    let dirs = [side.clone(), outside.clone()];
    assert_found(&find(&disk.at("repo"), &dirs), &side, &dirs);
    let own = disk.at("side/.git").display().to_string();
    linked_checkout(&disk.at("repo/.git"), &disk.at("side"), Some(&own), None);
    let found = find(&disk.at("repo"), &dirs);
    assert_found(&found, &outside, std::slice::from_ref(&outside));

    // A folder below the root of a repository that is only now made one.
    let (plain, bin) = (disk.at("project/sub"), disk.at("project/bin"));
    std::fs::create_dir_all(&plain).unwrap();
    tool_in(&bin);
    let dirs = [bin.clone(), outside.clone()];
    assert_found(&find(&plain, &dirs), &bin, &dirs);
    main_checkout(&plain);
    write(&plain.join("bin").join(tool_file()), "#!/bin/sh\n");
    let dirs = [plain.join("bin"), outside.clone()];
    let found = find(&plain, &dirs);
    assert_found(&found, &outside, std::slice::from_ref(&outside));
}

#[test]
fn a_folder_that_depends_on_the_working_folder_is_left_out() {
    let disk = Disk::new();
    let outside = disk.at("usr/bin");
    tool_in(&outside);
    let mut dirs: Vec<PathBuf> = ["", ".", "bin", "../work"].map(PathBuf::from).into();
    dirs.push(outside.clone());
    dirs.push(PathBuf::new());
    let found = find(&disk.at("absent"), &dirs);
    assert_found(&found, &outside, std::slice::from_ref(&outside));
}

#[test]
fn a_search_says_why_nothing_was_found() {
    let disk = Disk::new();
    main_checkout(&disk.at("repo"));
    let bin = disk.at("repo/bin");
    std::fs::create_dir_all(&bin).unwrap();
    // A folder that is left out does not make a program that is not in it "inside".
    let found = find(&disk.at("repo"), std::slice::from_ref(&bin));
    assert_eq!(found.program, Err(NotFound::Nowhere));
    tool_in(&bin);
    let found = find(&disk.at("repo"), std::slice::from_ref(&bin));
    assert_eq!(found.program, Err(NotFound::OnlyInside(bin)));
    let found = find(&disk.at("repo"), &[disk.at("absent")]);
    assert_eq!(found.program, Err(NotFound::Nowhere));
}

/// A home folder kept in Git is a repository like any other, with no exception. Below
/// it, a project of its own does not reach up.
#[test]
fn a_home_folder_kept_in_git_is_a_repository() {
    let disk = Disk::new();
    let home = disk.at("home");
    main_checkout(&home);
    main_checkout(&disk.at("home/project"));
    std::fs::create_dir_all(disk.at("home/plain/sub")).unwrap();
    let (local, outside) = (disk.at("home/.local/bin"), disk.at("usr/bin"));
    tool_in(&local);
    tool_in(&outside);
    let dirs = [local.clone(), outside.clone()];
    let found = find_from(&disk.at("home/project"), &dirs, Some(&home));
    assert_found(&found, &local, &dirs);
    for root in ["home", "home/plain", "home/plain/sub"] {
        let found = find_from(&disk.at(root), &dirs, Some(&home));
        assert_found(&found, &outside, std::slice::from_ref(&outside));
    }
}

/// A folder in no repository stands for itself, but not when it holds the home folder:
/// an app started from the Dock works in `/`.
#[test]
fn a_folder_in_no_repository_is_no_boundary_around_the_home_folder() {
    let disk = Disk::new();
    let home = disk.at("users/me");
    let (local, unpacked) = (
        disk.at("users/me/.local/bin"),
        disk.at("users/me/unpacked/bin"),
    );
    tool_in(&local);
    tool_in(&unpacked);
    let dirs = [unpacked.clone(), local.clone()];
    let root = home.ancestors().last().unwrap().to_path_buf();
    for from in [root.clone(), disk.at("users"), home.clone()] {
        let found = find_from(&from, &dirs, Some(&home));
        assert_found(&found, &unpacked, &dirs);
    }
    let found = find_from(&disk.at("users/me/unpacked"), &dirs, Some(&home));
    assert_found(&found, &local, std::slice::from_ref(&local));

    // With `/` as one root, the other one counts as it does alone.
    main_checkout(&disk.at("users/me/unpacked"));
    let found = search(
        &dirs,
        &[vec![tool_file()]],
        &[root, disk.at("users/me/unpacked")],
        Some(home.as_os_str()),
        Path::is_file,
    );
    assert_found(&found, &local, std::slice::from_ref(&local));
}

#[test]
fn one_round_of_names_is_looked_for_in_every_folder_before_the_next() {
    let disk = Disk::new();
    let (first, second) = (disk.at("first"), disk.at("second"));
    write(&first.join("git.cmd"), "script");
    write(&second.join("git.exe"), "program");
    let rounds = [vec!["git.exe".to_string()], vec!["git.cmd".to_string()]];
    let dirs = [first.clone(), second.clone()];
    let repo = [disk.at("absent")];
    let found = search(&dirs, &rounds, &repo, None, Path::is_file);
    assert_eq!(found.program, Ok(second.join("git.exe")));
    assert_eq!(found.folders, dirs);
    let found = search(&dirs[..1], &rounds, &repo, None, Path::is_file);
    assert_eq!(found.program, Ok(first.join("git.cmd")));
}

#[test]
fn a_noted_repository_counts_from_then_on() {
    let disk = Disk::with_repositories();
    let bin = disk.at("linked/bin");
    tool_in(&bin);
    let program = bin.join(tool_file());
    let known = |disk: &Disk| {
        let known = super::outside::known_repositories();
        assert!(known.contains(&std::env::current_dir().unwrap()));
        known.contains(&disk.at("repo"))
    };
    assert!(!known(&disk));
    assert!(is_outside(&program, &[disk.at("foreign")], None));
    note_repository(&disk.at("repo"));
    assert!(known(&disk));
    assert!(!is_outside(
        &program,
        &super::outside::known_repositories(),
        None
    ));
    assert_eq!(
        with_working_folder(vec![std::env::current_dir().unwrap()]).len(),
        1
    );
}

/// Told once for each repository, and after it is known.
#[test]
fn a_repository_that_becomes_known_is_told_of_once() {
    std::thread_local! {
        static TOLD: std::cell::RefCell<Vec<bool>> = const { std::cell::RefCell::new(Vec::new()) };
        static NEW: std::cell::RefCell<PathBuf> = const { std::cell::RefCell::new(PathBuf::new()) };
    }
    on_new_repository(|| {
        // Other tests note repositories on threads of their own.
        let known = NEW.with_borrow(|new| known_repositories().contains(new));
        TOLD.with_borrow_mut(|told| told.push(known));
    });
    let disk = Disk::with_repositories();
    for name in ["repo", "repo", "foreign", "repo"] {
        NEW.set(disk.at(name));
        note_repository(&disk.at(name));
    }
    assert_eq!(TOLD.take(), [true, true]);
}

/// A root keeps its `\\?\` where Windows would read another name without it.
#[test]
fn a_name_that_needs_its_prefix_is_told() {
    for name in [
        "a.", "a ", "a. ", "NUL", "nul.txt", "Con", "aux .log", "COM1", "lpt9.a", "COM¹", "CONOUT$",
    ] {
        for path in [
            format!(r"\\?\C:\work\{name}"),
            format!(r"\\?\C:\work\{name}\repo"),
            format!(r"\\?\UNC\server\share\{name}"),
        ] {
            assert!(only_verbatim(&path), "{path:?}");
        }
    }
    for name in [
        "a", ".git", "a.b", "nullable", "console", "COM", "COM10", "lpt", "con-fig", "my nul",
    ] {
        let path = format!(r"\\?\C:\work\{name}\repo");
        assert!(!only_verbatim(&path), "{path:?}");
    }
}

/// What a question costs, in file accesses. The first about a repository reads it; the
/// ones after it look only at what tells that it changed, and at the paths themselves.
#[cfg(unix)]
#[test]
fn a_second_question_does_not_read_the_repository_again() {
    let disk = Disk::new();
    main_checkout(&disk.at("repo"));
    for n in 0..30 {
        let dir = disk.at(&format!("lane-{n}"));
        let own = dir.join(".git").display().to_string();
        linked_checkout(&disk.at("repo/.git"), &dir, Some(&own), None);
    }
    let outside = disk.at("usr/bin");
    tool_in(&outside);
    let ask = || find(&disk.at("repo"), std::slice::from_ref(&outside));
    let (first, found) = disk::counted(&disk.base, ask);
    assert_found(&found, &outside, std::slice::from_ref(&outside));
    let (second, found) = disk::counted(&disk.base, ask);
    assert_found(&found, &outside, std::slice::from_ref(&outside));
    assert!(first > 60, "every record is read: {first}");
    // Three for the repository, one for each part of the folder's path from the test's own
    // on, and two for the program in it.
    let own = outside
        .ancestors()
        .filter(|dir| dir.starts_with(&disk.base));
    let parts = own.count();
    assert_eq!(second, 3 + parts + 2);
}

/// No program is looked for in a folder that is not there, however many names it could
/// have; the folder stays on the `PATH` for what gets started.
#[test]
fn a_missing_folder_is_not_searched_for_programs() {
    let disk = Disk::new();
    main_checkout(&disk.at("repo"));
    let (missing, outside) = (disk.at("missing"), disk.at("usr/bin"));
    tool_in(&outside);
    let dirs = [missing.clone(), outside.clone()];
    let asked = std::cell::RefCell::new(Vec::new());
    let found = search(
        &dirs,
        &[vec!["other".into(), tool_file()]],
        &[disk.at("repo")],
        None,
        |path| {
            asked.borrow_mut().push(path.to_path_buf());
            path.is_file()
        },
    );
    assert_found(&found, &outside, &dirs);
    let asked = asked.into_inner();
    assert!(!asked.is_empty());
    assert!(
        !asked.iter().any(|path| path.starts_with(&missing)),
        "{asked:?}"
    );
}

/// The folders of `PATH` are walked where a command is put together. The runner, which
/// gives a `PATH` to one that has none, does not walk them again.
#[test]
fn a_command_is_judged_once() {
    let disk = Disk::new();
    main_checkout(&disk.at("repo"));
    let (repo, home, bin) = (disk.at("repo"), disk.at("home"), disk.at("usr/bin"));
    tool_in(&bin);
    let git = if cfg!(windows) { "git.exe" } else { "git" };
    std::fs::copy(bin.join(tool_file()), bin.join(git)).unwrap();
    let (path, home) = (Some(bin.as_os_str()), Some(home.as_os_str()));
    let source = PathSource::Inherited;
    let mut cmd = build_capture_command_in(TOOL, &[], Some(&repo), &[], path, home, source);
    assert_eq!(cmd.get_program(), bin.join(tool_file()));
    let child = cmd.get_envs().find(|(name, _)| *name == "PATH");
    let child = child.and_then(|(_, value)| value).expect("a PATH");
    assert_eq!(std::env::split_paths(child).next().as_ref(), Some(&bin));
    let (again, ()) = disk::counted(Path::new(""), || {
        default_child_path_with_env(&mut cmd, path, home)
    });
    assert_eq!(again, 0);
    let git = super::env::git_outside(path, home, std::slice::from_ref(&repo));
    let child = git.child_path.expect("a PATH");
    assert_eq!(std::env::split_paths(&child).next(), Some(bin));
}

/// So does one whose environment was cut down to what is allowed, npm's for example. The
/// inherited `PATH` is allowed as well, and the one that was judged takes its place.
#[test]
fn a_restricted_command_is_judged_once() {
    let disk = Disk::new();
    main_checkout(&disk.at("repo"));
    let (repo, home, bin) = (disk.at("repo"), disk.at("home"), disk.at("usr/bin"));
    let tools = disk.at("repo/tools");
    tool_in(&tools);
    tool_in(&bin);
    let path = std::env::join_paths([&tools, &bin]).unwrap();
    let home = Some(home.as_os_str());
    for name in ["Path", "PATH"] {
        let source = PathSource::Inherited;
        let mut cmd =
            build_capture_command_in(TOOL, &[], Some(&repo), &[], Some(&path), home, source);
        super::env::restrict_env_to_allowlist(&mut cmd, [(name.into(), path.clone())], home);
        let (again, ()) = disk::counted(Path::new(""), || {
            default_child_path_with_env(&mut cmd, Some(&path), home)
        });
        assert_eq!(again, 0, "{name}");
        let child = cmd.get_envs().find(|(name, _)| *name == "PATH");
        let child = child.and_then(|(_, value)| value).expect("a PATH");
        let folders: Vec<PathBuf> = std::env::split_paths(child).collect();
        assert!(folders.contains(&bin), "{folders:?}");
        assert!(!folders.contains(&tools), "{folders:?}");
    }
}

/// An inherited `PATH` with no judged one beside it does not pass for one, however this
/// process has it spelled.
#[cfg(windows)]
#[test]
fn an_inherited_path_is_still_judged() {
    let disk = Disk::new();
    main_checkout(&disk.at("repo"));
    let (tools, bin) = (disk.at("repo/tools"), disk.at("usr/bin"));
    tool_in(&tools);
    tool_in(&bin);
    let path = std::env::join_paths([&tools, &bin]).unwrap();
    let home = disk.at("home");
    for name in ["Path", "PATH", "path"] {
        let mut cmd = std::process::Command::new(bin.join(tool_file()));
        cmd.current_dir(disk.at("repo"));
        let inherited = [(name.into(), path.clone())];
        super::env::restrict_env_to_allowlist(&mut cmd, inherited, Some(home.as_os_str()));
        default_child_path_with_env(&mut cmd, Some(&path), Some(home.as_os_str()));
        let mut paths = cmd
            .get_envs()
            .filter(|(name, _)| name.eq_ignore_ascii_case("PATH"));
        let child = paths.next().and_then(|(_, value)| value).expect("a PATH");
        let folders: Vec<PathBuf> = std::env::split_paths(child).collect();
        assert_eq!(folders, std::slice::from_ref(&bin), "{name}");
        assert_eq!(paths.count(), 0, "{name}");
    }
}

/// Once a folder was judged, every later question opens it one time to see that it is
/// still the same. That is what a longer `PATH` adds to each start.
#[test]
fn a_judged_folder_is_looked_at_once() {
    let disk = Disk::new();
    main_checkout(&disk.at("repo"));
    let dirs = [disk.at("usr/bin"), disk.at("usr/lib"), disk.at("usr/sbin")];
    tool_in(&dirs[0]);
    for dir in &dirs[1..] {
        std::fs::create_dir_all(dir).unwrap();
    }
    let ask = |some: &[PathBuf]| {
        let (asked, found) = disk::counted(&disk.base, || find(&disk.at("repo"), some));
        assert_found(&found, &dirs[0], some);
        asked
    };
    ask(&dirs);
    assert_eq!(ask(&dirs), ask(&dirs[..1]) + 2);
}

/// Windows takes a `..` out of the text of a path, and what a link in front of it means
/// with it. Such a folder is not used, and a program in it does not count as missing.
#[cfg(windows)]
#[test]
fn a_folder_with_a_step_up_is_not_judged_on_windows() {
    let disk = Disk::new();
    main_checkout(&disk.at("repo"));
    std::fs::create_dir_all(disk.at("usr/lib")).unwrap();
    tool_in(&disk.at("usr/bin"));
    let up = disk.at("usr/lib").join("..").join("bin");
    let found = find(&disk.at("repo"), std::slice::from_ref(&up));
    assert!(matches!(found.program, Err(NotFound::Unreadable(_))));
    assert!(found.folders.is_empty());
    let dirs = [up, disk.at("usr/bin")];
    let found = find(&disk.at("repo"), &dirs);
    assert_found(&found, &dirs[1], &dirs[1..]);
}

/// With nothing left there is a path where nothing is, never the bare name: the system
/// would look for that on `PATH` once more. The person is told which folder it is in.
#[test]
fn a_program_that_is_only_inside_is_not_started_and_the_folder_is_named() {
    let disk = Disk::new();
    main_checkout(&disk.at("repo"));
    let bin = disk.at("repo/tools");
    tool_in(&bin);
    let ask = |name: &str, folders: &[PathBuf], roots: &[PathBuf]| {
        program_outside(name, &[vec![tool_file()]], folders, None, roots)
    };
    let repo = [disk.at("repo")];
    let (program, folders) = ask(TOOL, std::slice::from_ref(&bin), &repo);
    assert!(program.is_absolute());
    assert!(!program.exists());
    assert!(folders.is_empty());
    let cmd = std::process::Command::new(&program);
    let error = super::run_bounded(cmd, TOOL, Duration::from_secs(20), None).unwrap_err();
    let message = error.message().to_string();
    assert_eq!(
        message,
        format!(
            "Failed to spawn {TOOL}: Waylode didn't use the {TOOL} it found. The app shows why."
        )
    );
    assert_eq!(
        super::for_a_person(message.clone()),
        format!(
            "Failed to spawn {TOOL}: {TOOL} was found only inside this project ({}), so Waylode \
             doesn't use it. Install {TOOL} outside the project, then try again.",
            bin.display()
        )
    );
    assert!(!super::is_spawn_not_found(&message));
    assert!(!bin.join("ran").exists());

    // One that is nowhere is simply not installed, and says so as before.
    let (program, _) = ask(TOOL, &[disk.at("absent")], &repo);
    assert!(program.is_absolute());
    assert!(!program.exists());
    assert_eq!(refused_program_message(program.as_os_str()), None);
    // A repository that cannot be read is neither.
    let (program, _) = ask(TOOL, &[disk.at("absent")], &[]);
    let message = super::for_a_person(refused_program_message(program.as_os_str()).unwrap());
    assert!(message.contains("could not tell"), "{message}");
}

/// The folders a running program was started with are judged as they were picked: one that
/// is not there is no reason to replace it, unless its place is in a repository.
#[test]
fn a_folder_that_is_not_there_is_no_reason_against_a_running_program() {
    let disk = Disk::new();
    main_checkout(&disk.at("repo"));
    std::fs::create_dir_all(disk.at("usr/bin")).unwrap();
    let roots = [disk.at("repo")];
    let keeps = |names: &[&str]| {
        let folders: Vec<PathBuf> = names.iter().map(|name| disk.at(name)).collect();
        let kept = super::outside::none_is_inside(&folders, &roots, None);
        let picked = search(&folders, &[], &roots, None, |_| false).folders;
        assert_eq!(kept, picked == folders, "{names:?}");
        kept
    };
    assert!(keeps(&[]));
    assert!(keeps(&["usr/bin", "usr/local/go/bin", "gone"]));
    assert!(!keeps(&["usr/bin", "repo/tools"]));
    assert!(!keeps(&["repo"]));
}

/// Which of the folders on `PATH` a child sees, and where its program comes from, for each
/// kind of child. Git comes from outside for all of them.
#[test]
fn a_child_gets_the_repositorys_folders_only_where_it_is_meant_to() {
    let disk = Disk::new();
    main_checkout(&disk.at("repo"));
    let (bin, outside) = (disk.at("repo/node_modules/.bin"), disk.at("usr/bin"));
    let git = if cfg!(windows) { "git.exe" } else { "git" };
    for dir in [&bin, &outside] {
        tool_in(dir);
        std::fs::copy(dir.join(tool_file()), dir.join(git)).unwrap();
    }
    let path = std::env::join_paths([&bin, &outside]).unwrap();
    let (repo, home) = (disk.at("repo"), disk.at("home"));
    let build = |program: &str, source| {
        let (path, home) = (Some(path.as_os_str()), Some(home.as_os_str()));
        let cmd = build_capture_command_in(program, &[], Some(&repo), &[], path, home, source);
        let child = cmd.get_envs().find(|(name, _)| *name == "PATH");
        let child = child
            .and_then(|(_, value)| value)
            .expect("a PATH")
            .to_owned();
        let sees = std::env::split_paths(&child).any(|dir| dir == bin);
        (PathBuf::from(cmd.get_program()), sees)
    };
    let (there, project) = (outside.join(tool_file()), bin.join(tool_file()));
    assert_eq!(build(TOOL, PathSource::Inherited), (there.clone(), false));
    assert_eq!(build(TOOL, PathSource::ForAgent), (there, true));
    assert_eq!(build(TOOL, PathSource::WithProject), (project, true));
    for source in [PathSource::ForAgent, PathSource::WithProject] {
        assert_eq!(
            build("git", source),
            (outside.join(git), true),
            "{source:?}"
        );
    }
    assert_eq!(
        build("git", PathSource::Inherited),
        (outside.join(git), false)
    );
}

/// A `.cmd` that starts a program by name, in a repository that has one of that name in its
/// top folder. A person's own command and a local CI step mean the one that is there. The
/// script runs in that repository, so it is made with `git init` and then approved, both
/// by `git_in`.
#[cfg(windows)]
#[test]
fn a_script_does_not_look_in_the_current_folder_first() {
    let disk = Disk::new();
    std::fs::create_dir_all(disk.at("repo")).unwrap();
    crate::test_support::git_in(&disk.at("repo"), &["init", "-b", "main"]);
    write(&disk.at("usr/bin/shim.cmd"), "@echo off\r\ncall helper\r\n");
    write(&disk.at("usr/bin/helper.cmd"), "@echo outside\r\n");
    write(&disk.at("repo/helper.cmd"), "@echo inside\r\n");
    // A folder of the repository, with nothing the script needs in it. The first kind of
    // child does not get it, the other two do.
    write(&disk.at("repo/tools/readme.txt"), "");
    let path = std::env::join_paths([disk.at("repo/tools"), disk.at("usr/bin")]).unwrap();
    let home = disk.at("home");
    let said = |source| {
        let (path, home) = (Some(path.as_os_str()), Some(home.as_os_str()));
        let repo = disk.at("repo");
        let cmd = build_capture_command_in("shim.cmd", &[], Some(&repo), &[], path, home, source);
        let run = super::run_bounded(cmd, "shim", Duration::from_secs(60), None).unwrap();
        String::from_utf8_lossy(&run.stdout).trim().to_string()
    };
    assert_eq!(said(PathSource::Inherited), "outside");
    assert_eq!(said(PathSource::ForAgent), "outside");
    assert_eq!(said(PathSource::WithProject), "inside");
}

/// A program named by its path is started as it is; what it starts by name is not taken
/// from the repository it works in.
#[cfg(unix)]
#[test]
fn a_program_named_by_its_path_gets_no_folder_of_the_repository() {
    let disk = Disk::new();
    main_checkout(&disk.at("repo"));
    let (bin, outside) = (disk.at("repo/tools"), disk.at("usr/bin"));
    let path = std::env::join_paths([&bin, &outside]).unwrap();
    let mut cmd = std::process::Command::new("/usr/bin/true");
    cmd.current_dir(disk.at("repo"));
    default_child_path_with_env(&mut cmd, Some(&path), Some(disk.at("home").as_os_str()));
    let child = cmd.get_envs().find(|(name, _)| *name == "PATH");
    let child = child.and_then(|(_, value)| value).expect("a PATH");
    let folders: Vec<PathBuf> = std::env::split_paths(child).collect();
    assert!(folders.contains(&outside), "{folders:?}");
    assert!(!folders.contains(&bin), "{folders:?}");
}

/// The program of a terminal session is a path in every case, and with none to start the
/// person reads why.
#[test]
fn a_session_starts_a_path_or_says_why_not() {
    let disk = Disk::new();
    main_checkout(&disk.at("repo"));
    let (bin, outside) = (disk.at("repo/tools"), disk.at("usr/bin"));
    tool_in(&bin);
    let start = |folders: &[&PathBuf]| {
        let path = std::env::join_paths(folders).unwrap();
        let home = disk.at("home");
        program_to_start(TOOL, Some(&path), Some(home.as_os_str()), &disk.at("repo"))
    };
    let program = start(&[&bin, &outside]);
    assert!(Path::new(&program).is_absolute());
    let why = super::for_a_person(not_startable(program.as_ref()).expect("only inside"));
    assert!(why.contains("only inside this project"), "{why}");
    let program = start(&[&outside]);
    assert!(Path::new(&program).is_absolute());
    let why = not_startable(program.as_ref()).expect("nowhere");
    assert!(why.contains("is not installed"), "{why}");
    assert!(!why.contains("os error"), "{why}");
    tool_in(&outside);
    let program = start(&[&bin, &outside]);
    assert_eq!(Path::new(&program), outside.join(tool_file()));
    assert_eq!(not_startable(program.as_ref()), None);
    assert_eq!(
        program_to_start("/bin/sh", None, None, &disk.at("repo")),
        "/bin/sh"
    );
}

/// A worktree whose repository is gone speaks against every checkout, and is told from
/// repositories that are whole or gone themselves. It is on no list the process shares:
/// there it would fail the tests that run meanwhile.
#[test]
fn a_damaged_repository_is_told_from_a_whole_one() {
    let disk = Disk::new();
    let (left, whole, gone) = (disk.at("left"), disk.at("whole"), disk.at("gone"));
    let record = gone.join(".git/worktrees/left");
    write(
        &left.join(".git"),
        &format!("gitdir: {}\n", record.display()),
    );
    for repository in [&whole, &disk.at("repo")] {
        main_checkout(repository);
    }
    let bin = disk.at("repo/tools");
    tool_in(&bin);
    let found = |root: &Path| find(root, std::slice::from_ref(&bin)).program;
    assert_eq!(found(&left), Err(NotFound::OnlyInside(bin.clone())));
    for root in [&whole, &gone] {
        assert_eq!(found(root), Ok(bin.join(tool_file())));
    }
    let known = [left.clone(), whole, gone];
    assert_eq!(super::outside::damaged_among(&known), [left]);
}

/// The lookup without a folder leaves out every repository that is open.
#[test]
fn a_tool_is_not_found_inside_a_repository_that_is_open() {
    super::forget_damaged_repositories();
    let disk = Disk::new();
    main_checkout(&disk.at("repo"));
    let bin = disk.at("repo/tools");
    tool_in(&bin);
    let home = disk.at("home");
    let find = || find_external_tool_with(TOOL, Some(bin.as_os_str()), Some(home.as_os_str()));
    assert_eq!(find().map(PathBuf::from), Some(bin.join(tool_file())));
    super::note_repository(&disk.at("repo"));
    assert_eq!(find(), None);
}
