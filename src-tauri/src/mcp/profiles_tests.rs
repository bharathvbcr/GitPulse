//! Tests for MCP `--profile` token reduction, `McpFamily` list pruning,
//! scoped `server/discover` instructions, and wire schema gating (`QW-2`).

use super::profiles::{
    self, Profile, ProfileSet, ServerConfig, CORE_TOOLS, MACOS_ONLY_TOOLS,
    MAX_WIRE_DESCRIPTION_BYTES, RETIRED_CODEINTEL_ALIASES,
};
use super::*;

fn with_tools_json<T>(content: Option<&str>, body: impl FnOnce() -> T) -> T {
    let serial = crate::test_support::env::env_serial();
    let dir = tempfile::TempDir::new().expect("tempdir");
    let tools_json = dir.path().join("tools.json");
    if let Some(text) = content {
        std::fs::write(&tools_json, text).expect("write tools.json");
    }
    let _env = crate::test_support::env::bind_env(&serial)
        .set(crate::tool_config::TOOL_CONFIG_ENV, &tools_json)
        .invalidating(crate::tool_config::invalidate_cache);
    body()
}

fn discover_for_config(config: &ServerConfig) -> Value {
    let mut era = Era::Unknown;
    let req = JsonRpcRequest {
        jsonrpc: "2.0".into(),
        id: Some(json!(1)),
        method: "server/discover".into(),
        params: json!({
            "_meta": {
                "io.modelcontextprotocol/protocolVersion": PROTOCOL_VERSION,
                "io.modelcontextprotocol/clientCapabilities": {}
            }
        }),
    };
    let Accepted::Ready(ready) = accept(req, &mut era) else {
        panic!("expected Ready");
    };
    run_with_config(ready, config)
        .result
        .expect("discover result")
}

#[test]
fn default_core_profile_cuts_wire_bytes_below_24kb_and_80_percent_smaller() {
    with_tools_json(None, || {
        let full_catalog = catalog();
        let before_bytes = serde_json::to_string(&json!({ "tools": full_catalog }))
            .unwrap()
            .len();

        let cfg = ServerConfig::default_wire();
        let core_wire = profiles::wire_tools(full_catalog, &cfg);
        let after_bytes = serde_json::to_string(&json!({ "tools": core_wire }))
            .unwrap()
            .len();

        assert_eq!(core_wire.len(), CORE_TOOLS.len());
        assert!(
            after_bytes <= 24 * 1024,
            "core tools/list wire bytes = {after_bytes} (expected <= 24576; before={before_bytes})"
        );
        let reduction_pct = 100.0 * (1.0 - (after_bytes as f64 / before_bytes as f64));
        assert!(
            reduction_pct >= 80.0,
            "expected >=80% wire cut, got {reduction_pct:.1}% ({before_bytes} -> {after_bytes})"
        );
    });
}

#[test]
fn every_wire_tool_description_is_under_240_bytes_and_omits_output_schema_by_default() {
    with_tools_json(None, || {
        let mut cfg = ServerConfig::default_wire();
        cfg.profiles = ProfileSet::full();
        let wire = profiles::wire_tools(catalog(), &cfg);
        assert!(!wire.is_empty());
        for tool in &wire {
            let name = tool["name"].as_str().unwrap();
            let desc = tool["description"].as_str().unwrap();
            assert!(
                desc.len() < MAX_WIRE_DESCRIPTION_BYTES,
                "{name} description is {} bytes (>= {MAX_WIRE_DESCRIPTION_BYTES}): {desc}",
                desc.len()
            );
            assert!(
                tool.get("outputSchema").is_none(),
                "{name} leaked outputSchema in compact wire mode"
            );
        }

        // With --full-schemas, outputSchema and extended descriptions are restored.
        cfg.full_schemas = true;
        cfg.compact_descriptions = false;
        let wire_full = profiles::wire_tools(catalog(), &cfg);
        for tool in &wire_full {
            let name = tool["name"].as_str().unwrap();
            assert_eq!(
                tool["outputSchema"]["type"], "object",
                "{name} missing outputSchema under --full-schemas"
            );
        }
        let insights_full = wire_full
            .iter()
            .find(|t| t["name"] == "waylode_insights")
            .unwrap();
        assert!(
            insights_full["description"].as_str().unwrap().len() >= MAX_WIRE_DESCRIPTION_BYTES,
            "full-schemas mode should restore extended description for waylode_insights"
        );
    });
}

#[test]
fn retired_codeintel_aliases_and_parser_free_preview_are_omitted_from_tools_list() {
    with_tools_json(None, || {
        let mut cfg = ServerConfig::default_wire();
        cfg.profiles = ProfileSet::full();
        let wire = profiles::wire_tools(catalog(), &cfg);
        let names: std::collections::BTreeSet<&str> =
            wire.iter().map(|t| t["name"].as_str().unwrap()).collect();

        for retired in RETIRED_CODEINTEL_ALIASES {
            assert!(
                !names.contains(retired),
                "retired alias {retired} must not appear in default tools/list"
            );
        }
        assert!(
            !names.contains("devmap_preview"),
            "parser-free devmap_preview must be auto-omitted from tools/list"
        );
        assert!(
            names.contains("waylode_agent_status"),
            "waylode_agent_status must be advertised"
        );
    });
}

#[test]
fn macos_only_tools_are_omitted_on_linux_and_windows() {
    with_tools_json(None, || {
        let mut cfg = ServerConfig::default_wire();
        cfg.profiles = ProfileSet::full();

        let non_macos = profiles::wire_tools_for_target(catalog(), &cfg, false, false);
        let non_macos_names: std::collections::BTreeSet<&str> = non_macos
            .iter()
            .map(|t| t["name"].as_str().unwrap())
            .collect();
        for tool in MACOS_ONLY_TOOLS {
            assert!(
                !non_macos_names.contains(tool),
                "{tool} must be omitted on non-macOS"
            );
        }

        let macos = profiles::wire_tools_for_target(catalog(), &cfg, true, false);
        let macos_names: std::collections::BTreeSet<&str> =
            macos.iter().map(|t| t["name"].as_str().unwrap()).collect();
        for tool in MACOS_ONLY_TOOLS {
            assert!(
                macos_names.contains(tool),
                "{tool} must be present on macOS full profile"
            );
        }
    });
}

#[test]
fn composable_profiles_cover_every_canonical_tool_and_reject_unknown_names() {
    let composed = ProfileSet::parse("core,worktrees,tasks,terminal,devmap,agents,git")
        .expect("all non-full profiles parse");
    for entry in catalog() {
        let name = entry["name"].as_str().unwrap();
        if profiles::is_retired_codeintel_alias(name) {
            continue;
        }
        assert!(
            composed.contains_tool(name),
            "canonical tool {name} does not belong to any named non-full profile"
        );
    }

    let err = ProfileSet::parse("core,bogus").unwrap_err();
    assert!(err.contains("bogus"), "{err}");
    assert!(err.contains("worktrees"), "{err}");
    assert!(ProfileSet::parse(" , ").is_err());

    let core_and_devmap = ProfileSet::parse("core,devmap").unwrap();
    assert!(core_and_devmap.contains_tool("waylode_insights"));
    assert!(core_and_devmap.contains_tool("devmap_impact"));
    assert!(!core_and_devmap.contains_tool("waylode_worktree_create"));
    assert_eq!(core_and_devmap.names(), vec!["core", "devmap"]);
    assert_eq!(Profile::Core.as_str(), "core");
}

#[test]
fn disabled_mcp_families_are_pruned_from_tools_list_and_discover() {
    // Default config: `awake` family is off, so `waylode_awake_session` must be absent
    // from tools/list and discover_result across all profiles (including agents & full).
    with_tools_json(None, || {
        for spec in ["core", "agents", "full"] {
            let mut cfg = ServerConfig::default_wire();
            cfg.profiles = ProfileSet::parse(spec).unwrap();
            let listed = tools_for_config(&cfg);
            assert!(
                listed.iter().all(|t| t["name"] != "waylode_awake_session"),
                "waylode_awake_session leaked into tools/list under profile={spec}"
            );
            let discover = discover_for_config(&cfg);
            let instructions = discover["instructions"].as_str().unwrap();
            assert!(
                !instructions.contains("waylode_awake_session"),
                "waylode_awake_session leaked into discover instructions under profile={spec}"
            );
        }
    });

    // Disabling `tasks` and `devmap` in tools.json removes those tools from `core`
    // tools/list and discover_result.
    with_tools_json(
        Some(r#"{"version":1,"mcp":{"tasks":false,"devmap":false}}"#),
        || {
            let cfg = ServerConfig::default_wire();
            let listed = tools_for_config(&cfg);
            let names: std::collections::BTreeSet<&str> =
                listed.iter().map(|t| t["name"].as_str().unwrap()).collect();
            assert!(!names.contains("waylode_list_tasks"));
            assert!(!names.contains("waylode_add_task"));
            assert!(!names.contains("waylode_complete_task"));
            assert!(!names.contains("devmap_status"));
            assert!(!names.contains("devmap_search"));
            assert!(names.contains("waylode_insights"));
            assert!(names.contains("waylode_sessions"));

            let discover = discover_for_config(&cfg);
            let instructions = discover["instructions"].as_str().unwrap();
            assert!(!instructions.contains("waylode_list_tasks"));
            assert!(!instructions.contains("devmap_status"));
            assert!(instructions.contains("waylode_insights"));
        },
    );

    // Enabling `awake: true` exposes `waylode_awake_session` in `agents` and `full`.
    with_tools_json(Some(r#"{"version":1,"mcp":{"awake":true}}"#), || {
        let mut cfg = ServerConfig::default_wire();
        cfg.profiles = ProfileSet::parse("agents").unwrap();
        let listed = tools_for_config(&cfg);
        assert!(
            listed.iter().any(|t| t["name"] == "waylode_awake_session"),
            "waylode_awake_session should appear when awake family is enabled"
        );
        let discover = discover_for_config(&cfg);
        let instructions = discover["instructions"].as_str().unwrap();
        assert!(instructions.contains("waylode_awake_session"));
    });
}

#[test]
fn discover_result_in_core_mode_omits_inactive_profile_tools() {
    with_tools_json(None, || {
        let cfg = ServerConfig::default_wire();
        let discover = discover_for_config(&cfg);
        assert_eq!(discover["ttlMs"], DISCOVER_TTL_MS);
        let instructions = discover["instructions"].as_str().unwrap();
        assert!(instructions.contains("waylode_insights"));
        assert!(instructions.contains("waylode_list_tasks"));
        assert!(instructions.contains("devmap_search"));

        // Inactive tools from worktrees, terminal, and agents profiles must not appear.
        for inactive in [
            "waylode_worktree_create",
            "waylode_worktree_merge",
            "waylode_terminal_spawn",
            "waylode_terminal_exec",
            "waylode_agent_register",
            "waylode_kickoff_agent",
            "waylode_awake_session",
        ] {
            assert!(
                !instructions.contains(inactive),
                "core discover instructions must not mention inactive tool {inactive}: {instructions}"
            );
        }
    });
}

#[test]
fn run_with_config_coordinates_output_schema_and_structured_content() {
    with_tools_json(None, || {
        let mut era = Era::Unknown;
        let req = JsonRpcRequest {
            jsonrpc: "2.0".into(),
            id: Some(json!(1)),
            method: "tools/list".into(),
            params: json!({
                "_meta": {
                    "io.modelcontextprotocol/protocolVersion": PROTOCOL_VERSION,
                    "io.modelcontextprotocol/clientCapabilities": {}
                }
            }),
        };
        let Accepted::Ready(ready) = accept(req, &mut era) else {
            panic!("expected Ready");
        };
        let compact_cfg = ServerConfig::default_wire();
        let list_resp = run_with_config(ready, &compact_cfg);
        let tools = list_resp.result.unwrap()["tools"]
            .as_array()
            .unwrap()
            .clone();
        assert_eq!(tools.len(), CORE_TOOLS.len());
        assert!(tools.iter().all(|t| t.get("outputSchema").is_none()));

        // Call a permitted tool outside the active `core` profile: it must still
        // execute normally, and compact mode MUST omit structuredContent.
        let call_req = JsonRpcRequest {
            jsonrpc: "2.0".into(),
            id: Some(json!(2)),
            method: "tools/call".into(),
            params: json!({
                "name": "waylode_host_load",
                "arguments": {},
                "_meta": {
                    "io.modelcontextprotocol/protocolVersion": PROTOCOL_VERSION,
                    "io.modelcontextprotocol/clientCapabilities": {}
                }
            }),
        };
        let Accepted::Ready(ready_call) = accept(call_req, &mut era) else {
            panic!("expected Ready");
        };
        let call_resp = run_with_config(ready_call, &compact_cfg);
        let call_res = call_resp.result.unwrap();
        assert_eq!(call_res["isError"], false);
        assert!(
            call_res.get("structuredContent").is_none(),
            "compact mode must omit structuredContent on tools/call"
        );
        let payload: Value =
            serde_json::from_str(call_res["content"][0]["text"].as_str().unwrap()).unwrap();
        assert!(payload.is_object());

        // Same call under full_schemas=true restores structuredContent.
        let full_cfg = ServerConfig::legacy_full_compat();
        let call_req_full = JsonRpcRequest {
            jsonrpc: "2.0".into(),
            id: Some(json!(3)),
            method: "tools/call".into(),
            params: json!({
                "name": "waylode_host_load",
                "arguments": {},
                "_meta": {
                    "io.modelcontextprotocol/protocolVersion": PROTOCOL_VERSION,
                    "io.modelcontextprotocol/clientCapabilities": {}
                }
            }),
        };
        let Accepted::Ready(ready_full) = accept(call_req_full, &mut era) else {
            panic!("expected Ready");
        };
        let full_resp = run_with_config(ready_full, &full_cfg);
        let full_res = full_resp.result.unwrap();
        assert_eq!(full_res["isError"], false);
        assert!(
            full_res.get("structuredContent").is_some(),
            "full_schemas mode must include structuredContent on modern tools/call"
        );
    });
}
