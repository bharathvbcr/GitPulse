// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

use super::*;
use crate::enterprise_policy::parse_policy;
use crate::tool_config::{self as config, TOOL_CONFIG_ENV};
use serde_json::json;
use std::path::Path;

fn policy(locked: Value) -> PolicyLoadOutcome {
    PolicyLoadOutcome::Loaded {
        policy: parse_policy(&json!({ "locked_tool_config": locked }).to_string()).unwrap(),
        path: "/etc/waylode/policy.json".into(),
    }
}

fn rejected() -> PolicyLoadOutcome {
    PolicyLoadOutcome::Rejected {
        path: "/etc/waylode/policy.json".into(),
        reason: "is a symlink".into(),
    }
}

/// Runs with `file` as the person's `tools.json`.
fn with_file(file: &str, run: impl FnOnce(&Path)) {
    let serial = crate::test_support::env::env_serial();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("tools.json");
    std::fs::write(&path, file).unwrap();
    let _env = crate::test_support::env::bind_env(&serial)
        .set(TOOL_CONFIG_ENV, &path)
        .invalidating(config::invalidate_cache);
    run(&path);
}

fn stored(path: &Path) -> Value {
    serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap()
}

/// A `tools.json` in which every value of [`sample`] is a change.
const OWN: &str = r#"{"version":1,"lappi":{"record_caller_data":true},"land_queue":{"auto_resolve_conflicts":true},"mcp":{"delegation":true},
    "manvi_pr_review":true,
    "ai_review_ended_runs":{"/repo/.git":{"provider":"anthropic","model":"m","destination":"d"}}}"#;

/// A valid value for each setting that differs from the one in [`OWN`].
fn sample(path: &str) -> Value {
    match path {
        "features.disabled" => json!(["view:health"]),
        "shared_checkout_guard" | "cross_worktree_claim_guard" => json!("enforce"),
        "land_queue.post_land_restack" => json!("off"),
        "lappi.record_caller_data"
        | "manvi_pr_review"
        | "ai_review_ended_runs"
        | "land_queue.auto_resolve_conflicts" => json!(false),
        // On unless the file says otherwise, so the change is turning it off.
        "agent_starts.hold_to_caller" | "launch_guard" => json!(false),
        // This family starts off, and a change to it here is turning it on.
        on if on.starts_with("mcp.") && on != "mcp.awake" => json!(false),
        _ => json!(true),
    }
}

fn nested(path: &str, value: Value) -> Value {
    match path.split_once('.') {
        Some((block, key)) => json!({ block: { key: value } }),
        None => json!({ path: value }),
    }
}

/// Every entry of the table: in force on read, not written to the person's
/// file by an unrelated save, and gone when the policy is.
#[test]
fn every_lockable_setting_is_enforced_and_never_saved() {
    for lockable in LOCKABLE {
        let lock = policy(nested(lockable.path, sample(lockable.path)));
        with_file(OWN, |path| {
            let own = config::load().unwrap();
            with_policy(&lock, || {
                let in_force = config::load().unwrap();
                assert!(!(lockable.unchanged)(&own, &in_force), "{}", lockable.path);
                config::set_disabled(crate::tool_install::ExternalTool::Devmap, true).unwrap();
                assert!(
                    (lockable.unchanged)(&in_force, &config::load().unwrap()),
                    "{} after a save",
                    lockable.path
                );
            });
            let block = lockable.path.split('.').next().unwrap();
            let after = config::load().unwrap();
            assert!((lockable.unchanged)(&own, &after), "{}", lockable.path);
            assert_eq!(stored(path)["devmap"]["disabled"], json!(true));
            assert_ne!(
                stored(path).pointer(&format!("/{}", lockable.path.replace('.', "/"))),
                Some(&sample(lockable.path)),
                "{block} was written to the person's file"
            );
        });
    }
}

/// A block nobody could read counts as on. A policy may turn it off, and the
/// person's own block is as it was once the policy is gone.
#[test]
fn a_lock_leaves_an_unreadable_agent_starts_block_as_it_was() {
    let file = r#"{"version":1,"agent_starts":{"hold_to_caller":"yes"}}"#;
    let lock = policy(json!({ "agent_starts": { "hold_to_caller": false } }));
    with_file(file, |path| {
        assert!(config::agent_starts().holds_to_caller());
        with_policy(&lock, || {
            assert!(!config::agent_starts().holds_to_caller());
            config::set_disabled(crate::tool_install::ExternalTool::Devmap, true).unwrap();
        });
        assert_eq!(stored(path)["agent_starts"]["hold_to_caller"], json!("yes"));
        assert!(config::agent_starts().holds_to_caller());
    });
}

/// The two switches that send code to a model: off under the lock whatever the
/// file says, not turned on by any save, and the person's own afterwards.
#[test]
fn a_policy_forces_the_ai_reviews_off_and_no_save_turns_them_on() {
    let lock = policy(json!({ "manvi_pr_review": false, "ai_review_ended_runs": false }));
    let route = || {
        Some(config::AiReviewRoute {
            provider: "anthropic".into(),
            model: "m".into(),
            destination: "d".into(),
        })
    };
    with_file(OWN, |path| {
        with_policy(&lock, || {
            assert!(!config::manvi_pr_review());
            assert!(!config::any_ai_review_ended_runs());
            assert_eq!(config::ai_review_ended_runs("/repo/.git"), Ok(None));
        });
        assert!(config::manvi_pr_review() && config::any_ai_review_ended_runs());
        std::fs::write(path, r#"{"version":1}"#).unwrap();
        config::invalidate_cache();
        with_policy(&lock, || {
            let refused = config::set_ai_review_ended_runs("/repo/.git", route()).unwrap_err();
            assert!(
                refused.contains("managed by your organization"),
                "{refused}"
            );
            // The page saves this one as part of a whole config.
            let base = config::load().unwrap();
            let mut next = base.clone();
            next.manvi_pr_review = true;
            config::save_confirmed_from(&next, Some(&base), &|_, _| true).unwrap();
            assert!(!config::manvi_pr_review());
        });
        assert!(stored(path).get("manvi_pr_review").is_none());
        assert!(stored(path).get("ai_review_ended_runs").is_none());
        // Another setting locked, or none, leaves both to the person.
        with_policy(&policy(json!({ "cursor_command_gate": true })), || {
            config::set_ai_review_ended_runs("/repo/.git", route()).unwrap();
            assert!(config::any_ai_review_ended_runs());
        });
    });
}

#[test]
fn a_policy_cannot_choose_to_send_code_to_a_model() {
    let locks = ActiveLocks::from_outcome(&policy(
        json!({ "manvi_pr_review": true, "ai_review_ended_runs": true }),
    ));
    assert_eq!(locks.problems.len(), 2, "{:?}", locks.problems);
    assert!(!locks.is_locked("manvi_pr_review") && !locks.is_locked("ai_review_ended_runs"));
    assert_eq!(locks.blocked(), None);
}

#[test]
fn changing_a_locked_setting_is_refused_and_writes_nothing() {
    let lock = policy(json!({
        "browser": { "local_only": true },
        "shared_checkout_guard": "enforce",
        "review_gate": { "default_on": true },
        "features": { "disabled": ["surface:fleet"] },
    }));
    with_file(r#"{"version":1}"#, |path| {
        with_policy(&lock, || {
            for refused in [
                config::save_browser_settings(config::BrowserSettings { local_only: false })
                    .map(drop),
                config::set_shared_checkout_guard(SharedCheckoutGuardMode::Off),
                config::set_review_gate(None, Some(false)),
                config::set_review_gate(Some("/repo/.git"), Some(false)),
                config::set_features(vec!["view:health".into()]),
            ] {
                let reason = refused.unwrap_err();
                assert!(reason.contains("managed by your organization"), "{reason}");
            }
            // Saving the value already in force is not a change.
            config::set_shared_checkout_guard(SharedCheckoutGuardMode::Enforce).unwrap();
        });
        assert!(stored(path).get("shared_checkout_guard").is_none());
        assert!(stored(path).get("browser").is_none());
    });
}

/// A page that read its settings under a lock still holds the locked values when
/// the lock is lifted. Saving something else there must not make them the
/// person's own.
#[test]
fn a_page_read_under_a_lock_does_not_save_the_locked_values_later() {
    let lock = policy(json!({
        "features": { "disabled": ["surface:fleet"] },
        "lappi": { "ask_on_pr_triage": true },
    }));
    with_file(r#"{"version":1}"#, |path| {
        let (features, lappi) = with_policy(&lock, || {
            (config::features_view().disabled, config::lappi_settings())
        });
        assert!(features.contains(&"surface:fleet".to_owned()) && lappi.ask_on_pr_triage);

        let mut next = features.clone();
        next.push("view:mavi".into());
        config::set_features_from(next, Some(&features)).unwrap();
        let mut asked = lappi.clone();
        asked.ask_on_ambiguous_commit_type = true;
        config::set_lappi_settings_from(asked, &lappi).unwrap();

        assert_eq!(stored(path)["features"]["disabled"], json!(["view:mavi"]));
        let own = config::lappi_settings();
        assert!(own.ask_on_ambiguous_commit_type && !own.ask_on_pr_triage);
    });
}

#[test]
fn a_refused_claim_guard_stores_neither() {
    let lock = policy(json!({"cross_worktree_claim_guard": "enforce"}));
    with_file(r#"{"version":1}"#, |path| {
        with_policy(&lock, || {
            let off = Some(SharedCheckoutGuardMode::Off);
            config::set_claim_guards(off, off).unwrap_err();
        });
        assert!(stored(path).get("shared_checkout_guard").is_none());
    });
}

#[test]
fn a_lock_that_would_do_nothing_is_reported() {
    let locks = ActiveLocks::from_outcome(&policy(json!({
        "features": { "disabled": ["surface:fleet", "surface:fleets"] },
        "mcp": { "devmap": true, "delegation": true },
        "lappi": { "record_caller_data": true },
    })));
    assert_eq!(locks.problems.len(), 4, "{:?}", locks.problems);
    for named in [
        "surface:fleets",
        "mcp.devmap",
        "mcp.delegation",
        "lappi.record_caller_data",
    ] {
        assert!(locks.problems.iter().any(|p| p.contains(named)), "{named}");
    }
    // The ids that do exist are still locked.
    assert!(locks.is_locked("features.disabled"));
    assert!(!locks.is_locked("mcp.devmap"));
    // An administrator may hold delegation off, never on, and not by text.
    assert!(!locks.is_locked("mcp.delegation"));
    let as_text = ActiveLocks::from_outcome(&policy(json!({"mcp": {"delegation": "false"}})));
    assert!(!as_text.is_locked("mcp.delegation"));
}

#[test]
fn a_repository_override_does_not_undo_a_locked_review_gate() {
    with_file(
        r#"{"version":1,"review_gate":{"repositories":{"/repo/.git":false}}}"#,
        |path| {
            with_policy(&policy(json!({"review_gate":{"default_on":true}})), || {
                assert_eq!(config::review_gate_enabled("/repo/.git"), Ok(true));
                config::set_turn_checkpoints_enabled(true).unwrap();
            });
            assert_eq!(
                stored(path)["review_gate"]["repositories"]["/repo/.git"],
                json!(false),
                "the person's override is kept for when the lock is lifted"
            );
            assert_eq!(config::review_gate_enabled("/repo/.git"), Ok(false));
        },
    );
}

#[test]
fn locked_features_add_to_the_persons_own_choice() {
    with_file(
        r#"{"version":1,"features":{"disabled":["view:health"]}}"#,
        |path| {
            with_policy(
                &policy(json!({"features":{"disabled":["surface:fleet"]}})),
                || {
                    let view = config::features_view();
                    assert_eq!(view.managed, ["surface:fleet"], "{:?}", view.disabled);
                    assert!(view.disabled.contains(&"view:health".to_owned()));
                    assert!(!config::feature_enabled("view:health"));
                    assert!(!config::feature_enabled("surface:fleet"));
                    config::set_features(vec!["surface:fleet".into(), "surface:tasks".into()])
                        .unwrap();
                    assert!(config::feature_enabled("view:health"));
                },
            );
            assert_eq!(
                stored(path)["features"]["disabled"],
                json!(["surface:tasks"])
            );
        },
    );
}

/// Breaking `tools.json`, or one block of it, is not a way around a lock.
#[test]
fn an_unreadable_file_or_block_does_not_lift_a_lock() {
    let lock = policy(json!({
        "mcp": { "terminal": false },
        "features": { "disabled": ["surface:fleet"] },
        "turn_checkpoints": { "enabled": true },
    }));
    for file in [
        "{ not json",
        r#"{"version":1,"features":"broken","turn_checkpoints":{"enabled":"x"}}"#,
    ] {
        with_file(file, |path| {
            with_policy(&lock, || {
                let dir = path.parent().unwrap();
                let refusal = config::mcp_tool_refusal("waylode_terminal_spawn").unwrap();
                assert!(refusal.contains("your organization's policy"), "{refusal}");
                assert!(!config::load_or_default().mcp.terminal, "{file}");
                assert!(!config::feature_enabled("surface:fleet"), "{file}");
                assert!(config::features_view()
                    .disabled
                    .contains(&"surface:fleet".to_string()));
                assert!(config::turn_checkpoint_settings().enabled, "{file}");
                assert!(config::turn_checkpoint_settings_in(dir).enabled, "{file}");
                assert!(
                    config::set_features(vec!["surface:fleet".into(), "surface:tasks".into()])
                        .is_err()
                );
            });
            assert_eq!(std::fs::read_to_string(path).unwrap(), file);
        });
    }
}

/// An unreadable features block survives an unrelated save under a lock.
#[test]
fn a_save_under_a_lock_keeps_a_block_nobody_could_read() {
    with_file(r#"{"version":1,"features":"broken"}"#, |path| {
        with_policy(
            &policy(json!({"features":{"disabled":["surface:fleet"]}})),
            || config::set_turn_checkpoints_enabled(true).unwrap(),
        );
        assert_eq!(stored(path)["features"], json!("broken"));
    });
}

#[test]
fn a_whole_config_save_keeps_the_persons_value_under_a_lock() {
    with_file(r#"{"version":1,"shared_checkout_guard":"off"}"#, |path| {
        with_policy(&policy(json!({"shared_checkout_guard":"enforce"})), || {
            config::save_confirmed(&ToolConfig::default(), &|_, _| true).unwrap();
        });
        assert_eq!(stored(path)["shared_checkout_guard"], json!("off"));
        // Which settings a rejected policy locks is not known: nothing is saved.
        let before = std::fs::read_to_string(path).unwrap();
        with_policy(&rejected(), || {
            config::save_confirmed(&ToolConfig::default(), &|_, _| true).unwrap_err();
        });
        assert_eq!(std::fs::read_to_string(path).unwrap(), before);
    });
}

/// Setup reads the config while a lock is in force and saves after it is lifted.
#[test]
fn a_lock_lifted_before_a_whole_config_save_leaves_the_persons_value() {
    let own = r#"{"version":1,"shared_checkout_guard":"off","mcp":{"terminal":true},
        "features":{"disabled":["view:mavi"]}}"#;
    with_file(own, |path| {
        let base = with_policy(
            &policy(json!({
                "shared_checkout_guard":"enforce",
                "mcp":{"terminal":false},
                "features":{"disabled":["surface:fleet"]},
            })),
            || config::load().unwrap(),
        );
        assert!(!base.mcp.terminal, "read under the lock");
        let mut next = base.clone();
        next.onboarding.dismissed = true;
        next.mcp.tasks = !base.mcp.tasks;
        config::save_confirmed_from(&next, Some(&base), &|_, _| true).unwrap();
        let saved = stored(path);
        assert_eq!(saved["shared_checkout_guard"], json!("off"));
        assert_eq!(saved["mcp"]["terminal"], json!(true));
        assert_eq!(saved["features"]["disabled"], json!(["view:mavi"]));
        // What the page did change is saved.
        assert_eq!(saved["onboarding"]["dismissed"], json!(true));
        assert_eq!(saved["mcp"]["tasks"], json!(next.mcp.tasks));
    });
}

/// A copy a page read under a lock is not saved over a file that cannot be read:
/// nothing would tell the policy's values in it from the person's own.
#[test]
fn a_whole_config_with_a_base_is_not_saved_over_a_file_that_cannot_be_read() {
    with_file(r#"{"version":1,"shared_checkout_guard":"off"}"#, |path| {
        let base = with_policy(&policy(json!({"shared_checkout_guard":"enforce"})), || {
            config::load().unwrap()
        });
        let mut next = base.clone();
        next.onboarding.dismissed = true;
        std::fs::write(path, "{ broken").unwrap();
        config::save_confirmed_from(&next, Some(&base), &|_, _| true).unwrap_err();
        assert_eq!(std::fs::read_to_string(path).unwrap(), "{ broken");
    });
}

/// With a rejected policy the locks are unknown: what the policy could lock
/// stays as it is, and the rest can still be changed.
#[test]
fn a_rejected_policy_freezes_the_lockable_settings_only() {
    with_file(r#"{"version":1}"#, |_| {
        with_policy(&rejected(), || {
            let reason =
                config::set_shared_checkout_guard(SharedCheckoutGuardMode::Off).unwrap_err();
            assert!(reason.contains("is a symlink"), "{reason}");
            config::set_disabled(crate::tool_install::ExternalTool::Devmap, true).unwrap();
        });
    });
}

#[test]
fn entries_that_cannot_be_enforced_are_problems_not_locks() {
    let PolicyLoadOutcome::Loaded { policy, .. } = policy(json!({
        "land_queue": { "post_land_restack": "auto" },
        "features": { "disabled": ["view:work"] },
        "mcp": false,
        "host_load": { "enabled": true },
        "browser": { "local_only": "yes" },
        "commit_trailers": { "assisted_by": true },
    })) else {
        unreachable!()
    };
    let (locks, problems) = locks_of(&policy);
    assert_eq!(locks.len(), 1);
    assert_eq!(locks[0].0.path, "commit_trailers.assisted_by");
    assert_eq!(problems.len(), 5, "{problems:?}");
}

#[test]
fn a_setting_locked_twice_is_reported_and_locked_once() {
    let PolicyLoadOutcome::Loaded { policy, .. } =
        policy(json!({"mcp":{"terminal":true},"mcp.terminal":false,"browser.local_only":true}))
    else {
        unreachable!()
    };
    let (locks, problems) = locks_of(&policy);
    assert_eq!(
        locks.iter().map(|(l, _)| l.path).collect::<Vec<_>>().len(),
        2,
        "a flat key alone is a lock"
    );
    assert_eq!(problems.len(), 1, "{problems:?}");
    assert!(problems[0].contains("mcp.terminal"), "{problems:?}");
}

#[test]
fn an_id_that_is_always_on_does_not_cost_the_others_their_lock() {
    let PolicyLoadOutcome::Loaded { policy, .. } =
        policy(json!({"features":{"disabled":["view:work","surface:fleet"]}}))
    else {
        unreachable!()
    };
    let (locks, problems) = locks_of(&policy);
    assert_eq!(locks[0].1, json!(["surface:fleet"]));
    assert_eq!(problems.len(), 1, "{problems:?}");
}

/// A value a setting can have but a policy may not choose is only reported; one
/// it cannot have leaves the policy's meaning open, and fails closed.
#[test]
fn only_a_value_that_does_not_fit_blocks_the_settings() {
    let blocked = |locked| ActiveLocks::from_outcome(&policy(locked)).blocked();
    for reported in [
        json!({"mcp":{"devmap":true}}),
        json!({"land_queue":{"post_land_restack":"auto"}}),
        json!({"features":{"disabled":["view:work"]}}),
        json!({"compiler_cache_off":true}),
    ] {
        assert_eq!(blocked(reported.clone()), None, "{reported}");
    }
    for unfit in [
        json!({"mcp":false}),
        json!({"mcp":{"terminal":"no"}}),
        json!({"shared_checkout_guard":"enforced"}),
        json!({"land_queue":{"post_land_restack":true}}),
        json!({"features":{"disabled":"surface:fleet"}}),
    ] {
        assert!(blocked(unfit.clone()).is_some(), "{unfit}");
    }
}

/// A rejected policy fails closed for all guard controls even when the person's
/// `tools.json` explicitly disables them, while preserving local numeric limits
/// and leaving unmanaged (`PolicyLoadOutcome::Absent`) behavior unchanged.
#[test]
fn a_rejected_policy_fails_closed_for_guard_controls() {
    let permissive = r#"{
        "version": 1,
        "cursor_command_gate": false,
        "launch_guard": false,
        "agent_starts": {
            "hold_to_caller": false,
            "limits": false,
            "per_minute": 2,
            "per_task": 4,
            "depth": 1,
            "checks_per_card": 2
        }
    }"#;
    with_file(permissive, |_| {
        // Unmanaged: local permissive values stay in force.
        assert!(!config::cursor_command_gate());
        assert!(!config::launch_guard());
        assert!(!config::agent_starts().holds_to_caller());
        assert!(!config::agent_starts().is_limited());

        with_policy(&rejected(), || {
            assert!(config::cursor_command_gate());
            assert!(config::launch_guard());
            let starts = config::agent_starts();
            assert!(starts.holds_to_caller());
            assert!(starts.is_limited());
            let limits = starts.start_limits().unwrap();
            assert_eq!(limits.per_minute, 2);
            assert_eq!(limits.per_task, 4);
            assert_eq!(limits.depth, 1);
            assert_eq!(starts.check_limit(), Some(2));
        });
    });
}

/// An unfit entry in `locked_tool_config` fails closed through `when_unknown`
/// while valid sibling locks in the same policy still apply via `ActiveLocks::apply`.
#[test]
fn an_unfit_lock_fails_closed_while_valid_sibling_locks_still_apply() {
    let permissive = r#"{
        "version": 1,
        "cursor_command_gate": false,
        "launch_guard": false,
        "agent_starts": {
            "hold_to_caller": false,
            "limits": false,
            "per_minute": 3
        },
        "shared_checkout_guard": "off",
        "mcp": { "terminal": true }
    }"#;
    let mixed = policy(json!({
        "cursor_command_gate": "yes",
        "shared_checkout_guard": "enforce",
        "mcp": { "terminal": false }
    }));
    assert!(ActiveLocks::from_outcome(&mixed).blocked().is_some());

    with_file(permissive, |_| {
        with_policy(&mixed, || {
            // Unfit and unspecified guard controls fail closed.
            assert!(config::cursor_command_gate());
            assert!(config::launch_guard());
            let starts = config::agent_starts();
            assert!(starts.holds_to_caller());
            assert!(starts.is_limited());
            assert_eq!(starts.start_limits().unwrap().per_minute, 3);

            // Valid sibling locks still apply on top of the fallbacks.
            let cfg = config::load_or_default();
            assert_eq!(cfg.shared_checkout_guard, SharedCheckoutGuardMode::Enforce);
            assert!(!cfg.mcp.terminal);
        });
    });
}
