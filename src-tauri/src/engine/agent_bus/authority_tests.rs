// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

use super::super::*;
use super::*;

const LEAD: &str = "claude:lead";
const WORKER: &str = "claude:worker";
const SID: &str = "aaaaaaaa-1111-4111-8111-111111111111";
const OTHER_SID: &str = "bbbbbbbb-2222-4222-8222-222222222222";

fn paths(of: &[&str]) -> Vec<String> {
    of.iter().map(ToString::to_string).collect()
}

fn limit_on(of: &[&str]) -> HandoffAuthority {
    HandoffAuthority {
        paths: paths(of),
        expires_at_ms: 1_000,
        granted_by: LEAD.into(),
        ..Default::default()
    }
}

// ── paths ────────────────────────────────────────────────────────────────────────────

#[test]
fn a_path_has_one_spelling_and_a_trick_is_refused() {
    for (raw, kept) in [
        ("src", "src"),
        ("src/", "src"),
        ("./src//lib.rs", "src/lib.rs"),
        (" src/**/**/a ", "src/**/a"),
        ("src*/", "src*/**"),
        ("src/**/", "src/**"),
        (".", "**"),
        ("**/", "**"),
    ] {
        let clean = clean_path(raw).unwrap();
        assert_eq!(clean, kept, "{raw:?}");
        assert_eq!(clean_path(&clean).as_deref(), Ok(kept), "said twice");
    }
    for raw in [
        "",
        "  ",
        "/etc/passwd",
        "~/notes",
        "~root",
        "C:/x",
        "..",
        "../up",
        "src/../../up",
        "src/../lib",
        "src\\lib.rs",
        "..\\up",
        "src/a\0b",
        "src/a\nb",
        "src/a\u{200b}b",
        "src /a",
        &"a".repeat(MAX_PATH_BYTES + 1),
    ] {
        assert!(
            clean_path(raw).is_err_and(|why| why.starts_with("authority_invalid:")),
            "{raw:?}"
        );
    }
    let many: Vec<String> = (0..=MAX_PATHS).map(|n| format!("p{n}")).collect();
    assert!(clean_paths(&many).is_err());
    assert!(clean_paths(&many[1..]).is_ok());
    let long: Vec<String> = (0..4).map(|n| format!("{n}{}", "x".repeat(200))).collect();
    assert!(
        clean_paths(&long).is_err(),
        "over what an older build carries"
    );
}

#[test]
fn a_folder_covers_what_is_under_it_and_no_name_that_only_begins_alike() {
    let inside = |of: &[&str], target: &str| allows_path(&paths(of), target);
    assert!(inside(&["src"], "src/a/b.rs"));
    assert!(inside(&["src/a.rs"], "src/a.rs"));
    assert!(inside(&["src/*.rs"], "src/a.rs"));
    assert!(inside(&["**/a.rs"], "a.rs"));
    assert!(inside(&["src/**/test_*"], "src/x/y/test_one"));
    for (of, target) in [
        ("src", "src2/a.rs"),
        ("src", "srcs"),
        ("src", "SRC/a.rs"),
        ("src", "other/src/a.rs"),
        ("src/*.rs", "src/deep/a.rs"),
        ("src/*", "src/deep/a.rs"),
        ("src/a.rs", "src/a.rs2"),
        ("src", "src/../up.rs"),
        ("src", "src\\..\\up.rs"),
        ("src", " src/a.rs"),
        ("src", "src//a.rs"),
        ("src", ""),
    ] {
        assert!(!inside(&[of], target), "{of} / {target:?}");
    }
    // Written by hand or by another build: not a spelling this one gives, so it matches nothing.
    for of in ["src/", "/src", "src/../src", "./src"] {
        assert!(!inside(&[of], "src/a.rs"), "{of}");
    }
}

#[test]
fn a_deep_file_and_a_pattern_of_many_stars_are_answered_at_once() {
    let pattern = "**/a/".repeat(40) + "b";
    let deep = "a/".repeat(MAX_TARGET_NAMES - 1) + "c";
    let started = std::time::Instant::now();
    assert!(!allows_path(&paths(&[&pattern]), &deep));
    assert!(
        !allows_path(&paths(&["**"]), &format!("a/{deep}")),
        "deeper than is judged"
    );
    assert!(!covers(&names_of(&pattern), &names_of(&deep)));
    assert!(started.elapsed() < std::time::Duration::from_secs(5));
}

// ── narrowing ────────────────────────────────────────────────────────────────────────

#[test]
fn a_child_has_to_be_shown_to_fit_inside_its_parent() {
    for (parent, child) in [
        ("src", "src"),
        ("src", "src/lib.rs"),
        ("src", "src/**/*.rs"),
        ("src/**", "src"),
        ("**", "anything/at/all"),
        ("**", "**/*.rs"),
        ("**/*.rs", "**/*.rs"),
        ("**/tests/**", "a/b/tests/**"),
        ("src/*/x", "src/a*/x"),
    ] {
        assert!(
            narrows(&limit_on(&[parent]), &limit_on(&[child])).is_ok(),
            "{child} is inside {parent}"
        );
    }
    for (parent, child) in [
        ("src", "src2"),
        ("src", "SRC"),
        ("src", "**"),
        ("src", "**/lib.rs"),
        ("src", "s*"),
        ("src", "*/lib.rs"),
        ("src/*", "src/**"),
        ("src/*", "src"),
        ("src/a?.rs", "src/a*.rs"),
        ("src/a", "src"),
        ("**/*.rs", "src"),
        // Only a path without wildcards means a folder's contents as well.
        ("**/tests", "a/b/tests/**"),
        // `src/a.rs` may also be a folder, and what is in it is not `src/*.rs`.
        ("src/*.rs", "src/a.rs"),
    ] {
        assert!(
            narrows(&limit_on(&[parent]), &limit_on(&[child])).is_err(),
            "{child} is not shown to be inside {parent}"
        );
    }
    let all = limit_on(&["src", "docs"]);
    assert!(narrows(&all, &limit_on(&["docs/a.md", "src/b.rs"])).is_ok());
    assert!(narrows(&all, &limit_on(&["docs/a.md", "b.rs"])).is_err());
    assert!(
        narrows(&all, &limit_on(&[])).is_err(),
        "no paths is every path"
    );
    assert!(narrows(&limit_on(&[]), &all).is_ok());

    let read_only = HandoffAuthority {
        read_only: true,
        ..limit_on(&["anywhere"])
    };
    assert!(narrows(&all, &read_only).is_ok(), "nothing fits everywhere");
    assert!(narrows(&read_only, &limit_on(&["anywhere"])).is_err());

    let later = HandoffAuthority {
        expires_at_ms: 1_001,
        ..limit_on(&["src"])
    };
    assert!(narrows(&all, &later).is_err());
}

/// Whatever is said to fit does: every path the child matches, its parent matches too.
#[test]
fn nothing_that_is_said_to_fit_reaches_further_than_its_parent() {
    let names = ["a", "b", "*", "a*", "?", "**"];
    let of_up_to_three = |names: &[&str]| -> Vec<String> {
        let mut all: Vec<String> = Vec::new();
        let mut last = vec![String::new()];
        for _ in 0..3 {
            last = last
                .iter()
                .flat_map(|head| names.iter().map(move |name| format!("{head}/{name}")))
                .collect();
            all.extend(last.iter().map(|path| path[1..].to_string()));
        }
        all
    };
    let patterns: BTreeSet<String> = of_up_to_three(&names)
        .iter()
        .map(|raw| clean_path(raw).unwrap())
        .collect();
    let files = of_up_to_three(&["a", "b", "ab"]);
    let matched: Vec<(&String, Vec<bool>)> = patterns
        .iter()
        .map(|p| {
            let one = std::slice::from_ref(p);
            (p, files.iter().map(|file| allows_path(one, file)).collect())
        })
        .collect();
    let mut fits = 0;
    for (parent, wide) in &matched {
        for (child, narrow) in &matched {
            if !covers(&names_of(parent), &names_of(child)) {
                continue;
            }
            fits += 1;
            let escaped = narrow.iter().zip(wide).position(|(n, w)| *n && !*w);
            assert!(
                escaped.is_none(),
                "{child} is said to fit {parent} and reaches {:?}",
                escaped.map(|at| &files[at])
            );
        }
    }
    assert!(fits > patterns.len(), "more than each in itself");
}

fn under(id: &str, authority: HandoffAuthority, suspended: bool) -> Limit {
    Limit {
        handoff_id: id.into(),
        authority,
        suspended,
    }
}

fn asks(of: Option<&[&str]>, read_only: Option<bool>, minutes: Option<u64>) -> AuthorityRequest {
    AuthorityRequest {
        paths: of.map(paths),
        read_only,
        ttl_minutes: minutes,
    }
}

#[test]
fn an_offer_by_a_limited_agent_carries_its_limit_or_a_narrower_one() {
    let settle = |asked: Option<&AuthorityRequest>, limits: &[Limit]| {
        super::settle(asked, limits, WORKER, 0)
    };
    assert_eq!(settle(None, &[]), Ok(None), "no limit is none");
    let free = settle(Some(&asks(Some(&["src/"]), None, None)), &[])
        .unwrap()
        .unwrap();
    assert_eq!(free.paths, ["src"]);
    assert_eq!(free.expires_at_ms, DEFAULT_TTL_MINUTES * 60_000);
    assert!(settle(Some(&asks(None, None, Some(5))), &[]).is_err());
    assert!(settle(Some(&asks(Some(&[]), Some(false), None)), &[]).is_err());

    let own = HandoffAuthority {
        expires_at_ms: 600_000,
        ..limit_on(&["src"])
    };
    let limits = [under("h-1", own.clone(), false)];
    let inherited = settle(None, &limits).unwrap().unwrap();
    assert_eq!(inherited.paths, own.paths);
    assert_eq!(inherited.expires_at_ms, own.expires_at_ms);
    assert_eq!(inherited.parent_handoff.as_deref(), Some("h-1"));
    assert_eq!(inherited.granted_by, WORKER);
    let empty = AuthorityRequest::default();
    assert_eq!(settle(Some(&empty), &limits).unwrap().unwrap(), inherited);

    let less = settle(Some(&asks(Some(&["src/a"]), None, Some(10))), &limits);
    assert_eq!(less.unwrap().unwrap().expires_at_ms, 600_000);
    let review = settle(Some(&asks(None, Some(true), None)), &limits);
    assert_eq!(review.unwrap().unwrap().expires_at_ms, 600_000, "no later");
    for wider in [
        asks(Some(&["docs"]), None, None),
        asks(Some(&["src", "docs"]), None, None),
        asks(Some(&["src/a"]), None, Some(11)),
    ] {
        let why = settle(Some(&wider), &limits).unwrap_err();
        assert!(why.starts_with("authority_refused:"), "{why}");
    }
    let read_only = HandoffAuthority {
        read_only: true,
        ..own.clone()
    };
    let reading = [under("h-r", read_only, false)];
    assert!(settle(Some(&asks(None, Some(false), None)), &reading).is_err());
    assert!(settle(None, &reading).unwrap().unwrap().read_only);

    // Under two, it says which; under none that is not blocked, it waits.
    let docs = HandoffAuthority {
        expires_at_ms: 600_000,
        ..limit_on(&["docs"])
    };
    let two = [limits[0].clone(), under("h-2", docs, false)];
    assert!(settle(None, &two).unwrap_err().contains("h-1, h-2"));
    let fits = settle(Some(&asks(Some(&["docs/a"]), None, None)), &two);
    assert_eq!(
        fits.unwrap().unwrap().parent_handoff.as_deref(),
        Some("h-2")
    );
    assert!(settle(Some(&asks(Some(&["src/a", "docs/a"]), None, None)), &two).is_err());
    let blocked = [under("h-1", own, true)];
    assert!(settle(None, &blocked).unwrap_err().contains("'progress'"));
}

#[test]
fn an_edit_is_allowed_by_any_one_of_the_open_limits() {
    let src = under("h-1", limit_on(&["src"]), false);
    let docs = under("h-2", limit_on(&["docs"]), false);
    let both = [src.clone(), docs.clone()];
    assert!(allows_edit(&both, Some("src/a.rs")));
    assert!(allows_edit(&both, Some("docs/a.md")));
    assert!(!allows_edit(&both, Some("a.rs")));
    assert!(!allows_edit(&both, None), "outside the repository");
    let blocked = [under("h-1", limit_on(&["src"]), true), docs];
    assert!(!allows_edit(&blocked, Some("src/a.rs")));
    let review = HandoffAuthority {
        read_only: true,
        ..limit_on(&[])
    };
    assert!(!allows_edit(
        &[under("h-3", review, false)],
        Some("src/a.rs")
    ));
    let only_a_time = [under("h-4", limit_on(&[]), false)];
    assert!(allows_edit(&only_a_time, None), "no limit on paths");
    let why = refusal(&[src], "/r/a.rs");
    for said in [
        "/r/a.rs",
        "h-1",
        "src",
        "'complete'",
        "'fail'",
        "1970-01-01T00:00:01Z",
    ] {
        assert!(why.contains(said), "{said}: {why}");
    }
}

// ── on the record ────────────────────────────────────────────────────────────────────

struct Repo(tempfile::TempDir);

impl Repo {
    fn new() -> Self {
        let dir = crate::test_support::git_repo();
        crate::test_support::trust_repo(dir.path());
        let repo = Self(dir);
        for (id, sid) in [(LEAD, None), (WORKER, Some(SID))] {
            repo.register(id, sid, None, None);
        }
        repo
    }

    fn path(&self) -> &str {
        self.0.path().to_str().unwrap()
    }

    fn register(&self, id: &str, sid: Option<&str>, role: Option<&str>, turn: Option<&str>) {
        let base = PeerUpsert {
            peer_id: Some(id.into()),
            provider: "claude".into(),
            surface: "external_cli".into(),
            provider_session_id: sid.map(str::to_string),
            role: role.map(str::to_string),
            turn_state: turn.map(str::to_string),
            worktree_path: self.path().to_string(),
            ..Default::default()
        };
        upsert_peer(self.path(), base).unwrap();
    }

    /// What a hook records of `id` with session `sid` in the process that started at `start`.
    fn seen(&self, id: &str, sid: &str, start: u64, (turn, ended): (&str, Option<&str>)) {
        let base = PeerUpsert {
            peer_id: Some(id.into()),
            provider: id.split(':').next().unwrap().into(),
            surface: "external_cli".into(),
            provider_session_id: Some(sid.into()),
            turn_state: Some(turn.into()),
            pid: Some(std::process::id()),
            proc_start_ns: Some(start),
            worktree_path: self.path().to_string(),
            ..Default::default()
        };
        let update = PeerRichUpsert {
            base,
            end_reason: ended.map(str::to_string),
            ..Default::default()
        };
        upsert_peer_with_meta(self.path(), update).unwrap();
    }

    /// An offer of `src/a.rs` and `run` with its claims, from one agent to another.
    fn hand(&self, id: &str, from: &str, to: &str, authority: Option<AuthorityRequest>) {
        let offer = WorkHandoffOffer {
            handoff_id: Some(id.into()),
            title: "title".into(),
            summary: "summary".into(),
            from_peer: from.into(),
            to_peer: to.into(),
            files: paths(&["src/a.rs"]),
            symbols: paths(&["run"]),
            transfer_claims: true,
            authority,
            ..Default::default()
        };
        create_work_handoff(self.path(), MessageOrigin::Agent, offer).unwrap();
    }

    fn record(&self, id: &str) -> AgentWorkHandoff {
        get_work_handoff(self.path(), id).unwrap().unwrap()
    }

    fn lanes(&self) -> PathBuf {
        lanes_dir_for_repo(self.path()).unwrap().1
    }

    fn offer(&self, id: &str, to: &str, authority: Option<AuthorityRequest>) -> AgentWorkHandoff {
        let offer = WorkHandoffOffer {
            handoff_id: Some(id.into()),
            title: "title".into(),
            summary: "summary".into(),
            from_peer: LEAD.into(),
            to_peer: to.into(),
            files: paths(&["src/a.rs"]),
            symbols: paths(&["run"]),
            transfer_claims: true,
            authority,
            ..Default::default()
        };
        create_work_handoff(self.path(), MessageOrigin::Agent, offer)
            .unwrap()
            .0
    }

    fn to(
        &self,
        who: &HandoffActor,
        id: &str,
        next: HandoffStatus,
    ) -> Result<AgentWorkHandoff, String> {
        let origin = MessageOrigin::Agent;
        transition_work_handoff_as(self.path(), origin, who, id, next, None, None)
            .map(|(handoff, _)| handoff)
            .map_err(CommandError::into_message)
    }

    fn end(
        &self,
        who: &HandoffActor,
        id: &str,
        next: HandoffStatus,
    ) -> Result<RecordedResult, String> {
        let check = ResultCheck::default();
        record_handoff_result(self.path(), who, id, next, None, None, check)
            .map(|recorded| recorded.expect("a record"))
            .map_err(CommandError::into_message)
    }

    /// Rewrites the stored record of `id`, as another build or the time would.
    fn rewrite(&self, id: &str, change: impl FnOnce(&mut serde_json::Value)) {
        let path = self.lanes().join(HANDOFFS_FILE);
        let mut state: serde_json::Value =
            serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        let rows = state["handoffs"].as_array_mut().unwrap();
        change(rows.iter_mut().find(|h| h["handoff_id"] == id).unwrap());
        fs::write(&path, state.to_string()).unwrap();
    }

    fn limits_of(&self, session: &str) -> Vec<String> {
        let common = self.0.path().join(".git");
        let limits = limits_on_session(&common, session, now_epoch_ms()).unwrap();
        limits.into_iter().map(|l| l.handoff_id).collect()
    }

    /// Who holds a claim on the offered file, in the lanes and in the file-claims log.
    fn holders(&self) -> (Vec<String>, Vec<Option<String>>) {
        let lanes = list_lanes(self.path())
            .unwrap()
            .into_iter()
            .filter(|lane| lane.claimed_files.iter().any(|f| f == "src/a.rs"))
            .map(|lane| lane.agent_id)
            .collect();
        let logged = crate::insights::claims::read_for_worktree(
            self.0.path(),
            crate::insights::claims::now_ms(),
        )
        .unwrap()
        .rows
        .into_iter()
        .filter(|row| row.path == "src/a.rs")
        .map(|row| row.run_id)
        .collect();
        (lanes, logged)
    }

    fn claim(&self, agent: &str) {
        let (files, symbols) = (paths(&["src/a.rs"]), paths(&["run"]));
        register_or_update_lane(self.path(), agent, "main", None, &[], &files, &symbols).unwrap();
    }
}

fn on_src() -> Option<AuthorityRequest> {
    Some(asks(Some(&["src"]), None, None))
}

fn worker() -> HandoffActor {
    HandoffActor {
        peer_id: WORKER.into(),
        session_id: Some(SID.into()),
        proven: true,
    }
}

#[test]
fn a_limited_handoff_is_moved_only_by_an_agent_shown_to_be_its_own() {
    let repo = Repo::new();
    let offered = repo.offer("h-1", WORKER, on_src());
    let authority = offered.authority.clone().unwrap();
    assert_eq!(
        offered.expires_at_ms,
        Some(authority.expires_at_ms),
        "work cannot start once its limit is over"
    );
    let named = HandoffActor::named(WORKER);
    let sessionless = HandoffActor {
        session_id: None,
        ..worker()
    };
    for who in [&named, &sessionless] {
        let why = repo.to(who, "h-1", HandoffStatus::Accepted).unwrap_err();
        assert!(why.starts_with("handoff_unproven:"), "{why}");
    }
    let person = transition_work_handoff(
        repo.path(),
        MessageOrigin::Person,
        "developer",
        "h-1",
        HandoffStatus::Accepted,
        None,
        None,
    );
    assert!(person
        .unwrap_err()
        .message()
        .starts_with("handoff_unproven:"));
    // Done before it was accepted, the work would have been under no limit.
    let early = repo.end(&worker(), "h-1", HandoffStatus::Completed);
    assert!(early.unwrap_err().starts_with("handoff_not_accepted:"));
    assert!(repo.limits_of(SID).is_empty(), "nothing holds before it");

    let accepted = repo.to(&worker(), "h-1", HandoffStatus::Accepted).unwrap();
    assert_eq!(accepted.accepted_by.as_deref(), Some(WORKER));
    assert_eq!(accepted.accepted_session.as_deref(), Some(SID));
    assert_eq!(repo.limits_of(&SID.to_uppercase()), ["h-1"]);
    assert!(repo.limits_of(OTHER_SID).is_empty());

    for next in [HandoffStatus::Completed, HandoffStatus::Blocked] {
        let spoofed = repo.end(&named, "h-1", next).unwrap_err();
        assert!(spoofed.starts_with("handoff_unproven:"), "{spoofed}");
    }
    let offerer = repo.to(&HandoffActor::named(LEAD), "h-1", HandoffStatus::Cancelled);
    assert!(offerer.unwrap_err().starts_with("handoff_unproven:"));

    repo.end(&worker(), "h-1", HandoffStatus::Blocked).unwrap();
    assert_eq!(repo.limits_of(SID), ["h-1"], "blocked holds on");
    repo.to(&worker(), "h-1", HandoffStatus::InProgress)
        .unwrap();
    let done = repo
        .end(&worker(), "h-1", HandoffStatus::Completed)
        .unwrap();
    assert_eq!(done.handoff.closed_by_peer.as_deref(), Some(WORKER));
    assert_eq!(done.handoff.closed_by_proven, Some(true));
    assert!(repo.limits_of(SID).is_empty(), "over with the handoff");
}

/// `/clear` ends the session and starts another in the same process, which the hooks record as
/// another peer. It is the same agent, so its limit stays. That holds for Claude Code only: a
/// process of another host runs several sessions.
#[test]
fn a_limit_outlives_a_clear_and_reaches_no_other_session_of_the_process() {
    let repo = Repo::new();
    let now = format!("claude:{OTHER_SID}");
    let idle = ("idle", None);
    repo.seen(WORKER, SID, 7, idle);
    repo.offer("h-1", WORKER, on_src());
    let accepted = repo.to(&worker(), "h-1", HandoffStatus::Accepted).unwrap();
    assert_eq!(accepted.accepted_pid, Some(std::process::id()));
    assert_eq!(accepted.accepted_proc_start_ns, Some(7));
    // While the first session runs, a second one in its process is another agent.
    repo.seen(&now, OTHER_SID, 7, idle);
    assert!(repo.limits_of(OTHER_SID).is_empty());

    repo.seen(WORKER, SID, 7, ("exited", Some("clear")));
    assert_eq!(repo.limits_of(OTHER_SID), ["h-1"]);
    let offer = |id: &str, authority: Option<AuthorityRequest>| {
        let offer = WorkHandoffOffer {
            handoff_id: Some(id.into()),
            title: "title".into(),
            summary: "summary".into(),
            from_peer: now.clone(),
            to_peer: "claude:third".into(),
            authority,
            offerer_session: Some(OTHER_SID.into()),
            ..Default::default()
        };
        create_work_handoff(repo.path(), MessageOrigin::Agent, offer)
            .map(|(handoff, _)| handoff.authority)
            .map_err(CommandError::into_message)
    };
    let wider = offer("h-wide", Some(asks(Some(&["**"]), None, None)));
    assert!(wider.unwrap_err().starts_with("authority_refused:"));
    let inherited = offer("h-in", None).unwrap().unwrap();
    assert_eq!(inherited.parent_handoff.as_deref(), Some("h-1"));

    // Another host's session, another process, and an end that is no `/clear`.
    repo.seen("codex:one", "codex-session-1", 7, idle);
    assert!(repo.limits_of("codex-session-1").is_empty());
    let elsewhere = "cccccccc-3333-4333-8333-333333333333";
    repo.seen("claude:elsewhere", elsewhere, 8, idle);
    assert!(repo.limits_of(elsewhere).is_empty());
    repo.seen(WORKER, SID, 7, ("exited", Some("other")));
    assert!(repo.limits_of(OTHER_SID).is_empty());

    // The record of the first session is gone.
    repo.seen(WORKER, SID, 7, ("exited", Some("clear")));
    deregister_peer(repo.path(), WORKER).unwrap();
    assert_eq!(repo.limits_of(OTHER_SID), ["h-1"]);
    let who = HandoffActor {
        peer_id: now.clone(),
        session_id: Some(OTHER_SID.into()),
        proven: true,
    };
    repo.end(&who, "h-1", HandoffStatus::Completed)
        .expect("it is who accepted it");
}

/// A name is free again once its holder is gone. Whoever takes it accepted nothing.
#[test]
fn another_agent_under_the_name_of_the_accepter_has_none_of_its_limits() {
    let repo = Repo::new();
    let idle = ("idle", None);
    repo.seen(WORKER, SID, 7, idle);
    repo.offer("h-1", WORKER, on_src());
    repo.to(&worker(), "h-1", HandoffStatus::Accepted).unwrap();
    let under_its_name = HandoffActor {
        session_id: Some(OTHER_SID.into()),
        ..worker()
    };
    let ends_it = || {
        let why = repo.end(&under_its_name, "h-1", HandoffStatus::Blocked);
        why.map(|done| done.handoff.status)
    };
    deregister_peer(repo.path(), WORKER).unwrap();
    repo.seen(WORKER, OTHER_SID, 8, idle);
    assert!(repo.limits_of(OTHER_SID).is_empty());
    let why = ends_it().unwrap_err();
    assert!(why.starts_with("handoff_accepted_by_another:"), "{why}");

    // The same process that registers again after `/clear` is the one that accepted.
    deregister_peer(repo.path(), WORKER).unwrap();
    repo.seen(WORKER, OTHER_SID, 7, idle);
    assert_eq!(repo.limits_of(OTHER_SID), ["h-1"]);
    assert_eq!(ends_it(), Ok(HandoffStatus::Blocked));
    // So is the session itself, resumed in another process.
    deregister_peer(repo.path(), WORKER).unwrap();
    repo.seen(WORKER, SID, 9, idle);
    assert_eq!(repo.limits_of(SID), ["h-1"]);
}

/// A crash strands no work that carries no limits: who holds the name next can finish it.
#[test]
fn another_session_finishes_work_without_limits_once_its_accepter_has_ended() {
    let repo = Repo::new();
    repo.register("claude:b1", Some(OTHER_SID), Some("builder"), None);
    repo.register(WORKER, Some(SID), Some("builder"), None);
    let second = HandoffActor {
        peer_id: "claude:b1".into(),
        session_id: Some(OTHER_SID.into()),
        proven: true,
    };
    for (id, authority) in [("h-limit", on_src()), ("h-free", None)] {
        repo.offer(id, "builder", authority);
        repo.to(&worker(), id, HandoffStatus::Accepted).unwrap();
        let why = repo.end(&second, id, HandoffStatus::Completed).unwrap_err();
        assert!(why.starts_with("handoff_accepted_by_another:"), "{why}");
    }
    deregister_peer(repo.path(), WORKER).unwrap();
    let why = repo
        .end(&second, "h-limit", HandoffStatus::Completed)
        .unwrap_err();
    assert!(why.starts_with("handoff_accepted_by_another:"), "{why}");
    repo.end(&second, "h-free", HandoffStatus::Completed)
        .expect("its accepter has ended");

    // `/clear` is no end, before the agent registers again and after.
    let here = crate::workbench::process_birth::stamp(std::process::id())
        .expect("this process")
        .start_ns;
    let repo = Repo::new();
    repo.register("claude:b1", Some(OTHER_SID), Some("builder"), None);
    repo.register(WORKER, Some(SID), Some("builder"), None);
    repo.seen(WORKER, SID, here, ("working", None));
    repo.offer("h-1", "builder", None);
    repo.to(&worker(), "h-1", HandoffStatus::Accepted).unwrap();
    let ends_it = || repo.end(&second, "h-1", HandoffStatus::Completed);
    repo.seen(WORKER, SID, here, ("exited", Some("clear")));
    assert!(ends_it().is_err());
    repo.seen(WORKER, THIRD_SID, here, ("working", None));
    assert!(ends_it().is_err());

    // After a crash no record says `exited`: the process is gone.
    let repo = Repo::new();
    repo.register("claude:b1", Some(OTHER_SID), Some("builder"), None);
    repo.register(WORKER, Some(SID), Some("builder"), None);
    repo.seen(WORKER, SID, 7, ("working", None));
    repo.offer("h-1", "builder", None);
    repo.to(&worker(), "h-1", HandoffStatus::Accepted).unwrap();
    repo.end(&second, "h-1", HandoffStatus::Completed)
        .expect("its process is gone");
}

/// `/clear`, a new registration and then a restart of Claude Code: still the agent that accepted.
#[test]
fn a_limit_follows_its_agent_through_a_clear_and_a_restart() {
    let idle = ("idle", None);
    // It registers again under its name, or the hook records the new session under an id of its own.
    for name in [WORKER.to_string(), format!("claude:{OTHER_SID}")] {
        let repo = Repo::new();
        repo.seen(WORKER, SID, 7, idle);
        repo.offer("h-1", WORKER, on_src());
        repo.to(&worker(), "h-1", HandoffStatus::Accepted).unwrap();
        repo.seen(WORKER, SID, 7, ("exited", Some("clear")));
        repo.seen(&name, OTHER_SID, 7, idle);
        let record = repo.record("h-1");
        assert_eq!(record.accepted_session.as_deref(), Some(SID));
        assert_eq!(record.later_sessions, [OTHER_SID]);
        assert_eq!(record.accepted_by.as_deref(), Some(WORKER));
        repo.seen(&name, OTHER_SID, 9, idle);
        assert_eq!(repo.limits_of(OTHER_SID), ["h-1"], "{name}");
        let who = HandoffActor {
            peer_id: name.clone(),
            session_id: Some(OTHER_SID.into()),
            proven: true,
        };
        // Back to the first one, in a process of its own.
        repo.seen(&name, OTHER_SID, 9, ("exited", Some("resume")));
        repo.seen(WORKER, SID, 10, idle);
        assert_eq!(repo.limits_of(SID), ["h-1"], "{name}");
        repo.end(&who, "h-1", HandoffStatus::Completed)
            .expect("it is who accepted it");
    }
}

/// The session between the two clears ran in another process. How it ended there is no matter here.
#[test]
fn a_limit_survives_a_second_clear_after_the_session_between_ended_elsewhere() {
    let idle = ("idle", None);
    let (second, third) = (format!("claude:{OTHER_SID}"), format!("claude:{THIRD_SID}"));
    // It was quit, or it crashed and nothing recorded an end.
    for end in [("exited", Some("prompt_input_exit")), idle] {
        let repo = Repo::new();
        repo.seen(WORKER, SID, 7, idle);
        repo.offer("h-1", WORKER, on_src());
        repo.to(&worker(), "h-1", HandoffStatus::Accepted).unwrap();
        repo.seen(WORKER, SID, 7, ("exited", Some("clear")));
        repo.seen(&second, OTHER_SID, 7, idle);
        repo.seen(&second, OTHER_SID, 7, end);
        // The first one is resumed in a new process.
        repo.seen(WORKER, SID, 10, idle);
        repo.seen(&third, THIRD_SID, 10, idle);
        assert!(repo.limits_of(THIRD_SID).is_empty(), "the first still runs");
        repo.seen(WORKER, SID, 10, ("exited", Some("clear")));
        assert_eq!(repo.limits_of(THIRD_SID), ["h-1"], "{end:?}");
        repo.seen(&third, THIRD_SID, 10, ("working", None));
        let later = repo.record("h-1").later_sessions;
        assert_eq!(later, [OTHER_SID, THIRD_SID], "{end:?}");
    }
}

/// `/resume` opens a conversation that was there before. It is the agent's only where it does that.
#[test]
fn a_conversation_opened_with_resume_is_bound_only_in_that_process() {
    let idle = ("idle", None);
    let resumed = ("exited", Some("resume"));
    let opened = format!("claude:{OTHER_SID}");
    let repo = Repo::new();
    repo.seen(WORKER, SID, 7, idle);
    repo.offer("h-1", WORKER, on_src());
    repo.to(&worker(), "h-1", HandoffStatus::Accepted).unwrap();
    repo.seen(WORKER, SID, 7, resumed);
    repo.seen(&opened, OTHER_SID, 7, idle);
    assert_eq!(repo.limits_of(OTHER_SID), ["h-1"]);
    assert!(repo.record("h-1").later_sessions.is_empty());

    repo.seen(&opened, OTHER_SID, 7, ("exited", Some("prompt_input_exit")));
    repo.seen(WORKER, SID, 10, idle);
    repo.seen(&opened, OTHER_SID, 9, idle);
    assert!(repo.limits_of(OTHER_SID).is_empty());
    let who = HandoffActor {
        peer_id: opened.clone(),
        session_id: Some(OTHER_SID.into()),
        proven: true,
    };
    let why = repo.end(&who, "h-1", HandoffStatus::Completed).unwrap_err();
    assert!(why.starts_with("only the addressee"), "{why}");
    assert_eq!(repo.limits_of(SID), ["h-1"]);

    // The last session that ended there decides: a clear before the resume changes nothing.
    let cleared = format!("claude:{THIRD_SID}");
    repo.seen(WORKER, SID, 10, ("exited", Some("clear")));
    repo.seen(&cleared, THIRD_SID, 10, idle);
    repo.seen(&cleared, THIRD_SID, 10, resumed);
    repo.seen(&opened, OTHER_SID, 10, idle);
    assert_eq!(repo.limits_of(OTHER_SID), ["h-1"]);
    assert_eq!(repo.record("h-1").later_sessions, [THIRD_SID]);
}

/// A handoff to a role can be taken by whoever holds it, and after that only by who took it.
#[test]
fn what_one_holder_of_a_role_accepted_another_cannot_end() {
    let repo = Repo::new();
    repo.register("claude:b1", Some(OTHER_SID), Some("builder"), None);
    repo.register(WORKER, Some(SID), Some("builder"), None);
    let second = HandoffActor {
        peer_id: "claude:b1".into(),
        session_id: Some(OTHER_SID.into()),
        proven: true,
    };
    for (id, authority) in [("h-limit", on_src()), ("h-free", None)] {
        repo.offer(id, "builder", authority);
        repo.to(&worker(), id, HandoffStatus::Accepted).unwrap();
        for next in [HandoffStatus::Completed, HandoffStatus::Failed] {
            let why = repo.end(&second, id, next).unwrap_err();
            assert!(why.starts_with("handoff_accepted_by_another:"), "{why}");
        }
        let why = repo.to(&second, id, HandoffStatus::InProgress).unwrap_err();
        assert!(why.starts_with("handoff_accepted_by_another:"), "{why}");
    }
    // The one that took it goes on when it has given up the role.
    repo.register(WORKER, Some(SID), Some("reviewer"), None);
    repo.end(&worker(), "h-limit", HandoffStatus::Completed)
        .unwrap();
    // A handoff without limits keeps taking the word of a caller nothing is known of.
    let named = repo.end(
        &HandoffActor::named(WORKER),
        "h-free",
        HandoffStatus::Failed,
    );
    assert_eq!(named.unwrap().handoff.closed_by_proven, Some(false));
}

/// A caller nothing is known of may go by a role. That binds the handoff to none of its holders.
#[test]
fn a_handoff_accepted_under_a_role_stays_with_its_addressee() {
    let repo = Repo::new();
    repo.register(WORKER, Some(SID), Some("builder"), None);
    repo.offer("h-1", WORKER, None);
    let accepted = repo.to(
        &HandoffActor::named("builder"),
        "h-1",
        HandoffStatus::Accepted,
    );
    assert_eq!(accepted.unwrap().accepted_by, None);
    repo.end(&HandoffActor::named(WORKER), "h-1", HandoffStatus::Failed)
        .unwrap();
}

#[test]
fn a_limit_holds_to_its_last_millisecond_and_not_at_its_end() {
    let repo = Repo::new();
    repo.offer("h-1", WORKER, on_src());
    let accepted = repo.to(&worker(), "h-1", HandoffStatus::Accepted).unwrap();
    let end = accepted.authority.as_ref().unwrap().expires_at_ms;
    let held = |now: u64| {
        let one = std::slice::from_ref(&accepted);
        authority_for_session(one, &[], Some(SID), None, now).len()
    };
    assert_eq!((held(end - 1), held(end), held(end + 1)), (1, 0, 0));
    // The peer keeps its limit in a new session of its own.
    let one = std::slice::from_ref(&accepted);
    let renewed = authority_for_session(one, &[], Some(OTHER_SID), Some(WORKER), end - 1);
    assert_eq!(renewed.len(), 1);
}

#[test]
fn a_limited_agent_cannot_offer_more_than_it_has_under_any_name() {
    let repo = Repo::new();
    repo.offer("h-1", WORKER, on_src());
    repo.to(&worker(), "h-1", HandoffStatus::Accepted).unwrap();
    let offer = |from: &str, id: &str, authority: Option<AuthorityRequest>| {
        let offer = WorkHandoffOffer {
            handoff_id: Some(id.into()),
            title: "title".into(),
            summary: "summary".into(),
            from_peer: from.into(),
            to_peer: "claude:third".into(),
            authority,
            offerer_session: Some(SID.into()),
            ..Default::default()
        };
        create_work_handoff(repo.path(), MessageOrigin::Agent, offer)
            .map(|(handoff, _)| handoff.authority)
            .map_err(CommandError::into_message)
    };
    for (n, from) in [WORKER, "claude:a-name-nobody-has"].into_iter().enumerate() {
        let inherited = offer(from, &format!("h-in-{n}"), None).unwrap().unwrap();
        assert_eq!(inherited.paths, ["src"]);
        assert_eq!(inherited.parent_handoff.as_deref(), Some("h-1"));
        let wider = offer(
            from,
            &format!("h-wide-{n}"),
            Some(asks(Some(&["**"]), None, None)),
        );
        assert!(wider.unwrap_err().starts_with("authority_refused:"));
    }
    let rows = read_messages(repo.path(), None, 0).unwrap().messages;
    assert!(
        rows.iter().all(|m| !m.body.contains("h-wide")),
        "a refused offer reaches nobody"
    );
    let row = rows.iter().find(|m| m.body.contains("h-in-0")).unwrap();
    let body: serde_json::Value = serde_json::from_str(&row.body).unwrap();
    assert_eq!(body["authority"]["paths"], serde_json::json!(["src"]));

    repo.end(&worker(), "h-1", HandoffStatus::Completed)
        .unwrap();
    assert_eq!(offer(WORKER, "h-after", None), Ok(None), "free again");
}

#[cfg(unix)]
#[test]
fn a_limit_names_no_protected_path_and_none_that_leads_out() {
    let repo = Repo::new();
    std::os::unix::fs::symlink("/etc", repo.0.path().join("out")).unwrap();
    for path in [
        "out",
        "out/passwd",
        ".git/hooks",
        ".mcp.json",
        ".claude/settings.json",
    ] {
        let why = asks(Some(&[path]), None, None).checked(repo.0.path());
        assert!(why.is_err_and(|why| why.contains("protected")), "{path}");
    }
    for minutes in [0, MAX_TTL_MINUTES + 1] {
        assert!(asks(Some(&["src"]), None, Some(minutes))
            .checked(repo.0.path())
            .is_err());
    }
    assert!(asks(Some(&["src"]), None, Some(1))
        .checked(repo.0.path())
        .is_ok());
}

/// A record of a build without limits has none, and one that such a build stripped has none left:
/// what is missing is never made up.
#[test]
fn a_record_without_the_field_has_no_limit() {
    let repo = Repo::new();
    repo.offer("h-old", WORKER, on_src());
    repo.to(&worker(), "h-old", HandoffStatus::Accepted)
        .unwrap();
    assert_eq!(repo.limits_of(SID), ["h-old"]);
    repo.rewrite("h-old", |row| {
        let row = row.as_object_mut().unwrap();
        for new in [
            "authority",
            "accepted_by",
            "accepted_session",
            "accepted_pid",
            "accepted_proc_start_ns",
            "claims_moved",
            "moved_files",
            "moved_symbols",
        ] {
            row.remove(new);
        }
    });
    assert!(repo.limits_of(SID).is_empty());
    let stored = get_work_handoff(repo.path(), "h-old").unwrap().unwrap();
    assert_eq!((stored.authority, stored.accepted_by), (None, None));
    repo.end(
        &HandoffActor::named(WORKER),
        "h-old",
        HandoffStatus::Completed,
    )
    .expect("held to what its record says");
}

/// A build without these fields carries what it does not know, up to a size and a count. The
/// longest a record can have stays inside both, so that build drops no limit.
#[test]
fn an_older_build_has_room_for_the_largest_limit() {
    let (name, id) = ("p".repeat(128), "h".repeat(64));
    let each = (MAX_PATHS_JSON_BYTES - 2) / 2 - 3;
    let authority = HandoffAuthority {
        paths: clean_paths(&["a".repeat(each.min(MAX_PATH_BYTES)), "b".repeat(200)]).unwrap(),
        read_only: true,
        expires_at_ms: u64::MAX,
        granted_by: name.clone(),
        parent_handoff: Some(id),
    };
    let paths = serde_json::to_string(&authority.paths).unwrap().len();
    let fields = serde_json::json!({
        "authority": authority, "accepted_by": name, "accepted_session": name,
        "accepted_pid": u32::MAX, "accepted_proc_start_ns": u64::MAX,
        "closed_by_peer": name, "closed_by_proven": false, "claims_moved": true,
    });
    let largest = fields.to_string().len() - paths + MAX_PATHS_JSON_BYTES;
    assert!(largest < extras::MAX_EXTRA_BYTES, "{largest}");
    // With the two lists of moved claims, which come after these and may be left out.
    assert!(fields.as_object().unwrap().len() + 2 < extras::MAX_EXTRA_FIELDS);
}

#[test]
fn limits_that_cannot_be_read_are_an_error_and_not_an_answer() {
    let repo = Repo::new();
    repo.offer("h-1", WORKER, on_src());
    repo.to(&worker(), "h-1", HandoffStatus::Accepted).unwrap();
    let common = repo.0.path().join(".git");
    let look = |session: &str| limits_on_session(&common, session, now_epoch_ms());
    assert!(look("").is_err(), "nobody to look up");
    // A status of a newer build, on a handoff this session accepted under limits.
    repo.rewrite("h-1", |row| row["status"] = "paused".into());
    assert!(look(SID).is_err_and(|why| why.contains("h-1")));
    assert_eq!(look(OTHER_SID), Ok(Vec::new()));
    repo.rewrite("h-1", |row| row["status"] = "accepted".into());
    // Its own session is on the record, so the registry is not needed for it.
    fs::write(repo.lanes().join(PEERS_FILE), "{").unwrap();
    assert_eq!(look(SID).unwrap().len(), 1);
    assert!(look(OTHER_SID).is_err());
    fs::write(repo.lanes().join(HANDOFFS_FILE), "{").unwrap();
    assert!(look(SID).is_err());
    fs::remove_file(repo.lanes().join(HANDOFFS_FILE)).unwrap();
    assert_eq!(look(SID), Ok(Vec::new()), "no handoffs at all");
}

/// A limit that is over asks nobody who they are.
#[test]
fn only_a_limit_that_holds_now_counts_as_one() {
    let repo = Repo::new();
    let common = repo.0.path().join(".git");
    let any = || has_limits(&common, now_epoch_ms());
    repo.offer("h-1", WORKER, on_src());
    assert!(!any(), "only offered");
    repo.to(&worker(), "h-1", HandoffStatus::Accepted).unwrap();
    assert!(any());
    let end = repo.record("h-1").authority.unwrap().expires_at_ms;
    assert!(!has_limits(&common, end));
    repo.end(&worker(), "h-1", HandoffStatus::Completed)
        .unwrap();
    assert!(!any());
    fs::write(repo.lanes().join(PEERS_FILE), "{").unwrap();
    let look = limits_on_session(&common, OTHER_SID, now_epoch_ms());
    assert_eq!(look, Ok(Vec::new()), "the registry is not needed for it");
}

// ── claims ───────────────────────────────────────────────────────────────────────────

fn held_by(name: &str) -> (Vec<String>, Vec<Option<String>>) {
    (vec![name.to_string()], vec![Some(name.to_string())])
}

/// Offers and accepts `id`, which moves the offerer's claims to the worker.
fn claims_moved(repo: &Repo, id: &str, authority: Option<AuthorityRequest>) {
    repo.claim(LEAD);
    repo.offer(id, WORKER, authority);
    repo.to(&worker(), id, HandoffStatus::Accepted).unwrap();
    assert_eq!(repo.holders(), held_by(WORKER));
}

#[test]
fn claims_of_a_limited_handoff_go_back_when_it_ends() {
    for (id, next) in [
        ("h-done", HandoffStatus::Completed),
        ("h-failed", HandoffStatus::Failed),
    ] {
        let repo = Repo::new();
        claims_moved(&repo, id, on_src());
        repo.end(&worker(), id, HandoffStatus::Blocked).unwrap();
        assert_eq!(repo.holders(), held_by(WORKER), "blocked work may resume");
        let ended = repo.end(&worker(), id, next).unwrap().handoff;
        assert!(!ended.claims_moved);
        assert_eq!(repo.holders(), held_by(LEAD), "{id}");
        let lanes = list_lanes(repo.path()).unwrap();
        let lead = lanes.iter().find(|l| l.agent_id == LEAD).unwrap();
        assert_eq!(lead.claimed_symbols, ["run"]);
    }
    // By the transition path as well, and by a person.
    let repo = Repo::new();
    claims_moved(&repo, "h-person", on_src());
    transition_work_handoff(
        repo.path(),
        MessageOrigin::Person,
        "developer",
        "h-person",
        HandoffStatus::Cancelled,
        None,
        None,
    )
    .unwrap();
    assert_eq!(repo.holders(), held_by(LEAD));
}

/// Of two agents that hold the role a handoff is for, the one that accepted it has the claims.
#[test]
fn claims_of_a_limited_handoff_to_a_role_go_to_who_accepted_it_and_back() {
    let repo = Repo::new();
    repo.register("claude:b1", Some(OTHER_SID), Some("builder"), None);
    repo.register(WORKER, Some(SID), Some("builder"), None);
    repo.claim(LEAD);
    repo.offer("h-1", "builder", on_src());
    repo.to(&worker(), "h-1", HandoffStatus::Accepted).unwrap();
    assert_eq!(repo.holders(), held_by(WORKER));
    repo.end(&worker(), "h-1", HandoffStatus::Failed).unwrap();
    assert_eq!(repo.holders(), held_by(LEAD));
}

#[test]
fn claims_of_a_limited_handoff_go_back_once_its_time_has_passed() {
    let repo = Repo::new();
    claims_moved(&repo, "h-1", on_src());
    repo.offer("h-before", "claude:c", None);
    assert_eq!(repo.holders(), held_by(WORKER), "its time has not passed");
    repo.rewrite("h-1", |row| row["authority"]["expires_at_ms"] = 1.into());
    // Any handoff write will do, as with a lapsed offer.
    repo.offer("h-after", "claude:c", None);
    assert_eq!(repo.holders(), held_by(LEAD));
    // Once: what the offerer does with them next is its own affair.
    release_lane(repo.path(), LEAD).unwrap();
    repo.offer("h-later", "claude:c", None);
    assert!(repo.holders().0.is_empty());
}

#[test]
fn claims_of_an_offerer_that_is_gone_are_released() {
    let repo = Repo::new();
    claims_moved(&repo, "h-1", on_src());
    repo.register(LEAD, None, None, Some("exited"));
    repo.end(&worker(), "h-1", HandoffStatus::Completed)
        .unwrap();
    assert_eq!(repo.holders(), (Vec::new(), Vec::new()));
}

#[test]
fn claims_the_receiver_gave_to_another_stay_there() {
    let repo = Repo::new();
    claims_moved(&repo, "h-1", on_src());
    repo.register("claude:third", Some(OTHER_SID), None, None);
    transfer_claims_atomic(
        repo.path(),
        WORKER,
        "claude:third",
        &paths(&["src/a.rs"]),
        &paths(&["run"]),
        None,
    )
    .unwrap();
    repo.end(&worker(), "h-1", HandoffStatus::Completed)
        .unwrap();
    assert_eq!(repo.holders(), held_by("claude:third"));
}

const THIRD: &str = "claude:third";
const THIRD_SID: &str = "cccccccc-3333-4333-8333-333333333333";

fn third() -> HandoffActor {
    HandoffActor {
        peer_id: THIRD.into(),
        session_id: Some(THIRD_SID.into()),
        proven: true,
    }
}

/// The lead's claims went to the worker with `h-1`, and from it to the third with `h-2`.
fn handed_down() -> Repo {
    let repo = Repo::new();
    repo.register(THIRD, Some(THIRD_SID), None, None);
    claims_moved(&repo, "h-1", on_src());
    repo.hand("h-2", WORKER, THIRD, None);
    repo.to(&third(), "h-2", HandoffStatus::Accepted).unwrap();
    assert_eq!(repo.holders(), held_by(THIRD));
    let (first, second) = (repo.record("h-1"), repo.record("h-2"));
    let end = |h: &AgentWorkHandoff| h.authority.as_ref().unwrap().expires_at_ms;
    assert_eq!(end(&first), end(&second), "a limit handed on ends with it");
    repo
}

#[test]
fn claims_handed_down_a_chain_come_back_to_its_first_offerer() {
    // Both run out at once.
    let repo = handed_down();
    for id in ["h-1", "h-2"] {
        repo.rewrite(id, |row| row["authority"]["expires_at_ms"] = 1.into());
    }
    repo.offer("h-after", "claude:c", None);
    assert_eq!(repo.holders(), held_by(LEAD));

    // The first ends while the last one still works.
    let repo = handed_down();
    let done = repo.end(&worker(), "h-1", HandoffStatus::Completed);
    assert!(done.unwrap().handoff.claims_moved, "not given back yet");
    assert_eq!(repo.holders(), held_by(THIRD));
    let done = repo.end(&third(), "h-2", HandoffStatus::Completed);
    assert!(!done.unwrap().handoff.claims_moved);
    assert_eq!(repo.holders(), held_by(LEAD));
    assert!(!repo.record("h-1").claims_moved);

    // The one in the middle has left.
    let repo = handed_down();
    repo.end(&worker(), "h-1", HandoffStatus::Completed)
        .unwrap();
    repo.register(WORKER, Some(SID), None, Some("exited"));
    repo.end(&third(), "h-2", HandoffStatus::Completed).unwrap();
    assert_eq!(repo.holders(), held_by(LEAD));
}

/// The one in the middle had work of two agents, handed on both as one, and left.
#[test]
fn claims_of_two_offerers_each_go_back_to_their_own() {
    let repo = Repo::new();
    let lane_of = |file: &str| -> Vec<String> {
        let lanes = list_lanes(repo.path()).unwrap();
        lanes
            .into_iter()
            .filter(|lane| lane.claimed_files.iter().any(|f| f == file))
            .map(|lane| lane.agent_id)
            .collect()
    };
    let hand = |id: &str, from: &str, to: &HandoffActor, files: &[&str]| {
        let offer = WorkHandoffOffer {
            handoff_id: Some(id.into()),
            title: "title".into(),
            summary: "summary".into(),
            from_peer: from.into(),
            to_peer: to.peer_id.clone(),
            files: paths(files),
            transfer_claims: true,
            authority: on_src(),
            ..Default::default()
        };
        create_work_handoff(repo.path(), MessageOrigin::Agent, offer).unwrap();
        repo.to(to, id, HandoffStatus::Accepted).unwrap();
    };
    repo.register(THIRD, Some(THIRD_SID), None, None);
    repo.register("claude:dora", None, None, None);
    for (who, file) in [(LEAD, "src/a.rs"), ("claude:dora", "src/d.rs")] {
        let files = paths(&[file]);
        register_or_update_lane(repo.path(), who, "main", None, &[], &files, &[]).unwrap();
    }
    hand("h-1", LEAD, &worker(), &["src/a.rs"]);
    hand("h-2", "claude:dora", &worker(), &["src/d.rs"]);
    hand("h-3", WORKER, &third(), &["src/a.rs", "src/d.rs"]);
    assert_eq!(lane_of("src/a.rs"), [THIRD]);
    assert_eq!(lane_of("src/d.rs"), [THIRD]);
    repo.register(WORKER, Some(SID), None, Some("exited"));
    repo.end(&third(), "h-3", HandoffStatus::Completed).unwrap();
    assert_eq!(lane_of("src/a.rs"), [LEAD]);
    assert_eq!(lane_of("src/d.rs"), ["claude:dora"]);
}

#[test]
fn a_receiver_keeps_the_claims_it_had_before_the_handoff() {
    let repo = Repo::new();
    repo.claim(WORKER);
    repo.offer("h-1", WORKER, on_src());
    let accepted = repo.to(&worker(), "h-1", HandoffStatus::Accepted).unwrap();
    assert!(!accepted.claims_moved, "the offerer had none to give");
    repo.end(&worker(), "h-1", HandoffStatus::Completed)
        .unwrap();
    assert_eq!(repo.holders().0, [WORKER]);
}

#[test]
fn claims_another_open_handoff_needs_go_back_when_that_one_ends() {
    let repo = Repo::new();
    claims_moved(&repo, "h-1", on_src());
    repo.offer("h-2", WORKER, on_src());
    let second = repo.to(&worker(), "h-2", HandoffStatus::Accepted).unwrap();
    assert!(!second.claims_moved, "the first one moved them");
    let first = repo.end(&worker(), "h-1", HandoffStatus::Completed);
    let first = first.unwrap().handoff;
    assert!(first.claims_moved);
    assert_eq!(first.moved_files, ["src/a.rs"]);
    assert_eq!(repo.holders(), held_by(WORKER));
    repo.end(&worker(), "h-2", HandoffStatus::Completed)
        .unwrap();
    assert_eq!(repo.holders(), held_by(LEAD));
    assert!(!repo.record("h-1").claims_moved);
}

#[test]
fn claims_wait_for_an_offerer_whose_branch_is_being_restacked() {
    let repo = Repo::new();
    let lead = PeerUpsert {
        peer_id: Some(LEAD.into()),
        provider: "claude".into(),
        branch: Some("feat/lead".into()),
        worktree_path: repo.path().to_string(),
        ..Default::default()
    };
    upsert_peer(repo.path(), lead).unwrap();
    claims_moved(&repo, "h-1", on_src());
    let hold = restack_hold::take(repo.path(), "feat/lead", None).unwrap();
    let done = repo.end(&worker(), "h-1", HandoffStatus::Completed);
    assert!(done.unwrap().handoff.claims_moved);
    assert_eq!(repo.holders(), held_by(WORKER), "nobody else could hold it");
    drop(hold);
    repo.offer("h-after", "claude:c", None);
    assert_eq!(repo.holders(), held_by(LEAD));
    assert!(!repo.record("h-1").claims_moved);
}

#[test]
fn claims_of_a_handoff_without_limits_stay_with_its_receiver() {
    let repo = Repo::new();
    claims_moved(&repo, "h-1", None);
    repo.end(&worker(), "h-1", HandoffStatus::Completed)
        .unwrap();
    assert_eq!(repo.holders(), held_by(WORKER));
}
