//! The `prompts` capability: the control plane's workflows, as templates a
//! user can pick.
//!
//! Prompts are *user-controlled*
//! ([prompts](https://modelcontextprotocol.io/specification/2026-07-28/server/prompts)) —
//! a host typically surfaces them as slash commands. Each one here answers a
//! question an agent working in a shared checkout actually has to ask before it
//! edits anything, and each resolves against live repository state rather than
//! emitting a static instruction the model then has to go and satisfy.
//!
//! Every prompt embeds the state it describes as a `resource` content block, so
//! the model reads the same document `resources/read` would return and the host
//! can show the user exactly what was injected.

use serde_json::{json, Value};

use super::uri;
use super::validate::Violation;

struct Argument {
    name: &'static str,
    description: &'static str,
    required: bool,
}

struct Prompt {
    name: &'static str,
    title: &'static str,
    description: &'static str,
    arguments: &'static [Argument],
    /// Repository facets embedded when the prompt is resolved, in order.
    facets: &'static [&'static str],
}

const REPO_ARG: Argument = Argument {
    name: "repo_path",
    description: "Absolute path to the git repository",
    required: true,
};

const PROMPT_PREFIX: &str = "waylode_";
const LEGACY_PROMPT_PREFIX: &str = "gitpulse_";

/// Canonicalize a legacy `gitpulse_<x>` prompt name to `waylode_<x>`.
pub fn canonical_prompt_name(name: &str) -> std::borrow::Cow<'_, str> {
    match name.strip_prefix(LEGACY_PROMPT_PREFIX) {
        Some(rest) if !rest.is_empty() => std::borrow::Cow::Owned(format!("{PROMPT_PREFIX}{rest}")),
        _ => std::borrow::Cow::Borrowed(name),
    }
}

const CATALOG: &[Prompt] = &[
    Prompt {
        name: "waylode_preflight",
        title: "Preflight before editing",
        description: "What is in flight in this repository right now — other worktrees, their uncommitted files, and the files already dirty in more than one worktree. It cannot know which file you will edit, so a clean worktree shows no overlap even when another worktree holds the file you are about to touch: read the other worktrees' files below, and ask waylode_collision_risk with the file's path before editing it. Run before the first edit of a session.",
        arguments: &[REPO_ARG],
        facets: &["context", "collisions", "elsewhere"],
    },
    Prompt {
        name: "waylode_collision_triage",
        title: "Triage overlapping work",
        description: "Every file with uncommitted changes in more than one worktree, or in a worktree two live agent sessions share, with the parties involved, so the overlap can be resolved before it becomes a conflict.",
        arguments: &[REPO_ARG],
        facets: &["collisions"],
    },
    Prompt {
        name: "waylode_handoff",
        title: "Hand off this worktree",
        description: "A summary of one worktree's in-flight state — branch, dirty files, parked merge or rebase, bound task — written for the next agent or person to pick it up.",
        arguments: &[REPO_ARG],
        facets: &["context", "changes"],
    },
    Prompt {
        name: "waylode_session_brief",
        title: "Brief me on this repository",
        description: "A full snapshot: worktrees, agent sessions, changes, collisions, ledger, and code-graph availability, with unavailable facets called out as unavailable.",
        arguments: &[REPO_ARG],
        facets: &["insights"],
    },
];

pub fn capability() -> Value {
    // User-defined prompt templates in `tools.json` can be added, edited, or
    // removed while `waylode-mcp` is running; subscribers receive
    // `notifications/prompts/list_changed` when the catalog changes.
    json!({ "listChanged": true })
}

/// Returns true if `name` matches one of the 4 built-in Waylode prompts
/// (including its legacy `gitpulse_*` alias).
pub fn is_builtin_name(name: &str) -> bool {
    let canonical = canonical_prompt_name(name);
    CATALOG.iter().any(|p| p.name == canonical.as_ref())
}

/// Read-only descriptors of the 4 built-in prompts for the Prompt Library UI.
pub fn builtin_info() -> Vec<crate::tool_config::BuiltinPromptInfo> {
    CATALOG
        .iter()
        .map(|p| crate::tool_config::BuiltinPromptInfo {
            name: p.name.to_string(),
            title: p.title.to_string(),
            description: p.description.to_string(),
            arguments: p
                .arguments
                .iter()
                .map(|a| crate::tool_config::CustomPromptArgument {
                    name: a.name.to_string(),
                    description: a.description.to_string(),
                    required: a.required,
                })
                .collect(),
            facets: p.facets.iter().map(|f| (*f).to_string()).collect(),
        })
        .collect()
}

/// Stable fingerprint of the current custom prompt catalog, used by
/// `waylode-mcp` to detect changes and emit `notifications/prompts/list_changed`.
pub fn custom_prompts_fingerprint() -> String {
    let custom = crate::tool_config::custom_prompts();
    serde_json::to_string(&custom).unwrap_or_default()
}

fn prompt_entry_owned(
    name: &str,
    title: &str,
    description: &str,
    arguments: &[crate::tool_config::CustomPromptArgument],
) -> Value {
    json!({
        "name": name,
        "title": title,
        "description": description,
        "arguments": arguments.iter().map(|arg| json!({
            "name": arg.name,
            "description": arg.description,
            "required": arg.required,
        })).collect::<Vec<_>>(),
    })
}

fn prompt_entry(name: &str, title: &str, description: &str, arguments: &[Argument]) -> Value {
    json!({
        "name": name,
        "title": title,
        "description": description,
        "arguments": arguments.iter().map(|arg| json!({
            "name": arg.name,
            "description": arg.description,
            "required": arg.required,
        })).collect::<Vec<_>>(),
    })
}

pub fn list() -> Vec<Value> {
    let mut out: Vec<Value> = CATALOG
        .iter()
        .map(|prompt| {
            prompt_entry(
                prompt.name,
                prompt.title,
                prompt.description,
                prompt.arguments,
            )
        })
        .collect();
    if super::expose_legacy_aliases() {
        for prompt in CATALOG {
            if let Some(rest) = prompt.name.strip_prefix(PROMPT_PREFIX) {
                let legacy_name = format!("{LEGACY_PROMPT_PREFIX}{rest}");
                let legacy_desc = format!(
                    "[DEPRECATED alias for {}] {}",
                    prompt.name, prompt.description
                );
                out.push(prompt_entry(
                    &legacy_name,
                    prompt.title,
                    &legacy_desc,
                    prompt.arguments,
                ));
            }
        }
    }
    for custom in crate::tool_config::custom_prompts() {
        out.push(prompt_entry_owned(
            &custom.name,
            &custom.title,
            &custom.description,
            &custom.arguments,
        ));
    }
    out
}

pub fn names() -> Vec<String> {
    let mut out: Vec<String> = CATALOG.iter().map(|p| p.name.to_string()).collect();
    for custom in crate::tool_config::custom_prompts() {
        out.push(custom.name);
    }
    out
}

pub fn exists(prompt: &str) -> bool {
    let canonical = canonical_prompt_name(prompt);
    if CATALOG.iter().any(|p| p.name == canonical.as_ref()) {
        return true;
    }
    crate::tool_config::custom_prompts()
        .iter()
        .any(|p| p.name == prompt)
}

/// Argument names a prompt accepts, for `completion/complete`.
pub fn argument_names(prompt: &str) -> Vec<String> {
    let canonical = canonical_prompt_name(prompt);
    if let Some(builtin) = CATALOG.iter().find(|p| p.name == canonical.as_ref()) {
        return builtin
            .arguments
            .iter()
            .map(|a| a.name.to_string())
            .collect();
    }
    crate::tool_config::custom_prompts()
        .into_iter()
        .find(|p| p.name == prompt)
        .map(|p| p.arguments.into_iter().map(|a| a.name).collect())
        .unwrap_or_default()
}

#[derive(Debug)]
pub enum PromptError {
    /// `-32602`: an unknown name or a missing argument. Both are the client's
    /// to fix, so both are invalid params rather than an internal error.
    InvalidParams(String),
}

impl PromptError {
    pub fn message(&self) -> &str {
        match self {
            Self::InvalidParams(m) => m,
        }
    }
}

/// Resolve one prompt against live repository state or user-defined templates.
pub fn get(name: &str, arguments: &Value) -> Result<Value, PromptError> {
    let canonical = canonical_prompt_name(name);
    if let Some(prompt) = CATALOG.iter().find(|p| p.name == canonical.as_ref()) {
        return get_builtin(prompt, arguments);
    }
    if let Some(custom) = crate::tool_config::custom_prompts()
        .into_iter()
        .find(|p| p.name == name)
    {
        return get_custom(&custom, arguments);
    }
    Err(PromptError::InvalidParams(format!(
        "no prompt named {name:?}; known: [{}]",
        names().join(", ")
    )))
}

fn get_custom(
    prompt: &crate::tool_config::CustomPromptTemplate,
    arguments: &Value,
) -> Result<Value, PromptError> {
    let mut violations: Vec<Violation> = Vec::new();
    let empty = serde_json::Map::new();
    let provided = arguments.as_object().unwrap_or(&empty);
    for argument in &prompt.arguments {
        match provided.get(&argument.name) {
            Some(Value::String(value)) if !value.trim().is_empty() => {}
            Some(Value::String(_)) | None | Some(Value::Null) if argument.required => {
                violations.push(Violation {
                    path: argument.name.clone(),
                    message: "required argument is missing or empty".into(),
                });
            }
            Some(value) if !value.is_string() && !value.is_null() => violations.push(Violation {
                path: argument.name.clone(),
                message: format!("must be a string, got {value}"),
            }),
            _ => {}
        }
    }
    for key in provided.keys() {
        if !prompt.arguments.iter().any(|a| a.name == *key) {
            let accepted: Vec<&str> = prompt.arguments.iter().map(|a| a.name.as_str()).collect();
            violations.push(Violation {
                path: key.clone(),
                message: format!("unknown argument; accepted: [{}]", accepted.join(", ")),
            });
        }
    }
    if !violations.is_empty() {
        return Err(PromptError::InvalidParams(
            violations
                .iter()
                .map(Violation::render)
                .collect::<Vec<_>>()
                .join("; "),
        ));
    }

    let mut rendered = prompt.template.clone();
    for argument in &prompt.arguments {
        let placeholder = format!("{{{{{}}}}}", argument.name);
        let value = provided
            .get(&argument.name)
            .and_then(Value::as_str)
            .unwrap_or("");
        rendered = rendered.replace(&placeholder, value);
    }

    Ok(json!({
        "description": if prompt.description.is_empty() {
            prompt.title.clone()
        } else {
            prompt.description.clone()
        },
        "messages": [{
            "role": "user",
            "content": [{
                "type": "text",
                "text": rendered,
            }],
        }],
    }))
}

fn get_builtin(prompt: &Prompt, arguments: &Value) -> Result<Value, PromptError> {
    // Prompt arguments are always strings on the wire, so this is the same
    // required/unknown check the tool schemas get, expressed against the
    // catalog rather than a JSON Schema.
    let mut violations: Vec<Violation> = Vec::new();
    let empty = serde_json::Map::new();
    let provided = arguments.as_object().unwrap_or(&empty);
    for argument in prompt.arguments {
        match provided.get(argument.name) {
            Some(Value::String(value)) if !value.trim().is_empty() => {}
            Some(Value::String(_)) | None | Some(Value::Null) if argument.required => {
                violations.push(Violation {
                    path: argument.name.to_string(),
                    message: "required argument is missing or empty".into(),
                });
            }
            Some(value) if !value.is_string() && !value.is_null() => violations.push(Violation {
                path: argument.name.to_string(),
                message: format!("must be a string, got {value}"),
            }),
            _ => {}
        }
    }
    for name in provided.keys() {
        if !prompt.arguments.iter().any(|a| a.name == name) {
            violations.push(Violation {
                path: name.clone(),
                message: format!(
                    "unknown argument; accepted: [{}]",
                    argument_names(prompt.name).join(", ")
                ),
            });
        }
    }
    if !violations.is_empty() {
        return Err(PromptError::InvalidParams(
            violations
                .iter()
                .map(Violation::render)
                .collect::<Vec<_>>()
                .join("; "),
        ));
    }

    let repo = provided["repo_path"].as_str().unwrap_or_default();
    let mut content = vec![json!({
        "type": "text",
        "text": format!("{}\n\nRepository: {repo}\n\nThe blocks below are live Waylode state, read at the moment this prompt was resolved. A facet marked `\"ok\": false` was not scanned — treat it as unknown, never as clean.", prompt.description),
    })];

    for facet in prompt.facets {
        let target = uri::repo_uri(facet, repo);
        // A facet that could not be read is embedded as an explicit failure
        // rather than dropped: a prompt that silently omits the collision block
        // reads exactly like one that found no collisions.
        let block = match super::resources::read(&target) {
            Ok(contents) => contents.into_iter().next().unwrap_or_else(|| {
                json!({
                    "uri": target,
                    "mimeType": "application/json",
                    "text": json!({ "ok": false, "error": "facet returned no content" }).to_string(),
                })
            }),
            Err(error) => json!({
                "uri": target,
                "mimeType": "application/json",
                "text": json!({
                    "ok": false,
                    "facet": facet,
                    "error": error.message(),
                }).to_string(),
            }),
        };
        content.push(json!({ "type": "resource", "resource": block }));
    }

    Ok(json!({
        "description": prompt.description,
        "messages": [{ "role": "user", "content": content }],
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_advertised_prompt_resolves_and_names_its_facets() {
        for prompt in CATALOG {
            assert!(!prompt.facets.is_empty(), "{} embeds nothing", prompt.name);
            for facet in prompt.facets {
                assert!(
                    super::super::resources::facet_names().contains(facet),
                    "{} embeds unknown facet {facet}",
                    prompt.name
                );
            }
        }
    }

    #[test]
    fn a_resolved_prompt_carries_one_block_per_facet_plus_the_instruction() {
        let resolved = get(
            "waylode_preflight",
            &json!({ "repo_path": "/no/such/repo" }),
        )
        .expect("resolves even when the repository does not");
        let content = resolved["messages"][0]["content"].as_array().unwrap();
        // The instruction, then context, collisions and the other worktrees'
        // dirty files.
        assert_eq!(content.len(), 4);
        assert_eq!(content[0]["type"], "text");
        for block in &content[1..] {
            assert_eq!(block["type"], "resource");
        }
        assert_eq!(resolved["messages"][0]["role"], "user");
        // Legacy gitpulse_* prompt name resolves to the exact same payload.
        assert_eq!(
            get(
                "gitpulse_preflight",
                &json!({ "repo_path": "/no/such/repo" })
            )
            .expect("legacy alias resolves"),
            resolved
        );
    }

    #[test]
    fn a_facet_that_could_not_be_read_is_embedded_as_a_failure_not_dropped() {
        // The honesty case: a prompt that quietly omitted the collision block
        // would be indistinguishable from one that found no collisions.
        let resolved = get(
            "waylode_collision_triage",
            &json!({ "repo_path": "/no/such/repo" }),
        )
        .expect("resolves");
        let content = resolved["messages"][0]["content"].as_array().unwrap();
        assert_eq!(content.len(), 2, "the failed facet was dropped");
        let text = content[1]["resource"]["text"].as_str().unwrap();
        let parsed: Value = serde_json::from_str(text).expect("block is JSON");
        assert_eq!(parsed["ok"], false, "{text}");
    }

    #[test]
    fn the_instruction_tells_the_model_how_to_read_an_unavailable_facet() {
        let resolved = get("waylode_session_brief", &json!({ "repo_path": "/tmp" })).unwrap();
        let text = resolved["messages"][0]["content"][0]["text"]
            .as_str()
            .unwrap();
        assert!(text.contains("never as clean"), "{text}");
    }

    #[test]
    fn an_unknown_prompt_names_the_ones_that_exist() {
        let error = get("nope", &json!({})).expect_err("unknown prompt");
        assert!(error.message().contains("waylode_preflight"));
    }

    #[test]
    fn a_missing_or_empty_required_argument_is_invalid_params() {
        for arguments in [
            json!({}),
            json!({ "repo_path": "" }),
            json!({ "repo_path": "   " }),
        ] {
            let error = get("waylode_preflight", &arguments).expect_err("{arguments}");
            assert!(error.message().contains("repo_path"), "{}", error.message());
        }
    }

    #[test]
    fn a_non_string_argument_is_refused_rather_than_stringified() {
        let error = get("waylode_preflight", &json!({ "repo_path": 7 })).expect_err("number");
        assert!(error.message().contains("must be a string"));
    }

    #[test]
    fn an_unknown_argument_is_refused_and_the_accepted_ones_named() {
        let error = get(
            "waylode_preflight",
            &json!({ "repo_path": "/tmp", "repoo_path": "/tmp" }),
        )
        .expect_err("typo");
        assert!(error.message().contains("repoo_path"));
        assert!(error.message().contains("accepted: [repo_path]"));
    }

    #[test]
    fn prompt_names_are_unique_and_namespaced() {
        let mut seen = std::collections::BTreeSet::new();
        for name in names() {
            assert!(name.starts_with("waylode_"), "{name} is not namespaced");
            assert!(seen.insert(name.clone()), "{name} is listed twice");
        }
    }

    #[test]
    fn expose_legacy_includes_the_four_deprecated_gitpulse_prompts() {
        let serial = crate::test_support::env::env_serial();
        {
            let _off = crate::test_support::env::bind_env(&serial)
                .remove(super::super::EXPOSE_LEGACY_ENV)
                .remove(super::super::LEGACY_EXPOSE_LEGACY_ENV);
            assert_eq!(list().len(), 4);
        }

        let _on =
            crate::test_support::env::bind_env(&serial).set(super::super::EXPOSE_LEGACY_ENV, "1");
        let expanded = list();
        assert_eq!(expanded.len(), 8);
        assert!(expanded.iter().any(|p| p["name"] == "gitpulse_preflight"));
        assert!(expanded.iter().any(|p| p["name"] == "waylode_preflight"));
    }

    #[test]
    fn listed_arguments_match_what_get_actually_enforces() {
        // The drift this catches: an argument advertised as required that the
        // resolver never checks, which a client discovers as a confusing empty
        // result rather than an error.
        for prompt in list() {
            let name = prompt["name"].as_str().unwrap();
            for argument in prompt["arguments"].as_array().unwrap() {
                if argument["required"] == json!(true) {
                    let error = get(name, &json!({})).expect_err("{name} with no arguments");
                    assert!(
                        error.message().contains(argument["name"].as_str().unwrap()),
                        "{name} advertises {} as required but does not enforce it",
                        argument["name"]
                    );
                }
            }
        }
    }

    #[test]
    fn capability_advertises_list_changed() {
        assert_eq!(capability(), json!({ "listChanged": true }));
    }

    #[test]
    fn custom_prompts_appear_in_list_and_resolve_with_arguments() {
        let serial = crate::test_support::env::env_serial();
        let dir = tempfile::TempDir::new().unwrap();
        let path = dir.path().join("tools.json");
        let _env = crate::test_support::env::bind_env(&serial)
            .set(crate::tool_config::TOOL_CONFIG_ENV, &path)
            .invalidating(crate::tool_config::invalidate_cache);

        let template = crate::tool_config::CustomPromptTemplate {
            name: "release_notes".into(),
            title: "Draft Release Notes".into(),
            description: "Generate release notes for a milestone".into(),
            arguments: vec![crate::tool_config::CustomPromptArgument {
                name: "version".into(),
                description: "Target semver tag".into(),
                required: true,
            }],
            template: "Summarize all changes for release {{version}}.".into(),
        };
        crate::tool_config::set_custom_prompts(vec![template]).unwrap();

        let listed = list();
        assert!(listed.iter().any(|p| p["name"] == "release_notes"));

        let missing = get("release_notes", &json!({})).expect_err("required arg missing");
        assert!(missing.message().contains("version"));

        let resolved = get("release_notes", &json!({ "version": "0.3.0" })).unwrap();
        assert_eq!(
            resolved["messages"][0]["content"][0]["text"],
            "Summarize all changes for release 0.3.0."
        );
    }
}
