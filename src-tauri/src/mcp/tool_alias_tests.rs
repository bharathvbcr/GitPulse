//! `gitpulse_*` is accepted as a legacy alias of every listed `waylode_*` tool
//! while the product transitions from GitPulse to Waylode. These tests hold the
//! alias to the same path as the listed name: same schema, same refusals, same
//! answer, nothing legacy listed by default, opt-in `WAYLODE_MCP_EXPOSE_LEGACY=1`
//! listing all 69 legacy aliases alongside the 81 canonical tools, and
//! `WAYLODE_MCP_NO_DEVMAP=1` suppressing the 12 embedded `devmap_*` tools.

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
    let expected_canonical = 69 + devmap_parity::TOOL_NAMES.len();
    assert_eq!(
        names.len(),
        expected_canonical,
        "expected 69 waylode_* + {} devmap_*",
        devmap_parity::TOOL_NAMES.len()
    );
    let own: Vec<&String> = names
        .iter()
        .filter(|n| n.starts_with(TOOL_PREFIX))
        .collect();
    assert_eq!(own.len(), 69, "expected 69 waylode_* tools");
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
fn expose_legacy_lists_all_69_deprecated_aliases_beside_canonical_81() {
    let serial = crate::test_support::env::env_serial();
    let guard = crate::test_support::env::bind_env(&serial)
        .remove(NO_DEVMAP_ENV)
        .remove(LEGACY_NO_DEVMAP_ENV);
    let _on = guard.set(EXPOSE_LEGACY_ENV, "1");

    let names = listed();
    let expected_canonical = 69 + devmap_parity::TOOL_NAMES.len();
    assert_eq!(
        names.len(),
        expected_canonical + 69,
        "expected {expected_canonical} canonical + 69 legacy tools"
    );
    assert!(names.contains(&"waylode_insights".to_string()));
    assert!(names.contains(&"gitpulse_insights".to_string()));
    assert!(names.contains(&"devmap_search".to_string()));
    let legacy_entry = tools()
        .into_iter()
        .find(|t| t["name"] == "gitpulse_insights")
        .expect("gitpulse_insights exposed");
    assert!(
        legacy_entry["description"]
            .as_str()
            .unwrap_or_default()
            .contains("DEPRECATED"),
        "{legacy_entry}"
    );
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
        69,
        "expected 69 waylode_* tools with NO_DEVMAP=1"
    );
    assert!(names.iter().all(|n| !n.starts_with("devmap_")));
    for removed in [
        "waylode_codeintel_search",
        "waylode_codeintel_impact",
        "waylode_codeintel_dependencies",
        "waylode_codeintel_trace",
        "waylode_codeintel_dead_symbols",
    ] {
        assert!(
            !names.iter().any(|n| n == removed),
            "{removed} must not be listed with NO_DEVMAP=1"
        );
    }
    assert!(names.contains(&"waylode_codeintel_suspects".to_string()));
    assert!(names.contains(&"waylode_codeintel_blast".to_string()));
    assert!(names.contains(&"waylode_insights".to_string()));
    assert!(names.contains(&"waylode_host_load".to_string()));
}

#[test]
fn no_devmap_and_expose_legacy_combined_lists_138_tools() {
    let serial = crate::test_support::env::env_serial();
    let _guard = crate::test_support::env::bind_env(&serial)
        .set(NO_DEVMAP_ENV, "1")
        .set(EXPOSE_LEGACY_ENV, "1");

    let names = listed();
    assert_eq!(
        names.len(),
        138,
        "expected 69 canonical waylode_* + 69 legacy gitpulse_* tools"
    );
    assert!(names.iter().all(|n| !n.starts_with("devmap_")));
}

#[test]
fn an_aliased_call_meets_the_same_schema_refusal_as_the_listed_name() {
    // Unknown keys and a missing required argument are refused by the schema
    // before any handler runs; the alias must not skip that step.
    for (listed, alias) in [
        ("waylode_insights", "gitpulse_insights"),
        ("waylode_worktree_prune", "gitpulse_worktree_prune"),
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

#[test]
fn removed_codeintel_tools_and_legacy_aliases_return_migration_errors() {
    let cases = [
        ("waylode_codeintel_search", "devmap_search", None),
        ("gitpulse_codeintel_search", "devmap_search", None),
        ("waylode_codeintel_impact", "devmap_impact", None),
        ("gitpulse_codeintel_impact", "devmap_impact", None),
        (
            "waylode_codeintel_dependencies",
            "devmap_dependencies",
            Some(("file_path", "target")),
        ),
        (
            "gitpulse_codeintel_dependencies",
            "devmap_dependencies",
            Some(("file_path", "target")),
        ),
        ("waylode_codeintel_trace", "devmap_trace", None),
        ("gitpulse_codeintel_trace", "devmap_trace", None),
        (
            "waylode_codeintel_dead_symbols",
            "devmap_dead_symbols",
            None,
        ),
        (
            "gitpulse_codeintel_dead_symbols",
            "devmap_dead_symbols",
            None,
        ),
    ];

    for (removed, replacement, param_rename) in cases {
        let got = answer(removed, json!({}));
        assert_eq!(
            got["result"]["isError"], true,
            "{removed} should return an in-band migration error: {got}"
        );
        let text = got["result"]["content"][0]["text"]
            .as_str()
            .unwrap_or_default();
        assert!(
            text.contains(removed),
            "{removed}: error should name the called tool: {text}"
        );
        assert!(
            text.contains(replacement),
            "{removed}: error should name {replacement}: {text}"
        );
        if let Some((old_param, new_param)) = param_rename {
            assert!(
                text.contains(old_param) && text.contains(new_param),
                "{removed}: error should explain parameter rename {old_param} -> {new_param}: {text}"
            );
        }
    }
}

#[test]
fn discover_instructions_advertise_81_canonical_tools_and_remaining_codeintel_surface() {
    let discovered = discover_result(true);
    let instructions = discovered["instructions"].as_str().unwrap_or_default();
    assert!(
        instructions.contains("81 canonical tools by default: 69 waylode_* + 12 devmap_*"),
        "{instructions}"
    );
    assert!(
        instructions.contains("waylode_codeintel_suspects")
            && instructions.contains("waylode_codeintel_blast"),
        "{instructions}"
    );
}
