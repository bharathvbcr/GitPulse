//! Shared byte budgets, structural array-cutting, and declarative tool
//! retry-guidance registry for DevMap CLI and MCP responses.
//!
//! A tool or CLI result that is merely *large* should not cost its caller the
//! answer or flood an agent context window. This crate shortens JSON payloads
//! by cutting eligible arrays, never by dropping keys: every facet of a payload
//! survives, a list keeps a prefix of its elements, its sibling counts
//! (`shown`, `returned`, `hidden`) and truncation flags (`truncated`,
//! `{key}_truncated`, `has_more`) are updated to stay consistent
//! (`shown + hidden == total`), and the payload gains [`TRUNCATION_KEY`]
//! describing what was cut along with tool-accurate `retry_guidance`.
//!
//! Cursor-paginated lists with opaque cursors (or cursors that cannot safely
//! roll back to a kept integer `id`) are never cut and instead fail with a
//! refusal naming `limit`.

use std::collections::HashMap;
use std::io;

use serde_json::{json, Map, Value};

/// Room the JSON-RPC response envelope around a tool result takes: `jsonrpc`,
/// `resultType`, `_meta`, the content block wrapper, and `isError`. The request
/// `id` is measured separately.
pub const ENVELOPE_RESERVE_BYTES: usize = 512;

/// Largest the compact text block of a modern MCP result may be. A modern
/// client reads `structuredContent`; the text exists for clients that read
/// nothing else, and carrying both full-size doubled every large result on the
/// wire.
pub const TEXT_MIRROR_BYTES: usize = 256 * 1024;

/// Default maximum byte size for `devmap --json` CLI output when the caller
/// does not pass `--max-json-bytes`.
pub const DEFAULT_CLI_JSON_BYTES: usize = 256 * 1024;

/// The top-level key a cut payload gains, describing the cut.
pub const TRUNCATION_KEY: &str = "result_truncation";

/// Rounds of cutting before a payload is given up on. Each round removes at
/// least the overshoot, so a payload that is still too big after this many has
/// nothing left that cutting a list can shorten.
const MAX_ROUNDS: usize = 64;

/// Bytes each round cuts beyond the overshoot, for the marker it adds and the
/// counts it rewrites.
const MARKER_SLACK_BYTES: usize = 512;

/// Cut lists the marker describes one by one, and the bytes each entry takes.
/// The rest are counted in `arrays_total`.
pub const MARKER_ENTRIES: usize = 64;
const MARKER_ENTRY_BYTES: usize = 96;

/// Declarative narrowing-parameter specification for one MCP tool or CLI
/// command.
///
/// Single source of truth for both `result_truncation.retry_guidance` and hard
/// oversized-result refusals, so no surface can cite a parameter (such as
/// `budget` on `devmap_cypher` or `devmap_blast`) that the tool does not
/// accept.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ToolBudgetSpec {
    /// Canonical tool or CLI command name.
    pub name: &'static str,
    /// Narrowing parameters or CLI flags accepted by this tool/command.
    pub narrowing_params: &'static [&'static str],
    /// Optional extra explanation for fan-out or special sizing behavior.
    pub note: Option<&'static str>,
}

/// Declarative registry of DevMap MCP tools and CLI commands and their real
/// narrowing parameters.
pub const TOOL_SPECS: &[ToolBudgetSpec] = &[
    // --- DevMap MCP tools ---
    ToolBudgetSpec {
        name: "devmap_status",
        narrowing_params: &["summary"],
        note: None,
    },
    ToolBudgetSpec {
        name: "devmap_search",
        narrowing_params: &["budget", "paths", "languages", "kinds"],
        note: None,
    },
    ToolBudgetSpec {
        name: "devmap_ask",
        narrowing_params: &["budget", "paths", "languages", "min_confidence"],
        note: None,
    },
    ToolBudgetSpec {
        name: "devmap_ask_evidence",
        narrowing_params: &["budget", "paths", "languages", "min_confidence"],
        note: None,
    },
    ToolBudgetSpec {
        name: "devmap_dependencies",
        narrowing_params: &["budget", "min_confidence", "min_rung"],
        note: None,
    },
    ToolBudgetSpec {
        name: "devmap_impact",
        narrowing_params: &["budget", "depth", "min_rung"],
        note: None,
    },
    ToolBudgetSpec {
        name: "devmap_trace",
        narrowing_params: &["budget", "depth", "min_rung"],
        note: None,
    },
    ToolBudgetSpec {
        name: "devmap_neighbors",
        narrowing_params: &["budget", "targets", "depth", "min_confidence", "min_rung"],
        note: Some(
            "devmap_neighbors spends its budget once per target and once per direction, so the \
             number you passed was multiplied by up to 32; lower `budget`, or ask about fewer \
             targets.",
        ),
    },
    ToolBudgetSpec {
        name: "devmap_dead_symbols",
        narrowing_params: &["budget"],
        note: None,
    },
    ToolBudgetSpec {
        name: "devmap_skeleton",
        narrowing_params: &["budget"],
        note: None,
    },
    ToolBudgetSpec {
        name: "devmap_clones",
        narrowing_params: &["budget", "kind", "min_nodes", "path"],
        note: None,
    },
    ToolBudgetSpec {
        name: "devmap_preview",
        narrowing_params: &["budget", "min_confidence"],
        note: None,
    },
    ToolBudgetSpec {
        name: "devmap_explore",
        narrowing_params: &[
            "budget",
            "limit",
            "depth",
            "paths",
            "languages",
            "kinds",
            "min_confidence",
        ],
        note: None,
    },
    ToolBudgetSpec {
        name: "devmap_literals",
        narrowing_params: &["budget", "exact"],
        note: None,
    },
    ToolBudgetSpec {
        name: "devmap_doc_drift",
        narrowing_params: &["budget", "paths", "exclude"],
        note: None,
    },
    ToolBudgetSpec {
        name: "devmap_affected_tests",
        narrowing_params: &["budget", "targets", "depth", "min_confidence"],
        note: None,
    },
    ToolBudgetSpec {
        name: "devmap_suspects",
        narrowing_params: &["depth"],
        note: None,
    },
    ToolBudgetSpec {
        name: "devmap_blast",
        narrowing_params: &["depth"],
        note: None,
    },
    ToolBudgetSpec {
        name: "devmap_routes",
        narrowing_params: &["budget", "filter"],
        note: None,
    },
    ToolBudgetSpec {
        name: "devmap_api_impact",
        narrowing_params: &["route"],
        note: None,
    },
    ToolBudgetSpec {
        name: "devmap_cypher",
        narrowing_params: &["limit"],
        note: None,
    },
    ToolBudgetSpec {
        name: "devmap_workspace_search",
        narrowing_params: &["budget"],
        note: None,
    },
    ToolBudgetSpec {
        name: "devmap_workspace_links",
        narrowing_params: &["limit"],
        note: None,
    },
    ToolBudgetSpec {
        name: "devmap_federate_impact",
        narrowing_params: &["limit", "source_repo"],
        note: None,
    },
    // --- DevMap CLI commands ---
    ToolBudgetSpec {
        name: "status",
        narrowing_params: &["--summary", "--max-json-bytes"],
        note: None,
    },
    ToolBudgetSpec {
        name: "routes",
        narrowing_params: &["--filter", "--max-json-bytes"],
        note: None,
    },
    ToolBudgetSpec {
        name: "workspace links",
        narrowing_params: &["--max-json-bytes"],
        note: None,
    },
    ToolBudgetSpec {
        name: "blast",
        narrowing_params: &["--depth", "--max-json-bytes"],
        note: None,
    },
    ToolBudgetSpec {
        name: "suspects",
        narrowing_params: &["--depth", "--max-json-bytes"],
        note: None,
    },
    ToolBudgetSpec {
        name: "search",
        narrowing_params: &[
            "--budget",
            "--path",
            "--language",
            "--kind",
            "--max-json-bytes",
        ],
        note: None,
    },
    ToolBudgetSpec {
        name: "explore",
        narrowing_params: &[
            "--budget",
            "--limit",
            "--depth",
            "--path",
            "--language",
            "--kind",
            "--max-json-bytes",
        ],
        note: None,
    },
    ToolBudgetSpec {
        name: "cypher",
        narrowing_params: &["--limit", "--max-json-bytes"],
        note: None,
    },
    ToolBudgetSpec {
        name: "impact",
        narrowing_params: &[
            "--budget",
            "--depth",
            "--min-confidence",
            "--max-json-bytes",
        ],
        note: None,
    },
    ToolBudgetSpec {
        name: "dependencies",
        narrowing_params: &["--budget", "--max-json-bytes"],
        note: None,
    },
    ToolBudgetSpec {
        name: "trace",
        narrowing_params: &["--budget", "--depth", "--max-json-bytes"],
        note: None,
    },
    ToolBudgetSpec {
        name: "neighbors",
        narrowing_params: &[
            "--budget",
            "--depth",
            "--min-confidence",
            "--max-json-bytes",
        ],
        note: None,
    },
    ToolBudgetSpec {
        name: "dead",
        narrowing_params: &[
            "--budget",
            "--path",
            "--exclude",
            "--min-confidence",
            "--max-json-bytes",
        ],
        note: None,
    },
    ToolBudgetSpec {
        name: "clones",
        narrowing_params: &["--budget", "--path", "--exclude", "--max-json-bytes"],
        note: None,
    },
    ToolBudgetSpec {
        name: "preview",
        narrowing_params: &["--budget", "--min-confidence", "--max-json-bytes"],
        note: None,
    },
    ToolBudgetSpec {
        name: "literals",
        narrowing_params: &["--budget", "--exact", "--max-json-bytes"],
        note: None,
    },
    ToolBudgetSpec {
        name: "doc-drift",
        narrowing_params: &["--budget", "--path", "--exclude", "--max-json-bytes"],
        note: None,
    },
    ToolBudgetSpec {
        name: "affected-tests",
        narrowing_params: &[
            "--budget",
            "--depth",
            "--min-confidence",
            "--max-json-bytes",
        ],
        note: None,
    },
    ToolBudgetSpec {
        name: "ask",
        narrowing_params: &["--budget", "--max-json-bytes"],
        note: None,
    },
    ToolBudgetSpec {
        name: "skeleton",
        narrowing_params: &["--budget", "--max-json-bytes"],
        note: None,
    },
    ToolBudgetSpec {
        name: "api-impact",
        narrowing_params: &["--max-json-bytes"],
        note: None,
    },
    ToolBudgetSpec {
        name: "workspace search",
        narrowing_params: &["--budget", "--max-json-bytes"],
        note: None,
    },
    ToolBudgetSpec {
        name: "federate impact",
        narrowing_params: &["--limit", "--max-json-bytes"],
        note: None,
    },
];

/// Look up a tool or CLI command in [`TOOL_SPECS`].
///
/// Recognizes `waylode_codeintel_*` aliases by normalizing them to their
/// `devmap_*` counterparts, and strips a leading `"devmap "` prefix for CLI
/// command names.
pub fn lookup_tool(name: &str) -> Option<&'static ToolBudgetSpec> {
    if let Some(spec) = TOOL_SPECS.iter().find(|spec| spec.name == name) {
        return Some(spec);
    }
    if let Some(rest) = name.strip_prefix("waylode_codeintel_") {
        let canonical = format!("devmap_{rest}");
        if let Some(spec) = TOOL_SPECS.iter().find(|spec| spec.name == canonical) {
            return Some(spec);
        }
    }
    if let Some(rest) = name.strip_prefix("devmap ") {
        if let Some(spec) = TOOL_SPECS.iter().find(|spec| spec.name == rest) {
            return Some(spec);
        }
    }
    None
}

/// Human-readable retry guidance derived from [`TOOL_SPECS`] for `tool`.
pub fn retry_guidance(tool: Option<&str>) -> String {
    if let Some(spec) = tool.and_then(lookup_tool) {
        let params = spec
            .narrowing_params
            .iter()
            .map(|p| format!("`{p}`"))
            .collect::<Vec<_>>()
            .join(", ");
        match (params.is_empty(), spec.note) {
            (false, Some(note)) => format!("{note} Narrow the request using {params}."),
            (false, None) => format!("Narrow the request using {params}."),
            (true, Some(note)) => note.to_string(),
            (true, None) => "Ask for less (a narrower argument or a smaller limit).".to_string(),
        }
    } else {
        "Ask for less (a narrower argument or a smaller limit).".to_string()
    }
}

/// Format a hard refusal for a response that exceeds `limit` bytes and cannot
/// be shortened, citing the tool's real narrowing parameters from
/// [`TOOL_SPECS`].
pub fn format_oversized_refusal(tool: &str, measured: usize, limit: usize) -> String {
    let guidance = retry_guidance(Some(tool));
    format!(
        "{tool} produced {measured} bytes, over the {limit}-byte limit on a single result. \
         Nothing is being sent: this server refuses to write a frame larger than it would agree \
         to read, and a truncated answer is worse than none because a cut list reads exactly like \
         a complete one. {guidance}"
    )
}

/// What a JSON-RPC response with request `id` may spend on one tool result,
/// given the transport's `max_frame_bytes`.
pub fn tool_budget_for_frame(max_frame_bytes: usize, id: &Value) -> usize {
    let id_bytes = serde_json::to_string(id).map_or(0, |text| text.len());
    max_frame_bytes.saturating_sub(id_bytes + ENVELOPE_RESERVE_BYTES)
}

/// Bytes `text` takes as a JSON string, quotes included.
///
/// The frame is measured on the wire, where a quote, a backslash or a control
/// character grows two to six times. A budget on raw length is not a budget.
pub fn escaped_len(text: &str) -> usize {
    2 + text.bytes().map(byte_cost).sum::<usize>()
}

/// Bytes one byte of text takes inside a JSON string, as `serde_json` writes
/// it: a quote, a backslash and the named control characters take two, any
/// other control character six, everything else (every byte of a multi-byte
/// character included) one.
fn byte_cost(byte: u8) -> usize {
    match byte {
        b'"' | b'\\' | 0x08 | 0x09 | 0x0a | 0x0c | 0x0d => 2,
        0..=0x1f => 6,
        _ => 1,
    }
}

/// [`byte_cost`] summed over the bytes of one character.
fn char_cost(character: char) -> usize {
    if character.is_ascii() {
        byte_cost(character as u8)
    } else {
        character.len_utf8()
    }
}

/// The longest prefix of `text`, ending on a character boundary, that takes at
/// most `budget` bytes inside a JSON string.
pub fn escaped_prefix(text: &str, budget: usize) -> &str {
    let mut used = 0;
    for (index, character) in text.char_indices() {
        used += char_cost(character);
        if used > budget {
            return &text[..index];
        }
    }
    text
}

/// What an MCP tool result is sent as.
#[derive(Debug, Clone, PartialEq)]
pub struct Fitted {
    /// The text block: compact JSON (bounded by [`TEXT_MIRROR_BYTES`] in modern
    /// mode).
    pub text: String,
    /// `structuredContent`, present in modern mode only.
    pub structured: Option<Value>,
}

/// Fit `payload` into `budget` wire bytes without tool-specific retry guidance.
///
/// Equivalent to `fit_for_tool(None, modern, payload, budget)`.
pub fn fit(modern: bool, payload: Value, budget: usize) -> Result<Fitted, String> {
    fit_for_tool(None, modern, payload, budget)
}

/// Fit `payload` into `budget` wire bytes for `tool`.
///
/// * **Legacy** (`modern` false): the text is the only copy and gets the whole
///   budget; it is shortened only as far as cutting the payload requires.
/// * **Modern** (`modern` true): `structuredContent` is the payload, cut to
///   what the budget leaves after the text. The text is the same compact JSON
///   up to [`TEXT_MIRROR_BYTES`] (never more than half the budget); past that
///   it is the compact form of the payload cut to that size, still JSON of the
///   same shape.
///
/// `Err` is the message of a tool execution error: the payload is too large and
/// holds no list left to cut, or what is left is a page (a list beside a
/// `next_cursor`) whose cursor cannot follow a cut.
pub fn fit_for_tool(
    tool: Option<&str>,
    modern: bool,
    payload: Value,
    budget: usize,
) -> Result<Fitted, String> {
    let compact = serde_json::to_string(&payload)
        .map_err(|error| format!("result could not be serialized: {error}"))?;
    if !modern {
        if escaped_len(&compact) <= budget {
            return Ok(Fitted {
                text: compact,
                structured: None,
            });
        }
        let original = compact.len();
        drop(compact);
        let cut = truncate(tool, payload, original, budget, escaped_compact_len)
            .map_err(|refusal| refusal_message(tool, &refusal, original, budget))?;
        return Ok(Fitted {
            text: to_compact(&cut)?,
            structured: None,
        });
    }

    let original = compact.len();
    // The mirror never takes more than half the budget, so the copy a modern
    // client reads always has at least the other half to itself.
    let mirror = TEXT_MIRROR_BYTES.min(budget / 2);
    let text = if escaped_len(&compact) <= mirror {
        compact
    } else {
        drop(compact);
        match truncate(tool, payload.clone(), original, mirror, escaped_compact_len) {
            Ok(cut) => to_compact(&cut)?,
            // Whatever stops the mirror (a page that cannot be cut honestly, or
            // a payload of long text with no list to cut) is the mirror's
            // problem, not the call's: the text says so and points at
            // `structuredContent`, which carries the result whole when the
            // budget allows. The call fails only if that copy cannot fit,
            // below.
            Err(_) => to_compact(&json!({
                TRUNCATION_KEY: {
                    "budget_bytes": mirror,
                    "original_bytes": original,
                    "arrays": [],
                    "arrays_total": 0,
                    "retry_guidance": retry_guidance(tool),
                    "note": "this result is too large to mirror as text; read structuredContent",
                }
            }))?,
        }
    };
    let room = budget.saturating_sub(escaped_len(&text));
    let structured = if original <= room {
        payload
    } else {
        truncate(tool, payload, original, room, compact_len)
            .map_err(|refusal| refusal_message(tool, &refusal, original, budget))?
    };
    Ok(Fitted {
        text,
        structured: Some(structured),
    })
}

/// Fit a single compact JSON value (such as `devmap --json` CLI output) into
/// `max_bytes`.
///
/// If the compact serialized JSON is already within `max_bytes`, returns
/// `payload` untouched. Otherwise trims eligible arrays, updates sibling
/// counts/flags (`shown`, `returned`, `hidden`, `truncated`), and attaches
/// `result_truncation` with `retry_guidance`.
pub fn fit_json(tool: Option<&str>, payload: Value, max_bytes: usize) -> Result<Value, String> {
    let original = compact_len(&payload);
    if original <= max_bytes {
        return Ok(payload);
    }
    truncate(tool, payload, original, max_bytes, compact_len)
        .map_err(|refusal| refusal_message(tool, &refusal, original, max_bytes))
}

fn to_compact(value: &Value) -> Result<String, String> {
    serde_json::to_string(value).map_err(|error| format!("result could not be serialized: {error}"))
}

/// Counts what is written, keeping nothing.
struct Counter(usize);

impl io::Write for Counter {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.0 += bytes.len();
        Ok(bytes.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// [`Counter`], counting each byte as it costs inside a JSON string.
struct EscapedCounter(usize);

impl io::Write for EscapedCounter {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.0 += bytes.iter().map(|byte| byte_cost(*byte)).sum::<usize>();
        Ok(bytes.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// The compact serialized size of `value`.
pub fn compact_len(value: &Value) -> usize {
    let mut counter = Counter(0);
    // A `Value` always serializes; the counter cannot fail.
    let _ = serde_json::to_writer(&mut counter, value);
    counter.0
}

/// The size of `value`'s compact text as a JSON string on the wire.
pub fn escaped_compact_len(value: &Value) -> usize {
    let mut counter = EscapedCounter(2);
    let _ = serde_json::to_writer(&mut counter, value);
    counter.0
}

/// One list that was cut, for the `arrays` member of [`TRUNCATION_KEY`].
struct Cut {
    pointer: String,
    kept: usize,
    total: usize,
}

/// The lists cut so far, in the order they were first cut, indexed by pointer
/// so recording a cut of a list already cut is a lookup, not a scan.
#[derive(Default)]
struct Cuts {
    list: Vec<Cut>,
    index: HashMap<String, usize>,
}

impl Cuts {
    fn record(&mut self, pointer: &str, kept: usize, total: usize) {
        match self.index.get(pointer) {
            Some(at) => self.list[*at].kept = kept,
            None => {
                self.index.insert(pointer.to_string(), self.list.len());
                self.list.push(Cut {
                    pointer: pointer.to_string(),
                    kept,
                    total,
                });
            }
        }
    }
}

/// `payload` with lists cut until `measure(payload) <= limit`.
fn truncate(
    tool: Option<&str>,
    mut payload: Value,
    original: usize,
    limit: usize,
    measure: fn(&Value) -> usize,
) -> Result<Value, Refusal> {
    let mut cuts = Cuts::default();
    let mut paged_left_alone = false;
    for _ in 0..MAX_ROUNDS {
        let size = measure(&payload);
        if size <= limit {
            return Ok(payload);
        }
        let mut cut_any = false;
        let mut need = size - limit + MARKER_SLACK_BYTES;
        for (floor, min_len) in [(1, 2), (0, 1)] {
            let (lists, left_alone) = cuttable_lists(&payload, min_len, floor);
            paged_left_alone |= left_alone;
            if floor == 1 {
                need += MARKER_ENTRY_BYTES * lists.len().min(MARKER_ENTRIES);
            }
            for pointer in lists {
                if need == 0 {
                    break;
                }
                let removed = cut_list(&mut payload, &pointer, need, floor, &mut cuts);
                cut_any |= removed > 0;
                need = need.saturating_sub(removed);
            }
            if need == 0 {
                break;
            }
        }
        if !cut_any {
            break;
        }
        describe_cuts(tool, &mut payload, limit, original, &cuts.list);
    }
    if measure(&payload) <= limit {
        return Ok(payload);
    }
    Err(if paged_left_alone {
        Refusal::Paged
    } else {
        Refusal::NothingToCut
    })
}

/// Why a payload could not be brought under its budget.
enum Refusal {
    /// It holds no list left to cut.
    NothingToCut,
    /// What remains is a page whose cursor cannot be kept honest across a cut.
    Paged,
}

/// The message of the tool execution error for a payload that cannot be cut
/// down: what it weighs, what it may, and what the caller can do.
fn refusal_message(
    tool: Option<&str>,
    refusal: &Refusal,
    original: usize,
    budget: usize,
) -> String {
    let prefix = match tool {
        Some(name) => format!("{name} result"),
        None => "tool result".to_string(),
    };
    match refusal {
        Refusal::NothingToCut => {
            let guidance = retry_guidance(tool);
            format!(
                "{prefix} is {original} bytes and cannot be shortened to its {budget} byte \
                 budget: it holds no list left to cut. {guidance}"
            )
        }
        Refusal::Paged => format!(
            "{prefix} is {original} bytes, over its {budget} byte budget, and it is a page whose \
             cursor cannot be moved without skipping rows, so it is not cut. Retry with a smaller \
             `limit`."
        ),
    }
}

/// Whether the cursor beside a list can follow a cut of it: numeric, with an
/// integer `id` on every element, so it can be moved to the last kept one.
fn cursor_can_follow(cursor: &Value, items: &[Value]) -> bool {
    (cursor.is_i64() || cursor.is_u64()) && has_row_ids(items)
}

/// Whether a list is a list of rows, each with an integer `id`.
fn has_row_ids(items: &[Value]) -> bool {
    !items.is_empty()
        && items
            .iter()
            .all(|item| item.get("id").is_some_and(Value::is_i64))
}

/// JSON pointers to the lists with at least `min_len` elements that are not
/// inside another such list, largest (by serialized bytes) first, and whether a
/// list was left out because it is a page whose cursor cannot follow a cut.
fn cuttable_lists(root: &Value, min_len: usize, floor: usize) -> (Vec<String>, bool) {
    struct Walk {
        min_len: usize,
        floor: usize,
        found: Vec<(usize, String)>,
        left_alone: bool,
    }
    fn walk(value: &Value, pointer: &mut String, state: &mut Walk) {
        match value {
            // Not descended into: cutting it shortens whatever is inside.
            Value::Array(items) if items.len() >= state.min_len => {
                state.found.push((compact_len(value), pointer.clone()));
            }
            Value::Array(items) => {
                for (index, item) in items.iter().enumerate() {
                    let mark = pointer.len();
                    pointer.push('/');
                    pointer.push_str(&index.to_string());
                    walk(item, pointer, state);
                    pointer.truncate(mark);
                }
            }
            Value::Object(members) => {
                let cursor = members.get("next_cursor");
                // A cursor names the last row of one list. With two lists whose
                // rows both carry ids it cannot be told which, and moving it for
                // one would skip rows of the other's page: neither is cut.
                let id_lists = members
                    .values()
                    .filter(|member| matches!(member, Value::Array(items) if has_row_ids(items)))
                    .count();
                for (key, item) in members {
                    if let (Value::Array(items), Some(cursor)) = (item, cursor) {
                        if items.len() >= state.min_len
                            && !(state.floor >= 1
                                && id_lists <= 1
                                && cursor_can_follow(cursor, items))
                        {
                            state.left_alone = true;
                            continue;
                        }
                    }
                    let mark = pointer.len();
                    pointer.push('/');
                    pointer.push_str(&key.replace('~', "~0").replace('/', "~1"));
                    walk(item, pointer, state);
                    pointer.truncate(mark);
                }
            }
            _ => {}
        }
    }
    let mut state = Walk {
        min_len,
        floor,
        found: Vec::new(),
        left_alone: false,
    };
    walk(root, &mut String::new(), &mut state);
    state.found.sort_by_key(|entry| std::cmp::Reverse(entry.0));
    (
        state
            .found
            .into_iter()
            .map(|(_, pointer)| pointer)
            .collect(),
        state.left_alone,
    )
}

/// Cut the list at `pointer` to the longest prefix that removes at least
/// `overshoot` bytes (or down to `floor` elements), and bring its parent's
/// counts (`shown`, `returned`, `hidden`) and flags into line. Returns the
/// bytes removed.
fn cut_list(
    root: &mut Value,
    pointer: &str,
    overshoot: usize,
    floor: usize,
    cuts: &mut Cuts,
) -> usize {
    let Some(Value::Array(items)) = root.pointer_mut(pointer) else {
        return 0;
    };
    let before = items.len();
    let mut keep = before;
    let mut removed = 0;
    while keep > floor && removed < overshoot {
        keep -= 1;
        removed += compact_len(&items[keep]) + 1;
    }
    items.truncate(keep);
    let last_id = items
        .last()
        .and_then(|item| item.get("id"))
        .and_then(Value::as_i64);

    cuts.record(pointer, keep, before);

    let removed_bytes = removed;
    let (parent_pointer, key) = pointer.rsplit_once('/').unwrap_or(("", pointer));
    let key = key.replace("~1", "/").replace("~0", "~");
    let Some(Value::Object(parent)) = root.pointer_mut(parent_pointer) else {
        return removed_bytes;
    };
    if keep == before {
        return removed_bytes;
    }
    for count in ["shown", "returned"] {
        if parent.get(count).is_some_and(Value::is_number) {
            parent.insert(count.into(), json!(keep));
        }
    }
    // Keep `shown + hidden == total` when the parent carries a numeric `hidden`
    // count. Prefer `total.saturating_sub(keep)` so multi-round cuts stay exact;
    // fall back to adding the newly dropped count if `total` is absent.
    if parent.get("hidden").is_some_and(Value::is_number) {
        let new_hidden = if let Some(total) = parent.get("total").and_then(Value::as_u64) {
            total.saturating_sub(keep as u64)
        } else {
            let prev_hidden = parent.get("hidden").and_then(Value::as_u64).unwrap_or(0);
            prev_hidden.saturating_add((before - keep) as u64)
        };
        parent.insert("hidden".into(), json!(new_hidden));
    }
    // Flags that already say "more exists" say it now, whatever they said.
    for flag in ["truncated".to_string(), format!("{key}_truncated")] {
        if parent.get(&flag).is_some_and(Value::is_boolean) {
            parent.insert(flag, json!(true));
        }
    }
    // A cursor says where the next page starts, and the rows this cut dropped
    // are the next page's first, so a numeric cursor naming the last row of the
    // page is moved back to the last row that is left.
    if let (Some(id), Some(cursor)) = (last_id, parent.get_mut("next_cursor")) {
        *cursor = json!(id);
        for flag in ["has_more", "truncated"] {
            if parent.get(flag).is_some_and(Value::is_boolean) {
                parent.insert(flag.into(), json!(true));
            }
        }
    }
    removed_bytes
}

/// Write [`TRUNCATION_KEY`] and the top-level `truncated` flag.
///
/// `arrays` lists the first [`MARKER_ENTRIES`] cut lists; `arrays_total` is how
/// many were cut, so a long list of cuts is a counted sample, not a silent one.
fn describe_cuts(
    tool: Option<&str>,
    payload: &mut Value,
    limit: usize,
    original: usize,
    cuts: &[Cut],
) {
    let Value::Object(root) = payload else {
        return;
    };
    let arrays: Vec<Value> = cuts
        .iter()
        .take(MARKER_ENTRIES)
        .map(|cut| json!({ "pointer": cut.pointer, "kept": cut.kept, "total": cut.total }))
        .collect();
    root.insert(
        TRUNCATION_KEY.into(),
        json!({
            "budget_bytes": limit,
            "original_bytes": original,
            "arrays": arrays,
            "arrays_total": cuts.len(),
            "retry_guidance": retry_guidance(tool),
        }),
    );
    set_truncated(root);
}

fn set_truncated(root: &mut Map<String, Value>) {
    if root.get("truncated").is_none_or(Value::is_boolean) {
        root.insert("truncated".into(), json!(true));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rows(count: usize, size: usize) -> Vec<Value> {
        (0..count)
            .map(|id| json!({ "id": id + 1, "blob": "r".repeat(size) }))
            .collect()
    }

    fn wire(fitted: &Fitted) -> usize {
        escaped_len(&fitted.text) + fitted.structured.as_ref().map_or(0, compact_len)
    }

    #[test]
    fn shown_plus_hidden_equals_total_after_trimming() {
        let payload = json!({
            "items": rows(60, 1000),
            "shown": 60,
            "hidden": 40,
            "total": 100,
            "truncated": true,
        });
        let fitted = fit_for_tool(Some("devmap_search"), true, payload, 25_000).unwrap();
        let structured = fitted.structured.unwrap();
        let kept = structured["items"].as_array().unwrap().len() as u64;
        assert!(kept < 60, "expected items to be trimmed");
        assert_eq!(structured["shown"].as_u64().unwrap(), kept);
        assert_eq!(structured["total"].as_u64().unwrap(), 100);
        assert_eq!(
            structured["shown"].as_u64().unwrap() + structured["hidden"].as_u64().unwrap(),
            structured["total"].as_u64().unwrap(),
            "shown + hidden must equal total: {structured}"
        );
        assert_eq!(structured["truncated"], true);
    }

    #[test]
    fn hidden_recalculates_when_total_is_absent() {
        let payload = json!({
            "items": rows(40, 1000),
            "shown": 40,
            "hidden": 5,
            "truncated": false,
        });
        let fitted = fit_json(Some("devmap_search"), payload, 12_000).unwrap();
        let kept = fitted["items"].as_array().unwrap().len() as u64;
        assert!(kept < 40);
        assert_eq!(fitted["shown"].as_u64().unwrap(), kept);
        assert_eq!(fitted["hidden"].as_u64().unwrap(), 5 + (40 - kept));
        assert_eq!(fitted["truncated"], true);
    }

    #[test]
    fn modern_text_mirror_is_capped_at_text_mirror_bytes() {
        let payload = json!({ "ok": true, "events": rows(300, 4000) });
        let fitted = fit(true, payload, 4 * 1024 * 1024 - 1000).unwrap();
        assert!(
            fitted.text.len() <= TEXT_MIRROR_BYTES,
            "mirror was {} bytes",
            fitted.text.len()
        );
        let mirror: Value = serde_json::from_str(&fitted.text).unwrap();
        assert!(mirror["events"].is_array());
        assert!(mirror[TRUNCATION_KEY].is_object());
        let structured = fitted.structured.unwrap();
        assert_eq!(structured["events"].as_array().unwrap().len(), 300);
        assert!(structured.get(TRUNCATION_KEY).is_none());
    }

    #[test]
    fn opaque_cursor_page_is_refused_with_limit_guidance() {
        for (has_more, cursor) in [
            (json!(true), json!("opaque")),
            (json!(false), json!("opaque")),
            (json!(false), Value::Null),
        ] {
            let tasks = json!({
                "has_more": has_more,
                "next_cursor": cursor,
                "returned": 40,
                "tasks": rows(40, 2000),
            });
            for modern in [true, false] {
                let message = fit(modern, tasks.clone(), 20_000)
                    .expect_err("opaque cursor page must be refused");
                assert!(message.contains("smaller `limit`"), "{message}");
                assert!(message.contains("20000"), "{message}");
            }
        }
    }

    #[test]
    fn numeric_cursor_rolls_back_to_last_kept_row() {
        let payload = json!({
            "returned": 50,
            "truncated": false,
            "next_cursor": 50,
            "events": rows(50, 2000),
        });
        let structured = fit(true, payload, 30_000).unwrap().structured.unwrap();
        let kept = structured["events"].as_array().unwrap();
        assert_eq!(structured["next_cursor"], kept.last().unwrap()["id"]);
        assert_eq!(structured["truncated"], true);
    }

    #[test]
    fn tool_retry_guidance_cites_real_parameters() {
        let cypher = json!({ "rows": rows(50, 1000), "shown": 50, "total": 50 });
        let trimmed = fit_for_tool(Some("devmap_cypher"), true, cypher, 15_000)
            .unwrap()
            .structured
            .unwrap();
        let guidance = trimmed[TRUNCATION_KEY]["retry_guidance"].as_str().unwrap();
        assert!(guidance.contains("`limit`"), "{guidance}");
        assert!(!guidance.contains("`budget`"), "{guidance}");

        let blast_refusal = format_oversized_refusal("devmap_blast", 9_000_000, 8_388_608);
        assert!(blast_refusal.contains("`depth`"), "{blast_refusal}");
        assert!(!blast_refusal.contains("`budget`"), "{blast_refusal}");

        let status_refusal = format_oversized_refusal("devmap_status", 9_000_000, 8_388_608);
        assert!(status_refusal.contains("`summary`"), "{status_refusal}");

        let neighbors_refusal = format_oversized_refusal("devmap_neighbors", 9_000_000, 8_388_608);
        assert!(
            neighbors_refusal.contains("per target"),
            "{neighbors_refusal}"
        );
        assert!(
            neighbors_refusal.contains("`budget`"),
            "{neighbors_refusal}"
        );

        // Waylode codeintel aliases resolve to their DevMap counterparts.
        let alias_guidance = retry_guidance(Some("waylode_codeintel_explore"));
        assert!(alias_guidance.contains("`budget`"), "{alias_guidance}");
        assert!(alias_guidance.contains("`limit`"), "{alias_guidance}");
    }

    #[test]
    fn fit_json_bounds_single_copy_cli_output() {
        let payload = json!({
            "routes": rows(80, 500),
            "shown": 80,
            "hidden": 0,
            "total": 80,
            "truncated": false,
        });
        let fitted = fit_json(Some("routes"), payload, 8_000).unwrap();
        assert!(compact_len(&fitted) <= 8_000);
        let kept = fitted["routes"].as_array().unwrap().len() as u64;
        assert_eq!(fitted["shown"].as_u64().unwrap(), kept);
        assert_eq!(fitted["hidden"].as_u64().unwrap(), 80 - kept);
        assert_eq!(fitted["truncated"], true);
        let guidance = fitted[TRUNCATION_KEY]["retry_guidance"].as_str().unwrap();
        assert!(guidance.contains("`--filter`"), "{guidance}");
        assert!(guidance.contains("`--max-json-bytes`"), "{guidance}");
    }

    #[test]
    fn wire_size_never_exceeds_budget_across_split_points() {
        for count in [2, 3, 7, 64, 200] {
            for budget in [3_000, 10_000, 100_000] {
                let payload = json!({
                    "items": rows(count, 700),
                    "shown": count,
                    "hidden": 0,
                    "total": count,
                    "truncated": false,
                });
                match fit_for_tool(Some("devmap_search"), true, payload, budget) {
                    Ok(fitted) => {
                        assert!(wire(&fitted) <= budget, "{count} rows, {budget}");
                        let structured = fitted.structured.unwrap();
                        let shown = structured["shown"].as_u64().unwrap();
                        let hidden = structured["hidden"].as_u64().unwrap();
                        assert_eq!(shown + hidden, count as u64);
                    }
                    Err(message) => assert!(message.contains("budget"), "{message}"),
                }
            }
        }
    }
}
