// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! The verification driver's state machine: stale head, a person who moved the
//! card meanwhile, a duplicate trigger, a sidecar that is down, a host that is
//! going away, and the bound on how many run at once.

use super::gate_tests::{head_of, record, store_record};
use super::tests::{filed, live, person_edits, profile};
use super::{complete_task, resolve};
use crate::ipc_error::CommandError;
use crate::workbench::auto_verify::{
    Permit, StartedBy, NOT_INSTALLED, NOT_SENT, OTHER_MODEL, OUTDATED, UNPINNED_LOCAL,
};
use crate::workbench::verification_driver::{
    base_from_parent_read, decide, judge_candidate_with, run_at, run_now, status, status_batch,
    target_of, verdict_covers, verification_base, Backend, Driver, Facts, Report, Step, Target,
    MAX_ACTIVE,
};
use crate::workbench::verification_gate::{self as gate, Memo, Record, STATE_COULD_NOT_RUN};
use crate::workbench::WorkbenchError;
use dc_store::Store;
use serde_json::{json, Value};
use std::cell::{Cell, RefCell};
use std::time::{Duration, Instant};

struct Fake {
    starts: RefCell<Vec<Value>>,
    sidecar_down: Cell<bool>,
    cancelled: Cell<bool>,
    clock: Cell<Duration>,
    epoch: Instant,
    /// When set, `head_of` returns this instead of reading the worktree.
    head_error: RefCell<Option<String>>,
    /// When set, `base_of` returns this instead of a base.
    base_error: RefCell<Option<String>>,
    /// When set, `base_of` answers the head itself: an empty range.
    base_is_head: Cell<bool>,
    /// Its own memo, so what one test reads is not another's to evict.
    memo: Memo,
    permit: Cell<Permit>,
    /// How often the permit was asked for.
    asked: Cell<usize>,
    /// When set, `start` refuses with this code and `refusal`, as the gate does
    /// when the answer changes after the permit was read.
    refuses: Cell<Option<&'static str>>,
    refusal: Cell<&'static str>,
    waiting: RefCell<std::collections::BTreeMap<String, &'static str>>,
}

impl Fake {
    fn new() -> Self {
        Self {
            starts: RefCell::new(Vec::new()),
            sidecar_down: Cell::new(false),
            cancelled: Cell::new(false),
            clock: Cell::new(Duration::ZERO),
            epoch: Instant::now(),
            head_error: RefCell::new(None),
            base_error: RefCell::new(None),
            base_is_head: Cell::new(false),
            memo: Memo::new(),
            permit: Cell::new(Permit::Send),
            asked: Cell::new(0),
            refuses: Cell::new(None),
            refusal: Cell::new("not sent"),
            waiting: RefCell::default(),
        }
    }
}

impl Backend for Fake {
    fn permit(&self) -> Permit {
        self.asked.set(self.asked.get() + 1);
        self.permit.get()
    }
    fn waiting(&self, id: &str) -> Option<&'static str> {
        self.waiting.borrow().get(id).copied()
    }
    fn start(&self, params: Value, _by: StartedBy) -> Result<Value, WorkbenchError> {
        if let Some(code) = self.refuses.get() {
            return Err(WorkbenchError::new(code, self.refusal.get()));
        }
        if self.sidecar_down.get() {
            return Err(WorkbenchError::new(
                "worker_error",
                "the sidecar is not running",
            ));
        }
        self.starts.borrow_mut().push(params);
        Ok(json!({"ok": true}))
    }
    fn head_of(&self, worktree: &str) -> Result<String, CommandError> {
        if let Some(err) = self.head_error.borrow().clone() {
            return Err(err.into());
        }
        gate::current_head(worktree)
    }
    fn base_of(&self, _: &str, head: &str) -> Result<String, CommandError> {
        if let Some(err) = self.base_error.borrow().clone() {
            return Err(err.into());
        }
        if self.base_is_head.get() {
            return Ok(head.to_owned());
        }
        Ok("1".repeat(40))
    }
    fn now(&self) -> Instant {
        self.epoch + self.clock.get()
    }
    fn cancelled(&self) -> bool {
        self.cancelled.get()
    }
    fn memo(&self) -> &Memo {
        &self.memo
    }
}

fn setup() -> (tempfile::TempDir, Store, tempfile::TempDir, String) {
    let (dir, path) = profile();
    let store = Store::open(&path).unwrap();
    let repo = crate::test_support::git_repo();
    crate::test_support::git_in(
        repo.path(),
        &["commit", "-q", "--allow-empty", "-m", "init"],
    );
    let id = filed(&store, &repo, "gp-drv", "Ship the exporter");
    (dir, store, repo, id)
}

/// A commit on the default branch is checked against its parent, so it needs one.
fn second_commit(repo: &tempfile::TempDir) {
    crate::test_support::git_in(
        repo.path(),
        &["commit", "-q", "--allow-empty", "-m", "second"],
    );
}

/// The agent claims done and is held in review.
fn claim(store: &Store, repo: &tempfile::TempDir, id: &str) {
    let r = complete_task(
        store,
        repo.path().to_str().unwrap(),
        id,
        "done",
        None,
        Some("done"),
        None,
    )
    .unwrap();
    assert_eq!(r["status"], "review", "{r}");
}

fn status_of(store: &Store, id: &str) -> String {
    live(store, id).unwrap()["status"]
        .as_str()
        .unwrap()
        .to_owned()
}
fn logs(store: &Store, id: &str) -> String {
    live(store, id).unwrap()["logs"]
        .as_str()
        .unwrap_or_default()
        .to_owned()
}

/// What the sidecar writes once it has a verdict, under the request the driver sent.
fn verdict(store: &Store, repo: &tempfile::TempDir, id: &str, outcome: &str, fake: &Fake) {
    let sent = fake.starts.borrow();
    let mut r = record(id, outcome, "settled", repo, &head_of(repo));
    r["request_id"] = sent.last().unwrap()["request_id"].clone();
    store_record(store, id, &r);
}

#[test]
fn a_held_claim_starts_one_verification_at_its_head_and_a_duplicate_trigger_starts_none() {
    let (_d, store, repo, id) = setup();
    claim(&store, &repo, &id);
    let fake = Fake::new();
    let mut driver = Driver::default();
    assert_eq!(driver.sweep(&store, &fake).started, 1);
    assert_eq!(driver.sweep(&store, &fake).started, 0);
    assert_eq!(driver.sweep(&store, &fake).started, 0);
    let sent = fake.starts.borrow();
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0]["head"], head_of(&repo));
    assert_eq!(sent[0]["item_id"], id);
    assert_eq!(
        sent[0]["request_id"],
        format!("auto-{id}-{}", head_of(&repo))
    );
    assert_eq!(status_of(&store, &id), "review");
}

#[test]
fn a_restarted_driver_does_not_start_a_second_verification_for_the_same_head() {
    let (_d, store, repo, id) = setup();
    claim(&store, &repo, &id);
    let fake = Fake::new();
    Driver::default().sweep(&store, &fake);
    // The sidecar has it running; a fresh driver (new process) adopts it.
    let mut r = record(&id, "", "running", &repo, &head_of(&repo));
    r["request_id"] = fake.starts.borrow()[0]["request_id"].clone();
    store_record(&store, &id, &r);
    assert_eq!(Driver::default().sweep(&store, &fake).started, 0);
}

#[test]
fn a_pass_for_the_head_moves_the_held_card_to_done_with_the_verdict_in_its_history() {
    let (_d, store, repo, id) = setup();
    claim(&store, &repo, &id);
    let fake = Fake::new();
    let mut driver = Driver::default();
    driver.sweep(&store, &fake);
    verdict(&store, &repo, &id, "passed", &fake);
    assert_eq!(driver.sweep(&store, &fake).promoted, 1);
    assert_eq!(status_of(&store, &id), "done");
    assert!(logs(&store, &id).contains("Verification passed; moved to done"));
    assert_eq!(driver.sweep(&store, &fake), Report::default());
}

#[test]
fn a_new_head_after_the_claim_is_stale_and_is_neither_started_nor_promoted() {
    let (_d, store, repo, id) = setup();
    claim(&store, &repo, &id);
    crate::test_support::git_in(
        repo.path(),
        &["commit", "-q", "--allow-empty", "-m", "more"],
    );
    let fake = Fake::new();
    let mut driver = Driver::default();
    assert_eq!(driver.sweep(&store, &fake), Report::default());
    assert!(fake.starts.borrow().is_empty());
}

#[test]
fn a_pass_recorded_for_an_older_head_does_not_promote_the_card() {
    let (_d, store, repo, id) = setup();
    // On a lane that has not landed: older work on the default branch itself
    // is landed work and does promote.
    crate::test_support::git_in(repo.path(), &["checkout", "-q", "-b", "lane"]);
    commit(repo.path(), "lane work");
    claim(&store, &repo, &id);
    let fake = Fake::new();
    let mut driver = Driver::default();
    driver.sweep(&store, &fake);
    let old = head_of(&repo);
    // Change tree contents (empty commits preserve tree_oid and remain valid).
    std::fs::write(repo.path().join("more_work.txt"), "more\n").unwrap();
    crate::test_support::git_in(repo.path(), &["add", "more_work.txt"]);
    crate::test_support::git_in(repo.path(), &["commit", "-q", "-m", "more"]);
    store_record(&store, &id, &record(&id, "passed", "settled", &repo, &old));
    driver.sweep(&store, &fake);
    assert_eq!(status_of(&store, &id), "review");
}

#[test]
fn a_card_the_person_moved_while_it_verified_is_not_moved_by_a_pass() {
    let (_d, store, repo, id) = setup();
    claim(&store, &repo, &id);
    let fake = Fake::new();
    let mut driver = Driver::default();
    driver.sweep(&store, &fake);
    person_edits(&store, &id, |i| {
        i.insert("status".into(), json!("in_progress"));
    });
    verdict(&store, &repo, &id, "passed", &fake);
    driver.sweep(&store, &fake);
    assert_eq!(status_of(&store, &id), "in_progress");
    assert!(!logs(&store, &id).contains("moved to done"));
}

#[test]
fn a_card_the_person_edited_while_it_verified_stays_in_review_with_the_pass_recorded_once() {
    let (_d, store, repo, id) = setup();
    claim(&store, &repo, &id);
    let fake = Fake::new();
    let mut driver = Driver::default();
    driver.sweep(&store, &fake);
    person_edits(&store, &id, |i| {
        i.insert("title".into(), json!("Ship the exporter, v2"));
    });
    verdict(&store, &repo, &id, "passed", &fake);
    assert_eq!(driver.sweep(&store, &fake).parked, 1);
    assert_eq!(status_of(&store, &id), "review");
    let after = logs(&store, &id);
    assert!(after.contains("the card changed meanwhile"), "{after}");
    // A later sweep, even from a fresh driver, does not undo that restraint.
    assert_eq!(Driver::default().sweep(&store, &fake), Report::default());
    assert_eq!(status_of(&store, &id), "review");
    assert_eq!(logs(&store, &id), after);
}

#[test]
fn failed_and_degraded_verdicts_keep_the_card_in_review_and_are_recorded_once() {
    for outcome in ["failed", "degraded"] {
        let (_d, store, repo, id) = setup();
        claim(&store, &repo, &id);
        let fake = Fake::new();
        let mut driver = Driver::default();
        driver.sweep(&store, &fake);
        verdict(&store, &repo, &id, outcome, &fake);
        assert_eq!(driver.sweep(&store, &fake).parked, 1, "{outcome}");
        assert_eq!(status_of(&store, &id), "review", "{outcome}");
        let after = logs(&store, &id);
        assert!(
            after.contains(&format!("--- Verification {outcome} (")),
            "{after}"
        );
        assert_eq!(driver.sweep(&store, &fake), Report::default(), "{outcome}");
        assert_eq!(logs(&store, &id), after, "{outcome}");
    }
}

#[test]
fn a_sidecar_that_is_down_is_recorded_as_could_not_run_not_failed_and_not_retried() {
    let (_d, store, repo, id) = setup();
    claim(&store, &repo, &id);
    let fake = Fake::new();
    fake.sidecar_down.set(true);
    let mut driver = Driver::default();
    assert_eq!(driver.sweep(&store, &fake).could_not_run, 1);
    assert_eq!(status_of(&store, &id), "review");
    let after = logs(&store, &id);
    assert!(after.contains("Verification could not run"), "{after}");
    assert!(after.contains("not a failed verification"), "{after}");
    let shown = status(&store, &fake, &id).unwrap();
    assert_eq!(shown["state"], "could_not_run", "{shown}");
    // Neither a retry storm nor a pass.
    fake.sidecar_down.set(false);
    assert_eq!(driver.sweep(&store, &fake), Report::default());
    assert!(fake.starts.borrow().is_empty());
    let identity = resolve(repo.path().to_str().unwrap()).unwrap().identity;
    let held = gate::check(fake.memo(), &store, &id, &identity, None);
    assert!(matches!(held, gate::Gate::Held(m) if m.contains("could not run")));
}

#[test]
fn a_verification_that_never_settles_is_recorded_as_could_not_run() {
    let (_d, store, repo, id) = setup();
    claim(&store, &repo, &id);
    let fake = Fake::new();
    let mut driver = Driver::default();
    driver.sweep(&store, &fake);
    fake.clock.set(Duration::from_secs(21 * 60));
    assert_eq!(driver.sweep(&store, &fake).could_not_run, 1);
    assert_eq!(
        status(&store, &fake, &id).unwrap()["state"],
        "could_not_run"
    );
}

/// A card whose agent keeps claiming done gets as many automatic checks as the
/// person allows, and a person's own Verify is not one of them.
#[test]
fn a_card_past_its_automatic_checks_waits_for_the_person_only_while_checks_are_limited() {
    for (settings, started) in [
        (r#"{"version":1}"#, 4),
        (
            r#"{"version":1,"agent_starts":{"limits":true,"checks_per_card":3}}"#,
            3,
        ),
    ] {
        let config = tempfile::tempdir().unwrap();
        let file = config.path().join("tools.json");
        std::fs::write(&file, settings).unwrap();
        let _env = crate::test_support::env::bind_env_owned(crate::test_support::env::env_serial())
            .set(crate::tool_config::TOOL_CONFIG_ENV, &file)
            .invalidating(crate::tool_config::invalidate_cache);
        crate::tool_config::invalidate_cache();
        let (_d, store, repo, id) = setup();
        let fake = Fake::new();
        let mut driver = Driver::default();
        let mut last = Report::default();
        for round in 0..4 {
            commit(repo.path(), &format!("attempt {round}"));
            claim(&store, &repo, &id);
            last = driver.sweep(&store, &fake);
            // The agent takes the card back before it claims it again.
            person_edits(&store, &id, |i| {
                i.insert("status".into(), json!("in_progress"));
            });
            driver.sweep(&store, &fake);
        }
        assert_eq!(fake.starts.borrow().len(), started, "{settings}");
        if started == 4 {
            assert_eq!(last.started, 1, "{settings}");
            continue;
        }
        assert_eq!((last.started, last.could_not_run), (0, 1));
        let history = logs(&store, &id);
        assert!(
            history.contains("3 automatic checks have run on this card"),
            "{history}"
        );
        assert_eq!(
            status(&store, &fake, &id).unwrap()["state"],
            "could_not_run"
        );
        run_now(&store, &fake, &id, None, StartedBy::Person).expect("the person may always check");
        assert_eq!(fake.starts.borrow().len(), started + 1);
    }
}

#[test]
fn a_host_that_is_shutting_down_starts_nothing() {
    let (_d, store, repo, id) = setup();
    claim(&store, &repo, &id);
    let fake = Fake::new();
    fake.cancelled.set(true);
    assert_eq!(Driver::default().sweep(&store, &fake), Report::default());
    assert!(fake.starts.borrow().is_empty());
}

#[test]
fn only_a_bounded_number_of_verifications_run_at_once() {
    let (_d, path) = profile();
    let store = Store::open(&path).unwrap();
    let repo = crate::test_support::git_repo();
    crate::test_support::git_in(
        repo.path(),
        &["commit", "-q", "--allow-empty", "-m", "init"],
    );
    let ids: Vec<String> = (0..MAX_ACTIVE + 2)
        .map(|n| filed(&store, &repo, &format!("gp-{n}"), &format!("Task {n}")))
        .collect();
    for id in &ids {
        claim(&store, &repo, id);
    }
    let fake = Fake::new();
    let mut driver = Driver::default();
    assert_eq!(driver.sweep(&store, &fake).started, MAX_ACTIVE);
    assert_eq!(driver.sweep(&store, &fake).started, 0);
    assert_eq!(fake.starts.borrow().len(), MAX_ACTIVE);
}

#[test]
fn a_card_that_is_not_a_held_claim_is_never_verified() {
    let (_d, store, repo, id) = setup();
    person_edits(&store, &id, |i| {
        i.insert("status".into(), json!("review"));
    });
    assert!(target_of(&live(&store, &id).unwrap()).is_none());
    let fake = Fake::new();
    assert_eq!(Driver::default().sweep(&store, &fake), Report::default());
    let _ = repo;
}

#[test]
fn the_held_block_names_the_worktree_and_head_the_claim_was_made_at() {
    let (_d, store, repo, id) = setup();
    claim(&store, &repo, &id);
    let target = target_of(&live(&store, &id).unwrap()).unwrap();
    assert_eq!(target.head, head_of(&repo));
    assert!(std::fs::canonicalize(&target.worktree).is_ok());
}

#[test]
fn status_names_every_state_apart() {
    let (_d, store, repo, id) = setup();
    let fake = Fake::new();
    assert_eq!(status(&store, &fake, &id).unwrap()["state"], "none");
    let head = head_of(&repo);
    for (state, outcome, want) in [
        ("running", "", "running"),
        ("settled", "passed", "passed"),
        ("settled", "failed", "failed"),
        ("settled", "degraded", "degraded"),
        ("settled", "mystery", "degraded"),
    ] {
        store_record(&store, &id, &record(&id, outcome, state, &repo, &head));
        assert_eq!(status(&store, &fake, &id).unwrap()["state"], want);
    }
    crate::test_support::git_in(
        repo.path(),
        &["commit", "-q", "--allow-empty", "-m", "more"],
    );
    store_record(&store, &id, &record(&id, "passed", "settled", &repo, &head));
    assert_eq!(status(&store, &fake, &id).unwrap()["stale"], true);
}

#[test]
fn decide_is_a_pure_function_of_what_it_is_given() {
    let target = Target {
        worktree: "/w".into(),
        head: "h1".into(),
    };
    let base = |latest: Option<Record>, head: &str, attempt: Option<(Duration, i64)>| {
        decide(&Facts {
            revision: 3,
            logs: "",
            target: &target,
            current_head: Ok(head.into()),
            latest: Ok(latest),
            attempt,
            item_id: "i",
        })
    };
    assert_eq!(base(None, "h1", None), Step::Start);
    assert_eq!(base(None, "h2", None), Step::Skip);
    assert_eq!(base(None, "h1", Some((Duration::ZERO, 3))), Step::Wait);
    let passed = Record {
        item_id: "i".into(),
        head: "h1".into(),
        state: "settled".into(),
        outcome: "passed".into(),
        request_id: "r".into(),
        ..Record::default()
    };
    assert_eq!(
        base(Some(passed.clone()), "h1", Some((Duration::ZERO, 3))),
        Step::Promote
    );
    assert_eq!(
        base(Some(passed.clone()), "h1", Some((Duration::ZERO, 2))),
        Step::PassedButChanged
    );
    let other_head = Record {
        head: "h0".into(),
        ..passed
    };
    assert_eq!(base(Some(other_head), "h1", None), Step::Start);
}

/// A claim whose worktree is gone was recorded as `could_not_run` once, then
/// again on every sweep: 920 identical blocks filled one card's log and its
/// evidence rows ran into the thousands, each write waking every open board.
/// An unreadable head records that once; a verdict already stored for the
/// claim — that one, or a settled one — is not written over.
#[test]
fn an_unreadable_head_is_recorded_once_and_never_over_a_stored_verdict() {
    let target = Target {
        worktree: "/gone".into(),
        head: "h1".into(),
    };
    let decide_with = |latest: Result<Option<Record>, String>| {
        decide(&Facts {
            revision: 3,
            logs: "",
            target: &target,
            current_head: Err("Cannot access path '/gone'".into()),
            latest,
            attempt: None,
            item_id: "i",
        })
    };
    assert!(matches!(decide_with(Ok(None)), Step::CouldNotRun(_)));
    let recorded = Record {
        item_id: "i".into(),
        head: "h1".into(),
        state: STATE_COULD_NOT_RUN.into(),
        request_id: "auto-i-h1".into(),
        ..Record::default()
    };
    assert_eq!(decide_with(Ok(Some(recorded.clone()))), Step::Skip);
    let settled = Record {
        state: "settled".into(),
        outcome: "failed".into(),
        ..recorded.clone()
    };
    assert_eq!(decide_with(Ok(Some(settled))), Step::Skip);
    // A record for another claim says nothing about this one.
    let older = Record {
        head: "h0".into(),
        ..recorded
    };
    assert!(matches!(decide_with(Ok(Some(older))), Step::CouldNotRun(_)));
    // A store that cannot be read is asked again, not written to.
    assert_eq!(decide_with(Err("locked".into())), Step::Skip);
}

/// The same, end to end: sweeps over a card whose worktree was deleted leave
/// one evidence row and one note, not one per sweep.
#[test]
fn sweeps_over_a_deleted_worktree_write_one_could_not_run() {
    let (_d, store, repo, id) = setup();
    claim(&store, &repo, &id);
    std::fs::remove_dir_all(repo.path()).unwrap();
    let fake = Fake::new();
    let mut driver = Driver::default();
    let mut total = 0;
    for _ in 0..5 {
        total += driver.sweep(&store, &fake).could_not_run;
        // A fresh driver, as after a restart, has no memory to lean on.
        driver = Driver::default();
    }
    assert_eq!(total, 1, "an unreadable head was recorded {total} times");
    assert_eq!(
        logs(&store, &id)
            .matches("Verification could not run")
            .count(),
        1
    );
    assert_eq!(status_of(&store, &id), "review");
}

/// The board's one-scan read gives every card the record the per-card read
/// gives it: the newest verification, past newer rows of other kinds, and
/// nothing for a card never verified.
#[test]
fn the_batched_verdict_read_agrees_with_the_per_card_read() {
    let (_d, store, repo, id) = setup();
    let other = filed(&store, &repo, "gp-other", "Another");
    let never = filed(&store, &repo, "gp-never", "Never verified");
    let head = head_of(&repo);
    store_record(&store, &id, &record(&id, "failed", "settled", &repo, &head));
    store_record(&store, &id, &record(&id, "passed", "settled", &repo, &head));
    store_record(&store, &other, &record(&other, "", "running", &repo, &head));
    store
        .evidence_append(
            "other.kind",
            Some(&other),
            None,
            None,
            "{\"not\":\"a verdict\"}",
        )
        .unwrap();
    let ids = [id.clone(), other.clone(), never.clone()];
    let memo = Memo::new();
    let batch = memo.latest_many(&store, &ids).unwrap();
    for one in &ids {
        assert_eq!(
            batch.get(one),
            Memo::new().latest(&store, one).unwrap().as_ref(),
            "{one}"
        );
    }
    assert_eq!(batch[&id].outcome, "passed");
    assert!(!batch.contains_key(&never));
    assert!(Memo::new().latest_many(&store, &[]).unwrap().is_empty());
}

/// Records more evidence of another kind for `item` than one evidence page
/// holds, all of it newer than what is already there.
fn bury_under_other_evidence(store: &Store, item: &str) {
    // One statement: `evidence_append` per row is ten thousand commits.
    store
        .connection()
        .execute(
            "WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < ?2)
             INSERT INTO evidence (type, task_id, data_json) SELECT 'other.kind', ?1, '{}' FROM n",
            rusqlite::params![item, dc_store::records::MAX_LIST_ROWS as i64 + 1],
        )
        .unwrap();
}

/// The newest verification is found however much evidence of other kinds
/// came after it: the read asks for verification rows, not for a page of
/// everything the card ever recorded.
#[test]
fn the_per_card_read_finds_a_verdict_behind_more_than_a_page_of_other_evidence() {
    let (_d, store, repo, id) = setup();
    let head = head_of(&repo);
    store_record(&store, &id, &record(&id, "passed", "settled", &repo, &head));
    bury_under_other_evidence(&store, &id);
    let found = Memo::new()
        .latest(&store, &id)
        .unwrap()
        .expect("the verdict");
    assert_eq!(found.outcome, "passed");
}

/// The same through a sweep. A verdict the read could not reach was "too
/// long to establish", so the card was skipped on every sweep and never moved.
#[test]
fn a_sweep_promotes_a_pass_that_sits_behind_more_than_a_page_of_other_evidence() {
    let (_d, store, repo, id) = setup();
    claim(&store, &repo, &id);
    let fake = Fake::new();
    let mut driver = Driver::default();
    assert_eq!(driver.sweep(&store, &fake).started, 1);
    verdict(&store, &repo, &id, "passed", &fake);
    bury_under_other_evidence(&store, &id);
    assert_eq!(driver.sweep(&store, &fake).promoted, 1);
    assert_eq!(status_of(&store, &id), "done");
}

/// One card's unreadable verdict is that card's trouble only: the sweep still
/// starts the verification another card is waiting for.
#[test]
fn an_unreadable_verdict_on_one_card_does_not_hold_up_another() {
    let (_d, store, repo, id) = setup();
    claim(&store, &repo, &id);
    store
        .evidence_append(
            gate::EVIDENCE_TYPE,
            Some(&id),
            None,
            None,
            "{\"request_id\": 7}",
        )
        .unwrap();
    let other = filed(&store, &repo, "gp-other", "Another");
    claim(&store, &repo, &other);
    let fake = Fake::new();
    assert_eq!(Driver::default().sweep(&store, &fake).started, 1);
    assert_eq!(fake.starts.borrow()[0]["item_id"], other);
}

/// The board reads verdicts on every refresh. That read commits nothing: a
/// commit there would itself be announced as a change and read again.
#[test]
fn the_host_verdict_read_leaves_the_profile_unchanged() {
    let (dir, path) = profile();
    let host = crate::workbench::WorkbenchState::for_profile(&path);
    let store = Store::open(&path).unwrap();
    let repo = crate::test_support::git_repo();
    crate::test_support::git_in(
        repo.path(),
        &["commit", "-q", "--allow-empty", "-m", "init"],
    );
    let id = filed(&store, &repo, "gp-ro", "Read me");
    store_record(
        &store,
        &id,
        &record(&id, "passed", "settled", &repo, &head_of(&repo)),
    );
    let observer = rusqlite::Connection::open(&path).unwrap();
    let version = || -> i64 {
        observer
            .query_row("PRAGMA data_version", [], |row| row.get(0))
            .unwrap()
    };
    // The host opens its own handle once, and the vendored store commits when
    // it does. That is the one-time upgrade gate, not the read: take the
    // baseline after it, so what is measured is the read.
    host.ensure_existing_profile_upgraded().unwrap();
    let before = version();
    let out = host
        .request("verifications.board", &json!({"ids": [id]}).to_string())
        .unwrap();
    assert_eq!(out["items"][&id]["state"], "passed", "{out}");
    assert_eq!(
        version(),
        before,
        "the verdict read committed to the profile"
    );
    // The task sheet polls this one every few seconds while a run is open.
    let out = host
        .request("verifications.status", &json!({"id": id}).to_string())
        .unwrap();
    assert_eq!(out["state"], "passed", "{out}");
    assert_eq!(
        version(),
        before,
        "the status read committed to the profile"
    );
    drop(dir);
}

#[test]
fn a_deferred_head_read_is_asked_again_and_a_permanent_one_is_recorded() {
    let target = Target {
        worktree: "/w".into(),
        head: "h1".into(),
    };
    let step = |head: Result<String, String>, latest: Option<Record>| {
        decide(&Facts {
            revision: 3,
            logs: "",
            target: &target,
            current_head: head.map_err(CommandError::from),
            latest: Ok(latest),
            attempt: None,
            item_id: "i",
        })
    };
    assert_eq!(
        step(
            Err("git rev-parse deferred under load after 2.000s: the git spawn rate limit admitted nothing sooner".into()),
            None
        ),
        Step::Skip
    );
    assert_eq!(
        step(
            Err("rev-parse timed out after 1.000s waiting for a process slot".into()),
            None
        ),
        Step::Skip
    );
    assert!(matches!(
        step(Err("not a git repository".into()), None),
        Step::CouldNotRun(why) if why.contains("not a git repository")
    ));
    let deferred = Record {
        item_id: "i".into(),
        head: "h1".into(),
        state: "could_not_run".into(),
        degraded: vec![
            "the worktree's head could not be read: git rev-parse deferred under load after 2.010s: the git spawn rate limit admitted nothing sooner"
                .into(),
        ],
        ..Record::default()
    };
    assert_eq!(step(Ok("h1".into()), Some(deferred.clone())), Step::Start);
    let waiting = decide(&Facts {
        revision: 3,
        logs: "",
        target: &target,
        current_head: Ok("h1".into()),
        latest: Ok(Some(deferred)),
        attempt: Some((Duration::from_secs(21 * 60), 3)),
        item_id: "i",
    });
    assert!(
        matches!(waiting, Step::CouldNotRun(ref why) if why.contains("no verdict")),
        "{waiting:?}"
    );
    let sidecar = Record {
        item_id: "i".into(),
        head: "h1".into(),
        state: "could_not_run".into(),
        degraded: vec!["the verification could not be started: the sidecar is not running".into()],
        ..Record::default()
    };
    assert_eq!(step(Ok("h1".into()), Some(sidecar)), Step::Skip);
}

#[test]
fn a_head_read_deferred_under_load_records_nothing_and_starts_once_it_can_be_read() {
    let (_d, store, repo, id) = setup();
    claim(&store, &repo, &id);
    let fake = Fake::new();
    *fake.head_error.borrow_mut() = Some("git rev-parse deferred under load after 2.000s: the git spawn rate limit admitted nothing sooner".into());
    let mut driver = Driver::default();
    assert_eq!(driver.sweep(&store, &fake), Report::default());
    assert!(fake.starts.borrow().is_empty());
    assert!(
        !logs(&store, &id).contains("could not run"),
        "{}",
        logs(&store, &id)
    );
    fake.head_error.borrow_mut().take();
    assert_eq!(driver.sweep(&store, &fake).started, 1);
    assert_eq!(driver.sweep(&store, &fake).started, 0);
    assert_eq!(fake.starts.borrow().len(), 1);
}

#[test]
fn a_base_read_deferred_under_load_records_nothing_and_is_asked_again() {
    let (_d, store, repo, id) = setup();
    claim(&store, &repo, &id);
    let fake = Fake::new();
    *fake.base_error.borrow_mut() = Some("merge-base deferred under load after 2.000s: the git spawn rate limit admitted nothing sooner".into());
    let mut driver = Driver::default();
    assert_eq!(driver.sweep(&store, &fake).could_not_run, 0);
    assert!(fake.starts.borrow().is_empty());
    assert!(
        !logs(&store, &id).contains("could not run"),
        "{}",
        logs(&store, &id)
    );
    fake.base_error.borrow_mut().take();
    assert_eq!(driver.sweep(&store, &fake).started, 1);
}

#[test]
fn a_could_not_run_caused_by_a_deferred_read_is_retried_once_the_head_can_be_read() {
    let (_d, store, repo, id) = setup();
    claim(&store, &repo, &id);
    let head = head_of(&repo);
    let mut rec = record(&id, "", "could_not_run", &repo, &head);
    rec["degraded"] = json!([
        "the worktree's head could not be read: git rev-parse deferred under load after 2.010s: the git spawn rate limit admitted nothing sooner"
    ]);
    store_record(&store, &id, &rec);
    let fake = Fake::new();
    let mut driver = Driver::default();
    assert_eq!(driver.sweep(&store, &fake).started, 1);
    assert_eq!(driver.sweep(&store, &fake).started, 0);
    assert_eq!(fake.starts.borrow().len(), 1);
}

#[test]
fn verification_base_of_a_commit_on_the_default_branch_is_its_parent() {
    let repo = crate::test_support::git_repo();
    crate::test_support::git_in(
        repo.path(),
        &["commit", "-q", "--allow-empty", "-m", "first"],
    );
    let parent = head_of(&repo);
    crate::test_support::git_in(
        repo.path(),
        &["commit", "-q", "--allow-empty", "-m", "second"],
    );
    let head = head_of(&repo);
    let base = verification_base(repo.path(), &head).unwrap();
    assert_eq!(base, parent);
    assert_ne!(base, head);
}

#[test]
fn verification_base_of_a_feature_branch_is_where_it_left_the_default_branch() {
    let repo = crate::test_support::git_repo();
    crate::test_support::git_in(
        repo.path(),
        &["commit", "-q", "--allow-empty", "-m", "first"],
    );
    crate::test_support::git_in(
        repo.path(),
        &["commit", "-q", "--allow-empty", "-m", "second"],
    );
    let fork = head_of(&repo);
    crate::test_support::git_in(repo.path(), &["checkout", "-q", "-b", "feature"]);
    crate::test_support::git_in(
        repo.path(),
        &["commit", "-q", "--allow-empty", "-m", "feature"],
    );
    let head = head_of(&repo);
    let base = verification_base(repo.path(), &head).unwrap();
    assert_eq!(base, fork);
    assert_ne!(base, head);
}

#[test]
fn verification_base_of_a_root_commit_on_the_default_branch_is_an_error() {
    let repo = crate::test_support::git_repo();
    crate::test_support::git_in(
        repo.path(),
        &["commit", "-q", "--allow-empty", "-m", "root"],
    );
    let err = verification_base(repo.path(), &head_of(&repo)).unwrap_err();
    assert!(err.contains("no parent"), "{err}", err = err.message());
}

#[test]
fn a_deferred_parent_read_is_not_rewritten_as_a_missing_parent() {
    let deferred =
        "rev-parse deferred under load after 2.000s: the git spawn rate limit admitted nothing sooner";
    assert_eq!(
        base_from_parent_read(Err(deferred.into()), "abc").unwrap_err(),
        deferred
    );
    let slot = "git rev-parse timed out after 1.500s waiting for a process slot";
    assert_eq!(
        base_from_parent_read(Err(slot.into()), "abc").unwrap_err(),
        slot
    );
    let missing =
        base_from_parent_read(Err("fatal: Needed a single revision".into()), "abc").unwrap_err();
    assert!(
        missing.contains("no parent"),
        "{missing}",
        missing = missing.message()
    );
    assert_eq!(
        base_from_parent_read(Err("not a git repository".into()), "abc").unwrap_err(),
        "not a git repository"
    );
    let same = base_from_parent_read(Ok("abc".into()), "abc").unwrap_err();
    assert!(same.contains("no parent"), "{same}", same = same.message());
}

#[test]
fn a_batched_read_names_only_verified_cards_and_marks_a_moved_head_stale() {
    let (_d, store, repo, id) = setup();
    let other = filed(&store, &repo, "gp-other", "Unverified");
    let fake = Fake::new();
    let head = head_of(&repo);
    store_record(&store, &id, &record(&id, "failed", "settled", &repo, &head));
    let ids = [id.clone(), other.clone()];
    let out = status_batch(&store, &fake, &ids).unwrap();
    assert_eq!(out["items"][&id]["state"], "failed", "{out}");
    assert_eq!(out["items"][&id]["stale"], false);
    assert!(out["items"].get(&other).is_none(), "{out}");
    crate::test_support::git_in(
        repo.path(),
        &["commit", "-q", "--allow-empty", "-m", "more"],
    );
    let out = status_batch(&store, &fake, &ids).unwrap();
    assert_eq!(out["items"][&id]["stale"], true);
}

#[test]
fn a_batched_read_that_cannot_read_a_record_fails_instead_of_reporting_none() {
    let (_d, store, repo, id) = setup();
    store_record(
        &store,
        &id,
        &record(&id, "passed", "settled", &repo, &head_of(&repo)),
    );
    store
        .evidence_append(
            gate::EVIDENCE_TYPE,
            Some(&id),
            None,
            None,
            "{\"request_id\": 7}",
        )
        .unwrap();
    let err = status_batch(&store, &Fake::new(), &[id]).unwrap_err();
    assert_eq!(err.code, "store_error");
}

#[test]
fn a_batched_read_is_bounded() {
    let (_d, store, _repo, _id) = setup();
    let ids: Vec<String> = (0..300).map(|n| format!("i{n}")).collect();
    assert_eq!(
        status_batch(&store, &Fake::new(), &ids).unwrap_err().code,
        "invalid_input"
    );
}

#[test]
fn a_manual_verify_after_the_claimed_worktree_was_torn_down_judges_the_repository_checkout() {
    let (_d, store, repo, id) = setup();
    let parent = tempfile::tempdir().unwrap();
    let linked = parent.path().join("attempt");
    let linked_str = linked.to_str().unwrap();
    crate::test_support::git_in(
        repo.path(),
        &["worktree", "add", "-q", "-b", "attempt", linked_str],
    );
    let claimed = complete_task(&store, linked_str, &id, "done", None, Some("done"), None).unwrap();
    assert_eq!(claimed["status"], "review", "{claimed}");
    let fake = Fake::new();
    let canon = |p: &str| std::fs::canonicalize(p).unwrap();
    // While the worktree exists it is the one judged.
    run_now(&store, &fake, &id, None, StartedBy::Person).unwrap();
    assert_eq!(
        canon(fake.starts.borrow()[0]["worktree"].as_str().unwrap()),
        canon(linked_str)
    );
    // Merge-and-teardown removes it; the re-verify must follow the work to the checkout.
    crate::test_support::git_in(repo.path(), &["worktree", "remove", "--force", linked_str]);
    assert!(!linked.exists());
    run_now(&store, &fake, &id, None, StartedBy::Person)
        .expect("the re-verify falls back to the repository checkout");
    let sent = fake.starts.borrow();
    assert_eq!(
        canon(sent[1]["worktree"].as_str().unwrap()),
        canon(repo.path().to_str().unwrap())
    );
}

/// A linked worktree with one commit of its own, claimed done and held in review.
fn claimed_attempt(
    store: &Store,
    repo: &tempfile::TempDir,
    id: &str,
    parent: &tempfile::TempDir,
) -> String {
    let linked = parent.path().join("attempt");
    let linked_str = linked.to_str().unwrap().to_owned();
    crate::test_support::git_in(
        repo.path(),
        &["worktree", "add", "-q", "-b", "attempt", &linked_str],
    );
    crate::test_support::git_in(
        &linked,
        &["commit", "-q", "--allow-empty", "-m", "the attempt's work"],
    );
    let claimed = complete_task(store, &linked_str, id, "done", None, Some("done"), None).unwrap();
    assert_eq!(claimed["status"], "review", "{claimed}");
    linked_str
}

#[test]
fn a_manual_verify_of_a_claim_whose_worktree_was_removed_unmerged_is_refused() {
    let (_d, store, repo, id) = setup();
    let parent = tempfile::tempdir().unwrap();
    let linked = claimed_attempt(&store, &repo, &id, &parent);
    // Abandoned: the worktree is deleted and its commit never reached the checkout.
    crate::test_support::git_in(repo.path(), &["worktree", "remove", "--force", &linked]);
    let fake = Fake::new();
    let error = run_now(&store, &fake, &id, None, StartedBy::Person)
        .expect_err("the checkout does not hold the claimed work");
    assert_eq!(error.code, "repository_unavailable", "{}", error.message);
    assert!(error.message.contains("not merged"), "{}", error.message);
    assert!(
        fake.starts.borrow().is_empty(),
        "no verification may judge the checkout in its place"
    );
}

#[test]
fn a_manual_verify_of_a_claim_merged_and_torn_down_judges_the_checkout_that_holds_it() {
    let (_d, store, repo, id) = setup();
    let parent = tempfile::tempdir().unwrap();
    let linked = claimed_attempt(&store, &repo, &id, &parent);
    crate::test_support::git_in(
        repo.path(),
        &["merge", "-q", "--no-ff", "-m", "merge", "attempt"],
    );
    crate::test_support::git_in(repo.path(), &["worktree", "remove", "--force", &linked]);
    let fake = Fake::new();
    run_now(&store, &fake, &id, None, StartedBy::Person)
        .expect("the merged work is judged where it landed");
    let sent = fake.starts.borrow();
    assert_eq!(
        std::fs::canonicalize(sent[0]["worktree"].as_str().unwrap()).unwrap(),
        std::fs::canonicalize(repo.path()).unwrap()
    );
}

#[test]
fn a_manual_verify_of_a_squash_merged_claim_is_refused_rather_than_guessed() {
    let (_d, store, repo, id) = setup();
    let parent = tempfile::tempdir().unwrap();
    let linked = claimed_attempt(&store, &repo, &id, &parent);
    // A squash lands the content under another commit: nothing proves the claim's commit landed.
    crate::test_support::git_in(repo.path(), &["merge", "-q", "--squash", "attempt"]);
    crate::test_support::git_in(
        repo.path(),
        &["commit", "-q", "--allow-empty", "-m", "squashed"],
    );
    crate::test_support::git_in(repo.path(), &["worktree", "remove", "--force", &linked]);
    let fake = Fake::new();
    assert!(run_now(&store, &fake, &id, None, StartedBy::Person).is_err());
    assert!(fake.starts.borrow().is_empty());
}

#[test]
fn the_base_after_a_teardown_merge_is_the_pre_merge_target_tip_not_head() {
    let (_d, store, repo, id) = setup();
    let parent = tempfile::tempdir().unwrap();
    let linked = claimed_attempt(&store, &repo, &id, &parent);
    let before = head_of(&repo);
    crate::test_support::git_in(
        repo.path(),
        &["merge", "-q", "--no-ff", "-m", "merge", "attempt"],
    );
    crate::test_support::git_in(repo.path(), &["worktree", "remove", "--force", &linked]);
    let after = head_of(&repo);
    assert_ne!(before, after);
    // What `HostBackend::base_of` answers in the primary checkout after the merge.
    let base = verification_base(repo.path(), &after).expect("a merge commit has a first parent");
    assert_eq!(
        base, before,
        "the base is the target's tip before the merge"
    );
    assert_ne!(base, after, "an empty range judges nothing");
}

#[test]
fn a_named_base_is_diffed_against_in_the_merged_checkout() {
    let (_d, store, repo, id) = setup();
    let parent = tempfile::tempdir().unwrap();
    let linked = claimed_attempt(&store, &repo, &id, &parent);
    let before = head_of(&repo);
    crate::test_support::git_in(
        repo.path(),
        &["merge", "-q", "--no-ff", "-m", "merge", "attempt"],
    );
    // A later merge lands on top: the earlier member is judged against everything since its own merge.
    crate::test_support::git_in(
        repo.path(),
        &["commit", "-q", "--allow-empty", "-m", "a later member"],
    );
    // The leftover worktree still exists: the named base still means the checkout.
    let fake = Fake::new();
    run_now(&store, &fake, &id, Some(&before), StartedBy::Person)
        .expect("a pre-merge tip is a valid base");
    let sent = fake.starts.borrow();
    let canon = |p: &str| std::fs::canonicalize(p).unwrap();
    assert_eq!(sent[0]["base"], before.as_str());
    assert_eq!(sent[0]["head"], head_of(&repo).as_str());
    assert_eq!(
        canon(sent[0]["worktree"].as_str().unwrap()),
        canon(repo.path().to_str().unwrap())
    );
    drop(sent);
    crate::test_support::git_in(repo.path(), &["worktree", "remove", "--force", &linked]);
}

#[test]
fn a_named_base_that_judges_nothing_or_is_not_a_commit_is_refused_without_starting() {
    let (_d, store, repo, id) = setup();
    crate::test_support::git_in(repo.path(), &["switch", "-q", "-c", "side"]);
    crate::test_support::git_in(
        repo.path(),
        &["commit", "-q", "--allow-empty", "-m", "side"],
    );
    let side = head_of(&repo);
    crate::test_support::git_in(repo.path(), &["switch", "-q", "main"]);
    crate::test_support::git_in(repo.path(), &["commit", "-q", "--allow-empty", "-m", "tip"]);
    let tip = head_of(&repo);
    let fake = Fake::new();
    for (named, code) in [
        (tip.as_str(), "invalid_input"),
        (side.as_str(), "invalid_input"),
        ("not-a-commit", "invalid_input"),
        ("abcdef0", "repository_unavailable"),
    ] {
        let error = run_now(&store, &fake, &id, Some(named), StartedBy::Person).expect_err(named);
        assert_eq!(error.code, code, "{named}: {}", error.message);
    }
    assert!(
        fake.starts.borrow().is_empty(),
        "nothing may be started for a refused base"
    );
}

// ---- adversarial review of the post-merge base (b17/007a2b4b-adv) ----

/// A claimed attempt in its own worktree and branch, so two members can coexist.
fn claimed_named_attempt(
    store: &Store,
    repo: &tempfile::TempDir,
    id: &str,
    parent: &tempfile::TempDir,
    name: &str,
) -> String {
    let linked = parent.path().join(name);
    let linked_str = linked.to_str().unwrap().to_owned();
    crate::test_support::git_in(
        repo.path(),
        &["worktree", "add", "-q", "-b", name, &linked_str],
    );
    crate::test_support::git_in(
        &linked,
        &[
            "commit",
            "-q",
            "--allow-empty",
            "-m",
            &format!("work of {name}"),
        ],
    );
    let claimed = complete_task(store, &linked_str, id, "done", None, Some("done"), None).unwrap();
    assert_eq!(claimed["status"], "review", "{claimed}");
    linked_str
}

#[test]
fn two_members_merged_in_turn_are_each_judged_over_their_own_pre_merge_tip() {
    let (_d, store, repo, id_a) = setup();
    let id_b = filed(&store, &repo, "gp-drv-b", "Ship the importer");
    let parent = tempfile::tempdir().unwrap();
    let lin_a = claimed_named_attempt(&store, &repo, &id_a, &parent, "mem-a");
    let lin_b = claimed_named_attempt(&store, &repo, &id_b, &parent, "mem-b");
    let before_a = head_of(&repo);
    crate::test_support::git_in(repo.path(), &["merge", "-q", "--no-ff", "-m", "A", "mem-a"]);
    crate::test_support::git_in(repo.path(), &["worktree", "remove", "--force", &lin_a]);
    let before_b = head_of(&repo);
    crate::test_support::git_in(repo.path(), &["merge", "-q", "--no-ff", "-m", "B", "mem-b"]);
    crate::test_support::git_in(repo.path(), &["worktree", "remove", "--force", &lin_b]);
    let tip = head_of(&repo);
    assert_ne!(before_a, before_b);
    let fake = Fake::new();
    run_now(&store, &fake, &id_a, Some(&before_a), StartedBy::Person)
        .expect("A over A's merge and B's");
    run_now(&store, &fake, &id_b, Some(&before_b), StartedBy::Person).expect("B over B's merge");
    let sent = fake.starts.borrow();
    assert_eq!(sent[0]["base"], before_a.as_str());
    assert_eq!(sent[0]["head"], tip.as_str());
    assert_eq!(sent[1]["base"], before_b.as_str());
    assert_eq!(sent[1]["head"], tip.as_str());
    assert_ne!(sent[0]["base"], sent[1]["base"]);
}

#[test]
fn a_short_uppercase_or_padded_base_resolves_to_the_full_commit_id() {
    let (_d, store, repo, id) = setup();
    let first = head_of(&repo);
    crate::test_support::git_in(repo.path(), &["commit", "-q", "--allow-empty", "-m", "tip"]);
    let fake = Fake::new();
    let forms = [
        first[..7].to_owned(),
        first.to_uppercase(),
        format!("  {first}\n"),
    ];
    for form in &forms {
        run_now(&store, &fake, &id, Some(form), StartedBy::Person)
            .unwrap_or_else(|e| panic!("{form:?}: {e:?}"));
    }
    for sent in fake.starts.borrow().iter() {
        assert_eq!(
            sent["base"],
            first.as_str(),
            "the full id is what is started"
        );
    }
}

#[test]
fn a_64_hex_base_in_a_sha1_repository_and_other_malformed_bases_start_nothing() {
    let (_d, store, repo, id) = setup();
    crate::test_support::git_in(repo.path(), &["commit", "-q", "--allow-empty", "-m", "tip"]);
    let fake = Fake::new();
    let sha256 = "a".repeat(64);
    let too_long = "a".repeat(65);
    let too_short = "abcdef".to_owned();
    let empty = String::new();
    for named in [&sha256, &too_long, &too_short, &empty] {
        let error = run_now(&store, &fake, &id, Some(named), StartedBy::Person).expect_err(named);
        assert!(
            error.code == "invalid_input" || error.code == "repository_unavailable",
            "{named}: {error:?}"
        );
    }
    assert!(fake.starts.borrow().is_empty());
}

#[test]
fn a_target_force_moved_after_the_merge_refuses_the_recorded_base() {
    let (_d, store, repo, id) = setup();
    let before = head_of(&repo);
    crate::test_support::git_in(repo.path(), &["switch", "-q", "-c", "side"]);
    crate::test_support::git_in(
        repo.path(),
        &["commit", "-q", "--allow-empty", "-m", "side"],
    );
    let side = head_of(&repo);
    crate::test_support::git_in(repo.path(), &["switch", "-q", "main"]);
    crate::test_support::git_in(
        repo.path(),
        &["commit", "-q", "--allow-empty", "-m", "merge"],
    );
    let merged = head_of(&repo);
    // Force-moved onto an unrelated line: the recorded base is no ancestor of the head.
    crate::test_support::git_in(repo.path(), &["reset", "-q", "--hard", &side]);
    let fake = Fake::new();
    let e = run_now(&store, &fake, &id, Some(&merged), StartedBy::Person)
        .expect_err("merged is not below side");
    assert_eq!(e.code, "invalid_input", "{e:?}");
    // Force-moved back to the pre-merge tip: an empty range.
    crate::test_support::git_in(repo.path(), &["reset", "-q", "--hard", &before]);
    let e =
        run_now(&store, &fake, &id, Some(&before), StartedBy::Person).expect_err("base == head");
    assert_eq!(e.code, "invalid_input", "{e:?}");
    assert!(fake.starts.borrow().is_empty());
}

#[test]
fn a_hex_base_that_is_also_a_branch_name_is_not_read_as_the_branch() {
    let (_d, store, repo, id) = setup();
    let root = head_of(&repo);
    crate::test_support::git_in(
        repo.path(),
        &["commit", "-q", "--allow-empty", "-m", "before"],
    );
    let before = head_of(&repo);
    crate::test_support::git_in(repo.path(), &["commit", "-q", "--allow-empty", "-m", "tip"]);
    // A branch named like the abbreviated id of `before`, pointing at the root commit.
    crate::test_support::git_in(repo.path(), &["branch", &before[..12], &root]);
    let fake = Fake::new();
    let _ = run_now(&store, &fake, &id, Some(&before[..12]), StartedBy::Person);
    let sent = fake.starts.borrow();
    assert!(
        sent.is_empty() || sent[0]["base"] == before.as_str(),
        "the base asked for was {before} but the range starts at {}",
        sent[0]["base"]
    );
}

/// The prefix the driver writes is the one it strips, and only that prefix is
/// stripped: a hostile path or a quoted refusal is still not a deferral.
#[test]
fn a_stored_line_is_a_deferral_only_by_the_drivers_own_prefix_and_the_anchored_shape() {
    use crate::workbench::verification_driver::stored_question_unasked;
    let refusal = "git rev-parse deferred under load after 2.010s: the git spawn rate limit admitted nothing sooner";
    let target = Target {
        worktree: "/gone".into(),
        head: "h1".into(),
    };
    // What the driver writes for a permanent failure carries the prefix.
    let Step::CouldNotRun(written) = decide(&Facts {
        revision: 1,
        logs: "",
        target: &target,
        current_head: Err("not a git repository".into()),
        latest: Ok(None),
        attempt: None,
        item_id: "i",
    }) else {
        panic!("a permanent failure is recorded");
    };
    assert!(!stored_question_unasked(&written));
    // The same prefix in front of a real refusal is read as the refusal.
    assert!(stored_question_unasked(&format!("{written}{refusal}")));
    assert!(stored_question_unasked(&format!(
        "the worktree's head could not be read: {refusal}"
    )));
    assert!(stored_question_unasked(refusal));
    // A path carrying a refusal, or text quoting one, is not.
    for hostile in [
        format!("the worktree's head could not be read: /x/{refusal}"),
        format!("Not a Git repository: /x {refusal}"),
        format!("some other prefix: {refusal}"),
        "the worktree's head could not be read: ".to_owned(),
    ] {
        assert!(!stored_question_unasked(&hostile), "{hostile}");
    }
}

/// `rev-parse` children started in `repo` so far.
fn rev_parses_in(repo: &std::path::Path) -> usize {
    // The log keys on the cwd as the caller spelled it: a card names its
    // worktree by canonical path, a direct caller by the tempdir's.
    // In the spelling git takes: the log keys a directory by it, so the verbatim
    // `\\?\` form of one Windows directory would count every child twice.
    let canonical = crate::engine::process::canonicalize_plain(repo).unwrap();
    let mut spellings = vec![repo.to_path_buf()];
    if canonical != repo {
        spellings.push(canonical);
    }
    spellings
        .iter()
        .flat_map(|path| crate::engine::process::spawn_log::spawns_in(path))
        .filter(|argv| argv.iter().any(|arg| arg == "rev-parse"))
        .count()
}

/// The driver sweeps every few seconds over every held card, and each sweep
/// reads each card's head. An unchanged worktree must not cost a process per
/// sweep: this was the whole of the steady `rev-parse` rate (23 cards every
/// 3 s is 7.7 launches a second).
#[test]
fn repeated_head_and_base_reads_of_an_unchanged_worktree_launch_git_at_most_once() {
    let _held = crate::engine::ref_cache::retention();
    let repo = crate::test_support::git_repo();
    let git = |args: &[&str]| crate::test_support::git_in(repo.path(), args);
    git(&["commit", "-q", "--allow-empty", "-m", "one"]);
    git(&["commit", "-q", "--allow-empty", "-m", "two"]);
    let path = repo.path().to_str().unwrap();
    let before = rev_parses_in(repo.path());
    let (head, base) = crate::engine::ref_cache::eager(|| {
        let head = gate::current_head(path).unwrap();
        let base = verification_base(repo.path(), &head).unwrap();
        for _ in 0..5 {
            assert_eq!(gate::current_head(path).unwrap(), head);
            assert_eq!(verification_base(repo.path(), &head).unwrap(), base);
        }
        (head, base)
    });
    assert_ne!(head, base);
    let spawned = crate::engine::process::spawn_log::spawns_in(repo.path());
    let head_reads = spawned
        .iter()
        .filter(|argv| argv.iter().any(|arg| arg == "HEAD^{commit}"))
        .count();
    assert_eq!(head_reads, 1, "head was read {head_reads} times");
    let used = rev_parses_in(repo.path()) - before;
    // The head once, then the base's own two reads once.
    assert!(
        used <= 3,
        "{used} rev-parse children for one head and one base"
    );
}

/// The gate report must say the verification driver's reads are the driver's:
/// the head and the base each name their own call site, so the next export
/// shows who is spending instead of an anonymous `git rev-parse`.
#[test]
fn verification_head_reads_are_attributed_in_the_gate_report() {
    use crate::engine::process::rev_parse_launches_from;
    let _held = crate::engine::ref_cache::retention();
    let repo = crate::test_support::git_repo();
    let git = |args: &[&str]| crate::test_support::git_in(repo.path(), args);
    git(&["commit", "-q", "--allow-empty", "-m", "one"]);
    let path = repo.path().to_str().unwrap();
    let heads = rev_parse_launches_from(gate::CURRENT_HEAD_SOURCE);
    gate::current_head(path).unwrap();
    assert!(
        rev_parse_launches_from(gate::CURRENT_HEAD_SOURCE) > heads,
        "the head read was not attributed to {}",
        gate::CURRENT_HEAD_SOURCE
    );
}

/// The base, asked for without going through `current_head`, so its own tag is
/// the only thing that can attribute it.
#[test]
fn verification_base_reads_are_attributed_in_the_gate_report() {
    use crate::engine::process::rev_parse_launches_from;
    use crate::workbench::verification_driver::VERIFICATION_BASE_SOURCE;
    let _held = crate::engine::ref_cache::retention();
    let repo = crate::test_support::git_repo();
    let git = |args: &[&str]| crate::test_support::git_in(repo.path(), args);
    git(&["commit", "-q", "--allow-empty", "-m", "one"]);
    git(&["commit", "-q", "--allow-empty", "-m", "two"]);
    let head = crate::engine::git_cli::git_text(repo.path(), &["rev-parse", "HEAD"])
        .unwrap()
        .trim()
        .to_owned();
    let bases = rev_parse_launches_from(VERIFICATION_BASE_SOURCE);
    verification_base(repo.path(), &head).unwrap();
    assert!(
        rev_parse_launches_from(VERIFICATION_BASE_SOURCE) > bases,
        "the base read was not attributed to {VERIFICATION_BASE_SOURCE}"
    );
}

/// N unchanged cards, swept repeatedly, launch nothing after the first read;
/// a commit in one card's worktree costs only that card a read.
#[test]
fn a_sweep_over_unchanged_cards_launches_no_git_and_a_commit_invalidates_only_its_card() {
    let _held = crate::engine::ref_cache::retention();
    let (_d, path) = profile();
    let store = Store::open(&path).unwrap();
    let mut repos = Vec::new();
    for n in 0..6 {
        let repo = crate::test_support::git_repo();
        crate::test_support::git_in(
            repo.path(),
            &["commit", "-q", "--allow-empty", "-m", "init"],
        );
        let id = filed(&store, &repo, &format!("gp-sweep-{n}"), "Ship the exporter");
        claim(&store, &repo, &id);
        repos.push(repo);
    }
    let fake = Fake::new();
    let mut driver = Driver::default();
    let counts = |repos: &[tempfile::TempDir]| -> Vec<usize> {
        repos.iter().map(|r| rev_parses_in(r.path())).collect()
    };
    crate::engine::ref_cache::eager(|| {
        // Warms every card's head.
        driver.sweep(&store, &fake);
        let warm = counts(&repos);
        assert!(
            warm.iter().all(|n| *n > 0),
            "the seam saw no spawns: {warm:?}"
        );
        for _ in 0..4 {
            driver.sweep(&store, &fake);
        }
        assert_eq!(counts(&repos), warm, "an idle sweep launched git");
        // One card's worktree commits: only it is read again.
        crate::test_support::git_in(
            repos[2].path(),
            &["commit", "-q", "--allow-empty", "-m", "more"],
        );
        driver.sweep(&store, &fake);
        for (n, (now, was)) in counts(&repos).iter().zip(&warm).enumerate() {
            assert_eq!(now - was, usize::from(n == 2), "card {n}");
        }
    });
}

/// Steady `rev-parse` launch rate of the driver's per-card head read: 23
/// fixture worktrees, one read each every `SWEEP_PERIOD` (3 s), for 60 s of
/// wall clock, the pre-fix read (`git_cli::git_text`, one child per call)
/// interleaved with the cached one, min of two rounds.
/// Run: `cargo test --lib -- --ignored --nocapture steady_head_read_rate`.
#[test]
#[ignore = "60 s per variant per round; run by hand for the numbers"]
fn steady_head_read_rate_before_and_after() {
    let repos: Vec<_> = (0..23)
        .map(|_| {
            let repo = crate::test_support::git_repo();
            crate::test_support::git_in(
                repo.path(),
                &["commit", "-q", "--allow-empty", "-m", "init"],
            );
            repo
        })
        .collect();
    // Past the racy window, so a stamp may be stored.
    std::thread::sleep(Duration::from_secs(4));
    let launches = |repos: &[tempfile::TempDir]| -> usize {
        repos.iter().map(|r| rev_parses_in(r.path())).sum()
    };
    let run = |cached: bool| -> f64 {
        let before = launches(&repos);
        let started = Instant::now();
        while started.elapsed() < crate::test_support::coverage_relaxed(Duration::from_secs(60)) {
            let sweep = Instant::now();
            for repo in &repos {
                let path = repo.path().to_str().unwrap();
                if cached {
                    gate::current_head(path).unwrap();
                } else {
                    crate::engine::git_cli::git_text(
                        repo.path(),
                        &["rev-parse", "--verify", "HEAD^{commit}"],
                    )
                    .unwrap();
                }
            }
            std::thread::sleep(Duration::from_secs(3).saturating_sub(sweep.elapsed()));
        }
        let used = launches(&repos) - before;
        eprintln!("cached={cached}: {used} launches");
        used as f64 / started.elapsed().as_secs_f64()
    };
    let (mut old, mut new) = (f64::MAX, f64::MAX);
    for _ in 0..2 {
        old = old.min(run(false));
        new = new.min(run(true));
    }
    eprintln!("steady rev-parse launches/s over 23 cards: before {old:.2}, after {new:.2}");
    assert!(new <= 1.0, "{new:.2} launches/s");
}

/// A ref moved with `update-ref` straight after it was read, inside one
/// timestamp tick, is still seen: git replaces the ref file by rename, so its
/// identity changes whatever its mtime says.
#[test]
fn a_head_moved_by_update_ref_within_the_same_tick_is_seen() {
    let _held = crate::engine::ref_cache::retention();
    let repo = crate::test_support::git_repo();
    let git = |args: &[&str]| crate::test_support::git_in(repo.path(), args);
    git(&["commit", "-q", "--allow-empty", "-m", "one"]);
    let path = repo.path().to_str().unwrap();
    let first = gate::current_head(path).unwrap();
    git(&["commit", "-q", "--allow-empty", "-m", "two"]);
    crate::engine::ref_cache::eager(|| {
        let second = gate::current_head(path).unwrap();
        assert_ne!(first, second);
        assert_eq!(gate::current_head(path).unwrap(), second);
        git(&["update-ref", "HEAD", &first]);
        assert_eq!(gate::current_head(path).unwrap(), first);
        git(&["update-ref", "HEAD", &second]);
        assert_eq!(gate::current_head(path).unwrap(), second);
    });
}

/// Children `git rev-parse --verify HEAD^{commit}` has started in `worktree`.
fn head_reads(worktree: &std::path::Path) -> usize {
    crate::engine::process::spawn_log::spawns_in(worktree)
        .iter()
        .filter(|argv| argv.iter().any(|arg| arg == "HEAD^{commit}"))
        .count()
}

/// The defect: every sweep read the head of every held card's worktree with a
/// fresh git child, so three cards on one unmoving worktree cost three
/// children every 3 s for as long as they stayed in review (71 of 109 children
/// in a 45 s sample of the running app). A head that no ref, HEAD or config
/// write has moved is answered from the ref-state cache instead.
#[test]
fn sweeping_held_cards_on_an_unmoved_worktree_spawns_at_most_one_head_read() {
    const CARDS: usize = 3;
    const SWEEPS: usize = 10;
    let _held = crate::engine::ref_cache::retention();
    crate::engine::ref_cache::eager(|| {
        let (_d, store, repo, first) = setup();
        let mut ids = vec![first];
        for n in 1..CARDS {
            ids.push(filed(
                &store,
                &repo,
                &format!("gp-drv-{n}"),
                &format!("Ship the exporter {n}"),
            ));
        }
        for id in &ids {
            claim(&store, &repo, id);
        }
        // The spelling the driver itself reads the head under.
        let worktree = target_of(&live(&store, &ids[0]).unwrap())
            .expect("the claim names its worktree")
            .worktree;
        let worktree = std::path::Path::new(&worktree);
        let claimed = head_reads(worktree);
        assert!(
            claimed >= 1,
            "the claims read the head, so this is the spelling the log files them under"
        );

        let fake = Fake::new();
        let mut driver = Driver::default();
        for _ in 0..SWEEPS {
            driver.sweep(&store, &fake);
        }
        assert_eq!(
            fake.starts.borrow().len(),
            MAX_ACTIVE,
            "the sweeps ran: {MAX_ACTIVE} verifications started, the rest wait"
        );
        let reads = head_reads(worktree) - claimed;
        assert!(
            reads <= 1,
            "{CARDS} cards x {SWEEPS} sweeps on a worktree that never moved spawned {reads} head reads"
        );
    });
}

/// A head read the spawn gate declined is not an answer: it is not kept, and
/// the driver still recognises it as a question it did not get to ask, so it
/// writes no `could_not_run` and asks again on the next sweep.
#[test]
fn a_head_read_the_gate_declined_stays_a_retryable_deferral_and_is_not_kept() {
    use crate::sysload::{inject_governor, GovernorInput, Level};
    let _held = crate::engine::ref_cache::retention();
    crate::engine::ref_cache::eager(|| {
        let (_d, _store, repo, _id) = setup();
        let path = repo.path().to_str().unwrap();
        let pressure = inject_governor(GovernorInput::test_pressure(Level::Critical));
        let declined = gate::current_head(path).unwrap_err();
        assert!(
            crate::workbench::verification_driver::git_question_unasked(declined.message()),
            "{declined}",
            declined = declined.message()
        );
        let target = Target {
            worktree: path.into(),
            head: "h1".into(),
        };
        let step = decide(&Facts {
            revision: 3,
            logs: "",
            target: &target,
            current_head: Err(declined),
            latest: Ok(None),
            attempt: None,
            item_id: "i",
        });
        assert_eq!(step, Step::Skip);
        drop(pressure);
        assert!(
            gate::current_head(path).is_ok(),
            "the refusal was not kept as the answer"
        );
    });
}

#[test]
fn verdict_covers_only_a_settled_pass_of_the_same_head() {
    let pass = Record {
        state: "settled".into(),
        outcome: "passed".into(),
        head: "abc".into(),
        ..Record::default()
    };
    assert!(verdict_covers(&pass, "abc"));
    for (state, outcome, head) in [
        ("settled", "failed", "abc"),
        ("settled", "degraded", "abc"),
        ("running", "passed", "abc"),
        ("settled", "passed", "other"),
        ("could_not_run", "", "abc"),
    ] {
        let record = Record {
            state: state.into(),
            outcome: outcome.into(),
            head: head.into(),
            ..Record::default()
        };
        assert!(!verdict_covers(&record, "abc"), "{state} {outcome} {head}");
    }
}

/// Manvi is pointed at the scratch checkout of the candidate, with that
/// commit's parent as the base. Starting does not move a ref.
#[test]
fn run_at_starts_verification_of_the_scratch_candidate() {
    let (_d, store, repo, id) = setup();
    crate::test_support::git_in(
        repo.path(),
        &["commit", "-q", "--allow-empty", "-m", "second"],
    );
    let head = head_of(&repo);
    let fake = Fake::new();
    run_at(&store, &fake, &id, repo.path(), &head).unwrap();
    assert_eq!(fake.starts.borrow().len(), 1);
    let sent = fake.starts.borrow();
    assert_eq!(sent[0]["head"], head);
    let sent_worktree = std::path::Path::new(sent[0]["worktree"].as_str().unwrap())
        .canonicalize()
        .unwrap();
    assert_eq!(sent_worktree, repo.path().canonicalize().unwrap());
    assert_ne!(sent[0]["base"], head);
    assert_eq!(
        git_text_head(repo.path()),
        head,
        "starting verification moved the checkout"
    );
}

fn git_text_head(repo: &std::path::Path) -> String {
    crate::engine::git_cli::git_text(repo, &["rev-parse", "HEAD"])
        .unwrap()
        .trim()
        .to_string()
}

/// `judge_candidate` fails closed: only a settled pass of exactly the
/// candidate lets the target ref move. Each of these is a way the wave could
/// otherwise land a commit nobody verified.
fn judge(
    store: &Store,
    fake: &Fake,
    repo: &tempfile::TempDir,
    id: &str,
    candidate: &str,
) -> (Result<(), String>, usize) {
    let mut sleeps = 0usize;
    let result = judge_candidate_with(store, fake, id, repo.path(), candidate, &mut |wait| {
        sleeps += 1;
        assert!(sleeps < 10_000, "the wait never ended");
        fake.clock.set(fake.clock.get() + wait);
    });
    (result, sleeps)
}

#[test]
fn a_settled_failure_of_the_candidate_is_refused_without_starting_another_run() {
    let (_d, store, repo, id) = setup();
    let head = head_of(&repo);
    store_record(&store, &id, &record(&id, "failed", "settled", &repo, &head));
    let fake = Fake::new();
    let (result, _) = judge(&store, &fake, &repo, &id, &head);
    let why = result.unwrap_err();
    assert!(why.contains("did not pass verification (failed)"), "{why}");
    assert!(fake.starts.borrow().is_empty());
}

#[test]
fn a_could_not_run_record_for_the_candidate_is_refused() {
    let (_d, store, repo, id) = setup();
    let head = head_of(&repo);
    store_record(
        &store,
        &id,
        &record(&id, "", STATE_COULD_NOT_RUN, &repo, &head),
    );
    let fake = Fake::new();
    let (result, _) = judge(&store, &fake, &repo, &id, &head);
    let why = result.unwrap_err();
    assert!(why.contains("could not run"), "{why}");
    assert!(fake.starts.borrow().is_empty());
}

/// No verdict ever arrives: the wait ends at its limit on the test clock with
/// a refusal, after exactly one run was started.
#[test]
fn a_verification_that_never_settles_is_refused_at_the_deadline() {
    let (_d, store, repo, id) = setup();
    crate::test_support::git_in(
        repo.path(),
        &["commit", "-q", "--allow-empty", "-m", "second"],
    );
    let head = head_of(&repo);
    let fake = Fake::new();
    let (result, sleeps) = judge(&store, &fake, &repo, &id, &head);
    let why = result.unwrap_err();
    assert!(why.contains("did not finish within 20 minutes"), "{why}");
    assert_eq!(fake.starts.borrow().len(), 1);
    assert!(sleeps > 1, "the wait did not poll");
}

/// A pass of some other commit (the lane tip, an older merge) does not cover
/// the candidate: a run is started for the candidate and, with no verdict for
/// it, the wait ends in a refusal.
#[test]
fn a_pass_for_a_different_commit_does_not_cover_the_candidate() {
    let (_d, store, repo, id) = setup();
    crate::test_support::git_in(
        repo.path(),
        &["commit", "-q", "--allow-empty", "-m", "second"],
    );
    let head = head_of(&repo);
    let other = "0".repeat(head.len());
    store_record(
        &store,
        &id,
        &record(&id, "passed", "settled", &repo, &other),
    );
    let fake = Fake::new();
    let (result, _) = judge(&store, &fake, &repo, &id, &head);
    assert!(result.is_err(), "{result:?}");
    assert_eq!(fake.starts.borrow().len(), 1, "no run for the candidate");
    assert_eq!(fake.starts.borrow()[0]["head"], head);
}

#[test]
fn a_settled_pass_of_the_candidate_is_accepted() {
    let (_d, store, repo, id) = setup();
    let head = head_of(&repo);
    store_record(&store, &id, &record(&id, "passed", "settled", &repo, &head));
    let fake = Fake::new();
    let (result, _) = judge(&store, &fake, &repo, &id, &head);
    assert_eq!(result, Ok(()));
    assert!(fake.starts.borrow().is_empty());
}

#[test]
fn a_host_that_is_closing_refuses_the_wait() {
    let (_d, store, repo, id) = setup();
    let head = head_of(&repo);
    let fake = Fake::new();
    fake.cancelled.set(true);
    let (result, _) = judge(&store, &fake, &repo, &id, &head);
    assert!(result.unwrap_err().contains("Waylode closed"));
    assert!(fake.starts.borrow().is_empty());
}

/// Five sweeps and a board read, each on its own connection, over a store
/// nobody writes to between them: the evidence table is walked once.
#[test]
fn sweeps_and_a_board_read_of_an_unchanged_store_walk_it_once() {
    use crate::workbench::verification_gate::memo::seam;
    let (_d, store, repo, id) = setup();
    // The claim judges the card through the host's shared memo (`complete_task`
    // has no backend), which walks the table once. That walk is the baseline: a
    // sweep through the fake's own memo is a second memo meeting the store for
    // the first time, so its first read walks once more, and nothing after it
    // does. Nothing writes in between: a probe that watched `data_version`,
    // `schema_version`, the driver connection's `total_changes` and every
    // table's row count across the sweeps saw all of them hold still.
    claim(&store, &repo, &id);
    let path = std::path::PathBuf::from(store.connection().path().unwrap());
    let claimed = seam::walks(&path);
    assert_eq!(claimed, 1, "the claim walks the table once");
    let fake = Fake::new();
    let mut driver = Driver::default();
    let first = driver.sweep(&store, &fake);
    assert_eq!(first.started, 1, "{first:?}");
    assert_eq!(
        seam::walks(&path),
        claimed + 1,
        "the fake's memo walks once for the first sweep"
    );
    let walked = seam::walks(&path);
    for _ in 0..5 {
        assert_eq!(driver.sweep(&store, &fake), Report::default());
    }
    let board = Store::open_readonly(&path).unwrap();
    status_batch(&board, &fake, std::slice::from_ref(&id)).unwrap();
    assert_eq!(
        seam::walks(&path),
        walked,
        "five more sweeps and a board read of an unchanged store walked it again"
    );
}

/// The driver's own connection follows the profile: it is reopened when the
/// file at the path is another file, and not held for one that is gone.
#[test]
fn the_driver_reopens_a_store_that_was_replaced() {
    use crate::workbench::verification_driver::driver_store;
    let memo = Memo::new();
    let verdict_of = |store: &Store| {
        memo.latest(store, "a")
            .unwrap()
            .map(|record| record.outcome)
    };
    let put = |store: &Store, outcome: &str| {
        store
            .evidence_append(
                gate::EVIDENCE_TYPE,
                Some("a"),
                None,
                None,
                &format!(r#"{{"item_id":"a","state":"settled","outcome":"{outcome}"}}"#),
            )
            .unwrap();
    };
    let (dir, path) = profile();
    {
        put(&Store::open(&path).unwrap(), "passed");
    }
    let mut held = None;
    for _ in 0..2 {
        // Same file both times: the connection is kept, not reopened.
        let store = driver_store(Some(path.clone()), &mut held).expect("opens");
        assert_eq!(verdict_of(store).as_deref(), Some("passed"));
    }
    let replacement = dir.path().join("replacement.sqlite");
    {
        put(&Store::open(&replacement).unwrap(), "failed");
    }
    // The held connection keeps the old file open; its log and index go with
    // it so the replacement is not opened against them.
    for suffix in ["-wal", "-shm"] {
        let mut companion = path.clone().into_os_string();
        companion.push(suffix);
        let _ = std::fs::remove_file(companion);
    }
    if cfg!(windows) {
        // Windows will not replace a database a connection holds open (the
        // driver's, and the memo's probe), so there is no replaced file to
        // follow: the move is refused, the connection is kept and still reads
        // the file it opened. (`FileId` knows no identity there, by design.)
        let refused = std::fs::rename(&replacement, &path).unwrap_err();
        assert_eq!(refused.kind(), std::io::ErrorKind::PermissionDenied);
        let kept = driver_store(Some(path.clone()), &mut held).expect("kept");
        assert_eq!(verdict_of(kept).as_deref(), Some("passed"));
        assert!(driver_store(None, &mut held).is_none());
        return;
    }
    std::fs::rename(&replacement, &path).unwrap();
    let after = driver_store(Some(path.clone()), &mut held).expect("reopens");
    assert_eq!(
        verdict_of(after).as_deref(),
        Some("failed"),
        "the connection still read the file that was replaced"
    );
    std::fs::remove_file(&path).unwrap();
    assert!(driver_store(Some(path.clone()), &mut held).is_none());
    assert!(driver_store(None, &mut held).is_none());
}

/// A backend that answers like the real one where it matters to the claim: the
/// base is read from git, and a started verification settles as passed under
/// the request, worktree and head it was sent.
struct Manvi<'a> {
    fake: Fake,
    store: &'a Store,
}

impl Backend for Manvi<'_> {
    fn permit(&self) -> Permit {
        self.fake.permit()
    }
    fn waiting(&self, id: &str) -> Option<&'static str> {
        self.fake.waiting(id)
    }
    fn start(&self, params: Value, by: StartedBy) -> Result<Value, WorkbenchError> {
        let response = self.fake.start(params.clone(), by)?;
        store_record(
            self.store,
            params["item_id"].as_str().unwrap(),
            &json!({
                "request_id": params["request_id"], "item_id": params["item_id"],
                "state": "settled", "outcome": "passed",
                "worktree": params["worktree"], "head": params["head"],
                "criteria": [], "degraded": [],
            }),
        );
        Ok(response)
    }
    fn head_of(&self, worktree: &str) -> Result<String, CommandError> {
        self.fake.head_of(worktree)
    }
    fn base_of(&self, worktree: &str, head: &str) -> Result<String, CommandError> {
        verification_base(std::path::Path::new(worktree), head)
    }
    fn now(&self) -> Instant {
        self.fake.now()
    }
    fn cancelled(&self) -> bool {
        self.fake.cancelled()
    }
    fn memo(&self) -> &Memo {
        self.fake.memo()
    }
}

fn commit(path: &std::path::Path, message: &str) {
    let slug: String = message
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '_' })
        .collect();
    let file = format!("{slug}.txt");
    std::fs::write(path.join(&file), format!("{message}\n")).unwrap();
    crate::test_support::git_in(path, &["add", &file]);
    crate::test_support::git_in(path, &["commit", "-q", "-m", message]);
}

#[test]
fn a_seeded_claim_verified_by_a_manvi_like_backend_leaves_a_passed_record_and_reaches_done() {
    let (_d, store, repo, id) = setup();
    commit(repo.path(), "second");
    claim(&store, &repo, &id);
    let manvi = Manvi {
        fake: Fake::new(),
        store: &store,
    };
    let mut driver = Driver::default();
    assert_eq!(driver.sweep(&store, &manvi).started, 1);
    let shown = status(&store, &manvi, &id).unwrap();
    assert_eq!(shown["state"], "passed", "{shown}");
    assert_eq!(shown["record"]["head"], head_of(&repo));
    assert_eq!(driver.sweep(&store, &manvi).promoted, 1);
    assert_eq!(status_of(&store, &id), "done");
}

#[test]
fn a_claim_whose_branch_moved_on_before_the_verdict_still_reaches_done_once_it_is_on_the_default_branch(
) {
    // The checkout the claim was taken in is the default branch itself, and
    // other work lands on it while Manvi verifies: the commit that was judged
    // is still an ancestor of the tip.
    let (_d, store, repo, id) = setup();
    commit(repo.path(), "second");
    claim(&store, &repo, &id);
    let manvi = Manvi {
        fake: Fake::new(),
        store: &store,
    };
    let mut driver = Driver::default();
    driver.sweep(&store, &manvi);
    commit(repo.path(), "someone else lands work");
    assert_eq!(driver.sweep(&store, &manvi).promoted, 1);
    assert_eq!(status_of(&store, &id), "done");
}

#[test]
fn a_lane_merged_and_removed_after_it_was_verified_reaches_done() {
    let (_d, store, repo, id) = setup();
    commit(repo.path(), "second");
    let parent = tempfile::tempdir().unwrap();
    let lane = parent.path().join("lane");
    crate::test_support::git_in(
        repo.path(),
        &[
            "worktree",
            "add",
            "-q",
            "-b",
            "lane",
            lane.to_str().unwrap(),
        ],
    );
    commit(&lane, "the work");
    let held = complete_task(
        &store,
        lane.to_str().unwrap(),
        &id,
        "done",
        None,
        Some("done"),
        None,
    )
    .unwrap();
    assert_eq!(held["status"], "review", "{held}");
    let manvi = Manvi {
        fake: Fake::new(),
        store: &store,
    };
    let mut driver = Driver::default();
    assert_eq!(driver.sweep(&store, &manvi).started, 1);
    crate::test_support::git_in(
        repo.path(),
        &["merge", "-q", "--no-ff", "-m", "land the lane", "lane"],
    );
    crate::test_support::git_in(
        repo.path(),
        &["worktree", "remove", "--force", lane.to_str().unwrap()],
    );
    assert_eq!(driver.sweep(&store, &manvi).promoted, 1);
    assert_eq!(status_of(&store, &id), "done");
    assert!(logs(&store, &id).contains("moved to done"));
}

#[test]
fn a_passed_lane_that_never_landed_is_not_promoted_and_does_not_spin() {
    let (_d, store, repo, id) = setup();
    commit(repo.path(), "second");
    let parent = tempfile::tempdir().unwrap();
    let lane = parent.path().join("lane");
    crate::test_support::git_in(
        repo.path(),
        &[
            "worktree",
            "add",
            "-q",
            "-b",
            "lane",
            lane.to_str().unwrap(),
        ],
    );
    commit(&lane, "the work");
    complete_task(
        &store,
        lane.to_str().unwrap(),
        &id,
        "done",
        None,
        Some("done"),
        None,
    )
    .unwrap();
    let manvi = Manvi {
        fake: Fake::new(),
        store: &store,
    };
    let mut driver = Driver::default();
    driver.sweep(&store, &manvi);
    crate::test_support::git_in(
        repo.path(),
        &["worktree", "remove", "--force", lane.to_str().unwrap()],
    );
    assert_eq!(driver.sweep(&store, &manvi), Report::default());
    assert_eq!(status_of(&store, &id), "review");
    assert_eq!(driver.sweep(&store, &manvi), Report::default());
}

#[test]
fn a_claim_with_an_empty_range_is_refused_and_says_where_the_target_comes_from() {
    let (_d, store, repo, id) = setup();
    claim(&store, &repo, &id);
    let held = logs(&store, &id);
    assert!(
        held.contains("repo_path"),
        "the held claim names its source: {held}"
    );
    let fake = Fake::new();
    fake.base_is_head.set(true);
    let mut driver = Driver::default();
    assert_eq!(driver.sweep(&store, &fake).could_not_run, 1);
    assert!(fake.starts.borrow().is_empty());
    let after = logs(&store, &id);
    assert!(after.contains("range is empty"), "{after}");
    assert!(after.contains("repo_path"), "{after}");
    assert_eq!(status_of(&store, &id), "review");
}

// ---- Adversarial attacks on the landed-commit relaxation (bl1121w3) ----

/// A lane that was verified (by the Manvi-like backend) and then removed
/// without being merged. Returns the lane parent dir (keep alive), lane path.
fn removed_unlanded_lane(
    store: &Store,
    repo: &tempfile::TempDir,
    id: &str,
    manvi: &Manvi<'_>,
    driver: &mut Driver,
) -> (tempfile::TempDir, std::path::PathBuf) {
    let parent = tempfile::tempdir().unwrap();
    let lane = parent.path().join("lane");
    crate::test_support::git_in(
        repo.path(),
        &[
            "worktree",
            "add",
            "-q",
            "-b",
            "lane",
            lane.to_str().unwrap(),
        ],
    );
    commit(&lane, "the work");
    complete_task(
        store,
        lane.to_str().unwrap(),
        id,
        "done",
        None,
        Some("done"),
        None,
    )
    .unwrap();
    assert_eq!(driver.sweep(store, manvi).started, 1);
    crate::test_support::git_in(
        repo.path(),
        &["worktree", "remove", "--force", lane.to_str().unwrap()],
    );
    (parent, lane)
}

#[test]
fn attack_the_landed_re_ask_is_rate_limited_by_the_backend_clock_and_never_promotes_unlanded_work()
{
    let (_d, store, repo, id) = setup();
    commit(repo.path(), "second");
    let manvi = Manvi {
        fake: Fake::new(),
        store: &store,
    };
    let mut driver = Driver::default();
    let (_p, _lane) = removed_unlanded_lane(&store, &repo, &id, &manvi, &mut driver);
    for minute in 0..5u64 {
        manvi.fake.clock.set(Duration::from_secs(minute * 61));
        assert_eq!(
            driver.sweep(&store, &manvi),
            Report::default(),
            "minute {minute}"
        );
        assert_eq!(status_of(&store, &id), "review");
    }
}

#[test]
fn attack_a_hold_is_re_asked_after_a_minute_and_a_later_landing_then_promotes() {
    let (_d, store, repo, id) = setup();
    commit(repo.path(), "second");
    let manvi = Manvi {
        fake: Fake::new(),
        store: &store,
    };
    let mut driver = Driver::default();
    let (_p, _lane) = removed_unlanded_lane(&store, &repo, &id, &manvi, &mut driver);
    assert_eq!(driver.sweep(&store, &manvi), Report::default());
    crate::test_support::git_in(
        repo.path(),
        &["merge", "-q", "--no-ff", "-m", "land late", "lane"],
    );
    // Inside the minute: still asleep (the gate is not asked), and never a
    // promotion of anything but landed work.
    manvi.fake.clock.set(Duration::from_secs(30));
    let early = driver.sweep(&store, &manvi);
    assert!(early.promoted <= 1, "{early:?}");
    manvi.fake.clock.set(Duration::from_secs(61));
    let late = driver.sweep(&store, &manvi);
    assert_eq!(
        status_of(&store, &id),
        "done",
        "early {early:?} late {late:?}"
    );
}

#[test]
fn attack_a_pass_for_an_unlanded_head_never_promotes_when_the_lane_moved_on() {
    let (_d, store, repo, id) = setup();
    commit(repo.path(), "second");
    let parent = tempfile::tempdir().unwrap();
    let lane = parent.path().join("lane");
    crate::test_support::git_in(
        repo.path(),
        &[
            "worktree",
            "add",
            "-q",
            "-b",
            "lane",
            lane.to_str().unwrap(),
        ],
    );
    commit(&lane, "the work");
    complete_task(
        &store,
        lane.to_str().unwrap(),
        &id,
        "done",
        None,
        Some("done"),
        None,
    )
    .unwrap();
    let manvi = Manvi {
        fake: Fake::new(),
        store: &store,
    };
    let mut driver = Driver::default();
    assert_eq!(driver.sweep(&store, &manvi).started, 1);
    commit(&lane, "newer unverified work");
    for minute in 0..3u64 {
        manvi.fake.clock.set(Duration::from_secs(minute * 61));
        let report = driver.sweep(&store, &manvi);
        assert_eq!(report.promoted, 0, "{report:?}");
        assert_eq!(status_of(&store, &id), "review");
    }
    assert!(!logs(&store, &id).contains("moved to done"));
}

#[test]
fn attack_a_pass_for_a_reset_away_default_branch_commit_never_promotes() {
    let (_d, store, repo, id) = setup();
    commit(repo.path(), "second");
    claim(&store, &repo, &id);
    let manvi = Manvi {
        fake: Fake::new(),
        store: &store,
    };
    let mut driver = Driver::default();
    assert_eq!(driver.sweep(&store, &manvi).started, 1);
    // The default branch is force-moved past the judged commit and the
    // checkout moves on to another line: the judged object still exists.
    crate::test_support::git_in(repo.path(), &["checkout", "-q", "--orphan", "fresh"]);
    // `git checkout --orphan` keeps the prior index staged; clear it so
    // `fresh` genuinely has an unrelated tree.
    crate::test_support::git_in(repo.path(), &["rm", "-q", "-rf", "."]);
    commit(repo.path(), "unrelated root");
    crate::test_support::git_in(repo.path(), &["branch", "-q", "-M", "main"]);
    let report = driver.sweep(&store, &manvi);
    assert_eq!(report.promoted, 0, "{report:?}");
    assert_eq!(status_of(&store, &id), "review");
}

/// A backend whose base is a rewrite of the head, as a symbolic or padded
/// spelling of "the range is empty".
struct Spelled {
    fake: Fake,
    spell: fn(&str) -> String,
}

impl Backend for Spelled {
    fn permit(&self) -> Permit {
        self.fake.permit()
    }
    fn waiting(&self, id: &str) -> Option<&'static str> {
        self.fake.waiting(id)
    }
    fn start(&self, params: Value, by: StartedBy) -> Result<Value, WorkbenchError> {
        self.fake.start(params, by)
    }
    fn head_of(&self, worktree: &str) -> Result<String, CommandError> {
        self.fake.head_of(worktree)
    }
    fn base_of(&self, _: &str, head: &str) -> Result<String, CommandError> {
        Ok((self.spell)(head))
    }
    fn now(&self) -> Instant {
        self.fake.now()
    }
    fn cancelled(&self) -> bool {
        self.fake.cancelled()
    }
    fn memo(&self) -> &Memo {
        self.fake.memo()
    }
}

#[test]
fn attack_a_base_that_spells_the_head_another_way_is_still_an_empty_range() {
    // Hypothetical for the production base reader (it returns full lowercase
    // ids), but the guard is the line of defence if that ever changes.
    type Spelling = (&'static str, fn(&str) -> String);
    let spellings: [Spelling; 4] = [
        ("uppercase", |h| h.to_uppercase()),
        ("trailing newline", |h| format!("{h}\n")),
        ("leading space", |h| format!(" {h}")),
        ("symbolic HEAD", |_| "HEAD".to_owned()),
    ];
    let mut breaks = Vec::new();
    for (label, spell) in spellings {
        let (_d, store, repo, id) = setup();
        claim(&store, &repo, &id);
        let backend = Spelled {
            fake: Fake::new(),
            spell,
        };
        let mut driver = Driver::default();
        let report = driver.sweep(&store, &backend);
        if report.started != 0 || !backend.fake.starts.borrow().is_empty() {
            breaks.push(format!(
                "{label}: started a verification over an empty range"
            ));
        }
    }
    assert!(breaks.is_empty(), "BREAKS:\n{}", breaks.join("\n"));
}

#[test]
fn a_check_that_may_not_be_sent_waits_and_writes_nothing() {
    for (permit, why) in [
        (Permit::Off, "off"),
        (Permit::Ask, "ask"),
        (Permit::Unreadable, "unreadable"),
    ] {
        let (_dir, store, repo, id) = setup();
        claim(&store, &repo, &id);
        let fake = Fake::new();
        fake.permit.set(permit);
        let logs = || {
            crate::workbench::intake::get_item(&store, &id)
                .unwrap()
                .unwrap()["logs"]
                .clone()
        };
        let before = logs();

        let mut driver = Driver::default();
        assert_eq!(driver.sweep(&store, &fake), Report::default(), "{why}");
        // A worktree that is gone is no "could not run" for a check never sent.
        *fake.head_error.borrow_mut() = Some("fatal: not a git repository".into());
        assert_eq!(driver.sweep(&store, &fake), Report::default(), "{why}");
        *fake.head_error.borrow_mut() = None;

        assert!(fake.starts.borrow().is_empty(), "{why}");
        assert_eq!(logs(), before, "{why}");
        assert_eq!(status_of(&store, &id), "review");
        assert_eq!(driver.waiting.get(&id).copied(), Some(why));
        fake.waiting.borrow_mut().clone_from(&driver.waiting);
        let shown = status_batch(&store, &fake, std::slice::from_ref(&id)).unwrap();
        assert_eq!(
            shown["items"][id.as_str()]["waiting"],
            why,
            "a card with no record"
        );
        assert_eq!(shown["items"][id.as_str()]["state"], "none");

        // The answer arrives.
        fake.permit.set(Permit::Send);
        assert_eq!(driver.sweep(&store, &fake).started, 1, "{why}");
        assert!(driver.waiting.is_empty());
    }
}

#[test]
fn an_answer_taken_back_between_the_permit_and_the_start_writes_nothing() {
    let (_dir, store, repo, id) = setup();
    claim(&store, &repo, &id);
    let fake = Fake::new();
    fake.refuses.set(Some(NOT_SENT));
    let mut driver = Driver::default();
    assert_eq!(driver.sweep(&store, &fake), Report::default());
    fake.refuses.set(None);
    assert_eq!(driver.sweep(&store, &fake).started, 1, "nothing held it");
}

#[test]
fn the_permit_is_asked_once_a_sweep_and_only_when_a_card_needs_it() {
    let (_dir, store, repo, id) = setup();
    let fake = Fake::new();
    fake.permit.set(Permit::Off);
    let mut driver = Driver::default();
    driver.sweep(&store, &fake);
    assert_eq!(fake.asked.get(), 0, "no card is waiting");
    claim(&store, &repo, &id);
    for extra in ["gp-two", "gp-three"] {
        let other = filed(&store, &repo, extra, "Another");
        claim(&store, &repo, &other);
    }
    driver.sweep(&store, &fake);
    assert_eq!(fake.asked.get(), 1);
}

#[test]
fn a_candidate_check_that_may_not_be_sent_is_refused_at_once() {
    let (_d, store, repo, id) = setup();
    second_commit(&repo);
    let head = head_of(&repo);
    let fake = Fake::new();
    fake.refuses.set(Some(NOT_SENT));
    fake.permit.set(Permit::Off);
    let (result, sleeps) = judge(&store, &fake, &repo, &id, &head);
    assert_eq!(result, Err("not sent".to_string()));
    assert_eq!(sleeps, 0);
    let written = Memo::new().latest(&store, &id).unwrap();
    assert!(written.is_none(), "{written:?}");
}

#[test]
fn a_candidate_check_refused_for_now_is_asked_again_while_it_may_be_sent() {
    for code in [NOT_SENT, OTHER_MODEL, "model_pending"] {
        let (_d, store, repo, id) = setup();
        second_commit(&repo);
        let head = head_of(&repo);
        let fake = Fake::new();
        fake.refuses.set(Some(code));
        let mut sleeps = 0;
        let result = judge_candidate_with(&store, &fake, &id, repo.path(), &head, &mut |wait| {
            sleeps += 1;
            fake.refuses.set((sleeps < 3).then_some(code));
            fake.clock.set(fake.clock.get() + wait);
        });
        assert!(result.unwrap_err().contains("did not finish"), "{code}");
        assert_eq!(fake.starts.borrow().len(), 1, "{code}");
    }
}

#[test]
fn a_card_that_was_waiting_does_not_become_could_not_run() {
    let (_d, store, repo, id) = setup();
    claim(&store, &repo, &id);
    let fake = Fake::new();
    let mut driver = Driver::default();
    fake.permit.set(Permit::Off);
    driver.sweep(&store, &fake);
    assert_eq!(driver.waiting.get(&id).copied(), Some("off"));
    fake.permit.set(Permit::Send);
    *fake.head_error.borrow_mut() = Some("fatal: not a git repository".into());
    let report = driver.sweep(&store, &fake);
    assert_eq!(report.could_not_run, 0);
    assert_eq!(driver.waiting.get(&id).copied(), Some("off"));
    assert!(Memo::new().latest(&store, &id).unwrap().is_none());
}

#[test]
fn a_check_held_for_another_model_leaves_the_card_waiting() {
    for code in [OTHER_MODEL, "model_pending"] {
        let (_d, store, repo, id) = setup();
        claim(&store, &repo, &id);
        let fake = Fake::new();
        fake.refuses.set(Some(code));
        let mut driver = Driver::default();
        let report = driver.sweep(&store, &fake);
        assert_eq!((report.started, report.could_not_run), (0, 0), "{code}");
        assert_eq!(
            driver.waiting.get(&id).copied(),
            Some("other_model"),
            "{code}"
        );
        assert!(Memo::new().latest(&store, &id).unwrap().is_none(), "{code}");
    }
}

#[test]
fn a_candidate_check_is_not_waited_out_when_waiting_cannot_change_it() {
    for why in [NOT_INSTALLED, OUTDATED, UNPINNED_LOCAL] {
        let (_d, store, repo, id) = setup();
        second_commit(&repo);
        let head = head_of(&repo);
        let fake = Fake::new();
        fake.refuses.set(Some(NOT_SENT));
        fake.refusal.set(why);
        let (result, sleeps) = judge(&store, &fake, &repo, &id, &head);
        assert_eq!((result, sleeps), (Err(why.to_string()), 0));
    }
}

#[test]
fn a_card_on_a_local_choice_that_cannot_be_held_to_says_so() {
    let (_d, store, repo, id) = setup();
    claim(&store, &repo, &id);
    let fake = Fake::new();
    fake.refuses.set(Some(NOT_SENT));
    fake.refusal.set(UNPINNED_LOCAL);
    let mut driver = Driver::default();
    driver.sweep(&store, &fake);
    assert_eq!(driver.waiting.get(&id).copied(), Some("local"));
}
