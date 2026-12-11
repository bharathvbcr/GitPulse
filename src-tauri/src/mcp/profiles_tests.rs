//! Tests for progressive MCP profile activation, compact wire formatting,
//! `McpFamily` filtering, dynamic `discover_result` instructions, and
//! `waylode_tools_manage`.

use super::profiles::{
    self, ProfileSet, ServerConfig, SessionState, CORE_TOOLS, MACOS_ONLY_TOOLS,
    MAX_WIRE_DESCRIPTION_BYTES, META_TOOL_NAME, RETIRED_CODEINTEL_ALIASES,
};
use super::*;

fn modern_req(id: i64, method: &str, mut params: Value) -> JsonRpcRequest {
    params["_meta"] = json!({
        "io.modelcontextprotocol/protocolVersion": PROTOCOL_VERSION,
        "io.modelcontextprotocol/clientCapabilities": {}
    });
    JsonRpcRequest {
        jsonrpc: "2.0".into(),
        id: Some(json!(id)),
        method: method.into(),
        params,
    }
}

fn accept_ready(req: JsonRpcRequest, era: &mut Era) -> Ready {
    match accept(req, era) {
        Accepted::Ready(ready) => ready,
        other => panic!("expected Ready, got {other:?}"),
    }
}

#[test]
fn default_core_profile_returns_13_tools_under_24kb_and_over_85_percent_smaller() {
    let serial = crate::test_support::env::env_serial();
    let _guard = crate::test_support::env::bind_env(&serial)
        .remove(NO_DEVMAP_ENV)
        .remove(LEGACY_NO_DEVMAP_ENV)
        .remove(EXPOSE_LEGACY_ENV)
        .remove(LEGACY_EXPOSE_LEGACY_ENV);

    let full_catalog = catalog();
    let before_bytes = serde_json::to_string(&json!({ "tools": full_catalog }))
        .unwrap()
        .len();

    let cfg = ServerConfig::default_wire();
    let core_wire = profiles::wire_tools(full_catalog, &cfg);
    let after_bytes = serde_json::to_string(&json!({ "tools": core_wire }))
        .unwrap()
        .len();

    assert_eq!(
        core_wire.len(),
        CORE_TOOLS.len() + 1,
        "expected 12 core tools + 1 waylode_tools_manage = 13 tools"
    );
    assert!(
        core_wire
            .iter()
            .any(|t| t["name"].as_str() == Some(META_TOOL_NAME)),
        "waylode_tools_manage must be present in default core tools/list"
    );
    assert!(
        after_bytes < 24 * 1024,
        "core tools/list wire bytes = {after_bytes} (expected < 24576; before={before_bytes})"
    );
    let reduction_pct = 100.0 * (1.0 - (after_bytes as f64 / before_bytes as f64));
    assert!(
        reduction_pct >= 85.0,
        "expected >=85% wire cut, got {reduction_pct:.1}% ({before_bytes} -> {after_bytes})"
    );
}

#[test]
fn every_wire_tool_description_is_under_240_bytes_and_omits_output_schema_by_default() {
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

    // With --full-schemas, outputSchema is preserved on every wire tool.
    cfg.full_schemas = true;
    let wire_full = profiles::wire_tools(catalog(), &cfg);
    for tool in &wire_full {
        let name = tool["name"].as_str().unwrap();
        assert_eq!(
            tool["outputSchema"]["type"], "object",
            "{name} missing outputSchema under --full-schemas"
        );
    }
}

#[test]
fn retired_aliases_preview_and_default_off_awake_are_omitted_from_full_tools_list() {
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
        !names.contains("waylode_awake_session"),
        "default-off awake tool waylode_awake_session must not appear even under --profile full"
    );
}

#[test]
fn macos_only_tools_are_omitted_on_linux_and_windows() {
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
}

#[test]
fn capabilities_reports_tools_list_changed_across_discover_initialize_and_manifest() {
    assert_eq!(capabilities()["tools"]["listChanged"], json!(true));

    // 1. server/discover
    let mut era = Era::Unknown;
    let session = SessionState::new(ServerConfig::default_wire());
    let discover = run_with_session(
        accept_ready(modern_req(1, "server/discover", json!({})), &mut era),
        &session,
    );
    assert_eq!(
        discover.response.result.unwrap()["capabilities"]["tools"]["listChanged"],
        json!(true)
    );

    // 2. legacy initialize
    let mut legacy_era = Era::Unknown;
    let init_req = JsonRpcRequest {
        jsonrpc: "2.0".into(),
        id: Some(json!(2)),
        method: "initialize".into(),
        params: json!({ "protocolVersion": "2025-11-25" }),
    };
    let Accepted::Answered(init_resp) = accept(init_req, &mut legacy_era) else {
        panic!("expected Answered for initialize");
    };
    assert_eq!(
        init_resp.result.unwrap()["capabilities"]["tools"]["listChanged"],
        json!(true)
    );

    // 3. waylode://server/manifest
    let manifest_contents = resources::read("waylode://server/manifest").unwrap();
    let manifest: Value =
        serde_json::from_str(manifest_contents[0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(
        manifest["capabilities"]["tools"]["listChanged"],
        json!(true)
    );
}

#[test]
fn discover_instructions_are_scoped_to_active_profiles_and_under_800_bytes_in_core() {
    let serial = crate::test_support::env::env_serial();
    let _guard = crate::test_support::env::bind_env(&serial)
        .remove(NO_DEVMAP_ENV)
        .remove(LEGACY_NO_DEVMAP_ENV);

    let cfg = ServerConfig::default_wire();
    let instructions = discover_instructions(&cfg);
    assert!(
        instructions.len() < 800,
        "core discover instructions are {} bytes (expected < 800): {instructions}",
        instructions.len()
    );
    assert!(instructions.contains("waylode_insights"), "{instructions}");
    assert!(instructions.contains(META_TOOL_NAME), "{instructions}");
    assert!(
        !instructions.contains("waylode_worktree_create"),
        "inactive worktree tools must not appear in core discover instructions: {instructions}"
    );
    assert!(
        !instructions.contains("waylode_awake_session"),
        "disabled awake tool must not appear in discover instructions: {instructions}"
    );
}

#[test]
fn dynamic_session_activation_updates_tools_list_omits_ttl_and_flags_list_changed() {
    let serial = crate::test_support::env::env_serial();
    let _guard = crate::test_support::env::bind_env(&serial)
        .remove(NO_DEVMAP_ENV)
        .remove(LEGACY_NO_DEVMAP_ENV)
        .remove(EXPOSE_LEGACY_ENV)
        .remove(LEGACY_EXPOSE_LEGACY_ENV);

    let mut era = Era::Unknown;
    let session = SessionState::new(ServerConfig::default_wire());

    // Initial tools/list: 13 tools, no ttlMs caching in dynamic mode, no outputSchema.
    let list1 = run_with_session(
        accept_ready(modern_req(1, "tools/list", json!({})), &mut era),
        &session,
    );
    assert!(!list1.tools_list_changed);
    let res1 = list1.response.result.unwrap();
    assert!(
        res1.get("ttlMs").is_none(),
        "dynamic tools/list must omit TOOLS_TTL_MS caching"
    );
    let tools1 = res1["tools"].as_array().unwrap();
    assert_eq!(tools1.len(), 13);
    assert!(!tools1
        .iter()
        .any(|t| t["name"] == "waylode_worktree_create"));

    // Search for inactive worktree tools.
    let search = run_with_session(
        accept_ready(
            modern_req(
                2,
                "tools/call",
                json!({
                    "name": META_TOOL_NAME,
                    "arguments": { "action": "search", "query": "worktree create" }
                }),
            ),
            &mut era,
        ),
        &session,
    );
    assert!(!search.tools_list_changed);
    let search_res = search.response.result.unwrap();
    assert_eq!(search_res["isError"], false);
    assert!(
        search_res.get("structuredContent").is_none(),
        "compact mode must omit structuredContent"
    );
    let search_payload: Value =
        serde_json::from_str(search_res["content"][0]["text"].as_str().unwrap()).unwrap();
    assert!(search_payload["matches"]
        .as_array()
        .unwrap()
        .iter()
        .any(|m| m["name"] == "waylode_worktree_create" && m["active"] == false));

    // Describe an inactive tool to inspect its full schema.
    let describe = run_with_session(
        accept_ready(
            modern_req(
                3,
                "tools/call",
                json!({
                    "name": META_TOOL_NAME,
                    "arguments": { "action": "describe", "tool": "waylode_worktree_create" }
                }),
            ),
            &mut era,
        ),
        &session,
    );
    let desc_payload: Value = serde_json::from_str(
        describe.response.result.unwrap()["content"][0]["text"]
            .as_str()
            .unwrap(),
    )
    .unwrap();
    assert_eq!(desc_payload["tool"]["name"], "waylode_worktree_create");
    assert_eq!(desc_payload["tool"]["inputSchema"]["type"], "object");
    assert_eq!(desc_payload["active"], false);

    // Activate worktrees profile -> tools_list_changed must be true.
    let activate = run_with_session(
        accept_ready(
            modern_req(
                4,
                "tools/call",
                json!({
                    "name": META_TOOL_NAME,
                    "arguments": { "action": "activate", "profiles": ["worktrees"] }
                }),
            ),
            &mut era,
        ),
        &session,
    );
    assert!(
        activate.tools_list_changed,
        "activating worktrees must trigger tools_list_changed"
    );
    let act_payload: Value = serde_json::from_str(
        activate.response.result.unwrap()["content"][0]["text"]
            .as_str()
            .unwrap(),
    )
    .unwrap();
    assert_eq!(act_payload["list_changed"], true);
    assert_eq!(act_payload["activated"], json!(["worktrees"]));

    // Subsequent tools/list now includes worktree tools.
    let list2 = run_with_session(
        accept_ready(modern_req(5, "tools/list", json!({})), &mut era),
        &session,
    );
    let tools2 = list2.response.result.unwrap()["tools"]
        .as_array()
        .unwrap()
        .clone();
    assert!(tools2
        .iter()
        .any(|t| t["name"] == "waylode_worktree_create"));
    assert!(tools2.len() > tools1.len());

    // Activating worktrees again is idempotent (tools_list_changed == false).
    let activate_again = run_with_session(
        accept_ready(
            modern_req(
                6,
                "tools/call",
                json!({
                    "name": META_TOOL_NAME,
                    "arguments": { "action": "activate", "profiles": ["worktrees"] }
                }),
            ),
            &mut era,
        ),
        &session,
    );
    assert!(!activate_again.tools_list_changed);

    // Deactivating worktrees returns to core and triggers tools_list_changed.
    let deactivate = run_with_session(
        accept_ready(
            modern_req(
                7,
                "tools/call",
                json!({
                    "name": META_TOOL_NAME,
                    "arguments": { "action": "deactivate", "profiles": ["worktrees"] }
                }),
            ),
            &mut era,
        ),
        &session,
    );
    assert!(deactivate.tools_list_changed);
    let list3 = run_with_session(
        accept_ready(modern_req(8, "tools/list", json!({})), &mut era),
        &session,
    );
    assert_eq!(
        list3.response.result.unwrap()["tools"]
            .as_array()
            .unwrap()
            .len(),
        13
    );
}

#[test]
fn stale_pagination_cursor_is_rejected_with_32602_after_profile_activation() {
    let mut era = Era::Unknown;
    let session = SessionState::new(ServerConfig::default_wire());
    // Mint a cursor for the initial 13-tool list using page::offset format.
    use base64::engine::general_purpose::URL_SAFE_NO_PAD;
    use base64::Engine as _;
    let stale_cursor = URL_SAFE_NO_PAD.encode("tools:0:13");

    // Activate worktrees so the active tool count changes from 13 to 31.
    let act = run_with_session(
        accept_ready(
            modern_req(
                1,
                "tools/call",
                json!({
                    "name": META_TOOL_NAME,
                    "arguments": { "action": "activate", "profiles": ["worktrees"] }
                }),
            ),
            &mut era,
        ),
        &session,
    );
    assert!(act.tools_list_changed);

    // Replaying the cursor minted for 13 entries must fail with -32602.
    let list = run_with_session(
        accept_ready(
            modern_req(2, "tools/list", json!({ "cursor": stale_cursor })),
            &mut era,
        ),
        &session,
    );
    let err = list
        .response
        .error
        .expect("expected -32602 for stale cursor");
    assert_eq!(err["code"], -32602);
    assert!(err["message"]
        .as_str()
        .unwrap()
        .contains("changed since it was issued"));
}

#[test]
fn disabled_mcp_family_in_tools_json_is_pruned_and_blocks_profile_activation() {
    let serial = crate::test_support::env::env_serial();
    let tmp = tempfile::tempdir().unwrap();
    let config_path = tmp.path().join("tools.json");
    std::fs::write(&config_path, r#"{"version":1,"mcp":{"worktrees":false}}"#).unwrap();
    let _guard = crate::test_support::env::bind_env(&serial)
        .set(
            crate::tool_config::TOOL_CONFIG_ENV,
            config_path.to_str().unwrap(),
        )
        .remove(crate::tool_config::LEGACY_TOOL_CONFIG_ENV)
        .remove(NO_DEVMAP_ENV)
        .remove(LEGACY_NO_DEVMAP_ENV);

    let mut era = Era::Unknown;
    let session = SessionState::new(ServerConfig::default_wire());

    // Activating worktrees must be rejected with a remediation hint because
    // the worktrees family is disabled in tools.json.
    let act = run_with_session(
        accept_ready(
            modern_req(
                1,
                "tools/call",
                json!({
                    "name": META_TOOL_NAME,
                    "arguments": { "action": "activate", "profiles": ["worktrees"] }
                }),
            ),
            &mut era,
        ),
        &session,
    );
    assert!(!act.tools_list_changed);
    let res = act.response.result.unwrap();
    assert_eq!(res["isError"], true);
    let msg = res["content"][0]["text"].as_str().unwrap();
    assert!(
        msg.contains("worktrees") && msg.contains("tools.json"),
        "expected remediation hint naming worktrees and tools.json, got: {msg}"
    );

    // Even under --profile full, disabled worktree tools must not appear in tools/list.
    let mut full_cfg = ServerConfig::default_wire();
    full_cfg.profiles = ProfileSet::full();
    let wire = tools_for_config(&full_cfg);
    assert!(!wire
        .iter()
        .any(|t| t["name"].as_str().unwrap().starts_with("waylode_worktree_")));
}
