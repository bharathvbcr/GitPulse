// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

use super::*;
use crate::engine::best_of_n::{BestOfNCandidateSpec, BestOfNCoordinator, CandidateStatus};
use crate::engine::{agent_bus, worktree};
use crate::insights::claims;
use crate::ledger::{self, bindings};
use crate::test_support::{git_in, git_stdout, repo_with_worktrees, trust_repo};
use std::cell::RefCell;
use tempfile::TempDir;

struct Fixture {
    _main: TempDir,
    parent: TempDir,
    repo: String,
    /// `wt-00`, `wt-01`, .. beside each other.
    worktrees: Vec<String>,
}

impl Fixture {
    fn new(linked: usize) -> Self {
        let (main, parent, paths) = repo_with_worktrees(linked);
        trust_repo(main.path());
        let repo = text_of(&canonicalize_plain(main.path()).unwrap()).unwrap();
        Self {
            _main: main,
            parent,
            repo,
            worktrees: paths.iter().map(|p| text_of(p).unwrap()).collect(),
        }
    }

    /// `name` beside the worktrees, in the canonical spelling.
    fn beside(&self, name: &str) -> String {
        let parent = canonicalize_plain(self.parent.path()).unwrap();
        text_of(&parent.join(name)).unwrap()
    }

    fn listed(&self) -> Vec<String> {
        worktree::read_worktree_entries(Path::new(&self.repo))
            .unwrap()
            .into_iter()
            .map(|entry| entry.path)
            .collect()
    }
}

fn anyone() -> Asked<'static, ()> {
    Asked {
        in_use: &|_| Ok(()),
        judge: &|_, _| Ok(()),
        terminals: &|_| Ok(()),
    }
}

/// Fails the test if anything is asked: the refusal comes before that.
fn nobody() -> Asked<'static, ()> {
    Asked {
        in_use: &|_| panic!("asked who works there"),
        judge: &|_, _| panic!("asked the gate"),
        terminals: &|_| panic!("moved the tabs"),
    }
}

fn move_it(repo: &str, from: &str, to: &str) -> Relocation {
    let (_, done) = move_worktree_with(repo, from, to, &anyone()).expect("the move");
    assert!(done.not_followed.is_empty(), "{:?}", done.not_followed);
    done
}

#[test]
fn the_gate_reads_the_line_git_runs() {
    let moving = move_worktree_argv("/w/a", "/w/b");
    assert!(moving.vouched());
    assert_eq!(
        &*moving.line(),
        &["git", "worktree", "move", "/w/a", "/w/b"]
    );
    let all = repair_worktree_argv(&[]);
    assert!(all.vouched());
    assert_eq!(&*all.line(), &["git", "worktree", "repair"]);
    let one = repair_worktree_argv(&["/w/a".to_owned()]);
    assert_eq!(&*one.line(), &["git", "worktree", "repair", "/w/a"]);
}

#[test]
fn a_path_is_carried_only_when_it_is_the_worktree_or_inside_it() {
    let moved = Relocated {
        from: vec![
            PathBuf::from("/w/linked-a"),
            PathBuf::from("/real/linked-a"),
        ],
        to: PathBuf::from("/new/place"),
    };
    for (old, new) in [
        ("/w/linked-a", "/new/place"),
        ("/w/linked-a/src", "/new/place/src"),
        ("/real/linked-a/src", "/new/place/src"),
    ] {
        let mut path = old.to_owned();
        assert!(moved.carry(&mut path), "{old}");
        assert_eq!(Path::new(&path), Path::new(new));
    }
    for other in ["/w/linked-ab", "/w/linked", "/w", "src", ""] {
        let mut path = other.to_owned();
        assert!(!moved.carry(&mut path), "{other}");
        assert_eq!(path, other);
    }
}

#[test]
fn a_move_takes_the_worktree_and_its_uncommitted_work() {
    let at = Fixture::new(2);
    std::fs::write(Path::new(&at.worktrees[0]).join("draft.txt"), "draft").unwrap();
    let to = at.beside("elsewhere");
    let done = move_it(&at.repo, &at.worktrees[0], &to);
    assert_eq!(
        done.moved,
        [Place {
            from: at.worktrees[0].clone(),
            to: to.clone(),
        }]
    );
    assert!(!Path::new(&at.worktrees[0]).exists());
    assert_eq!(
        git_stdout(Path::new(&to), &["status", "--porcelain"]).trim(),
        "?? draft.txt"
    );
    let listed = at.listed();
    assert!(listed.contains(&to) && listed.contains(&at.worktrees[1]));
    assert!(!listed.contains(&at.worktrees[0]));
}

/// The tab a person clicks in may be the worktree itself.
#[test]
fn a_worktree_can_be_moved_from_its_own_tab() {
    let at = Fixture::new(1);
    let to = at.beside("elsewhere");
    let seen = RefCell::new(String::new());
    let asked = Asked {
        judge: &|repo, _| {
            *seen.borrow_mut() = repo.to_owned();
            Ok(())
        },
        ..anyone()
    };
    move_worktree_with(&at.worktrees[0], &at.worktrees[0], &to, &asked).expect("the move");
    assert_eq!(*seen.borrow(), at.repo, "judged where git runs");
    assert!(at.listed().contains(&to));
}

#[test]
fn what_agents_claimed_follows_the_worktree() {
    let at = Fixture::new(2);
    for (agent, place) in [("mover", &at.worktrees[0]), ("neighbour", &at.worktrees[1])] {
        agent_bus::register_or_update_lane(
            &at.repo,
            agent,
            "agent/branch",
            Some(place.as_str()),
            &[],
            &["src/lib.rs".to_owned()],
            &[],
        )
        .expect("a claim");
        claims::record_observed(
            Path::new(place),
            agent,
            "src/lib.rs",
            place,
            ledger::ids::now_millis(),
        )
        .expect("a file claim");
    }
    let to = at.beside("elsewhere");
    move_it(&at.repo, &at.worktrees[0], &to);

    let now = ledger::ids::now_millis();
    let mut lanes: Vec<(String, Option<String>)> = agent_bus::list_live_lanes_at(&at.repo, now)
        .unwrap()
        .into_iter()
        .map(|lane| {
            let place = lane.worktree_path.map(|path| plain_path_text(&path));
            (lane.agent_id, place)
        })
        .collect();
    lanes.sort();
    assert_eq!(
        lanes,
        [
            ("mover".to_owned(), Some(to.clone())),
            ("neighbour".to_owned(), Some(at.worktrees[1].clone())),
        ]
    );
    let rows = claims::read_for_worktree(Path::new(&at.repo), now)
        .unwrap()
        .rows;
    let held = |place: &str| {
        rows.iter()
            .filter(|row| plain_path_text(&row.worktree) == place)
            .filter_map(|row| row.session_id.clone())
            .collect::<Vec<_>>()
    };
    assert_eq!(held(&to), ["mover"]);
    assert_eq!(held(&at.worktrees[1]), ["neighbour"]);
}

/// The task a worktree is bound to decides what may be changed in it, and what
/// has been read of its transcripts decides what is recorded twice.
#[test]
fn its_task_and_what_the_ledger_read_follow_the_worktree() {
    let at = Fixture::new(1);
    let (from, to) = (&at.worktrees[0], at.beside("elsewhere"));
    bindings::bind(&at.repo, from, "TASK-7").expect("bound");
    ledger::advance_transcripts(
        &at.repo,
        from,
        vec![ledger::TranscriptAdvance {
            file_key: "transcript".to_owned(),
            from: None,
            to: 42,
            fingerprint: None,
            parser_state: None,
            drafts: Vec::new(),
        }],
    )
    .expect("read so far");
    move_it(&at.repo, from, &to);

    assert_eq!(
        bindings::resolve(&at.repo, &to).unwrap().as_deref(),
        Some("TASK-7")
    );
    assert_eq!(
        ledger::transcript_progress(&at.repo, &to).unwrap().offsets["transcript"],
        42
    );
    // A worktree made at the old place is a new one.
    git_in(
        Path::new(&at.repo),
        &["worktree", "add", "-q", "-b", "later", from],
    );
    trust_repo(Path::new(from));
    assert_eq!(bindings::resolve(&at.repo, from).unwrap(), None);
    assert!(ledger::transcript_progress(&at.repo, from)
        .unwrap()
        .offsets
        .is_empty());
}

#[test]
fn a_race_finds_its_lane_at_the_new_place() {
    let at = Fixture::new(0);
    let lane = |provider: &str| BestOfNCandidateSpec {
        label: provider.to_owned(),
        provider: provider.to_owned(),
        model: None,
    };
    let race = BestOfNCoordinator::new()
        .create_race(&at.repo, "Race", "Change it", &[lane("a"), lane("b")], None)
        .expect("a race");
    let from = race.candidates[0].worktree_path.clone();
    let to = at.beside("elsewhere");
    move_it(&at.repo, &from, &to);

    let kept = shared_coordinator().get_race(&race.id).unwrap();
    let recorded = BestOfNCoordinator::read_recorded(&at.repo)
        .unwrap()
        .get_race(&race.id)
        .unwrap();
    for race_now in [kept, recorded] {
        assert_eq!(race_now.candidates[0].worktree_path, to);
        assert_ne!(race_now.candidates[0].status, CandidateStatus::Failed);
        assert_eq!(
            race_now.candidates[1].worktree_path,
            race.candidates[1].worktree_path
        );
    }
}

/// An index that names another folder answers with paths that are not there.
#[test]
fn the_code_index_names_the_new_place() {
    let at = Fixture::new(1);
    let index = |place: &str| Path::new(place).join(".devcouncil/codeintel/devmap.sqlite");
    let old = index(&at.worktrees[0]);
    std::fs::create_dir_all(old.parent().unwrap()).unwrap();
    drop(devmap_store::Store::open(&old).unwrap());
    let conn = rusqlite::Connection::open(&old).unwrap();
    conn.execute(
        "INSERT INTO generations (id, created_at, head_sha, analysis_json, repo_root)
         VALUES (1, 1700000000.0, '1111111111111111111111111111111111111111', '{}', ?1)",
        [&at.worktrees[0]],
    )
    .unwrap();
    conn.execute(
        "UPDATE pending_state SET repo_root = ?1 WHERE singleton = 1",
        [&at.worktrees[0]],
    )
    .unwrap();
    drop(conn);
    let to = at.beside("elsewhere");
    move_it(&at.repo, &at.worktrees[0], &to);
    let conn = rusqlite::Connection::open(index(&to)).unwrap();
    for table in ["generations", "pending_state"] {
        let root: String = conn
            .query_row(&format!("SELECT repo_root FROM {table}"), [], |r| r.get(0))
            .unwrap();
        assert_eq!(plain_path_text(&root), to, "{table}");
    }
}

/// Who works there, then the gate, then git, with nobody else changing the
/// repository in between.
#[test]
fn the_last_questions_are_asked_under_the_repositorys_lock() {
    let at = Fixture::new(1);
    let to = at.beside("elsewhere");
    let asked = RefCell::new(Vec::new());
    let locked = || {
        let repo = PathBuf::from(&at.repo);
        std::thread::spawn(move || repo_mutation_lock(&repo).try_lock().is_err())
            .join()
            .unwrap()
    };
    move_worktree_with(
        &at.repo,
        &at.worktrees[0],
        &to,
        &Asked {
            in_use: &|path| {
                asked
                    .borrow_mut()
                    .push(("in use", path.to_owned(), locked()));
                Ok(())
            },
            judge: &|repo, _| {
                asked.borrow_mut().push(("gate", repo.to_owned(), locked()));
                Ok(())
            },
            terminals: &|_| Ok(()),
        },
    )
    .expect("the move");
    assert_eq!(
        *asked.borrow(),
        [
            ("in use", at.worktrees[0].clone(), true),
            ("gate", at.repo.clone(), true),
        ]
    );
}

#[test]
fn a_refusal_leaves_the_worktree_and_its_records() {
    let at = Fixture::new(1);
    let (from, to) = (&at.worktrees[0], at.beside("elsewhere"));
    bindings::bind(&at.repo, from, "TASK-7").expect("bound");
    let busy = Asked {
        in_use: &|_| Err("somebody works there".to_owned()),
        judge: &|_, _| panic!("asked the gate"),
        terminals: &|_| panic!("moved the tabs"),
    };
    let refused = Asked {
        in_use: &|_| Ok(()),
        judge: &|_, _| Err::<(), _>("the gate says no".to_owned()),
        terminals: &|_| panic!("moved the tabs"),
    };
    for (asked, why) in [
        (&busy, "somebody works there"),
        (&refused, "the gate says no"),
    ] {
        let error = move_worktree_with(&at.repo, from, &to, asked).expect_err(why);
        assert_eq!(error.message(), why);
        assert!(Path::new(from).is_dir() && !Path::new(&to).exists());
        assert!(at.listed().contains(from));
        assert_eq!(
            bindings::resolve(&at.repo, from).unwrap().as_deref(),
            Some("TASK-7")
        );
    }
}

/// The commands a person allowed in a worktree are in a file in its folder, which
/// goes along. Another worktree at the old place starts without them.
#[test]
fn what_was_allowed_goes_with_the_worktree_and_stays_with_nobody_else() {
    use crate::grants::capability::{check_grant_match, create_grant, CreateGrantRequest};
    let at = Fixture::new(1);
    let old = &at.worktrees[0];
    let request = CreateGrantRequest {
        ttl_secs: 600,
        path_globs: Vec::new(),
        argv_prefixes: vec!["make check".to_owned()],
        reason: "for this worktree".to_owned(),
        granted_by: None,
    };
    create_grant(old, request).unwrap();
    let allowed = |folder: &str| check_grant_match(folder, "make check", None).unwrap();
    assert!(allowed(old).is_some());

    let to = at.beside("elsewhere");
    move_it(&at.repo, old, &to);
    assert!(allowed(&to).is_some(), "the file did not arrive");

    git_in(
        Path::new(&at.repo),
        &["worktree", "add", "-q", "--detach", old],
    );
    assert!(allowed(old).is_none());
}

/// An approval belongs to the repository and covers each worktree it lists,
/// moved or not. The move changes nothing about it: whatever else comes to the
/// old place has none, also when the approval was given there.
#[test]
fn an_approval_is_the_repositorys_wherever_its_worktrees_are() {
    use crate::repository_trust::require;
    let at = Fixture::new(1);
    let old = &at.worktrees[0];
    let place = Path::new(old);
    trust_repo(place);
    let to = at.beside("elsewhere");
    move_it(&at.repo, old, &to);
    assert!(require(Path::new(&to)).is_ok());

    // A folder that says it is that worktree, with the link of the moved one.
    std::fs::create_dir(place).unwrap();
    std::fs::copy(Path::new(&to).join(".git"), place.join(".git")).unwrap();
    assert!(require(place).is_err());
    assert!(require(Path::new(&to)).is_ok());
    std::fs::remove_dir_all(place).unwrap();

    // Another repository. `git_in` would approve what it makes with `init`.
    std::fs::create_dir(place).unwrap();
    git_stdout(place, &["init", "-q"]);
    assert!(require(place).is_err());
    std::fs::remove_dir_all(place).unwrap();

    // Another worktree of the approved repository is covered like all of them.
    git_in(
        Path::new(&at.repo),
        &["worktree", "add", "-q", "--detach", old],
    );
    assert!(require(place).is_ok());
}

#[test]
fn a_worktree_of_a_campaign_that_is_not_finished_stays() {
    use crate::campaigns::dag::old_campaign_dir;
    {
        let at = Fixture::new(1);
        let old = &at.worktrees[0];
        let common = crate::engine::git_cli::resolve_git_common_dir(Path::new(&at.repo)).unwrap();
        let repo_id = crate::repo_records_store::resolve_repo_id_for_write(&common).unwrap();
        let db = crate::repo_records_store::db_path().unwrap();
        let conn = crate::repo_records_store::open_db(&db).unwrap();
        let record = |landed: bool| {
            let step = serde_json::json!({"status": "passed", "worktree_path": old});
            let dag = serde_json::json!({"id": "c-1", "title": "Port", "nodes": [step]});
            serde_json::json!({"dag": dag, "landed": landed}).to_string()
        };
        crate::repo_records_store::put_campaign(&conn, &repo_id, "c-1", &record(false), 1).unwrap();
        let to = at.beside("elsewhere");
        let error = move_worktree_with(&at.repo, old, &to, &nobody())
            .unwrap_err()
            .into_message();
        assert!(error.contains("\"Port\""), "{error}");
        assert!(Path::new(old).is_dir() && !Path::new(&to).exists());

        crate::repo_records_store::put_campaign(&conn, &repo_id, "c-1", &record(true), 2).unwrap();
        let (_, done) = move_worktree_with(&at.repo, old, &to, &anyone()).unwrap();
        assert_eq!(done.not_followed.len(), 1, "{:?}", done.not_followed);
        assert!(done.not_followed[0].what.contains("\"Port\""));
    }
    {
        let at = Fixture::new(1);
        let dir = old_campaign_dir(Path::new(&at.repo)).unwrap();
        it_stays_until_the_campaign_is_over(&at, &dir);
    }
}

fn it_stays_until_the_campaign_is_over(at: &Fixture, dir: &Path) {
    let old = &at.worktrees[0];
    std::fs::create_dir_all(dir).unwrap();
    let record = |landed: bool| {
        let step = serde_json::json!({"status": "passed", "worktree_path": old});
        let dag = serde_json::json!({"id": "c-1", "title": "Port", "nodes": [step]});
        serde_json::json!({"dag": dag, "landed": landed}).to_string()
    };
    std::fs::write(dir.join("c-1.json"), record(false)).unwrap();
    let to = at.beside("elsewhere");
    let error = move_worktree_with(&at.repo, old, &to, &nobody())
        .unwrap_err()
        .into_message();
    assert!(error.contains("\"Port\""), "{error}");
    assert!(Path::new(old).is_dir() && !Path::new(&to).exists());

    std::fs::write(dir.join("c-1.json"), record(true)).unwrap();
    let (_, done) = move_worktree_with(&at.repo, old, &to, &anyone()).unwrap();
    assert_eq!(done.not_followed.len(), 1, "{:?}", done.not_followed);
    assert!(done.not_followed[0].what.contains("\"Port\""));
}

#[test]
fn a_locked_worktree_stays_and_git_says_why() {
    let at = Fixture::new(1);
    let (from, to) = (&at.worktrees[0], at.beside("elsewhere"));
    git_in(Path::new(&at.repo), &["worktree", "lock", from]);
    let error = move_worktree_with(&at.repo, from, &to, &anyone())
        .expect_err("locked")
        .into_message();
    assert!(
        error.contains("left as it is") && error.contains("locked"),
        "{error}"
    );
    assert!(Path::new(from).is_dir() && !Path::new(&to).exists());
}

/// Git would move it into the folder, beside what is in it.
#[test]
fn a_worktree_only_moves_to_a_place_that_is_free() {
    let at = Fixture::new(2);
    let empty = at.beside("empty");
    std::fs::create_dir(&empty).unwrap();
    let inside = text_of(&Path::new(&at.worktrees[0]).join("inner")).unwrap();
    let git_dir = text_of(&Path::new(&at.repo).join(".git").join("wt")).unwrap();
    for (to, why) in [
        (empty, "already something"),
        (at.worktrees[1].clone(), "already something"),
        (inside, "into itself"),
        (at.beside("not/there"), "does not exist"),
        (git_dir, "inside a git directory"),
    ] {
        let error = move_worktree_with(&at.repo, &at.worktrees[0], &to, &nobody())
            .expect_err(why)
            .into_message();
        assert!(error.contains(why), "{to}: {error}");
        assert!(Path::new(&at.worktrees[0]).join("seed.txt").is_file());
    }
}

#[test]
fn the_main_checkout_and_malformed_paths_are_refused_first() {
    let at = Fixture::new(1);
    let to = at.beside("elsewhere");
    let error = move_worktree_with(&at.repo, &at.repo, &to, &nobody())
        .expect_err("the main checkout")
        .into_message();
    assert!(error.contains("primary checkout"), "{error}");
    for bad in [
        "",
        "relative/path",
        "-flag",
        "--force",
        "/tmp/bad\0path",
        "/w/../x",
    ] {
        assert!(move_worktree_with(&at.repo, bad, &to, &nobody()).is_err());
        assert!(move_worktree_with(&at.repo, &at.worktrees[0], bad, &nobody()).is_err());
        let moved = MovedByHand {
            recorded: at.worktrees[0].clone(),
            now_at: bad.to_owned(),
        };
        assert!(repair_worktrees_with(&at.repo, Some(&moved), &[], &nobody()).is_err());
    }
}

/// The folder is where the person asked for it. What did not follow is said,
/// not a reason to call the move failed.
#[test]
fn a_record_that_cannot_follow_is_named() {
    let at = Fixture::new(1);
    let to = at.beside("elsewhere");
    let asked = Asked {
        terminals: &|_| Err("the disk is full".to_owned()),
        ..anyone()
    };
    let (_, done) = move_worktree_with(&at.repo, &at.worktrees[0], &to, &asked).expect("the move");
    assert_eq!(
        done.not_followed,
        [NotFollowed {
            what: "its terminal tabs".to_owned(),
            why: "the disk is full".to_owned(),
        }]
    );
    assert!(Path::new(&to).is_dir());
}

fn by_hand(at: &Fixture, to: &str) -> MovedByHand {
    std::fs::rename(&at.worktrees[0], to).expect("moved by hand");
    MovedByHand {
        recorded: at.worktrees[0].clone(),
        now_at: to.to_owned(),
    }
}

#[test]
fn a_worktree_moved_by_hand_is_recorded_again_with_its_task() {
    let at = Fixture::new(2);
    bindings::bind(&at.repo, &at.worktrees[0], "TASK-7").expect("bound");
    let moved = by_hand(&at, &at.beside("by-hand"));
    let (_, done) =
        repair_worktrees_with(&at.repo, Some(&moved), &[], &anyone()).expect("the repair");
    assert!(done.not_followed.is_empty(), "{:?}", done.not_followed);
    assert_eq!(
        done.moved,
        [Place {
            from: moved.recorded.clone(),
            to: moved.now_at.clone(),
        }]
    );
    assert!(at.listed().contains(&moved.now_at));
    git_in(Path::new(&moved.now_at), &["status"]);
    assert_eq!(
        bindings::resolve(&at.repo, &moved.now_at)
            .unwrap()
            .as_deref(),
        Some("TASK-7")
    );
    // With every link in order there is nothing to do, and nothing moves.
    let (_, again) = repair_worktrees_with(&at.repo, None, &[], &anyone()).expect("a repair");
    assert_eq!(again, Relocation::default());
}

/// One worktree, moved again and again: by the app, then by hand, then repaired.
#[test]
fn a_worktree_that_moved_before_is_followed_to_where_it_ends_up() {
    let at = Fixture::new(1);
    bindings::bind(&at.repo, &at.worktrees[0], "TASK-7").expect("bound");
    let mut current = at.worktrees[0].clone();
    for n in 1..=5 {
        // In the spelling a person has it in, which may go through a link.
        let next = at.parent.path().join(format!("again-{n}"));
        let next = next.to_str().unwrap().to_owned();
        move_it(&at.repo, &current, &next);
        assert!(!Path::new(&current).exists() && Path::new(&next).is_dir());
        current = next;
    }
    let last = at.beside("by-hand");
    std::fs::rename(&current, &last).expect("moved by hand");
    let moved = MovedByHand {
        recorded: current,
        now_at: last.clone(),
    };
    repair_worktrees_with(&at.repo, Some(&moved), &[], &anyone()).expect("the repair");
    for _ in 0..5 {
        let (_, again) = repair_worktrees_with(&at.repo, None, &[], &anyone()).expect("a repair");
        assert_eq!(again, Relocation::default());
    }
    let shown = worktree::list_worktrees(&at.repo).expect("the list the app shows");
    assert_eq!(shown.len(), 2);
    assert!(shown
        .iter()
        .any(|entry| lane_identity(Path::new(&entry.path)) == lane_identity(Path::new(&last))));
    assert_eq!(
        bindings::resolve(&at.repo, &last).unwrap().as_deref(),
        Some("TASK-7")
    );
}

#[test]
fn only_the_folder_that_was_there_is_recorded_as_moved() {
    let at = Fixture::new(2);
    let plain = at.beside("plain");
    std::fs::create_dir(&plain).unwrap();
    let still = MovedByHand {
        recorded: at.worktrees[1].clone(),
        now_at: plain.clone(),
    };
    let moved = by_hand(&at, &at.beside("by-hand"));
    for (given, why) in [
        (still, "is still at"),
        (
            MovedByHand {
                now_at: at.worktrees[1].clone(),
                ..moved.clone()
            },
            "another one of this repository",
        ),
        (
            MovedByHand {
                now_at: plain,
                ..moved.clone()
            },
            "is missing",
        ),
        (
            MovedByHand {
                recorded: at.beside("never"),
                ..moved.clone()
            },
            "no worktree recorded",
        ),
    ] {
        let error = repair_worktrees_with(&at.repo, Some(&given), &[], &nobody())
            .expect_err(why)
            .into_message();
        assert!(error.contains(why), "{error}");
    }
}

/// Its record has the same name.
#[test]
fn a_worktree_that_is_somebody_elses_is_not_recorded_as_ours() {
    let (at, other) = (Fixture::new(1), Fixture::new(1));
    let recorded = at.worktrees[0].clone();
    std::fs::rename(&recorded, at.beside("elsewhere")).unwrap();
    let theirs = MovedByHand {
        recorded,
        now_at: other.worktrees[0].clone(),
    };
    let error = repair_worktrees_with(&at.repo, Some(&theirs), &[], &nobody())
        .unwrap_err()
        .into_message();
    assert!(error.contains("another repository"), "{error}");
}

#[test]
fn a_setting_that_still_names_the_old_folder_is_named() {
    let moved = Relocated {
        from: vec![PathBuf::from("/w/a")],
        to: PathBuf::from("/w/b"),
    };
    let roots = ["/w/a", "/w/a/out", "/w/ab", "/w", "~/w/a"].map(str::to_owned);
    let named: Vec<String> = writable_there(&roots, &moved)
        .into_iter()
        .map(|left| left.what)
        .collect();
    assert_eq!(named.len(), 2, "{named:?}");
    assert!(named[0].ends_with(" /w/a") && named[1].ends_with(" /w/a/out"));
}

#[test]
fn a_folder_that_would_get_a_git_file_is_named_before() {
    let at = Fixture::new(1);
    let link = Path::new(&at.worktrees[0]).join(".git");
    std::fs::remove_file(&link).unwrap();
    let named = preview_repair(&at.repo).unwrap().gets_git_file;
    assert_eq!(named, [at.worktrees[0].clone()]);
    let error = repair_worktrees_with(&at.repo, None, &[], &nobody())
        .expect_err("nobody was told")
        .into_message();
    assert!(error.contains(&at.worktrees[0]), "{error}");
    assert!(!link.exists());
    repair_worktrees_with(&at.repo, None, &named, &anyone()).expect("the repair");
    assert!(link.is_file());
    assert_eq!(preview_repair(&at.repo).unwrap(), RepairPreview::default());
}

/// A repository without a linked worktree has nothing recorded, which is no
/// error.
#[test]
fn a_repair_without_worktrees_has_nothing_to_name() {
    let at = Fixture::new(0);
    assert_eq!(preview_repair(&at.repo).unwrap(), RepairPreview::default());
    repair_worktrees_with(&at.repo, None, &[], &anyone()).expect("a repair");
}

/// Without a path git would make the submodule's own link absolute.
#[test]
fn a_repair_leaves_the_link_of_a_submodule_alone() {
    let at = Fixture::new(0);
    let outer = TempDir::new().unwrap();
    git_in(outer.path(), &["init", "-q"]);
    git_in(
        outer.path(),
        &[
            "-c",
            "protocol.file.allow=always",
            "submodule",
            "add",
            "-q",
            &at.repo,
            "sub",
        ],
    );
    let sub = canonicalize_plain(&outer.path().join("sub")).unwrap();
    trust_repo(&sub);
    let repo = text_of(&sub).unwrap();
    let link = std::fs::read_to_string(sub.join(".git")).unwrap();
    assert!(link.starts_with("gitdir: .."), "{link}");
    assert!(preview_repair(&repo).unwrap().link_gets_absolute);

    let lane = at.beside("lane");
    git_in(&sub, &["worktree", "add", "-q", "--detach", &lane]);
    assert_eq!(preview_repair(&repo).unwrap(), RepairPreview::default());
    let line = RefCell::new(Vec::new());
    let asked = Asked {
        judge: &|_, argv| {
            *line.borrow_mut() = argv.full().iter().map(|word| (*word).to_owned()).collect();
            Ok(())
        },
        ..anyone()
    };
    repair_worktrees_with(&repo, None, &[], &asked).expect("a repair");
    assert_eq!(*line.borrow(), ["git", "worktree", "repair", &lane]);
    assert_eq!(std::fs::read_to_string(sub.join(".git")).unwrap(), link);
}

/// Whose a folder is whose `.git` file leads nowhere, nothing on disk says. The
/// person may know.
#[test]
fn a_refused_repair_says_what_the_person_can_do() {
    let at = Fixture::new(1);
    let no = Asked {
        in_use: &|_| Ok(()),
        judge: &|_, _| Err::<(), _>("No.".to_owned()),
        terminals: &|_| Ok(()),
    };
    let plain = repair_worktrees_with(&at.repo, None, &[], &no)
        .expect_err("refused")
        .into_message();
    assert_eq!(plain, "No.", "no advice where nothing is lost");
    std::fs::write(
        Path::new(&at.worktrees[0]).join(".git"),
        format!("gitdir: {}/gone/.git/worktrees/wt-00\n", at.beside("x")),
    )
    .unwrap();
    let advised = repair_worktrees_with(&at.repo, None, &[], &no)
        .expect_err("refused")
        .into_message();
    let command = format!("git worktree repair \"{}\"", at.worktrees[0]);
    assert!(
        advised.starts_with("No. ")
            && advised.contains(&command)
            && advised.contains("every other folder"),
        "{advised}"
    );
}
