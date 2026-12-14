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

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use super::uri;
use super::validate::Violation;

pub const MCP_PROMPTS_CONFIG_ENV: &str = "WAYLODE_MCP_PROMPTS_CONFIG";
const MCP_PROMPTS_FILENAME: &str = "mcp-prompts.json";
const MAX_PROMPTS_CONFIG_BYTES: u64 = 512 * 1024;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CustomPromptArg {
    pub name: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub required: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PromptOverride {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub instructions: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub facets: Option<Vec<String>>,
}

impl PromptOverride {
    pub fn is_empty(&self) -> bool {
        self.title.as_deref().is_none_or(|s| s.trim().is_empty())
            && self
                .description
                .as_deref()
                .is_none_or(|s| s.trim().is_empty())
            && self
                .instructions
                .as_deref()
                .is_none_or(|s| s.trim().is_empty())
            && self.facets.is_none()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CustomPromptDef {
    pub name: String,
    pub title: String,
    #[serde(default)]
    pub description: String,
    pub instructions: String,
    #[serde(default)]
    pub arguments: Vec<CustomPromptArg>,
    #[serde(default)]
    pub facets: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UserPromptsConfig {
    #[serde(default = "default_config_version")]
    pub version: u32,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub overrides: BTreeMap<String, PromptOverride>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub custom: Vec<CustomPromptDef>,
}

fn default_config_version() -> u32 {
    1
}

impl Default for UserPromptsConfig {
    fn default() -> Self {
        Self {
            version: default_config_version(),
            overrides: BTreeMap::new(),
            custom: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct BuiltinPromptInfo {
    pub name: String,
    pub title: String,
    pub description: String,
    pub default_instructions: String,
    pub arguments: Vec<CustomPromptArg>,
    pub facets: Vec<String>,
}

pub fn prompts_config_path() -> Option<PathBuf> {
    if let Some(explicit) = std::env::var_os(MCP_PROMPTS_CONFIG_ENV) {
        let path = PathBuf::from(explicit);
        if !path.as_os_str().is_empty() {
            return Some(path);
        }
    }
    crate::tool_config::default_config_dir().map(|dir| dir.join(MCP_PROMPTS_FILENAME))
}

pub fn load_user_prompts_from(path: &Path) -> UserPromptsConfig {
    let Ok(meta) = std::fs::metadata(path) else {
        return UserPromptsConfig::default();
    };
    if !meta.is_file() || meta.len() > MAX_PROMPTS_CONFIG_BYTES {
        return UserPromptsConfig::default();
    }
    let Ok(raw) = std::fs::read_to_string(path) else {
        return UserPromptsConfig::default();
    };
    serde_json::from_str(&raw).unwrap_or_default()
}

pub fn load_user_prompts() -> UserPromptsConfig {
    let Some(path) = prompts_config_path() else {
        return UserPromptsConfig::default();
    };
    load_user_prompts_from(&path)
}

pub fn save_user_prompts_to(path: &Path, config: &UserPromptsConfig) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|e| format!("failed to create prompts config directory: {e}"))?;
    }
    let mut json = serde_json::to_string_pretty(config)
        .map_err(|e| format!("failed to serialize prompts config: {e}"))?;
    json.push('\n');
    devmap_query::write_atomic(path, json.as_bytes())
        .map_err(|e| format!("failed to write prompts config: {e}"))?;
    Ok(())
}

pub fn save_user_prompts(config: &UserPromptsConfig) -> Result<PathBuf, String> {
    let path = prompts_config_path()
        .ok_or_else(|| "platform config directory is unavailable".to_string())?;
    save_user_prompts_to(&path, config)?;
    Ok(path)
}

/// Fast fingerprint of the local prompts config file so `waylode-mcp` can
/// detect changes and push `notifications/prompts/list_changed`.
pub fn catalog_fingerprint() -> u64 {
    let Some(path) = prompts_config_path() else {
        return 0;
    };
    let Ok(meta) = std::fs::metadata(&path) else {
        return 0;
    };
    let mtime_ns = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| d.as_nanos() as u64)
        .unwrap_or(0);
    let len = meta.len();
    let content_hash = std::fs::read(&path)
        .map(|bytes| crate::ledger::ids::fnv1a64(&bytes))
        .unwrap_or(0);
    mtime_ns ^ len.rotate_left(17) ^ content_hash.rotate_left(31)
}

pub fn builtin_prompts() -> Vec<BuiltinPromptInfo> {
    CATALOG
        .iter()
        .map(|p| BuiltinPromptInfo {
            name: p.name.to_string(),
            title: p.title.to_string(),
            description: p.description.to_string(),
            default_instructions: default_instructions_for(p.description),
            arguments: p
                .arguments
                .iter()
                .map(|a| CustomPromptArg {
                    name: a.name.to_string(),
                    description: a.description.to_string(),
                    required: a.required,
                })
                .collect(),
            facets: p.facets.iter().map(|f| (*f).to_string()).collect(),
        })
        .collect()
}

pub fn is_builtin_prompt(name: &str) -> bool {
    let canonical = canonical_prompt_name(name);
    CATALOG.iter().any(|p| p.name == canonical.as_ref())
}

fn default_instructions_for(description: &str) -> String {
    format!(
        "{description}\n\nRepository: {{{{repo_path}}}}\n\nThe blocks below are live Waylode state, read at the moment this prompt was resolved. A facet marked `\"ok\": false` was not scanned — treat it as unknown, never as clean."
    )
}

fn render_template(template: &str, provided: &serde_json::Map<String, Value>) -> String {
    let mut rendered = template.to_string();
    for (k, v) in provided {
        if let Some(s) = v.as_str() {
            rendered = rendered.replace(&format!("{{{{{k}}}}}"), s);
        }
    }
    rendered
}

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
    // Local prompt overrides and custom prompts can be edited while the server
    // runs, and `waylode-mcp` pushes `notifications/prompts/list_changed` when
    // the local prompts file changes.
    json!({ "listChanged": true })
}

fn prompt_entry(
    name: &str,
    title: &str,
    description: &str,
    arguments: &[CustomPromptArg],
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

fn builtin_args(arguments: &[Argument]) -> Vec<CustomPromptArg> {
    arguments
        .iter()
        .map(|arg| CustomPromptArg {
            name: arg.name.to_string(),
            description: arg.description.to_string(),
            required: arg.required,
        })
        .collect()
}

pub fn list() -> Vec<Value> {
    let user = load_user_prompts();
    let mut out: Vec<Value> = CATALOG
        .iter()
        .map(|prompt| {
            let ov = user.overrides.get(prompt.name);
            let title = ov
                .and_then(|o| o.title.as_deref())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or(prompt.title);
            let description = ov
                .and_then(|o| o.description.as_deref())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or(prompt.description);
            let args = builtin_args(prompt.arguments);
            prompt_entry(prompt.name, title, description, &args)
        })
        .collect();

    for custom in &user.custom {
        if custom.name.trim().is_empty() || is_builtin_prompt(&custom.name) {
            continue;
        }
        out.push(prompt_entry(
            custom.name.trim(),
            if custom.title.trim().is_empty() {
                custom.name.trim()
            } else {
                custom.title.trim()
            },
            custom.description.trim(),
            &custom.arguments,
        ));
    }

    if super::expose_legacy_aliases() {
        for prompt in CATALOG {
            if let Some(rest) = prompt.name.strip_prefix(PROMPT_PREFIX) {
                let ov = user.overrides.get(prompt.name);
                let title = ov
                    .and_then(|o| o.title.as_deref())
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .unwrap_or(prompt.title);
                let description = ov
                    .and_then(|o| o.description.as_deref())
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .unwrap_or(prompt.description);
                let legacy_name = format!("{LEGACY_PROMPT_PREFIX}{rest}");
                let legacy_desc = format!("[DEPRECATED alias for {}] {}", prompt.name, description);
                let args = builtin_args(prompt.arguments);
                out.push(prompt_entry(&legacy_name, title, &legacy_desc, &args));
            }
        }
    }
    out
}

pub fn names() -> Vec<String> {
    let user = load_user_prompts();
    let mut out: Vec<String> = CATALOG.iter().map(|p| p.name.to_string()).collect();
    for custom in &user.custom {
        let name = custom.name.trim();
        if !name.is_empty() && !is_builtin_prompt(name) && !out.iter().any(|n| n == name) {
            out.push(name.to_string());
        }
    }
    out
}

/// Argument names a prompt accepts, for `completion/complete`.
pub fn argument_names(prompt: &str) -> Vec<String> {
    let canonical = canonical_prompt_name(prompt);
    if let Some(found) = CATALOG.iter().find(|p| p.name == canonical.as_ref()) {
        return found.arguments.iter().map(|a| a.name.to_string()).collect();
    }
    let user = load_user_prompts();
    user.custom
        .iter()
        .find(|c| c.name.trim() == prompt.trim())
        .map(|c| c.arguments.iter().map(|a| a.name.clone()).collect())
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

fn validate_arguments(
    prompt_name: &str,
    declared: &[CustomPromptArg],
    provided: &serde_json::Map<String, Value>,
) -> Result<(), PromptError> {
    let mut violations: Vec<Violation> = Vec::new();
    for argument in declared {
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
    let accepted = argument_names(prompt_name);
    for arg_name in provided.keys() {
        if !declared.iter().any(|a| &a.name == arg_name) {
            violations.push(Violation {
                path: arg_name.clone(),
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
    Ok(())
}

fn embed_facets(facets: &[String], repo: &str, content: &mut Vec<Value>) {
    if repo.trim().is_empty() {
        return;
    }
    for facet in facets {
        if !super::resources::facet_names().contains(&facet.as_str()) {
            continue;
        }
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
}

/// Resolve one prompt against live repository state.
pub fn get(name: &str, arguments: &Value) -> Result<Value, PromptError> {
    let canonical = canonical_prompt_name(name);
    let user = load_user_prompts();
    let empty = serde_json::Map::new();
    let provided = arguments.as_object().unwrap_or(&empty);

    if let Some(prompt) = CATALOG.iter().find(|p| p.name == canonical.as_ref()) {
        let declared = builtin_args(prompt.arguments);
        validate_arguments(prompt.name, &declared, provided)?;

        let ov = user.overrides.get(prompt.name);
        let description = ov
            .and_then(|o| o.description.as_deref())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(prompt.description);
        let facets: Vec<String> = ov
            .and_then(|o| o.facets.clone())
            .filter(|list| !list.is_empty())
            .unwrap_or_else(|| prompt.facets.iter().map(|f| (*f).to_string()).collect());
        let repo = provided
            .get("repo_path")
            .and_then(Value::as_str)
            .unwrap_or_default();
        let text = match ov
            .and_then(|o| o.instructions.as_deref())
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            Some(custom_instructions) => render_template(custom_instructions, provided),
            None => format!(
                "{description}\n\nRepository: {repo}\n\nThe blocks below are live Waylode state, read at the moment this prompt was resolved. A facet marked `\"ok\": false` was not scanned — treat it as unknown, never as clean."
            ),
        };

        let mut content = vec![json!({
            "type": "text",
            "text": text,
        })];
        embed_facets(&facets, repo, &mut content);

        return Ok(json!({
            "description": description,
            "messages": [{ "role": "user", "content": content }],
        }));
    }

    if let Some(custom) = user
        .custom
        .iter()
        .find(|c| c.name.trim() == name.trim() && !c.name.trim().is_empty())
    {
        validate_arguments(custom.name.trim(), &custom.arguments, provided)?;
        let repo = provided
            .get("repo_path")
            .and_then(Value::as_str)
            .unwrap_or_default();
        let text = render_template(&custom.instructions, provided);
        let mut content = vec![json!({
            "type": "text",
            "text": text,
        })];
        embed_facets(&custom.facets, repo, &mut content);

        return Ok(json!({
            "description": custom.description,
            "messages": [{ "role": "user", "content": content }],
        }));
    }

    Err(PromptError::InvalidParams(format!(
        "no prompt named {name:?}; known: [{}]",
        names().join(", ")
    )))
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
            assert!(seen.insert(name), "{name} is listed twice");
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
}
