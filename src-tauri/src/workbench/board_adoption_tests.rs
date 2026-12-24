// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

use super::*;
use dc_store::Store;
use serde_json::json;
use std::sync::atomic::{AtomicUsize, Ordering};

/// One person's `Application Support`: the two folders earlier builds used and
/// the place this one keeps its board.
struct Machine {
    root: tempfile::TempDir,
}

impl Machine {
    fn new() -> Self {
        Self {
            root: tempfile::tempdir().unwrap(),
        }
    }
    fn profile(&self) -> PathBuf {
        self.root.path().join("Waylode")
    }
    fn waylode(&self) -> PathBuf {
        self.profile().join("workbench.sqlite")
    }
    fn gitpulse(&self) -> PathBuf {
        self.root.path().join("GitPulse").join("workbench.sqlite")
    }
    fn target(&self) -> PathBuf {
        board_in(&self.profile())
    }
    fn dir(&self) -> PathBuf {
        self.target().parent().unwrap().to_path_buf()
    }
    fn sources(&self) -> [PathBuf; 2] {
        [self.waylode(), self.gitpulse()]
    }
    fn adopt(&self) -> Result<(), String> {
        adopt(&self.target(), &self.sources(), Edition::Primary)
    }
    fn pending(&self) -> Result<(), String> {
        pending(&self.target(), &self.sources(), Edition::Primary)
    }
    fn files(&self) -> Vec<String> {
        let mut names: Vec<String> = fs::read_dir(self.dir())
            .unwrap()
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            .collect();
        names.sort();
        names
    }
    fn backups(&self) -> usize {
        self.files()
            .iter()
            .filter(|name| name.ends_with(".bak"))
            .count()
    }
}

fn notice(target: &Path) -> Option<String> {
    notice_in(target, Edition::Primary)
}

fn notice_in(target: &Path, edition: Edition) -> Option<String> {
    let said: Vec<String> = notices(target, edition)
        .into_iter()
        .map(|(_, said)| said)
        .collect();
    (!said.is_empty()).then(|| said.join("\n"))
}

fn request(store: &Store, method: &str, input: serde_json::Value) {
    store
        .workbench_request(method, &input.to_string())
        .unwrap_or_else(|error| panic!("{method}: {}: {}", error.code, error.message));
}

/// A board as the store itself makes it, holding the tasks `titles` and the
/// repository that using it registers.
fn board(path: &Path, titles: &[&str]) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    let store = Store::open(path).unwrap();
    store.upgrade_workbench_profile().unwrap();
    request(
        &store,
        "repositories.put",
        json!({"request_id":"r","id":"r","expected_revision":0,"name":"r","identity_key":"local:r"}),
    );
    add(&store, titles);
}

fn add(store: &Store, titles: &[&str]) {
    for title in titles {
        request(
            store,
            "items.put",
            json!({"request_id":format!("put-{title}"),"id":title,"expected_revision":0,
                   "title":title,"repository_ids":["r"],"primary_repository_id":"r"}),
        );
    }
}

/// The schema `v0.2.0-beta.1` wrote: 17, before the queue and outbox tables.
fn as_beta_1(path: &Path) {
    let conn = Connection::open(path).unwrap();
    conn.execute_batch(
        "DROP TABLE IF EXISTS work_outbox;
         DROP TABLE IF EXISTS work_issue_sync;
         DROP TABLE IF EXISTS work_queue_members;
         DROP TABLE IF EXISTS work_queue;
         UPDATE work_meta SET version=17 WHERE id=1;",
    )
    .unwrap();
}

fn titles(path: &Path) -> Vec<String> {
    let conn = open_read_only(path).unwrap();
    let mut rows = conn
        .prepare("SELECT id FROM work_items ORDER BY id")
        .unwrap();
    let ids = rows.query_map([], |row| row.get(0)).unwrap();
    ids.collect::<rusqlite::Result<_>>().unwrap()
}

fn version(path: &Path) -> i64 {
    open_read_only(path)
        .unwrap()
        .query_row("SELECT version FROM work_meta WHERE id=1", [], |row| {
            row.get(0)
        })
        .unwrap()
}

#[test]
fn a_fresh_install_adopts_nothing_and_writes_nothing() {
    let machine = Machine::new();
    machine.adopt().unwrap();
    machine.pending().unwrap();
    assert!(!machine.profile().exists());
}

#[test]
fn a_beta_1_board_is_copied_upgraded_and_left_as_it_was() {
    let machine = Machine::new();
    board(&machine.gitpulse(), &["a", "b"]);
    as_beta_1(&machine.gitpulse());
    let before = fs::read(machine.gitpulse()).unwrap();

    let waiting = machine.pending().unwrap_err();
    assert!(waiting.contains("Open the Waylode app once"), "{waiting}");
    assert!(!machine.profile().exists(), "asking must change nothing");

    machine.adopt().unwrap();
    machine.pending().unwrap();
    assert_eq!(titles(&machine.target()), ["a", "b"]);
    assert_eq!(
        version(&machine.target()),
        crate::workbench::WORKBENCH_SCHEMA
    );
    assert_eq!(version(&machine.gitpulse()), 17);
    assert_eq!(fs::read(machine.gitpulse()).unwrap(), before);
    assert_eq!(
        machine.files(),
        [RECORD, "workbench.sqlite"],
        "no copy, log or needless backup stays behind"
    );
    assert_eq!(notice(&machine.target()), None);
}

#[test]
fn what_only_the_write_ahead_log_holds_is_adopted_too() {
    let machine = Machine::new();
    board(&machine.waylode(), &["a"]);
    let writer = Store::open(machine.waylode()).unwrap();
    add(&writer, &["b"]);
    let mut log = machine.waylode().into_os_string();
    log.push("-wal");
    assert!(fs::metadata(&log).unwrap().len() > 0, "b is in the log");
    machine.adopt().unwrap();
    assert_eq!(titles(&machine.target()), ["a", "b"]);
}

#[test]
fn an_empty_new_board_gives_way_and_is_kept_as_a_backup() {
    let machine = Machine::new();
    board(&machine.waylode(), &["a"]);
    // What the builds of December 19 to 21 left: a board that only ever
    // registered a repository.
    board(&machine.target(), &[]);
    assert!(machine.pending().is_err());
    machine.adopt().unwrap();
    assert_eq!(titles(&machine.target()), ["a"]);
    assert_eq!(machine.backups(), 1);
    let backup = machine
        .files()
        .into_iter()
        .find(|name| name.ends_with(".bak"))
        .unwrap();
    assert_eq!(inspect(&machine.dir().join(backup)).unwrap(), Held::Nothing);
}

#[cfg(unix)]
#[test]
fn the_adopted_board_and_the_backup_are_private() {
    use std::os::unix::fs::PermissionsExt;
    let machine = Machine::new();
    board(&machine.waylode(), &["a"]);
    board(&machine.target(), &[]);
    machine.adopt().unwrap();
    for name in machine.files() {
        if name.starts_with("workbench.sqlite") {
            let mode = fs::metadata(machine.dir().join(&name))
                .unwrap()
                .permissions();
            assert_eq!(mode.mode() & 0o777, 0o600, "{name}");
        }
    }
}

#[test]
fn a_new_board_with_anything_in_it_is_kept_and_the_older_one_named() {
    let machine = Machine::new();
    board(&machine.waylode(), &["old-1", "old-2"]);
    board(&machine.target(), &["new"]);
    machine.pending().unwrap();
    machine.adopt().unwrap();
    assert_eq!(titles(&machine.target()), ["new"]);
    assert_eq!(titles(&machine.waylode()), ["old-1", "old-2"]);
    let said = notice(&machine.target()).unwrap();
    assert!(
        said.contains(&format!("{} (2 tasks)", machine.waylode().display())),
        "{said}"
    );
}

/// Whatever a person or an agent can make counts, not only tasks.
#[test]
fn a_workspace_or_a_changed_setting_is_content() {
    let machine = Machine::new();
    board(&machine.target(), &[]);
    let holds = || held_by(&machine.target()).unwrap() == Held::Live;
    assert!(!holds());
    let conn = Connection::open(machine.target()).unwrap();
    for (change, undo) in [
        (
            "UPDATE work_automation SET revision=2",
            "UPDATE work_automation SET revision=1",
        ),
        (
            "UPDATE work_notification_settings SET revision=2",
            "UPDATE work_notification_settings SET revision=1",
        ),
        (
            "CREATE TABLE work_later(x); INSERT INTO work_later VALUES(1)",
            "DROP TABLE work_later",
        ),
    ] {
        conn.execute_batch(change).unwrap();
        assert!(holds(), "{change}");
        conn.execute_batch(undo).unwrap();
        assert!(!holds(), "{undo}");
    }
    let store = Store::open(machine.target()).unwrap();
    request(
        &store,
        "workspaces.put",
        json!({"request_id":"w","id":"w","expected_revision":0,"name":"w","repository_ids":[]}),
    );
    assert!(holds());
}

#[test]
fn of_two_older_boards_the_waylode_one_is_adopted_and_the_other_can_be_had() {
    let machine = Machine::new();
    board(&machine.waylode(), &["waylode"]);
    board(&machine.gitpulse(), &["gitpulse"]);
    machine.adopt().unwrap();
    assert_eq!(titles(&machine.target()), ["waylode"]);
    let said = notice(&machine.target()).unwrap();
    assert!(
        said.contains(&format!("{} (1 task)", machine.gitpulse().display())),
        "{said}"
    );
    assert!(
        said.contains(&format!(
            "move {} and {} to another folder",
            machine.dir().display(),
            machine.waylode().display()
        )),
        "{said}"
    );

    // Doing what it says gives the other board.
    let away = machine.root.path().join("away");
    fs::rename(machine.dir(), &away).unwrap();
    fs::rename(machine.waylode(), away.join("older.sqlite")).unwrap();
    machine.adopt().unwrap();
    assert_eq!(titles(&machine.target()), ["gitpulse"]);
}

/// What the profile migration leaves: the GitPulse board and its copy.
#[test]
fn an_older_board_with_nothing_more_in_it_is_not_mentioned() {
    let machine = Machine::new();
    board(&machine.gitpulse(), &["a", "b"]);
    fs::create_dir_all(machine.profile()).unwrap();
    fs::copy(machine.gitpulse(), machine.waylode()).unwrap();
    add(&Store::open(machine.waylode()).unwrap(), &["c"]);
    machine.adopt().unwrap();
    assert_eq!(titles(&machine.target()), ["a", "b", "c"]);
    assert_eq!(notice(&machine.target()), None);
}

#[test]
fn an_empty_waylode_board_does_not_hide_the_gitpulse_one() {
    let machine = Machine::new();
    board(&machine.waylode(), &[]);
    board(&machine.gitpulse(), &["gitpulse"]);
    machine.adopt().unwrap();
    assert_eq!(titles(&machine.target()), ["gitpulse"]);
    assert_eq!(notice(&machine.target()), None);
}

const RACER: &str = "WAYLODE_TEST_ADOPTION_RACER";

/// The body one racing process runs; does nothing in an ordinary run.
#[test]
fn a_racing_process_adopts() {
    let Some(root) = std::env::var_os(RACER) else {
        return;
    };
    let profile = PathBuf::from(root).join("Waylode");
    adopt(
        &board_in(&profile),
        &[profile.join("workbench.sqlite")],
        Edition::Primary,
    )
    .unwrap();
}

#[test]
fn two_processes_at_once_adopt_once() {
    let machine = Machine::new();
    board(&machine.waylode(), &["a", "b"]);
    board(&machine.target(), &[]);
    let racer = || {
        use crate::procguard::LockedSpawn;
        std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "workbench::board_adoption::tests::a_racing_process_adopts",
            ])
            .env(RACER, machine.root.path())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn_locked()
            .unwrap()
    };
    let mut racers: Vec<_> = (0..4).map(|_| racer()).collect();
    for child in &mut racers {
        assert!(child.wait().unwrap().success());
    }
    assert_eq!(titles(&machine.target()), ["a", "b"]);
    assert_eq!(machine.backups(), 1, "{:?}", machine.files());
}

#[test]
fn a_crash_at_any_step_is_finished_by_the_next_start() {
    for new_board in [false, true] {
        for step in [Step::Copied, Step::Recorded, Step::Swapped] {
            let machine = Machine::new();
            board(&machine.waylode(), &["a"]);
            board(&machine.gitpulse(), &["other"]);
            if new_board {
                board(&machine.target(), &[]);
            }
            // A panic unwinds past the clean-up, as a killed process would.
            let crashed = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                adopt_with(&machine.target(), &machine.sources(), None, &|at| {
                    assert_ne!(at, step, "crash");
                    Ok(())
                })
            }));
            assert!(crashed.is_err());
            if step != Step::Swapped {
                assert!(machine.pending().is_err(), "{step:?}: no empty board");
            }
            machine.adopt().unwrap();
            assert_eq!(titles(&machine.target()), ["a"], "{step:?}");
            let record = read_record(&machine.dir()).unwrap().unwrap();
            assert_eq!(record.state, State::Adopted, "{step:?}");
            assert_eq!(record.source, Some(machine.waylode()), "{step:?}");
            assert_eq!(record.older.len(), 1, "{step:?}");
            assert!(leftovers(&machine.dir()).unwrap().is_empty(), "{step:?}");
        }
    }
}

/// An interrupted run that had not swapped, then a board someone filled.
#[test]
fn a_board_filled_after_an_interrupted_run_is_kept_as_its_own() {
    let machine = Machine::new();
    board(&machine.waylode(), &["old"]);
    let crashed = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        adopt_with(&machine.target(), &machine.sources(), None, &|at| {
            assert_ne!(at, Step::Recorded, "crash");
            Ok(())
        })
    }));
    assert!(crashed.is_err());
    board(&machine.target(), &["new"]);
    machine.adopt().unwrap();
    assert_eq!(titles(&machine.target()), ["new"]);
    assert!(notice(&machine.target()).unwrap().contains("(1 task)"));
}

#[test]
fn a_corrupt_older_board_is_an_error_and_never_an_empty_board() {
    let machine = Machine::new();
    fs::create_dir_all(machine.profile()).unwrap();
    fs::write(
        machine.waylode(),
        b"this is not a database, whatever it says",
    )
    .unwrap();
    board(&machine.gitpulse(), &["gitpulse"]);
    for answer in [machine.pending(), machine.adopt()] {
        let error = answer.unwrap_err();
        assert!(error.contains("could not be brought over"), "{error}");
        assert!(
            error.contains(&machine.waylode().display().to_string()),
            "{error}"
        );
    }
    assert!(!machine.target().exists());

    // Damage in a table that deciding what to adopt never reads.
    fs::remove_file(machine.waylode()).unwrap();
    board(&machine.waylode(), &["a"]);
    let (page, size): (usize, usize) = {
        let conn = Connection::open(machine.waylode()).unwrap();
        let one = |sql: &str| conn.query_row(sql, [], |row| row.get::<_, i64>(0)).unwrap();
        (
            one("SELECT rootpage FROM sqlite_schema WHERE name='work_requests'") as usize,
            one("PRAGMA page_size") as usize,
        )
    };
    let mut bytes = fs::read(machine.waylode()).unwrap();
    bytes[(page - 1) * size..page * size].fill(0xA5);
    fs::write(machine.waylode(), &bytes).unwrap();
    assert_eq!(inspect(&machine.waylode()).unwrap(), Held::Live);
    let error = machine.adopt().unwrap_err();
    assert!(error.contains("could not be brought over"), "{error}");
    assert!(!machine.target().exists());
    assert_eq!(fs::read(machine.waylode()).unwrap(), bytes);
    assert!(leftovers(&machine.dir()).unwrap().is_empty());
}

#[cfg(unix)]
#[test]
fn an_unreadable_older_board_is_an_error_and_never_an_empty_board() {
    use std::os::unix::fs::PermissionsExt;
    // SAFETY: geteuid has no preconditions and cannot fail.
    if unsafe { libc::geteuid() } == 0 {
        eprintln!("not run: root reads every file");
        return;
    }
    let machine = Machine::new();
    board(&machine.waylode(), &["a"]);
    fs::set_permissions(machine.waylode(), fs::Permissions::from_mode(0o000)).unwrap();
    for answer in [machine.pending(), machine.adopt()] {
        let error = answer.unwrap_err();
        assert!(error.contains("could not be brought over"), "{error}");
    }
    assert!(!machine.target().exists());
    fs::set_permissions(machine.waylode(), fs::Permissions::from_mode(0o600)).unwrap();
    machine.adopt().unwrap();
    assert_eq!(titles(&machine.target()), ["a"]);
}

#[test]
fn a_board_someone_emptied_later_stays_empty() {
    let machine = Machine::new();
    board(&machine.waylode(), &["a"]);
    machine.adopt().unwrap();
    let conn = Connection::open(machine.target()).unwrap();
    conn.execute_batch(
        "PRAGMA foreign_keys=OFF; DELETE FROM work_enhancement_queue;
         DELETE FROM work_item_repositories; DELETE FROM work_items;",
    )
    .unwrap();
    drop(conn);
    assert_eq!(held_by(&machine.target()).unwrap(), Held::Nothing);
    machine.adopt().unwrap();
    assert!(titles(&machine.target()).is_empty());

    // Nor after deleting the board itself, or a record nobody can read.
    fs::remove_file(machine.target()).unwrap();
    machine.adopt().unwrap();
    assert!(!machine.target().exists());
    fs::write(machine.dir().join(RECORD), b"{ damaged").unwrap();
    machine.adopt().unwrap();
    assert!(!machine.target().exists());
}

/// The check that the board is still empty is made while nothing else can
/// write to it, and a board that is open elsewhere is not replaced.
#[test]
fn a_new_board_open_in_another_process_is_not_replaced() {
    let machine = Machine::new();
    board(&machine.waylode(), &["a"]);
    board(&machine.target(), &[]);
    let other = Store::open(machine.target()).unwrap();
    other.ensure_local_repository().unwrap();
    let steps = AtomicUsize::new(0);
    let error = adopt_with(&machine.target(), &machine.sources(), None, &|_| {
        steps.fetch_add(1, Ordering::Relaxed);
        Ok(())
    })
    .unwrap_err();
    assert!(error.contains("could not be replaced"), "{error}");
    assert_eq!(
        steps.load(Ordering::Relaxed),
        2,
        "it got as far as the swap"
    );
    drop(other);
    machine.adopt().unwrap();
    assert_eq!(titles(&machine.target()), ["a"]);
}

/// The swap failed because an agent server had the new board open, and that
/// server then added a task.
#[test]
fn a_task_added_after_a_failed_swap_does_not_pass_for_the_adopted_board() {
    for crash in [false, true] {
        let machine = Machine::new();
        board(&machine.waylode(), &["old-1", "old-2"]);
        board(&machine.target(), &[]);
        if crash {
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                adopt_with(&machine.target(), &machine.sources(), None, &|at| {
                    assert_ne!(at, Step::Recorded, "crash");
                    Ok(())
                })
            }))
            .unwrap_err();
        }
        let server = Store::open(machine.target()).unwrap();
        server.ensure_local_repository().unwrap();
        machine.adopt().unwrap_err();
        add(&server, &["new"]);
        drop(server);

        machine.adopt().unwrap();
        assert_eq!(titles(&machine.target()), ["new"]);
        let record = read_record(&machine.dir()).unwrap().unwrap();
        assert_eq!(record.state, State::Kept);
        let said = notice(&machine.target()).unwrap();
        assert!(
            said.contains(&format!("{} (2 tasks)", machine.waylode().display())),
            "{said}"
        );
        // Doing what it says gives the older board.
        assert!(said.contains(&format!("move {} to", machine.dir().display())));
        fs::rename(machine.dir(), machine.root.path().join("away")).unwrap();
        machine.adopt().unwrap();
        assert_eq!(titles(&machine.target()), ["old-1", "old-2"]);
    }
}

#[test]
fn a_change_to_the_old_board_after_the_copy_is_said() {
    let machine = Machine::new();
    board(&machine.gitpulse(), &["a", "b"]);
    as_beta_1(&machine.gitpulse());
    machine.adopt().unwrap();
    // Work on the new board is no news about the old one.
    add(&Store::open(machine.target()).unwrap(), &["c"]);
    assert_eq!(notice(&machine.target()), None);

    let old = Connection::open(machine.gitpulse()).unwrap();
    old.execute_batch(
        "UPDATE work_items SET revision=2,body=json_set(body,'$.revision',2) WHERE id='a'",
    )
    .unwrap();
    let said = notice(&machine.target()).unwrap();
    assert!(said.contains("tasks were changed there"), "{said}");
    old.execute_batch(
        "INSERT INTO work_items(id,revision,body,primary_repository_id)
         SELECT 'late',1,json_set(body,'$.id','late','$.revision',1),primary_repository_id
         FROM work_items WHERE id='b'",
    )
    .unwrap();
    let said = notice(&machine.target()).unwrap();
    assert!(said.contains("1 task was added there"), "{said}");
    assert!(
        said.contains(&machine.gitpulse().display().to_string()),
        "{said}"
    );
    assert_eq!(titles(&machine.target()), ["a", "b", "c"]);
}

fn delete(path: &Path, id: &str) {
    let store = Store::open(path).unwrap();
    request(
        &store,
        "items.delete",
        json!({"request_id":format!("delete-{id}"),"id":id,"expected_revision":1}),
    );
}

#[test]
fn deleted_tasks_alone_do_not_keep_a_new_board() {
    let machine = Machine::new();
    board(&machine.waylode(), &["old"]);
    board(&machine.target(), &["tried"]);
    delete(&machine.target(), "tried");
    assert_eq!(held_by(&machine.target()).unwrap(), Held::OnlyDeleted);
    assert!(machine.pending().is_err());
    machine.adopt().unwrap();
    assert_eq!(titles(&machine.target()), ["old"]);
    let backup = machine
        .files()
        .into_iter()
        .find(|name| name.ends_with(".bak"))
        .unwrap();
    assert_eq!(titles(&machine.dir().join(backup)), ["tried"]);

    // After a completed adoption, deleting everything brings nothing back.
    delete(&machine.target(), "old");
    machine.adopt().unwrap();
    assert_eq!(held_by(&machine.target()).unwrap(), Held::OnlyDeleted);
    assert_eq!(machine.backups(), 1);

    // And an older board with nothing live either is no reason to swap.
    let machine = Machine::new();
    board(&machine.waylode(), &["old"]);
    delete(&machine.waylode(), "old");
    board(&machine.target(), &["tried"]);
    delete(&machine.target(), "tried");
    machine.pending().unwrap();
    machine.adopt().unwrap();
    assert_eq!(titles(&machine.target()), ["tried"]);
    assert_eq!(notice(&machine.target()), None);
}

/// A downgrade restores the newest `pre-schema` copy beside the board.
#[test]
fn copies_of_the_empty_board_go_aside_with_it() {
    let machine = Machine::new();
    board(&machine.waylode(), &["a"]);
    board(&machine.target(), &[]);
    let stale = machine.dir().join("workbench.sqlite.pre-schema-19.bak");
    fs::copy(machine.target(), &stale).unwrap();
    machine.adopt().unwrap();
    assert!(!stale.exists());
    let files = machine.files();
    let aside = |name: &&String| {
        name.starts_with("workbench.sqlite.before-adoption-")
            && name.ends_with(".pre-schema-19.bak")
    };
    assert_eq!(files.iter().filter(aside).count(), 1, "{files:?}");
}

/// `workspace export --profile-dir` and its siblings name a folder the app
/// never opens, so opening the app is no advice there.
#[test]
fn a_named_folder_in_the_old_layout_gets_advice_that_works() {
    let machine = Machine::new();
    board(&machine.waylode(), &["a"]);
    let said = settled_board_in(&machine.profile()).unwrap_err();
    assert!(!said.contains("Open the Waylode app"), "{said}");
    for path in [machine.waylode(), machine.target()] {
        assert!(said.contains(&path.display().to_string()), "{said}");
    }
    fs::create_dir_all(machine.dir()).unwrap();
    fs::rename(machine.waylode(), machine.target()).unwrap();
    let board = settled_board_in(&machine.profile()).unwrap();
    assert_eq!(titles(&board), ["a"]);
}

/// On Linux the folder above the state folder may not exist yet.
#[test]
fn the_folder_for_the_lock_is_made_first() {
    let root = tempfile::tempdir().unwrap();
    let old = root.path().join("GitPulse/workbench.sqlite");
    board(&old, &["a"]);
    let target = board_in(&root.path().join("state/waylode"));
    adopt(&target, &[old], Edition::Primary).unwrap();
    assert_eq!(titles(&target), ["a"]);
}

/// A person who goes on without the GitPulse profile is still told of its board.
#[test]
fn a_declined_board_is_left_and_named() {
    let machine = Machine::new();
    board(&machine.gitpulse(), &["a"]);
    let room = room_for(&machine.root.path().join("GitPulse"), &machine.profile());
    assert!(room >= fs::metadata(machine.gitpulse()).unwrap().len());
    adopt_with(
        &machine.target(),
        &machine.sources(),
        Some(Leave::Edition),
        &|_| Ok(()),
    )
    .unwrap();
    assert!(!machine.target().exists());
    machine.pending().unwrap();
    assert!(notice(&machine.target()).unwrap().contains("(1 task)"));
    assert_eq!(
        room_for(&machine.root.path().join("GitPulse"), &machine.profile()),
        0
    );
}

/// The path every opener asks for, end to end: the host brings the board over,
/// and a process that does not own the profile refuses until then.
#[test]
fn the_host_adopts_and_other_processes_wait_for_it() {
    use crate::test_support::env::{bind_env, env_serial};
    let serial = env_serial();
    let home = tempfile::tempdir().unwrap();
    let _env = bind_env(&serial)
        .set("HOME", home.path())
        .set("XDG_CONFIG_HOME", home.path().join(".config"));
    let earlier = earlier_boards();
    assert!(earlier.iter().all(|board| board.starts_with(home.path())));
    board(earlier.last().unwrap(), &["mine"]);
    let refused = crate::workbench::intake::default_profile_path().unwrap_err();
    assert!(refused.message.contains("Open the Waylode app once"));

    let host = crate::workbench::WorkbenchState::default();
    let listed = host.request("items.list", "{}").unwrap();
    assert!(listed.to_string().contains("mine"), "{listed}");
    let board = crate::workbench::intake::default_profile_path().unwrap();
    assert_eq!(titles(&board), ["mine"]);
}

/// While the copy runs a request says so at once, and a copy that failed is
/// tried again when the person asks for it, not at every request.
#[test]
fn a_request_during_the_copy_is_told_and_a_failed_copy_can_be_retried() {
    use crate::test_support::env::{bind_env, coverage_relaxed, env_serial};
    let serial = env_serial();
    let home = tempfile::tempdir().unwrap();
    let _env = bind_env(&serial)
        .set("HOME", home.path())
        .set("XDG_CONFIG_HOME", home.path().join(".config"));
    let old = earlier_boards().pop().unwrap();
    board(&old, &["mine"]);
    let good = fs::read(&old).unwrap();
    let profile = crate::path_layout::state_dir().unwrap();
    let running =
        crate::tool_config::MigrationLock::for_profile(&profile, Duration::from_secs(1)).unwrap();
    let host = crate::workbench::WorkbenchState::default();
    let list = || host.request("items.list", "{}");
    let asked = std::time::Instant::now();
    assert_eq!(list().unwrap_err().code, "board_adopting");
    assert!(asked.elapsed() < coverage_relaxed(Duration::from_secs(20)));
    fs::write(&old, b"not a database").unwrap();
    drop(running);
    let settled = || loop {
        match list() {
            Err(error) if error.code == "board_adopting" => {}
            answer => return answer,
        }
    };
    let failed = settled().unwrap_err();
    assert_eq!(failed.code, "board_not_adopted", "{}", failed.message);
    assert!(failed.message.contains("could not be brought over"));

    fs::write(&old, good).unwrap();
    assert_eq!(list().unwrap_err().code, "board_not_adopted");
    host.request("board.retry", "{}").unwrap();
    // A thread that cannot be started is a failure like any other.
    let refused = crate::workbench::intake::adopted_profile_path_on(None, &|_| {
        Err(std::io::Error::other("no thread"))
    })
    .unwrap_err();
    assert_eq!(refused.code, "board_not_adopted");
    assert!(refused.message.contains("no thread"));
    assert_eq!(list().unwrap_err().code, "board_not_adopted");
    host.request("board.retry", "{}").unwrap();
    assert!(settled().unwrap().to_string().contains("mine"));
}

/// Both editions used one board until December 19. Labs starts its own, and
/// says where the tasks from before are.
#[test]
fn labs_copies_nothing_and_says_where_the_shared_tasks_are() {
    let machine = Machine::new();
    board(&machine.waylode(), &["a", "b"]);
    let before = fs::read(machine.waylode()).unwrap();
    let labs = machine.profile().join("labs/workbench.sqlite");
    pending(&labs, &machine.sources(), Edition::Labs).unwrap();
    adopt(&labs, &machine.sources(), Edition::Labs).unwrap();
    assert!(!labs.exists(), "nothing is copied");
    let said = notice_in(&labs, Edition::Labs).unwrap();
    assert!(
        said.contains(&format!("{} (2 tasks)", machine.waylode().display())),
        "{said}"
    );
    assert!(said.contains("Open Waylode, not Labs"), "{said}");
    assert_eq!(fs::read(machine.waylode()).unwrap(), before);

    // Waylode itself still gets them.
    machine.adopt().unwrap();
    assert_eq!(titles(&machine.target()), ["a", "b"]);

    // Nobody without shared tasks is told anything.
    let machine = Machine::new();
    board(&machine.waylode(), &[]);
    let labs = machine.profile().join("labs/workbench.sqlite");
    adopt(&labs, &machine.sources(), Edition::Labs).unwrap();
    assert_eq!(notice_in(&labs, Edition::Labs), None);
}

/// The profile migration of a development build copied the GitPulse board; then
/// the tasks were deleted in Waylode.
#[test]
fn tasks_deleted_in_the_newer_board_do_not_come_back_from_the_older_one() {
    let machine = Machine::new();
    board(&machine.gitpulse(), &["a", "b"]);
    fs::create_dir_all(machine.profile()).unwrap();
    fs::copy(machine.gitpulse(), machine.waylode()).unwrap();
    delete(&machine.waylode(), "a");
    delete(&machine.waylode(), "b");
    assert_eq!(inspect(&machine.waylode()).unwrap(), Held::OnlyDeleted);
    machine.adopt().unwrap();
    assert_eq!(held_by(&machine.target()).unwrap(), Held::OnlyDeleted);
    let record = read_record(&machine.dir()).unwrap().unwrap();
    assert_eq!(record.source, Some(machine.waylode()));
    assert_eq!(notice(&machine.target()), None);

    // The same when the board already in place is the one that knows.
    let machine = Machine::new();
    board(&machine.gitpulse(), &["a"]);
    fs::create_dir_all(machine.dir()).unwrap();
    fs::copy(machine.gitpulse(), machine.target()).unwrap();
    delete(&machine.target(), "a");
    machine.pending().unwrap();
    machine.adopt().unwrap();
    assert_eq!(held_by(&machine.target()).unwrap(), Held::OnlyDeleted);

    // One the newer board never saw is not lost in silence: its board is named.
    let machine = Machine::new();
    board(&machine.gitpulse(), &["a"]);
    fs::create_dir_all(machine.profile()).unwrap();
    fs::copy(machine.gitpulse(), machine.waylode()).unwrap();
    delete(&machine.waylode(), "a");
    add(&Store::open(machine.gitpulse()).unwrap(), &["c"]);
    machine.adopt().unwrap();
    assert_eq!(held_by(&machine.target()).unwrap(), Held::OnlyDeleted);
    let said = notice(&machine.target()).expect("the older board is named");
    assert!(
        said.contains(&machine.gitpulse().display().to_string()),
        "{said}"
    );

    // A task changed in the older board after that copy is not the deleted one.
    let machine = Machine::new();
    board(&machine.gitpulse(), &["a"]);
    fs::create_dir_all(machine.profile()).unwrap();
    fs::copy(machine.gitpulse(), machine.waylode()).unwrap();
    delete(&machine.waylode(), "a");
    Connection::open(machine.gitpulse())
        .unwrap()
        .execute_batch("UPDATE work_items SET revision=9,body=json_set(body,'$.revision',9)")
        .unwrap();
    machine.adopt().unwrap();
    assert_eq!(held_by(&machine.target()).unwrap(), Held::Live);
}

/// An agent that is told nothing but "try again" does so forever.
#[test]
fn a_waiting_process_is_told_what_it_waits_for() {
    let machine = Machine::new();
    board(&machine.waylode(), &["a"]);
    let said = || machine.pending().unwrap_err();
    assert!(said().contains("Open the Waylode app once"), "{}", said());

    let copying =
        crate::tool_config::MigrationLock::for_profile(&machine.profile(), BUSY_WAIT).unwrap();
    assert!(said().contains("is bringing over"), "{}", said());
    assert!(!said().contains("Open the Waylode app"), "{}", said());
    drop(copying);

    board(&machine.target(), &[]);
    let other = Store::open(machine.target()).unwrap();
    other.ensure_local_repository().unwrap();
    let why = machine.adopt().unwrap_err();
    assert!(said().contains("does not help"), "{}", said());
    assert!(said().contains(&why), "{}", said());
    assert!(!said().contains("app once"), "{}", said());
    drop(other);
    machine.adopt().unwrap();
    machine.pending().unwrap();
    assert!(!machine.files().iter().any(|name| name == FAILURE));
}

#[test]
fn an_empty_waylode_board_does_not_undo_the_decline() {
    for tasks in [&[][..], &["gone"][..]] {
        let machine = Machine::new();
        board(&machine.gitpulse(), &["declined"]);
        board(&machine.waylode(), tasks);
        for id in tasks {
            delete(&machine.waylode(), id);
        }
        decline(
            &machine.target(),
            &machine.sources(),
            Some(&machine.gitpulse()),
        )
        .unwrap();
        machine.adopt().unwrap();
        assert!(!machine.target().exists());
    }
    // One with tasks is still brought over, and only that one.
    let machine = Machine::new();
    board(&machine.gitpulse(), &["declined"]);
    board(&machine.waylode(), &["mine"]);
    decline(
        &machine.target(),
        &machine.sources(),
        Some(&machine.gitpulse()),
    )
    .unwrap();
    machine.adopt().unwrap();
    assert_eq!(titles(&machine.target()), ["mine"]);
}

/// Choosing to go on without the old profile and then, after a crash, to bring
/// it over: the later choice counts.
#[test]
fn a_decline_can_be_taken_back_and_a_finished_decision_cannot() {
    let machine = Machine::new();
    board(&machine.gitpulse(), &["wanted"]);
    let decline = || {
        decline(
            &machine.target(),
            &machine.sources(),
            Some(&machine.gitpulse()),
        )
        .unwrap();
    };
    decline();
    machine.adopt().unwrap();
    assert!(!machine.target().exists(), "declined until taken back");
    take_back_decline(&machine.target()).unwrap();
    machine.adopt().unwrap();
    assert_eq!(titles(&machine.target()), ["wanted"]);

    // Adopted, then emptied: neither answer changes that any more.
    let adopted = read_record(&machine.dir()).unwrap();
    delete(&machine.target(), "wanted");
    decline();
    take_back_decline(&machine.target()).unwrap();
    assert_eq!(read_record(&machine.dir()).unwrap(), adopted);

    // Nor does one with a board of its own, or a record that cannot be read.
    let machine = Machine::new();
    board(&machine.gitpulse(), &["theirs"]);
    board(&machine.target(), &["mine"]);
    machine.adopt().unwrap();
    take_back_decline(&machine.target()).unwrap();
    assert!(decided(&machine.dir()).unwrap());
    fs::write(machine.dir().join(RECORD), "not json").unwrap();
    take_back_decline(&machine.target()).unwrap();
    assert!(decided(&machine.dir()).unwrap());

    take_back_decline(&Machine::new().target()).unwrap();
}
