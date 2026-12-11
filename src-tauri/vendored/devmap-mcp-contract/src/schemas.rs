//! Canonical JSON Schema definitions and descriptions for the 12 shared
//! `devmap_*` MCP tools, plus reusable property builders shared with
//! `devmap-serve`.

use serde_json::{json, Value};

use crate::{
    shared_command_for_tool, ASK_DEFAULT_MIN_CONFIDENCE, CLONE_KINDS, DEFAULT_BUDGET,
    DEFAULT_DEPTH, DEFAULT_EXPLORE_LIMIT, ENUM_MAX_LEN, EXPLORE_DEFAULT_BUDGET, MAX_ARG_CHARS,
    MAX_CLONE_MIN_NODES, MAX_EXPLORE_LIMIT, MAX_FILTER_CHARS, MAX_NEIGHBOR_TARGETS,
    MAX_PREVIEW_CONTENT_CHARS, MAX_SCOPE_KINDS, MAX_SCOPE_LANGUAGES, MAX_SCOPE_PATHS,
    MAX_TOKEN_BUDGET, MAX_TRAVERSAL_DEPTH, PREVIEW_CALLER_MIN_CONFIDENCE,
};

/// Standard token-budget property for single-budget tools.
pub fn budget_prop(default: u32) -> Value {
    json!({
        "type": "integer",
        "minimum": 1,
        "maximum": MAX_TOKEN_BUDGET,
        "default": default,
        "description": "Token budget for the answer. The response reports shown/hidden/total \
    and whether it was truncated, so a small budget yields a short answer that still says how much \
    it withheld."
    })
}

/// Token-budget property for `devmap_neighbors`, which spends its budget once
/// per target and once per direction.
pub fn fan_out_budget_prop(default: u32) -> Value {
    let fan_out = MAX_NEIGHBOR_TARGETS * 2;
    json!({
        "type": "integer",
        "minimum": 1,
        "maximum": MAX_TOKEN_BUDGET,
        "default": default,
        "description": format!(
            "Token budget **per target, per direction** — not for the answer as a whole. This \
    tool walks callers and callees separately for each target, and spends this budget on each walk, \
    so a call over the maximum {} targets can return up to {fan_out}x the number given ({fan_out} x \
    {default} tokens at the default). Size it by what one target's callers are worth to you, then \
    multiply by 2x the number of targets to predict the total. Every other tool here spends its \
    budget once.",
            MAX_NEIGHBOR_TARGETS
        )
    })
}

/// Traversal-depth property.
pub fn depth_prop(default: u32) -> Value {
    json!({
        "type": "integer",
        "minimum": 1,
        "maximum": MAX_TRAVERSAL_DEPTH,
        "default": default,
        "description": "Maximum traversal depth. A walk stopped by this cap sets \
    walk_incomplete in the response — an empty result from a capped walk means 'we stopped looking', \
    not 'nothing is there'."
    })
}

/// Edge-confidence floor property defaulting to `0.0`.
pub fn confidence_prop() -> Value {
    confidence_prop_defaulting(0.0)
}

/// Edge-confidence floor property with an explicit default.
pub fn confidence_prop_defaulting(default: f32) -> Value {
    json!({
        "type": "number",
        "minimum": 0.0,
        "maximum": 1.0,
        "default": default,
        "description": "Minimum edge confidence, in [0,1]. Non-finite values are refused rather \
    than coerced."
    })
}

/// Resolution-ladder rung floor property (`min_rung`).
pub fn rung_prop() -> Value {
    let names: Vec<&str> = devmap_query::Rung::ALL
        .iter()
        .map(|rung| rung.label())
        .collect();
    json!({
        "type": "string",
        "enum": names,
        "maxLength": ENUM_MAX_LEN,
        "description": "Admit only edges at or above this rung of the resolution ladder: \
    `deterministic` (one answer the evidence admits — same file, import binding, typed receiver), \
    `high` (adds a unique global match), `speculative` (everything, including `AmbiguousGlobal` \
    fan-out). Omit for no floor. Prefer this to a float `min_confidence`: the rung is the boundary \
    the resolver states. The answer's `rungs` histogram counts the population before the cut, so \
    `filtered_out` says how much this narrowed it. Any other name is refused, never ignored."
    })
}

/// `paths` scope filter property.
pub fn scope_paths_prop(ranking: &str) -> Value {
    json!({
        "type": "array",
        "items": {"type": "string", "minLength": 1, "maxLength": MAX_ARG_CHARS},
        "minItems": 1,
        "maxItems": MAX_SCOPE_PATHS,
        "description": format!(
            "Restrict {ranking} to files under these repository-relative path prefixes \
    (`frontend/`, `src/app.tsx`); an absolute path inside the repository is accepted. A prefix \
    matches at a path segment, so `frontend` does not admit `frontend2/`. Applied before ranking, so \
    term weights and the call graph are the scope's own. A prefix that matches no indexed file is \
    refused, never answered empty. The answer's `scope` reports the scoped and whole corpus sizes."
        )
    })
}

/// `languages` scope filter property.
pub fn scope_languages_prop(ranking: &str) -> Value {
    json!({
        "type": "array",
        "items": {"type": "string", "minLength": 1, "maxLength": MAX_FILTER_CHARS},
        "minItems": 1,
        "maxItems": MAX_SCOPE_LANGUAGES,
        "description": format!(
            "Restrict {ranking} to files in these languages, as the index labels them \
    (`go`, `python`, `typescript`, `tsx` — `.tsx` is its own label). Combined with `paths`, a file \
    must satisfy both. A language no indexed file has is refused, and the refusal lists the ones \
    there are."
        )
    })
}

/// `kinds` scope filter property.
pub fn scope_kinds_prop() -> Value {
    json!({
        "type": "array",
        "items": {"type": "string", "minLength": 1, "maxLength": MAX_FILTER_CHARS},
        "minItems": 1,
        "maxItems": MAX_SCOPE_KINDS,
        "description": "Restrict the name query to these symbol kinds (`function`, `struct`, \
    `method`). Matched ignoring case and echoed in canonical spelling. One unknown entry refuses \
    the call and lists the known kinds. Combined with paths and languages, a symbol must pass all \
    three. total counts only matches that pass."
    })
}

/// Singular alias filter property (`path`, `language`, `kind`).
pub fn singular_filter_prop(description: &str) -> Value {
    json!({
        "type": "string",
        "minLength": 1,
        "maxLength": MAX_ARG_CHARS,
        "description": description
    })
}

/// Canonical `(description, inputSchema)` for one of the 12 shared command tags.
/// Returns `None` for commands outside [`crate::SHARED_TOOLS`].
pub fn shared_tool_description_and_schema(cmd: &str) -> Option<(&'static str, Value)> {
    let pair = match cmd {
        "status" => (
            "Index health for this repository: generation id, node and edge counts, how \
many files are pending, any degraded reason, and the build-time resolution_rate (per-language \
attribution coverage). Call this first when another tool returns an empty or surprising answer — \
a zero node_count means the index is not built, which is a different fact from 'the symbol does \
not exist'. When resolution_rate is null the rate was not recorded; that is not a rate of zero.",
            json!({"type": "object", "properties": {}, "additionalProperties": false}),
        ),
        "search" => (
            "Find symbols by name. This does not find string literals; use devmap_literals \
for a value such as an event action, IPC command or config key. Pass path, language and kind \
(or paths, languages and kinds) to narrow a common name such as record or run. The answer's \
scope echoes the filters that were applied, and total counts only matches that pass them.",
            json!({
                "type": "object",
                "properties": {
                    "query": {"type": "string", "maxLength": MAX_ARG_CHARS,
                        "description": "Symbol name or prefix to search for."},
                    "budget": budget_prop(DEFAULT_BUDGET),
                    "semantic": {"type": "boolean", "default": false,
                        "description": "Rank by name similarity instead of FTS prefix matching."},
                    "path": singular_filter_prop(
                        "One repository-relative path prefix. Same as a single entry of paths."),
                    "paths": scope_paths_prop("the name query"),
                    "language": singular_filter_prop(
                        "One language, as the index labels it. Same as a single entry of languages."),
                    "languages": scope_languages_prop("the name query"),
                    "kind": singular_filter_prop(
                        "One symbol kind, ignoring case (function, struct). Same as a single entry of kinds."),
                    "kinds": scope_kinds_prop()
                },
                "required": ["query"],
                "additionalProperties": false
            }),
        ),
        "ask_evidence" => (
            "The `devmap_ask` answer shaped for reading, so the first reads are already done. \
Three quarters of `budget` go to the hits, in `devmap_ask`'s order; a hit whose lines an earlier \
hit already prints costs only its lead, so the pack holds every hit `devmap_ask` would at that \
budget and sometimes more. A quarter goes to `related_tests`: test files that reach the implementation hits over \
inbound call edges (depth 3), nearest first. The hits are grouped into `files` in rank \
order. Each unit has a `role`: `test` when its file is a test path or a test runner invokes it (`#[test]`, \
pytest `test_*`, JUnit `@Test`), else `implementation`; a file is `test` when its path is or all its \
units are. Each file lists its `units` in line order: \
the hit with its verbatim source, `qualified_name`, `calls` / `called_by` naming other hits joined \
by admitted call edges at the same `min_confidence`, and `contained_in` when its lines are already \
shown by an enclosing hit. Use it for a behaviour question in unfamiliar code; use `devmap_search` \
for a known name. Pass `paths` / `languages` to rank within one subtree or language; \
`related_tests` is then restricted to it too, and `scope.related_tests_outside_scope` counts what that left out.",
            json!({
                "type": "object",
                "properties": {
                    "query": {"type": "string", "maxLength": MAX_ARG_CHARS,
                        "description": "A plain-language question or description of behaviour."},
                    "budget": budget_prop(DEFAULT_BUDGET),
                    "min_confidence": confidence_prop_defaulting(ASK_DEFAULT_MIN_CONFIDENCE),
                    "paths": scope_paths_prop("the question"),
                    "languages": scope_languages_prop("the question")
                },
                "required": ["query"],
                "additionalProperties": false
            }),
        ),
        "deps" => (
            "What the target depends on — its outbound edges. Accepts a file path or a \
symbol name. An empty list is complete: read `note` for the inbound edges it left out.",
            json!({
                "type": "object",
                "properties": {
                    "target": {"type": "string", "maxLength": MAX_ARG_CHARS,
                        "description": "File path or symbol name."},
                    "budget": budget_prop(DEFAULT_BUDGET),
                    "min_confidence": confidence_prop(),
                    "min_rung": rung_prop()
                },
                "required": ["target"],
                "additionalProperties": false
            }),
        ),
        "impact" => (
            "Blast radius: what reaches the target, walked in reverse to a depth cap. Use \
before deleting or changing a symbol. `items` mixes every hop; pass layers=true to get \
`blast_radius` banded by distance, where depth 1 is the direct callers. `unresolved_namesakes` \
lists call sites that name the target but were not bound to it (untyped receiver, module \
loaded by file path) — candidates to verify, not callers. A result carrying walk_incomplete \
is a partial blast radius, not a complete one. `layers` and `min_rung` are refused together: the \
distance bands are walked without a rung floor, so honouring both would return two halves that \
describe different graphs.",
            json!({
                "type": "object",
                "properties": {
                    "target": {"type": "string", "maxLength": MAX_ARG_CHARS,
                        "description": "File path or symbol name."},
                    "budget": budget_prop(DEFAULT_BUDGET),
                    "depth": depth_prop(DEFAULT_DEPTH as u32),
                    "min_rung": rung_prop(),
                    "layers": {"type": "boolean", "default": false,
                        "description": "Also band the reached symbols by hop distance \
            (`blast_radius.layers`). The budget is split between the bands and the edge list."}
                },
                "required": ["target"],
                "additionalProperties": false
            }),
        ),
        "trace" => (
            "Forward call paths from a symbol, or the paths between two symbols when 'to' \
is supplied.",
            json!({
                "type": "object",
                "properties": {
                    "from": {"type": "string", "maxLength": MAX_ARG_CHARS,
                        "description": "Origin symbol or file."},
                    "to": {"type": "string", "maxLength": MAX_ARG_CHARS,
                        "description": "Optional destination; when set, returns paths between the two."},
                    "budget": budget_prop(DEFAULT_BUDGET),
                    "depth": depth_prop(DEFAULT_DEPTH as u32),
                    "min_rung": rung_prop()
                },
                "required": ["from"],
                "additionalProperties": false
            }),
        ),
        "neighbors" => (
            "Callers and callees for up to 16 targets in one exchange. Prefer this over \
separate dependencies+impact calls: it is one round trip and it detects when the index moved \
underneath the answer.",
            json!({
                "type": "object",
                "properties": {
                    "targets": {
                        "type": "array",
                        "items": {"type": "string", "maxLength": MAX_ARG_CHARS},
                        "minItems": 1,
                        "maxItems": MAX_NEIGHBOR_TARGETS,
                        "description": "Symbols or file paths. More than the maximum is refused, never silently trimmed."
                    },
                    "budget": fan_out_budget_prop(DEFAULT_BUDGET),
                    "depth": depth_prop(DEFAULT_DEPTH as u32),
                    "min_confidence": confidence_prop(),
                    "min_rung": rung_prop()
                },
                "required": ["targets"],
                "additionalProperties": false
            }),
        ),
        "dead" => (
            "Dead-symbol candidates with per-row confidence — not one flat delete list. \
0.9 means no inbound evidence after the call walk *and* a language that has earned the confident \
tier against its labelled fixture and corpus record; any other language's would-be 0.9 row is \
published at 0.4 with a reason starting `confident_tier_unproven`. `only_ambiguous_callers`, \
unresolved-namesake, `external_supertype` / `object_literal_member` (something outside the graph \
may call it by name) and `exported_unreferenced` (an export the manifest or the language proves \
module-private) rows sit at 0.4 \
(unconfirmed); each 0.4 row's `evidence` counts the unbound sites naming it and gives the first \
`first_path`/`first_line` to check. `excluded` counts, per language, the uncalled symbols never \
examined — spared by visibility (`not_examined`) or by a recorded reason (`exempt`, `by_reason`) — \
so a short list over a mostly-exported corpus is not read as no dead code. \
`NoNamesake` sites are explained gaps in the unresolved ledger, not dead findings. \
Read `walk_incomplete` before treating an empty or short list as complete; a partial \
corpus caps findings below the confident tier. `items` comes from a one-hop inbound join, which \
cannot see a subsystem whose functions only call each other; `dead_clusters` is the component \
pass that can — groups of symbols reached by nothing outside the group. An empty \
`dead_clusters` is a finding (the pass ran and found none); an absent one means it was not \
measured, and `dead_clusters_incomplete` says why when the pass refused. \
`dead_clusters_truncated` counts clusters the producer's cap left out. Always pass `repo_path`.",
            json!({
                "type": "object",
                "properties": {"budget": budget_prop(DEFAULT_BUDGET)},
                "additionalProperties": false
            }),
        ),
        "clones" => (
            "Duplicate and structurally similar code groups.",
            json!({
                "type": "object",
                "properties": {
                    "budget": budget_prop(DEFAULT_BUDGET),
                    "kind": {"type": "string", "enum": CLONE_KINDS, "maxLength": ENUM_MAX_LEN,
                        "description": "Restrict to one clone kind. Omit for both."},
                    "min_nodes": {"type": "integer", "minimum": 1, "maximum": MAX_CLONE_MIN_NODES,
                        "description": "Ignore groups whose members are smaller than this AST node count."},
                    "path": {"type": "string", "minLength": 1, "maxLength": MAX_ARG_CHARS,
                        "description": "Repository-relative file or directory (an absolute path under the \
indexed root is read as the relative path it denotes): only the groups holding a symbol from it, each \
with every member listed. Omit for the whole corpus. Refused, never answered empty: a path naming the \
whole repository, a `..` component, an absolute path outside the root, and a path no indexed file is \
under."}
                },
                "additionalProperties": false
            }),
        ),
        "preview" => (
            "Speculative edit preview: given replacement content for a file, report which \
callers the edit would break before it is written. Reads the index and the supplied content; \
writes nothing.",
            json!({
                "type": "object",
                "properties": {
                    "file": {"type": "string", "maxLength": MAX_ARG_CHARS,
                        "description": "Repository-relative path of the file being edited."},
                    "content": {"type": "string", "maxLength": MAX_PREVIEW_CONTENT_CHARS,
                        "description": "Proposed full replacement content for that file."},
                    "budget": budget_prop(DEFAULT_BUDGET),
                    "min_confidence": confidence_prop_defaulting(PREVIEW_CALLER_MIN_CONFIDENCE)
                },
                "required": ["file", "content"],
                "additionalProperties": false
            }),
        ),
        "explore" => (
            "Definitions matching a name, each with its source, its callers, its callees and a layered blast radius — the whole neighbourhood in one call. Pass path, language and kind (or paths, languages and kinds) to narrow a common name. scope echoes the filters, and definitions.total counts only matches that pass them. Name search does not find string literals; use devmap_literals for those. Prefer this over search followed by dependencies and impact: it is one round trip, and the budget division across the four parts is reported in `budget`.",
            json!({
                "type": "object",
                "properties": {
                    "query": {"type": "string", "maxLength": MAX_ARG_CHARS,
                        "description": "Symbol name or fragment to explore around."},
                    "path": singular_filter_prop(
                        "One repository-relative path prefix. Same as a single entry of paths."),
                    "paths": scope_paths_prop("the name query"),
                    "language": singular_filter_prop(
                        "One language, as the index labels it. Same as a single entry of languages."),
                    "languages": scope_languages_prop("the name query"),
                    "kind": singular_filter_prop(
                        "One symbol kind, ignoring case. Same as a single entry of kinds."),
                    "kinds": scope_kinds_prop(),
                    "limit": {"type": "integer", "minimum": 1,
                        "maximum": MAX_EXPLORE_LIMIT, "default": DEFAULT_EXPLORE_LIMIT,
                        "description": "Maximum definitions to expand. Echoed in the response so a \
            short list is attributable to the cap rather than to the index."},
                    "budget": {
                        "type": "integer", "minimum": 1, "maximum": MAX_TOKEN_BUDGET,
                        "default": EXPLORE_DEFAULT_BUDGET,
                        "description": "Token budget for the whole answer, divided across \
            definitions, both edge directions and the blast radius. The division actually used is reported in \
            the response's `budget`."
                    },
                    "depth": depth_prop(DEFAULT_DEPTH as u32),
                    "min_confidence": confidence_prop()
                },
                "required": ["query"],
                "additionalProperties": false
            }),
        ),
        "affected" => (
            "Test files reachable through the inbound blast radius of some symbols — which tests to run for a change. Ranked nearest-first, so a budget-trimmed list keeps the tests closest to the change. Targets that match nothing are named in the response rather than dropped, because a target that resolved to nothing and a target with no tests are different facts.",
            json!({
                "type": "object",
                "properties": {
                    "targets": {
                        "type": "array",
                        "items": {"type": "string", "maxLength": MAX_ARG_CHARS},
                        "minItems": 1,
                        "maxItems": MAX_NEIGHBOR_TARGETS,
                        "description": "Symbols or file paths the change touches. More than the \
            maximum is refused, never silently trimmed."
                    },
                    "budget": budget_prop(DEFAULT_BUDGET),
                    "depth": depth_prop(DEFAULT_DEPTH as u32),
                    "min_confidence": confidence_prop()
                },
                "required": ["targets"],
                "additionalProperties": false
            }),
        ),
        _ => return None,
    };
    Some(pair)
}

/// Canonical `inputSchema` for one of the 12 shared `devmap_*` tools by MCP tool name.
pub fn tool_input_schema(tool_name: &str) -> Option<Value> {
    let cmd = shared_command_for_tool(tool_name)?;
    shared_tool_description_and_schema(cmd).map(|(_, schema)| schema)
}

/// Canonical tool description for one of the 12 shared `devmap_*` tools by MCP tool name.
pub fn tool_description(tool_name: &str) -> Option<&'static str> {
    let cmd = shared_command_for_tool(tool_name)?;
    shared_tool_description_and_schema(cmd).map(|(desc, _)| desc)
}
