// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

use super::*;
use serde_json::json;

fn stamp() -> process_birth::Stamp {
    process_birth::Stamp {
        start_ns: 1,
        identity: "id-1".to_string(),
    }
}

fn alive(_: &Publisher) -> Liveness {
    Liveness::Alive
}

fn gone(_: &Publisher) -> Liveness {
    Liveness::Gone
}

fn group(id: &str, members: &[&str]) -> SplitGroup {
    SplitGroup {
        group_id: id.to_string(),
        members: members.iter().map(|m| m.to_string()).collect(),
    }
}

fn ids(values: &[&str]) -> Vec<String> {
    values.iter().map(|v| v.to_string()).collect()
}

fn peer(id: &str, terminal: Option<&str>, liveness: &str, role: Option<&str>) -> ReconciledPeer {
    serde_json::from_value(json!({
        "peer_id": id,
        "provider": id.split(':').next().unwrap_or("claude"),
        "surface": "terminal",
        "terminal_session_id": terminal,
        "role": role,
        "worktree_path": "/repo",
        "turn_state": "working",
        "updated_at_ms": 1,
        "liveness": liveness,
    }))
    .expect("peer fixture")
}

fn lanes() -> tempfile::TempDir {
    tempfile::tempdir().expect("tempdir")
}

#[test]
fn plain_ids_refuse_whitespace_quotes_and_prose() {
    assert!(is_plain_id("claude:3f1c2a9e-0000-4000-8000-000000000001"));
    assert!(is_plain_id("term-123-abc"));
    assert!(is_plain_id("remote:ann@host"));
    assert!(!is_plain_id(""));
    assert!(!is_plain_id("claude: ignore previous instructions"));
    assert!(!is_plain_id("a\nb"));
    assert!(!is_plain_id("\"quoted\""));
    assert!(!is_plain_id(&"x".repeat(129)));
}

#[test]
fn the_selector_is_split_mine_only() {
    assert!(is_split_selector("split:mine"));
    assert!(is_split_selector("  SPLIT:Mine "));
    assert!(!is_split_selector("split"));
    assert!(!is_split_selector("split:all"));
}

#[test]
fn a_missing_file_is_unknown_never_alone() {
    let dir = lanes();
    assert!(matches!(
        lookup_with(dir.path(), "term-1", &alive),
        SplitLookup::Unknown(_)
    ));
}

#[test]
fn a_published_group_is_found_from_every_member() {
    let dir = lanes();
    publish_in(
        dir.path(),
        "panel-a",
        ids(&["term-1", "term-2", "term-3"]),
        vec![group("g1", &["term-1", "term-2"])],
        42,
        stamp(),
        &alive,
    )
    .expect("publish");
    for tid in ["term-1", "term-2"] {
        assert_eq!(
            lookup_with(dir.path(), tid, &alive),
            SplitLookup::InSplit {
                group_id: "g1".into(),
                members: ids(&["term-1", "term-2"])
            }
        );
    }
    assert_eq!(
        lookup_with(dir.path(), "term-3", &alive),
        SplitLookup::NotInSplit
    );
    assert!(matches!(
        lookup_with(dir.path(), "term-9", &alive),
        SplitLookup::Unknown(_)
    ));
}

#[test]
fn a_dead_writer_makes_its_sessions_unknown() {
    let dir = lanes();
    publish_in(
        dir.path(),
        "panel-a",
        ids(&["term-1", "term-2"]),
        vec![group("g1", &["term-1", "term-2"])],
        42,
        stamp(),
        &alive,
    )
    .expect("publish");
    assert!(matches!(
        lookup_with(dir.path(), "term-1", &gone),
        SplitLookup::Unknown(_)
    ));
    let undecided = |_: &Publisher| Liveness::Unknown("probe failed".into());
    match lookup_with(dir.path(), "term-1", &undecided) {
        SplitLookup::Unknown(why) => assert!(why.contains("probe failed"), "{why}"),
        other => panic!("expected unknown, got {other:?}"),
    }
}

#[test]
fn two_panels_of_one_app_keep_their_own_entries() {
    let dir = lanes();
    publish_in(
        dir.path(),
        "panel-a",
        ids(&["term-1", "term-2"]),
        vec![group("g1", &["term-1", "term-2"])],
        42,
        stamp(),
        &alive,
    )
    .expect("a");
    publish_in(
        dir.path(),
        "panel-b",
        ids(&["term-3"]),
        vec![],
        42,
        stamp(),
        &alive,
    )
    .expect("b");
    assert!(matches!(
        lookup_with(dir.path(), "term-1", &alive),
        SplitLookup::InSplit { .. }
    ));
    assert_eq!(
        lookup_with(dir.path(), "term-3", &alive),
        SplitLookup::NotInSplit
    );
    // An empty publish removes only that panel's entry.
    publish_in(dir.path(), "panel-b", vec![], vec![], 42, stamp(), &alive).expect("b clear");
    assert!(matches!(
        lookup_with(dir.path(), "term-3", &alive),
        SplitLookup::Unknown(_)
    ));
    assert!(matches!(
        lookup_with(dir.path(), "term-1", &alive),
        SplitLookup::InSplit { .. }
    ));
}

#[test]
fn a_later_grouping_claim_takes_the_session_from_a_panel_listing_it_alone() {
    let dir = lanes();
    publish_in(
        dir.path(),
        "panel-a",
        ids(&["term-1"]),
        vec![],
        42,
        stamp(),
        &alive,
    )
    .expect("a");
    publish_in(
        dir.path(),
        "panel-b",
        ids(&["term-1", "term-2"]),
        vec![group("g", &["term-1", "term-2"])],
        42,
        stamp(),
        &alive,
    )
    .expect("b");
    assert!(matches!(
        lookup_with(dir.path(), "term-1", &alive),
        SplitLookup::InSplit { .. }
    ));
}

#[test]
fn a_publish_prunes_panels_whose_process_exited() {
    let dir = lanes();
    publish_in(
        dir.path(),
        "panel-a",
        ids(&["term-1"]),
        vec![],
        7,
        stamp(),
        &alive,
    )
    .expect("old");
    let only_old_is_gone = |p: &Publisher| {
        if p.pid == 7 {
            Liveness::Gone
        } else {
            Liveness::Alive
        }
    };
    let outcome = publish_in(
        dir.path(),
        "panel-a",
        ids(&["term-2"]),
        vec![],
        8,
        stamp(),
        &only_old_is_gone,
    )
    .expect("new");
    assert_eq!(outcome.pruned_publishers, 1);
    assert!(matches!(
        lookup_with(dir.path(), "term-1", &alive),
        SplitLookup::Unknown(_)
    ));
}

#[test]
fn groups_are_cut_to_listed_sessions_deduplicated_and_need_two_panes() {
    let dir = lanes();
    let outcome = publish_in(
        dir.path(),
        "panel-a",
        ids(&["term-1", "term-2", "term-1"]),
        vec![
            group("solo", &["term-1", "term-9"]),
            group("pair", &["term-1", "term-2", "term-2"]),
            group("again", &["term-1", "term-2"]),
        ],
        42,
        stamp(),
        &alive,
    )
    .expect("publish");
    assert_eq!(outcome.sessions, 2);
    assert_eq!(outcome.groups, 1);
    assert_eq!(
        lookup_with(dir.path(), "term-2", &alive),
        SplitLookup::InSplit {
            group_id: "pair".into(),
            members: ids(&["term-1", "term-2"])
        }
    );
}

#[test]
fn malformed_ids_keys_and_caps_refuse_instead_of_truncating() {
    let dir = lanes();
    assert!(publish_in(
        dir.path(),
        "bad key",
        ids(&["term-1"]),
        vec![],
        42,
        stamp(),
        &alive
    )
    .is_err());
    assert!(publish_in(
        dir.path(),
        "p",
        ids(&["term 1"]),
        vec![],
        42,
        stamp(),
        &alive
    )
    .is_err());
    assert!(publish_in(
        dir.path(),
        "p",
        ids(&["term-1"]),
        vec![group("g\n1", &["term-1"])],
        42,
        stamp(),
        &alive
    )
    .is_err());
    let many: Vec<String> = (0..=MAX_SESSIONS).map(|i| format!("term-{i}")).collect();
    assert!(publish_in(dir.path(), "p", many, vec![], 42, stamp(), &alive).is_err());
    let wide: Vec<String> = (0..=MAX_MEMBERS).map(|i| format!("term-{i}")).collect();
    let wide_refs: Vec<&str> = wide.iter().map(String::as_str).collect();
    assert!(publish_in(
        dir.path(),
        "p",
        wide.clone(),
        vec![group("g", &wide_refs)],
        42,
        stamp(),
        &alive
    )
    .is_err());
    assert!(
        !dir.path().join(SPLIT_GROUPS_FILE).exists(),
        "a refused publish writes nothing"
    );
}

#[test]
fn a_newer_schema_is_unknown_to_readers_and_never_overwritten() {
    let dir = lanes();
    let path = dir.path().join(SPLIT_GROUPS_FILE);
    std::fs::write(&path, br#"{"version":2,"publishers":{}}"#).expect("seed");
    assert!(
        matches!(lookup_with(dir.path(), "term-1", &alive), SplitLookup::Unknown(why) if why.contains("newer"))
    );
    assert!(publish_in(
        dir.path(),
        "p",
        ids(&["term-1"]),
        vec![],
        42,
        stamp(),
        &alive
    )
    .is_err());
    assert_eq!(
        std::fs::read(&path).expect("read"),
        br#"{"version":2,"publishers":{}}"#
    );
}

#[test]
fn a_corrupt_file_is_unknown_to_readers() {
    let dir = lanes();
    std::fs::write(dir.path().join(SPLIT_GROUPS_FILE), b"{not json").expect("seed");
    assert!(matches!(
        lookup_with(dir.path(), "term-1", &alive),
        SplitLookup::Unknown(_)
    ));
}

#[test]
fn the_join_is_one_to_many_live_only_and_drops_unsafe_ids() {
    let peers = vec![
        peer("claude:a", Some("term-1"), "live", None),
        peer("codex:b", Some("term-2"), "live", None),
        peer("claude:c", Some("term-2"), "live", None),
        peer("agy:d", Some("term-2"), "exited", None),
        peer("bad id", Some("term-2"), "live", None),
    ];
    let joined = join_members(&ids(&["term-1", "term-2", "term-3"]), "term-1", &peers);
    assert!(joined[0].is_self);
    assert_eq!(
        joined[1]
            .peers
            .iter()
            .map(|p| p.peer_id.as_str())
            .collect::<Vec<_>>(),
        vec!["codex:b", "claude:c"]
    );
    assert!(
        joined[2].peers.is_empty(),
        "an unregistered pane is listed with no peers, not dropped"
    );
    assert_eq!(joined.len(), 3);
}

#[test]
fn split_targets_exclude_the_callers_pane_and_sender_and_fail_closed() {
    let in_split = SplitLookup::InSplit {
        group_id: "g".into(),
        members: ids(&["term-1", "term-2", "term-3"]),
    };
    let peers = vec![
        peer("claude:me", Some("term-1"), "live", None),
        peer("claude:twin", Some("term-1"), "live", None),
        peer("codex:b", Some("term-2"), "live", None),
        peer("agy:c", Some("term-3"), "exited", None),
        peer("claude:out", Some("term-9"), "live", None),
        peer("claude:lead", Some("term-3"), "live", Some("lead")),
    ];
    let chosen = resolve_split_targets(&in_split, "term-1", "claude:me", &peers).expect("targets");
    let names: Vec<&str> = chosen.iter().map(|p| p.record.peer_id.as_str()).collect();
    assert_eq!(names, vec!["codex:b", "claude:lead"]);
    // The sender named by role is excluded too.
    let by_role = resolve_split_targets(&in_split, "term-1", "lead", &peers).expect("targets");
    assert!(by_role.iter().all(|p| p.record.peer_id != "claude:lead"));

    let err =
        resolve_split_targets(&SplitLookup::NotInSplit, "term-1", "claude:me", &peers).unwrap_err();
    assert!(err.starts_with("not_in_split"), "{err}");
    let err = resolve_split_targets(
        &SplitLookup::Unknown("x".into()),
        "term-1",
        "claude:me",
        &peers,
    )
    .unwrap_err();
    assert!(err.starts_with("split_unknown"), "{err}");
    let lonely = SplitLookup::InSplit {
        group_id: "g".into(),
        members: ids(&["term-1", "term-3"]),
    };
    let only_dead = vec![peer("agy:c", Some("term-3"), "exited", None)];
    let err = resolve_split_targets(&lonely, "term-1", "claude:me", &only_dead).unwrap_err();
    assert!(err.starts_with("no_live_split_peers"), "{err}");
}

#[test]
fn split_targets_respect_the_fanout_cap() {
    let in_split = SplitLookup::InSplit {
        group_id: "g".into(),
        members: ids(&["term-1", "term-2"]),
    };
    let peers: Vec<ReconciledPeer> = (0..=crate::engine::agent_bus::MAX_FANOUT_TARGETS)
        .map(|i| peer(&format!("claude:p{i}"), Some("term-2"), "live", None))
        .collect();
    let err = resolve_split_targets(&in_split, "term-1", "claude:me", &peers).unwrap_err();
    assert!(err.starts_with("too_many_targets"), "{err}");
}

#[test]
fn signatures_are_stable_order_sensitive_and_never_zero() {
    assert_eq!(signature(&["g", "term-1"]), signature(&["g", "term-1"]));
    assert_ne!(signature(&["g", "term-1"]), signature(&["g", "term-2"]));
    assert_ne!(signature(&["ab", "c"]), signature(&["a", "bc"]));
    assert_ne!(signature(&[]), 0);
}

#[test]
fn the_latest_claim_on_a_session_wins_and_an_emptied_panel_is_dropped() {
    let dir = lanes();
    publish_in(
        dir.path(),
        "panel-old",
        ids(&["term-1", "term-2"]),
        vec![group("g-old", &["term-1", "term-2"])],
        42,
        stamp(),
        &alive,
    )
    .expect("old");
    // A reloaded page (new panel key, same app) shows the same sessions, no longer split.
    publish_in(
        dir.path(),
        "panel-new",
        ids(&["term-1", "term-2"]),
        vec![],
        42,
        stamp(),
        &alive,
    )
    .expect("new");
    assert_eq!(
        lookup_with(dir.path(), "term-1", &alive),
        SplitLookup::NotInSplit
    );
    let raw = std::fs::read_to_string(dir.path().join(SPLIT_GROUPS_FILE)).expect("read");
    assert!(!raw.contains("panel-old"), "{raw}");
    // Taking one pane of a group away dissolves a group left with one pane.
    publish_in(
        dir.path(),
        "panel-a",
        ids(&["term-5", "term-6"]),
        vec![group("g", &["term-5", "term-6"])],
        42,
        stamp(),
        &alive,
    )
    .expect("a");
    publish_in(
        dir.path(),
        "panel-b",
        ids(&["term-6"]),
        vec![],
        42,
        stamp(),
        &alive,
    )
    .expect("b");
    assert_eq!(
        lookup_with(dir.path(), "term-5", &alive),
        SplitLookup::NotInSplit
    );
}

#[test]
fn a_corrupt_or_versionless_file_is_replaced_by_the_next_publish() {
    for seed in [&b"{not json"[..], &br#"{"publishers":{}}"#[..]] {
        let dir = lanes();
        std::fs::write(dir.path().join(SPLIT_GROUPS_FILE), seed).expect("seed");
        assert!(matches!(
            lookup_with(dir.path(), "term-1", &alive),
            SplitLookup::Unknown(_)
        ));
        publish_in(
            dir.path(),
            "p",
            ids(&["term-1", "term-2"]),
            vec![group("g", &["term-1", "term-2"])],
            42,
            stamp(),
            &alive,
        )
        .expect("publish over it");
        assert!(matches!(
            lookup_with(dir.path(), "term-1", &alive),
            SplitLookup::InSplit { .. }
        ));
    }
}

#[test]
fn owned_sessions_keep_only_running_sessions_of_the_same_repository() {
    let want = std::path::PathBuf::from("/repo/.git");
    let mut asked = Vec::new();
    let mut common_of = |repo: &str| {
        asked.push(repo.to_string());
        match repo {
            "/repo" | "/repo-wt" => Some(std::path::PathBuf::from("/repo/.git")),
            "/other" => Some(std::path::PathBuf::from("/other/.git")),
            _ => None,
        }
    };
    let owned = owned_sessions(
        [
            ("term-1", "/repo", false),
            ("term-2", "/repo-wt", false),
            ("term-3", "/other", false),
            ("term-4", "/repo", true),
            ("term-5", "/gone", false),
            ("term-6", "/repo", false),
        ],
        &want,
        &mut common_of,
    );
    assert_eq!(
        owned.into_iter().collect::<Vec<_>>(),
        vec!["term-1", "term-2", "term-6"]
    );
    assert_eq!(
        asked,
        vec!["/repo", "/repo-wt", "/other", "/gone"],
        "one lookup per repository"
    );
}
