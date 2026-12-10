//! `gitpulse_*` is accepted as a legacy alias of every listed `waylode_*` tool
//! while the product transitions from GitPulse to Waylode, and the 5 retired
//! overlapping `waylode_codeintel_*` tools are accepted as legacy aliases of
//! their `devmap_*` replacements. These tests hold every alias to the same
//! path as the canonical tool: same schema, same refusals, same answer,
//! nothing legacy listed by default, opt-in `WAYLODE_MCP_EXPOSE_LEGACY=1`
//! listing all 80 `gitpulse_*` aliases and 5 `waylode_codeintel_*` aliases
//! alongside the 92 canonical tools, and `WAYLODE_MCP_NO_DEVMAP=1` suppressing
//! both the 12 embedded `devmap_*` tools and the 5 overlapping
//! `waylode_codeintel_*` aliases.

use super::*;

fn request(params: Value) -> JsonRpcRequest {
    JsonRpcRequest {
        jsonrpc: "2.0".into(),
        id: Some(json!(1)),
        method: "tools/call".into(),
        params,
    }
}

/// The whole response to a `tools/call`, as JSON, for comparing two calls.
fn answer(name: &str, arguments: Value) -> Value {
    let mut era = Era::Unknown;
    let response = process_request(
        request(json!({
            "name": name,
            "arguments": arguments,
            "_meta": {
                "io.modelcontextprotocol/protocolVersion": PROTOCOL_VERSION,
                "io.modelcontextprotocol/clientCapabilities": {}
            }
        })),
        &mut era,
    )
    .expect("tools/call is answered");
    serde_json::to_value(&response).expect("response serialises")
}

fn listed() -> Vec<String> {
    tools()
        .iter()
        .filter_map(|tool| tool["name"].as_str().map(str::to_owned))
        .collect()
}

#[test]
fn an_alias_reads_as_the_listed_name_and_nothing_else_changes() {
    assert_eq!(canonical_tool_name("gitpulse_insights"), "waylode_insights");
    assert_eq!(canonical_tool_name("waylode_insights"), "waylode_insights");
    assert_eq!(canonical_tool_name("devmap_search"), "devmap_search");
    // The 5 retired overlapping codeintel tools map to their devmap_* counterparts
    // under both waylode_ and gitpulse_ prefixes.
    for &(legacy, devmap) in &LEGACY_CODEINTEL_DEVMAP_ALIASES {
        assert_eq!(canonical_tool_name(legacy), devmap, "{legacy}");
        let gitpulse_legacy = format!("{TOOL_ALIAS_PREFIX}{}", &legacy[TOOL_PREFIX.len()..]);
        assert_eq!(
            canonical_tool_name(&gitpulse_legacy),
            devmap,
            "{gitpulse_legacy}"
        );
    }
    // The 2 Waylode-unique Git-integrated codeintel tools stay under waylode_*.
    assert_eq!(
        canonical_tool_name("waylode_codeintel_suspects"),
        "waylode_codeintel_suspects"
    );
    assert_eq!(
        canonical_tool_name("gitpulse_codeintel_suspects"),
        "waylode_codeintel_suspects"
    );
    assert_eq!(
        canonical_tool_name("waylode_codeintel_blast"),
        "waylode_codeintel_blast"
    );
    assert_eq!(
        canonical_tool_name("gitpulse_codeintel_blast"),
        "waylode_codeintel_blast"
    );
    // The bare prefix names no tool; it is not turned into one.
    assert_eq!(canonical_tool_name("gitpulse_"), "gitpulse_");
    assert_eq!(
        canonical_tool_name("GitPulse_insights"),
        "GitPulse_insights"
    );
    assert_eq!(canonical_tool_name(""), "");
}

#[test]
fn every_listed_tool_has_its_alias_and_none_is_listed_by_default() {
    let serial = crate::test_support::env::env_serial();
    let _off = crate::test_support::env::bind_env(&serial)
        .remove(EXPOSE_LEGACY_ENV)
        .remove(LEGACY_EXPOSE_LEGACY_ENV)
        .remove(NO_DEVMAP_ENV)
        .remove(LEGACY_NO_DEVMAP_ENV);

    let names = listed();
    let expected_canonical = 80 + devmap_parity::TOOL_NAMES.len();
    assert_eq!(
        names.len(),
        expected_canonical,
        "expected 80 waylode_* + {} devmap_*",
        devmap_parity::TOOL_NAMES.len()
    );
    let own: Vec<&String> = names
        .iter()
        .filter(|n| n.starts_with(TOOL_PREFIX))
        .collect();
    assert_eq!(own.len(), 80, "expected 80 waylode_* tools");
    assert!(names.contains(&"waylode_codeintel_suspects".to_string()));
    assert!(names.contains(&"waylode_codeintel_blast".to_string()));
    for &(legacy, devmap) in &LEGACY_CODEINTEL_DEVMAP_ALIASES {
        assert!(
            !names.contains(&legacy.to_string()),
            "{legacy} should not be listed by default"
        );
        assert!(
            names.contains(&devmap.to_string()),
            "{devmap} should be listed by default"
        );
    }
    for name in &names {
        assert!(
            !name.starts_with(TOOL_ALIAS_PREFIX),
            "{name} is listed under the legacy alias prefix by default"
        );
    }
    for name in own {
        let alias = format!("{TOOL_ALIAS_PREFIX}{}", &name[TOOL_PREFIX.len()..]);
        assert_eq!(canonical_tool_name(&alias), name.as_str(), "{alias}");
    }
}

#[test]
fn expose_legacy_lists_deprecated_aliases_beside_canonical_92() {
    let serial = crate::test_support::env::env_serial();
    let guard = crate::test_support::env::bind_env(&serial)
        .remove(NO_DEVMAP_ENV)
        .remove(LEGACY_NO_DEVMAP_ENV);
    let _on = guard.set(EXPOSE_LEGACY_ENV, "1");

    let catalog_tools = tools();
    let names: Vec<String> = catalog_tools
        .iter()
        .filter_map(|t| t["name"].as_str().map(str::to_owned))
        .collect();
    let expected_canonical = 80 + devmap_parity::TOOL_NAMES.len();
    assert_eq!(
        names.len(),
        expected_canonical + 80 + LEGACY_CODEINTEL_DEVMAP_ALIASES.len(),
        "expected {expected_canonical} canonical + 80 gitpulse_* + 5 legacy codeintel tools"
    );
    assert!(names.contains(&"waylode_insights".to_string()));
    assert!(names.contains(&"gitpulse_insights".to_string()));
    assert!(names.contains(&"devmap_search".to_string()));
    let legacy_entry = catalog_tools
        .iter()
        .find(|t| t["name"] == "gitpulse_insights")
        .expect("gitpulse_insights exposed");
    assert!(
        legacy_entry["description"]
            .as_str()
            .unwrap_or_default()
            .contains("DEPRECATED"),
        "{legacy_entry}"
    );
    for &(legacy, devmap) in &LEGACY_CODEINTEL_DEVMAP_ALIASES {
        let entry = catalog_tools
            .iter()
            .find(|t| t["name"] == legacy)
            .unwrap_or_else(|| panic!("{legacy} should be exposed when EXPOSE_LEGACY=1"));
        let desc = entry["description"].as_str().unwrap_or_default();
        assert!(
            desc.contains("DEPRECATED") && desc.contains(devmap),
            "{legacy} description must point to {devmap}: {desc}"
        );
    }
}

#[test]
fn no_devmap_env_suppresses_embedded_devmap_tools() {
    let serial = crate::test_support::env::env_serial();
    let _guard = crate::test_support::env::bind_env(&serial)
        .remove(EXPOSE_LEGACY_ENV)
        .remove(LEGACY_EXPOSE_LEGACY_ENV)
        .set(NO_DEVMAP_ENV, "1");

    let names = listed();
    assert_eq!(
        names.len(),
        80,
        "expected 80 waylode_* tools with NO_DEVMAP=1"
    );
    assert!(names.iter().all(|n| !n.starts_with("devmap_")));
    for &(legacy, _) in &LEGACY_CODEINTEL_DEVMAP_ALIASES {
        assert!(
            !names.contains(&legacy.to_string()),
            "{legacy} must stay suppressed with NO_DEVMAP=1"
        );
    }
    assert!(names.contains(&"waylode_insights".to_string()));
    assert!(names.contains(&"waylode_host_load".to_string()));
    assert!(names.contains(&"waylode_codeintel_suspects".to_string()));
    assert!(names.contains(&"waylode_codeintel_blast".to_string()));
}

#[test]
fn no_devmap_and_expose_legacy_combined_lists_160_tools() {
    let serial = crate::test_support::env::env_serial();
    let _guard = crate::test_support::env::bind_env(&serial)
        .set(NO_DEVMAP_ENV, "1")
        .set(EXPOSE_LEGACY_ENV, "1");

    let names = listed();
    assert_eq!(
        names.len(),
        160,
        "expected 80 canonical waylode_* + 80 legacy gitpulse_* tools"
    );
    assert!(names.iter().all(|n| !n.starts_with("devmap_")));
    for &(legacy, _) in &LEGACY_CODEINTEL_DEVMAP_ALIASES {
        assert!(
            !names.contains(&legacy.to_string()),
            "{legacy} must remain suppressed when NO_DEVMAP=1 even with EXPOSE_LEGACY=1"
        );
    }
}

/// Build an indexed fixture with a 4-hop call chain in `src/island.rs`:
/// `chain_4 -> chain_3 -> chain_2 -> chain_1 -> chain_0`.
/// At depth 3 (`MCP_DEFAULT_WALK_DEPTH`), walking callers of `chain_0` or
/// tracing `chain_4 -> chain_0` stops before reaching the 4th hop and sets
/// `walk_incomplete`, distinguishing depth 3 from the app's depth 10.
fn four_hop_repo() -> (tempfile::TempDir, String) {
    let dir = crate::codeintel::tests::repo_with_one_generation();
    let root = dir.path().to_string_lossy().into_owned();
    let conn = rusqlite::Connection::open(crate::codeintel::devmap_db_path(&root))
        .expect("open fixture db");

    for k in 0i64..=4 {
        let name = format!("chain_{k}");
        conn.execute(
            "INSERT INTO payload_nodes
               (payload_id, ord_in_file, name, qualified_name, kind,
                span_start, span_end, is_exported)
             VALUES (3, ?1, ?2, ?2, 'Function', 0, 20, 1)",
            (k, &name),
        )
        .expect("insert chain node");
        let fts_rowid = (3i64 << 24) | k;
        conn.execute(
            "INSERT INTO nodes_fts (rowid, name, qualified_name, path)
             VALUES (?1, ?2, ?2, 'src/island.rs')",
            (fts_rowid, &name),
        )
        .expect("insert chain fts row");
        if k > 0 {
            conn.execute(
                "INSERT INTO edge_rows
                   (edge_id, source_file_id, target_file_id,
                    source_symbol, target_symbol, edge_kind, confidence,
                    valid_from, valid_to)
                 VALUES (?1, 3, 3, ?2, ?3, 'Calls', 0.9, 1, NULL)",
                (20 + k, &name, format!("chain_{}", k - 1)),
            )
            .expect("insert chain edge");
        }
    }
    conn.close().expect("close fixture db");
    (dir, root)
}

/// Strip wall-clock timestamps from `source_freshness` so back-to-back calls
/// compare equal even across a millisecond boundary.
fn normalized_structured(response: &Value) -> Value {
    let mut payload = response["result"]["structuredContent"].clone();
    if let Some(freshness) = payload
        .get_mut("source_freshness")
        .and_then(Value::as_object_mut)
    {
        freshness.remove("verified_age_ms");
        freshness.remove("checked_at");
    }
    payload
}

#[test]
fn legacy_codeintel_calls_match_devmap_parity_freshness_depth_and_args() {
    let (_dir, root) = four_hop_repo();

    // 1. search: verify_freshness: true and optional devmap_* scope filters work
    let search_args = json!({ "repo_path": root, "query": "chain_" });
    let expected_search = normalized_structured(&answer("devmap_search", search_args.clone()));
    assert_eq!(
        normalized_structured(&answer("waylode_codeintel_search", search_args.clone())),
        expected_search
    );
    assert_eq!(
        normalized_structured(&answer("gitpulse_codeintel_search", search_args)),
        expected_search
    );
    // Optional devmap_* filter parameters are accepted on legacy calls
    let filtered_args = json!({
        "repo_path": root,
        "query": "chain_",
        "path": "src/island.rs",
        "language": "rust",
        "kind": "function"
    });
    let filtered_legacy = answer("waylode_codeintel_search", filtered_args.clone());
    assert_ne!(
        filtered_legacy["result"]["isError"], true,
        "{filtered_legacy}"
    );
    assert_eq!(
        normalized_structured(&filtered_legacy),
        normalized_structured(&answer("devmap_search", filtered_args))
    );
    let search_payload = &filtered_legacy["result"]["structuredContent"];
    assert!(
        search_payload["source_freshness"]["fresh"].is_boolean(),
        "legacy search must run verify_freshness: true: {search_payload}"
    );

    // 2. dependencies: legacy `file_path` maps to `target`, `target` also works,
    //    and `devmap_dependencies` itself still refuses `file_path`.
    let dep_devmap = normalized_structured(&answer(
        "devmap_dependencies",
        json!({ "repo_path": root, "target": "src/caller.rs" }),
    ));
    let dep_legacy_file_path = normalized_structured(&answer(
        "waylode_codeintel_dependencies",
        json!({ "repo_path": root, "file_path": "src/caller.rs" }),
    ));
    assert_eq!(dep_legacy_file_path, dep_devmap);
    assert_eq!(
        normalized_structured(&answer(
            "gitpulse_codeintel_dependencies",
            json!({ "repo_path": root, "file_path": "src/caller.rs" })
        )),
        dep_devmap
    );
    // Migrating caller can send `target` + optional `min_confidence`
    let dep_migrated = normalized_structured(&answer(
        "waylode_codeintel_dependencies",
        json!({ "repo_path": root, "target": "src/caller.rs", "min_confidence": 0.5 }),
    ));
    assert_eq!(
        dep_migrated,
        normalized_structured(&answer(
            "devmap_dependencies",
            json!({ "repo_path": root, "target": "src/caller.rs", "min_confidence": 0.5 })
        ))
    );
    // Sending both `file_path` and `target` is refused rather than silently dropping one.
    let dep_both = answer(
        "waylode_codeintel_dependencies",
        json!({ "repo_path": root, "file_path": "src/caller.rs", "target": "src/callee.rs" }),
    );
    assert_eq!(dep_both["result"]["isError"], true, "{dep_both}");
    // Direct `devmap_dependencies` still rejects legacy `file_path`.
    let dep_direct_legacy_arg = answer(
        "devmap_dependencies",
        json!({ "repo_path": root, "file_path": "src/caller.rs" }),
    );
    assert_eq!(
        dep_direct_legacy_arg["result"]["isError"], true,
        "{dep_direct_legacy_arg}"
    );

    // 3. impact: enforces MCP_DEFAULT_WALK_DEPTH (3) and matches devmap_impact
    let impact_args = json!({ "repo_path": root, "target": "chain_0" });
    let impact_devmap = normalized_structured(&answer("devmap_impact", impact_args.clone()));
    let impact_legacy =
        normalized_structured(&answer("waylode_codeintel_impact", impact_args.clone()));
    assert_eq!(impact_legacy, impact_devmap);
    assert_eq!(
        normalized_structured(&answer("gitpulse_codeintel_impact", impact_args)),
        impact_devmap
    );
    assert_eq!(
        impact_legacy["items"].as_array().map(Vec::len),
        Some(3),
        "default walk depth 3 should stop after 3 hops on 4-hop chain: {impact_legacy}"
    );
    assert!(
        impact_legacy["walk_incomplete"].is_string(),
        "default depth 3 cut must be disclosed in walk_incomplete: {impact_legacy}"
    );
    // Optional `depth: 4` reaches all 4 hops on legacy call too.
    let impact_deep = normalized_structured(&answer(
        "waylode_codeintel_impact",
        json!({ "repo_path": root, "target": "chain_0", "depth": 4 }),
    ));
    assert_eq!(
        impact_deep,
        normalized_structured(&answer(
            "devmap_impact",
            json!({ "repo_path": root, "target": "chain_0", "depth": 4 })
        ))
    );
    assert_eq!(impact_deep["items"].as_array().map(Vec::len), Some(4));

    // 4. trace: enforces MCP_DEFAULT_WALK_DEPTH (3) and matches devmap_trace
    let trace_args = json!({ "repo_path": root, "from": "chain_4", "to": "chain_0" });
    let trace_devmap = normalized_structured(&answer("devmap_trace", trace_args.clone()));
    let trace_legacy =
        normalized_structured(&answer("waylode_codeintel_trace", trace_args.clone()));
    assert_eq!(trace_legacy, trace_devmap);
    assert_eq!(
        normalized_structured(&answer("gitpulse_codeintel_trace", trace_args)),
        trace_devmap
    );
    // At depth 3, a 4-hop path is not reached; with depth 4 it succeeds.
    assert_eq!(
        trace_legacy["items"].as_array().map(Vec::len),
        Some(0),
        "4-hop trace should not complete within default depth 3: {trace_legacy}"
    );
    let trace_deep = normalized_structured(&answer(
        "waylode_codeintel_trace",
        json!({ "repo_path": root, "from": "chain_4", "to": "chain_0", "depth": 4 }),
    ));
    assert_eq!(
        trace_deep,
        normalized_structured(&answer(
            "devmap_trace",
            json!({ "repo_path": root, "from": "chain_4", "to": "chain_0", "depth": 4 })
        ))
    );
    assert_eq!(trace_deep["items"].as_array().map(Vec::len), Some(4));

    // 5. dead_symbols: matches devmap_dead_symbols
    let dead_args = json!({ "repo_path": root });
    let dead_devmap = normalized_structured(&answer("devmap_dead_symbols", dead_args.clone()));
    assert_eq!(
        normalized_structured(&answer("waylode_codeintel_dead_symbols", dead_args.clone())),
        dead_devmap
    );
    assert_eq!(
        normalized_structured(&answer("gitpulse_codeintel_dead_symbols", dead_args)),
        dead_devmap
    );
}

#[test]
fn discover_instructions_state_85_canonical_tools_and_devmap_split() {
    let result = discover_result(true);
    let instructions = result["instructions"]
        .as_str()
        .expect("instructions string");
    assert!(
        instructions.contains("92 canonical tools by default: 80 waylode_* + 12 devmap_*"),
        "{instructions}"
    );
    assert!(
        instructions.contains("waylode_codeintel_suspects"),
        "{instructions}"
    );
    assert!(
        instructions.contains("waylode_codeintel_blast"),
        "{instructions}"
    );
    assert!(
        !instructions.contains("waylode_codeintel_*"),
        "{instructions}"
    );
}

#[test]
fn an_aliased_call_meets_the_same_schema_refusal_as_the_listed_name() {
    // Unknown keys and a missing required argument are refused by the schema
    // before any handler runs; the alias must not skip that step.
    for (listed, alias) in [
        ("waylode_insights", "gitpulse_insights"),
        ("waylode_worktree_prune", "gitpulse_worktree_prune"),
        (
            "waylode_worktree_cache_prune",
            "gitpulse_worktree_cache_prune",
        ),
        ("waylode_add_task", "gitpulse_add_task"),
        ("waylode_delete_task", "gitpulse_delete_task"),
    ] {
        let probe = json!({ "alias_probe_unknown_key": true });
        let expected = answer(listed, probe.clone());
        let got = answer(alias, probe);
        assert_eq!(got, expected, "{alias} answered differently from {listed}");
        assert_eq!(
            got["result"]["isError"], true,
            "{alias} was not refused: {got}"
        );
    }
}

#[test]
fn an_aliased_write_on_an_untrusted_repository_is_refused_like_the_listed_name() {
    // A real repository, not yet trusted: the only thing standing between the
    // call and the write is the trust gate. Plain `git init`, not
    // `test_support::git_in`, which trusts every repository it initialises.
    let dir = tempfile::tempdir().unwrap();
    use crate::procguard::LockedSpawn;
    assert!(std::process::Command::new("git")
        .args(["init", "-q"])
        .arg(dir.path())
        .status_locked()
        .unwrap()
        .success());
    let repo = dir
        .path()
        .canonicalize()
        .unwrap()
        .to_string_lossy()
        .into_owned();
    let args = json!({ "repo_path": repo });
    let expected = answer("waylode_worktree_prune", args.clone());
    let got = answer("gitpulse_worktree_prune", args.clone());
    assert_eq!(got, expected);
    assert_eq!(got["result"]["isError"], true, "{got}");

    // Trusting the same repository changes the answer under both names, so the
    // refusal above came from the trust gate and not from something else the
    // alias got wrong.
    crate::test_support::trust_repo(dir.path());
    for name in ["gitpulse_worktree_prune", "waylode_worktree_prune"] {
        let trusted = answer(name, args.clone());
        assert_ne!(
            trusted, expected,
            "{name} is refused the same way once trusted"
        );
    }
}

#[test]
fn an_unknown_alias_is_a_protocol_error_that_names_what_was_sent() {
    let got = answer("gitpulse_no_such_tool", json!({}));
    assert_eq!(got["error"]["code"], -32602, "{got}");
    let message = got["error"]["message"].as_str().unwrap_or_default();
    assert!(message.contains("gitpulse_no_such_tool"), "{message}");
}
