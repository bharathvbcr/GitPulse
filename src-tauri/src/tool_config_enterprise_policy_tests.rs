// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! `locked_tool_config` in the managed `policy.json`: in force over
//! `tools.json`, never written into it, and failing closed when refused.

use super::*;
use crate::enterprise_policy::{test_managed::Managed, ENTERPRISE_POLICY_FILE};
use serde_json::json;

/// A temporary `tools.json` and managed directory, both in force for `f`.
fn with_managed(f: impl FnOnce(&Path, &Path)) {
    let serial = crate::test_support::env::env_serial();
    let dir = tempfile::TempDir::new().unwrap();
    let path = dir.path().join("tools.json");
    let managed = dir.path().join("managed");
    fs::create_dir(&managed).unwrap();
    let _env = crate::test_support::env::bind_env(&serial)
        .set(TOOL_CONFIG_ENV, &path)
        .invalidating(invalidate_cache);
    let _managed = Managed::at(&managed);
    f(&path, &managed.join(ENTERPRISE_POLICY_FILE));
}

fn lock(policy: &Path, locked: serde_json::Value) {
    let body = json!({ "schema_version": 1, "locked_tool_config": locked });
    fs::write(policy, body.to_string()).unwrap();
}

fn on_disk(path: &Path) -> ToolConfig {
    parse_config(&fs::read_to_string(path).unwrap()).unwrap()
}

#[test]
fn a_lock_is_in_force_as_soon_as_the_policy_is_there_and_gone_with_it() {
    with_managed(|path, policy| {
        update(|cfg| {
            cfg.devmap.binary = Some("/opt/devmap".into());
            Ok(())
        })
        .unwrap();
        assert!(load().unwrap().mcp.worktrees);
        assert_eq!(mcp_tool_refusal("devmap_search"), None);

        // No `invalidate_cache`: the policy is part of what the cache is keyed by.
        lock(
            policy,
            json!({ "version": 99, "mcp": { "worktrees": false, "devmap": false } }),
        );
        let cfg = load().unwrap();
        assert!(!cfg.mcp.worktrees);
        assert!(cfg.mcp.terminal, "the rest of the block is the person's");
        assert_eq!(cfg.version, CONFIG_VERSION);
        assert_eq!(cfg.devmap.binary.as_deref(), Some("/opt/devmap"));
        assert_eq!(worktree_tools_on(), Ok(false));
        assert!(!mcp_worktree_listing_allowed());
        assert!(mcp_tool_refusal("devmap_search").is_some());

        fs::remove_file(policy).unwrap();
        assert!(load().unwrap().mcp.worktrees);
        assert!(on_disk(path).mcp.worktrees);
    });
}

#[test]
fn a_save_cannot_lift_a_lock_and_does_not_write_it_into_the_users_file() {
    with_managed(|path, policy| {
        lock(
            policy,
            json!({ "mcp": { "worktrees": false }, "browser": { "local_only": true } }),
        );
        // The page sends back the whole config it was given.
        let mut page = load().unwrap();
        page.mcp.tasks = false;
        save(&page).unwrap();
        let file = on_disk(path);
        assert!(file.mcp.worktrees, "the person's own value");
        assert!(!file.browser.local_only);
        assert!(!file.mcp.tasks, "the change that was theirs to make");

        page.mcp.worktrees = true;
        save(&page).unwrap();
        assert!(!load().unwrap().mcp.worktrees);
        let refused = save_browser_settings(BrowserSettings { local_only: false }).unwrap_err();
        assert!(
            refused.contains("managed by your organization"),
            "{refused}"
        );
        assert!(browser_settings().local_only);
        assert!(!on_disk(path).browser.local_only);
    });
}

#[test]
fn the_readers_that_name_their_own_file_are_under_the_locks_too() {
    with_managed(|path, policy| {
        let dir = path.parent().unwrap();
        lock(
            policy,
            json!({
                "shared_checkout_guard": "enforce",
                "cross_worktree_claim_guard": "enforce",
                "turn_checkpoints": { "enabled": true },
                "compiler_cache_off": true
            }),
        );
        for text in [None, Some(r#"{"version":1}"#)] {
            if let Some(text) = text {
                fs::write(path, text).unwrap();
            }
            assert_eq!(
                shared_checkout_guard_in(dir),
                SharedCheckoutGuardMode::Enforce
            );
            assert_eq!(
                cross_worktree_claim_guard_in(dir),
                SharedCheckoutGuardMode::Enforce
            );
            assert!(turn_checkpoint_settings_in(dir).enabled);
            assert!(!compiler_cache_enabled_at(path));
        }
    });
}

#[test]
fn a_refused_policy_or_a_lock_that_does_not_fit_fails_closed() {
    with_managed(|path, policy| {
        save(&ToolConfig::default()).unwrap();
        let before = fs::read(path).unwrap();
        for bad in [
            "not json",
            r#"{"schema_version":2}"#,
            r#"{"locked_tool_config":{"mcp":{"worktrees":"no"}}}"#,
        ] {
            fs::write(policy, bad).unwrap();
            assert!(load().unwrap_err().contains("enterprise policy"), "{bad}");
            assert!(worktree_tools_on().is_err(), "{bad}");
            assert!(!mcp_worktree_listing_allowed(), "{bad}");
            let refusal = mcp_tool_refusal("devmap_search").expect(bad);
            assert!(refusal.contains("enterprise policy"), "{refusal}");
            assert!(mcp_resource_refusal("insights").is_some(), "{bad}");
            assert_eq!(mcp_tool_refusal("waylode_status"), None, "{bad}");
            assert!(browser_settings().local_only, "{bad}");
        }
        // Which fields are locked is not known, so a whole-config save is refused.
        fs::write(policy, "not json").unwrap();
        assert!(save(&ToolConfig::default()).is_err());
        assert_eq!(fs::read(path).unwrap(), before);
    });
}

#[test]
fn breaking_the_users_file_does_not_lift_a_tool_lock() {
    with_managed(|path, policy| {
        lock(policy, json!({ "mcp": { "devmap": false } }));
        fs::write(path, "{broken").unwrap();
        assert!(load().is_err());
        assert!(mcp_tool_refusal("devmap_search").is_some());
        assert_eq!(mcp_tool_refusal("waylode_terminal_spawn"), None);
    });
}

/// The settings a policy cannot promise to lock are still laid over the file,
/// beside the ones it can, and a save keeps the person's own value of both.
#[test]
fn a_setting_outside_the_lockable_ones_is_still_in_force_and_not_saved() {
    with_managed(|path, policy| {
        lock(
            policy,
            json!({
                "compiler_cache_off": true,
                "review_gate": { "default_on": false, "repositories": { "/repo/.git": true } }
            }),
        );
        assert!(!compiler_cache_enabled());
        assert_eq!(review_gate_enabled("/repo/.git"), Ok(true));
        assert_eq!(review_gate_enabled("/other/.git"), Ok(false));
        save(&load().unwrap()).unwrap();
        let file = on_disk(path);
        assert!(!file.compiler_cache_off);
        assert!(file.review_gate.repositories.is_empty());
    });
}

#[test]
fn a_policy_may_forbid_what_needs_a_yes_and_may_not_give_it() {
    with_managed(|path, policy| {
        lock(
            policy,
            json!({ "auto_verify": true, "manvi_steward": { "claude_allowed": true } }),
        );
        assert_eq!(auto_verify(), Ok(None));
        assert!(!manvi_steward_settings().claude_allowed);
        set_auto_verify(true).unwrap();
        for no in [json!("false"), json!("no")] {
            lock(
                policy,
                json!({ "auto_verify": no, "manvi_steward": { "claude_allowed": no } }),
            );
            assert_eq!(auto_verify(), Ok(Some(false)), "{no}");
            assert!(!manvi_steward_settings().claude_allowed, "{no}");
        }
        lock(policy, json!({ "auto_verify": false }));
        assert_eq!(auto_verify(), Ok(Some(false)));
        assert_eq!(on_disk(path).auto_verify, Some(true), "not written over");
    });
}

/// What the person chose beyond the defaults still holds while the policy is
/// not known; what they chose below them does not.
#[test]
fn while_the_policy_is_not_known_nothing_is_looser_than_the_person_chose() {
    with_managed(|path, policy| {
        fs::write(
            path,
            r#"{"version":1,"shared_checkout_guard":"enforce","cross_worktree_claim_guard":"off",
                "mcp":{"terminal":false,"awake":true},"features":{"disabled":["view:mavi"]},
                "land_queue":{"post_land_restack":"auto"}}"#,
        )
        .unwrap();
        let dir = path.parent().unwrap();
        for bad in [
            "not json",
            r#"{"locked_tool_config":{"mcp":{"tasks":false},"browser":{"local_only":"yes"}}}"#,
        ] {
            fs::write(policy, bad).unwrap();
            assert_eq!(shared_checkout_guard(), SharedCheckoutGuardMode::Enforce);
            assert_eq!(
                shared_checkout_guard_in(dir),
                SharedCheckoutGuardMode::Enforce
            );
            assert_eq!(cross_worktree_claim_guard(), SharedCheckoutGuardMode::Ask);
            let cfg = load_or_default();
            assert!(!cfg.mcp.terminal && !cfg.mcp.awake, "{bad}");
            assert!(!feature_enabled("view:mavi"), "{bad}");
            assert_eq!(
                cfg.land_queue.post_land_restack,
                crate::engine::land_queue::PostLandRestackMode::Suggest
            );
        }
        // The entries that could be read hold beside the one that could not.
        assert!(!load_or_default().mcp.tasks);
    });
}
