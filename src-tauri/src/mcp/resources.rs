//! The `resources` capability: addressable, argument-free views of the control
//! plane.
//!
//! Tools answer parameterised questions; resources are documents a host can put
//! in a picker, cache by URI, and hand to a model without a tool call. The two
//! overlap in subject and not in shape, which is why they are separate modules
//! rather than one with a flag — except for the composed `status` document,
//! which had exactly one definition inline in the tool dispatch and now has
//! exactly one here that both call.
//!
//! Every repository-scoped facet is a *template*, not a listed resource: the
//! set returned by `resources/list` **MUST NOT** vary per connection
//! ([resources#capabilities](https://modelcontextprotocol.io/specification/2026-07-28/server/resources)),
//! and which repositories exist is a property of the machine, not of this
//! server. Listing them would make the catalog depend on the caller's disk.

use serde_json::{json, Value};

use super::budget;
use super::uri::{self, Target, UriError};

/// Ceiling on one resource document, in bytes of the text as it is carried on
/// the wire: after JSON escaping, which grows a quote or a control character
/// two to six times.
///
/// stdio has no backpressure: a 200 MB `insights` payload for a monorepo is
/// written to the pipe in one `writeln!` and the client has to buffer all of
/// it. Truncation here is always *reported* — never a silently shortened
/// document that reads as complete.
///
/// Below the frame by a quarter megabyte, which is what the response around the
/// document (the envelope, the `uri`, the notice) may take. A cap equal to the
/// frame could never fit it: any document near the cap overflowed, and the
/// transport could only answer that with an error.
pub const MAX_DOCUMENT_BYTES: usize = super::MAX_FRAME_BYTES - 256 * 1024;

/// Room the notice appended to a cut document may take on the wire.
const NOTICE_RESERVE_BYTES: usize = 512;

/// The MIME type of a document that was cut at [`MAX_DOCUMENT_BYTES`]: no
/// longer JSON, so a reader that must tell a cut document from a whole one
/// (the `gitpulse-mcp read` exit status) keys on it, not on the notice's
/// wording.
pub const CUT_DOCUMENT_MIME_TYPE: &str = "text/plain";

/// The member the result budget adds to a payload it had to cut
/// ([`budget`] is private to `mcp`): the one name, for readers outside it.
pub const RESULT_TRUNCATION_KEY: &str = super::budget::TRUNCATION_KEY;

/// A repository facet: one `gitpulse://<facet>{+repo_path}` template.
struct Facet {
    name: &'static str,
    title: &'static str,
    description: &'static str,
}

/// Advertised facets, in a stable order so the template list is cacheable.
const FACETS: &[Facet] = &[
    Facet {
        name: "insights",
        title: "Repository insights",
        description: "Worktrees, agent sessions (running sessions per worktree path), uncommitted changes, overlapping dirty files, ledger and code-graph availability. Facets fail independently, so a missed scan is reported rather than read as clean.",
    },
    Facet {
        name: "status",
        title: "Repository status",
        description: "Ledger status, code-graph availability, and the worktree list for one repository.",
    },
    Facet {
        name: "collisions",
        title: "Collision risk",
        description: "Files with uncommitted changes in more than one worktree, and dirty files in any worktree two or more live agent sessions share. Unscanned worktrees are counted, never implied clean.",
    },
    Facet {
        name: "elsewhere",
        title: "Other worktrees' dirty files",
        description: "The uncommitted files of every other worktree, for a worktree that is itself clean. It cannot know which file you will edit; ask waylode_collision_risk with a path for that. A worktree with scanned false was not read.",
    },
    Facet {
        name: "changes",
        title: "Active changes",
        description: "Working-tree file list for the repository's main worktree (path, staged, conflicted, churn), capped.",
    },
    Facet {
        name: "context",
        title: "Change context",
        description: "In-flight context: branch, dirty files, parked merge or rebase, bound task, and the collisions that involve this worktree.",
    },
    Facet {
        name: "ledger",
        title: "Ledger events",
        description: "Most recent durable ledger events (actor, tool, verdict, changes).",
    },
    Facet {
        name: "tasks",
        title: "Task view",
        description: "Task details, leases, and worktree bindings from dc-store.",
    },
    Facet {
        name: "codeintel",
        title: "Code graph status",
        description: "Whether the devmap code graph is present for this repository, and how current it is.",
    },
    Facet {
        name: "campaign",
        title: "Verified campaign audit",
        description: "Formal multi-agent campaign invariant audit over <git-common-dir>/gitpulse/campaign.json: single-writer file/directory leases, SHA-256 hash-chained BULLETIN entries, sole-committer Integrator target-branch commits, 0600 CSPRNG HMAC-SHA256 authentication, and refs/gitpulse/campaign/state Git ODB anchoring.",
    },
    Facet {
        name: "peers",
        title: "Registered A2A peers",
        description: "Registered and reconciled agent peers, live/resumable/exited liveness, capabilities, and active task summaries for this repository.",
    },
    Facet {
        name: "threads",
        title: "Agent inbox threads",
        description: "Persistent agent inbox threads, open structured asks, and active lane claims for this repository.",
    },
    Facet {
        name: "handoffs",
        title: "Agent work handoffs",
        description: "Durable structured work handoffs persisted in <git-common-dir>/gitpulse/lanes/handoffs.json.",
    },
    Facet {
        name: "radar",
        title: "Parallel worktree radar",
        description: "Live cross-worktree awareness matrix combining claim conflicts, semantic CSR overlaps, and git merge conflicts.",
    },
    Facet {
        name: "blast",
        title: "Change blast radius",
        description: "Bounded static blast-radius report for repository changes including impacted symbols, files, affected tests, and unattributed ranges.",
    },
    Facet {
        name: "forge",
        title: "Cached forge snapshot",
        description: "Locally cached, secret-redacted pull requests, issues, CI runs, and releases persisted by the Waylode desktop app, with explicit as_of/stale freshness metadata and section-level error flags. Never makes network calls or spawns gh.",
    },
    Facet {
        name: "refs",
        title: "Repository refs",
        description: "Local branches, remote-tracking branches, tags, configured remotes, and exact ref counts for this repository (bounded first page; use waylode_list_refs to filter or paginate).",
    },
    Facet {
        name: "coverage",
        title: "Repository test coverage",
        description: "Compact repository-level test coverage summary: overall totals, per-language splits, artifact health and staleness counts, toolchain plans, and top uncovered files (capped). Requires an explicitly trusted repository.",
    },
];

/// Server documents that need no repository. These are the whole of
/// `resources/list`.
const SERVER_DOCS: &[Facet] = &[
    Facet {
        name: "manifest",
        title: "Server manifest",
        description: "This server's identity, protocol version, advertised capabilities, and full tool catalog.",
    },
    Facet {
        name: "health",
        title: "Server health",
        description: "Runtime posture: agent-harness availability and gate posture, descriptor headroom, and build version.",
    },
];

pub fn capability() -> Value {
    // Neither `listChanged` nor `subscribe`: this server pushes nothing, and
    // advertising a notification it never sends would make a client wait for
    // one. The spec allows omitting both.
    json!({})
}

/// Concrete, listable resources — the server documents only.
pub fn list() -> Vec<Value> {
    SERVER_DOCS
        .iter()
        .map(|doc| {
            json!({
                "uri": format!("{}server/{}", uri::SCHEME, doc.name),
                "name": doc.name,
                "title": doc.title,
                "description": doc.description,
                "mimeType": "application/json",
            })
        })
        .collect()
}

/// Repository-scoped facets, as RFC 6570 templates.
pub fn templates() -> Vec<Value> {
    FACETS
        .iter()
        .map(|facet| {
            json!({
                "uriTemplate": format!("{}{}{{+repo_path}}", uri::SCHEME, facet.name),
                "name": facet.name,
                "title": facet.title,
                "description": facet.description,
                "mimeType": "application/json",
            })
        })
        .collect()
}

/// Facet names, for `completion/complete` and for the catalog contract test.
pub fn facet_names() -> Vec<&'static str> {
    FACETS.iter().map(|f| f.name).collect()
}

/// Why a read failed, kept distinct so the caller can pick the right JSON-RPC
/// code: a URI this server does not address is `-32602`, a backend that broke
/// is `-32603`. Collapsing them would tell a client to fix its URI when the
/// disk was the problem.
#[derive(Debug)]
pub enum ReadError {
    NotFound(String),
    Internal(String),
}

impl ReadError {
    pub fn message(&self) -> &str {
        match self {
            Self::NotFound(m) | Self::Internal(m) => m,
        }
    }
}

impl From<UriError> for ReadError {
    fn from(error: UriError) -> Self {
        Self::NotFound(error.to_string())
    }
}

/// Read one resource.
///
/// Returns the `contents` array for a `resources/read` result. It is never
/// empty on success: the spec forbids an empty `contents` for a resource that
/// does not exist, because a client cannot tell that from a resource that
/// exists and is blank — so a missing one is an error, not `[]`.
pub fn read(target_uri: &str) -> Result<Vec<Value>, ReadError> {
    let payload = match uri::parse(target_uri)? {
        Target::Server(name) => server_document(&name)?,
        Target::Repo { facet, path } => {
            // A facet answers to the same `mcp` family as the tool that serves
            // the document, so switching a family off closes both doors.
            if let Some(refusal) = crate::tool_config::mcp_resource_refusal(&facet) {
                return Err(ReadError::NotFound(refusal));
            }
            repo_facet(&facet, &path)?
        }
    };
    Ok(vec![text_content(target_uri, payload)])
}

fn text_content(target_uri: &str, payload: Value) -> Value {
    let text = serde_json::to_string_pretty(&payload).unwrap_or_else(|error| {
        // Reachable if a backend ever produces a non-finite float, which
        // serde_json refuses to serialize. Saying so beats an empty document.
        json!({ "ok": false, "error": format!("result could not be serialized: {error}") })
            .to_string()
    });
    // A character costs at most six bytes escaped, so a document under a sixth
    // of the cap cannot overflow it and is not measured (the manifest is read
    // on every `resources/read`, and counting its characters showed in the
    // bench).
    let (text, truncated) = if text.len() > MAX_DOCUMENT_BYTES / 6
        && budget::escaped_len(&text) - 2 > MAX_DOCUMENT_BYTES
    {
        // Cut where the *escaped* prefix fits, leaving room for the notice.
        let prefix = budget::escaped_prefix(&text, MAX_DOCUMENT_BYTES - NOTICE_RESERVE_BYTES);
        (
            format!(
                "{prefix}\n\n… truncated: document is {} bytes, capped at {} bytes as carried \
                 on the wire. Use the equivalent tool with a narrower argument to read it \
                 in full.",
                text.len(),
                MAX_DOCUMENT_BYTES
            ),
            true,
        )
    } else {
        (text, false)
    };
    json!({
        "uri": target_uri,
        // Truncated JSON is no longer JSON, and labelling it as such would make
        // a client's parse failure look like a server bug rather than a cap.
        "mimeType": if truncated { CUT_DOCUMENT_MIME_TYPE } else { "application/json" },
        "text": text,
    })
}

/// devmap-extract declares its schema as a string (it forms the payload
/// identity `{ANALYZER_VERSION}:extract-v{N}`); the manifest reports it as the
/// number it names. A constant that is not a whole number reports `null`, which
/// the parity check reads as "did not say" rather than a match.
fn extraction_schema_version() -> Option<u64> {
    devmap_extract::cache::EXTRACTION_SCHEMA_VERSION
        .parse()
        .ok()
}

fn server_document(name: &str) -> Result<Value, ReadError> {
    match name {
        "manifest" => Ok(json!({
            "name": super::SERVER_NAME,
            "version": super::server_version(),
            "storeSchemaVersion": crate::codeintel::SUPPORTED_STORE_SCHEMA,
            // The two dc-store schemas this build embeds, so a cross-app check
            // can ask an installed binary rather than trust the source it
            // might not have been built from (scripts/check-schema-parity.mjs).
            "dcStoreSchemaVersion": dc_store::SCHEMA_VERSION,
            "workbenchSchemaVersion": dc_store::workbench::WORKBENCH_SCHEMA,
            "extractionSchemaVersion": extraction_schema_version(),
            // The stack-lease format this build reads and writes, so the parity
            // check can ask the installed binary (devmap prints it in --version).
            "stackLeaseFormatVersion": devmap_query::STACK_FORMAT_VERSION,
            "protocolVersion": super::PROTOCOL_VERSION,
            "legacyVersions": super::LEGACY_VERSIONS,
            // Derived from the tool annotations, so it cannot claim "read-only"
            // while a tool writes. It said `true` after the task-board tools
            // began writing the GitPulse task profile.
            "readOnly": super::tools().iter().all(|tool| tool["annotations"]["readOnlyHint"] == true),
            // True whenever any advertised mutating tool writes to Git refs,
            // index, or worktrees (excluding lane-bus/overlay metadata tools
            // such as claim, release, send_message, and overlay_sync).
            "gitWrites": super::tools().iter().any(|tool| {
                tool["annotations"]["readOnlyHint"] != true
                    && tool["name"].as_str().is_some_and(|n| {
                        matches!(
                            n,
                            "waylode_worktree_create"
                                | "waylode_worktree_switch"
                                | "waylode_worktree_isolate"
                                | "waylode_worktree_prune"
                                | "waylode_worktree_merge"
                                | "waylode_worktree_merge_batch"
                                | "waylode_worktree_commit"
                                | "waylode_land_proposals"
                                | "waylode_stack_restack"
                                | "waylode_checkpoint_restore"
                        )
                    })
            }),
            "writes": super::tools().iter()
                .filter(|tool| tool["annotations"]["readOnlyHint"] != true)
                .filter_map(|tool| tool["name"].as_str().map(str::to_owned))
                .collect::<Vec<_>>(),
            "capabilities": super::capabilities(),
            "tools": super::tools(),
            "resources": list(),
            "resourceTemplates": templates(),
            "prompts": super::prompts::list(),
        })),
        "health" => {
            let harness = crate::harness::HarnessStatus::probe();
            Ok(json!({
                "version": super::server_version(),
                "harness": {
                    "available": harness.available,
                    "binary": harness.binary,
                    "protocol": harness.protocol,
                    "posture": harness.posture,
                    "ops": harness.ops,
                    "error": harness.error,
                    "errorCode": harness.error_code,
                },
                // Reported rather than asserted: with no harness installed every
                // guarded action runs unchecked, and that has to be visible.
                "commandGate": if harness.available { "active" } else { "absent: mutating git actions run unguarded" },
                "openFileLimit": crate::limits::describe_open_file_limit(),
            }))
        }
        other => Err(ReadError::NotFound(format!(
            "no server document named {other:?}; known: [{}]",
            SERVER_DOCS
                .iter()
                .map(|d| d.name)
                .collect::<Vec<_>>()
                .join(", ")
        ))),
    }
}

/// One page of the ledger from `cursor`, shared by `gitpulse_ledger_events` and
/// the `ledger` resource so the two cannot drift.
///
/// `tail` pages *forward* from a cursor — deliberately, so a consumer holding
/// the last id it saw gets the same answer whether it has been listening for
/// an hour or just opened. `returned` says how many came back, `truncated` is
/// true only when more events really follow (an exactly-full final page is not
/// truncated), and `next_cursor` is what to pass to get them.
///
/// A page is bounded in bytes as well as rows: each row is cut field by field
/// ([`crate::ledger::LedgerEvent::bounded`]) and the page ends at the last row
/// that fits [`crate::ledger::PAGE_MAX_BYTES`], so a thousand heavy rows come
/// back as several pages whose `next_cursor` continues without a gap.
pub fn ledger_page(anchor: &str, cursor: i64, limit: u32) -> Result<Value, String> {
    ledger_query_page(
        anchor,
        &crate::ledger::EventQuery {
            after: cursor,
            limit,
            ..crate::ledger::EventQuery::default()
        },
        None,
    )
}

/// What every ledger answer says about how current and how whole it is,
/// merged into the page: the [`crate::ledger::Freshness`] fields (`as_of`,
/// `last_catch_up`, `stale`, the last catch-up's counts including
/// `skipped_lines`) and the legacy-unconsolidated caveat, which is the same
/// text `status_readonly` carries (`caveat`, with its `caveat_code`; both
/// empty when there is none). A page with rows and no such block reads as
/// "this is everything, as of now", which nothing here can promise.
fn with_freshness(mut page: Value, anchor: &str, caveat: Option<&str>) -> Value {
    // The same status the status and insights facets serialize, minus the two
    // fields the page already spends on its own `error`.
    let view = json!(crate::ledger::status_readonly(anchor));
    if let (Some(page), Some(fields)) = (page.as_object_mut(), view.as_object()) {
        for (key, value) in fields {
            if key != "error" && key != "error_code" {
                page.insert(key.clone(), value.clone());
            }
        }
        page.insert("caveat".into(), json!(caveat.unwrap_or_default()));
        page.insert(
            "caveat_code".into(),
            json!(if caveat.is_some() {
                crate::ledger::bindings::LEGACY_UNCONSOLIDATED_CODE
            } else {
                ""
            }),
        );
    }
    page
}

/// [`ledger_page`] for a filtered, ordered query: the same bounds and the same
/// `truncated` / `next_cursor` contract, in the query's own order. In newest
/// first order `next_cursor` is the lowest id returned, to be passed back as
/// the next query's `before`.
pub fn ledger_query_page(
    anchor: &str,
    query: &crate::ledger::EventQuery,
    caveat: Option<&str>,
) -> Result<Value, String> {
    match crate::ledger::query_readonly_page(anchor, query, crate::ledger::PAGE_MAX_BYTES)
        .map_err(|e| e.to_string())?
    {
        Some(page) => {
            let next_cursor = page.events.last().map(|event| event.id);
            // The read took one row past the limit to settle this, so a full
            // final page is not truncated, and a page cut for its size always
            // has more behind it.
            let truncated = page.byte_capped || page.more;
            // Every row says whether its verdict was cut: `verdict_truncated`
            // is null for a whole one. The verdict has no room for a marker,
            // so the record is the row's own optional field.
            let events: Vec<Value> = page
                .events
                .iter()
                .map(|event| {
                    let mut row = json!(event);
                    row["verdict_truncated"] = page
                        .verdict_cuts
                        .get(&event.id)
                        .map_or(Value::Null, |cut| json!(cut));
                    row
                })
                .collect();
            Ok(with_freshness(
                json!({
                    "ok": true,
                    "returned": events.len(),
                    "truncated": truncated,
                    "next_cursor": next_cursor,
                    "events": events,
                }),
                anchor,
                caveat,
            ))
        }
        // No ledger is not an empty ledger, and must not read as one.
        None => Ok(with_freshness(
            json!({
                "ok": false,
                "error": "no ledger in this repository yet; nothing has been recorded",
                "returned": 0,
                "truncated": false,
                "events": [],
            }),
            anchor,
            caveat,
        )),
    }
}

/// The insights snapshot as MCP reports it: the in-process snapshot, which the
/// hooks consume as it is. Its `ledger` facet is already the honest status
/// (never `recording`, `dropped` scoped, with freshness).
///
/// The running app is asked first, over the mailbox the edit hooks use: every
/// agent session has its own MCP process, and each used to scan every worktree
/// for itself. An answer from the app carries `served_by: {source: "app",
/// age_ms}`; whatever keeps the app from answering (absent, slow, too old,
/// busy, an older build, a facet it could not read) leaves this process to scan
/// for itself, which is the document the tool has always returned.
///
/// When the app did not serve it, the document says why in `app_unserved` and
/// how long the ask took in `stages_ms.app_ask`. Both used to be visible only
/// at Debug, which release builds do not log, so a reader could not tell "not
/// asked" from "refused" from "too slow", and the ask's cost was invisible
/// beside `duration_ms`.
pub fn insights_document(repo: &str) -> Value {
    let asking = std::time::Instant::now();
    match crate::hooks::insights_from_app(repo) {
        Ok((snapshot, age_ms)) => served_document(&snapshot, age_ms),
        Err(why) => {
            let asked_ms = asking.elapsed().as_millis() as u64;
            log::debug!(target: "mcp", "insights: scanning here, the app did not: {why}");
            let mut snapshot = crate::insights::snapshot(repo);
            snapshot.stages_ms.app_ask = Some(asked_ms);
            // The whole call, as on the served path, whose clock starts at the ask.
            snapshot.duration_ms = snapshot.duration_ms.saturating_add(asked_ms);
            unserved_document(&snapshot, &why)
        }
    }
}

/// Like [`insights_document`], but when the running app returns partial
/// [`crate::insights::AppFacets`] (e.g. one timed-out or missing facet),
/// reuses every healthy app facet via [`crate::insights::snapshot_from_app_partial`]
/// and scans only the missing/partial facet locally under deadline instead of
/// discarding the entire app snapshot.
pub fn insights_document_partial(repo: &str) -> Value {
    insights_document_partial_with_options(repo, false)
}

/// Like [`insights_document_partial`], with opt-in repository test coverage
/// scanning when `include_coverage` is `true`. When `false`, coverage scanning
/// is skipped completely so default calls add zero latency overhead.
pub fn insights_document_partial_with_options(repo: &str, include_coverage: bool) -> Value {
    let asking = std::time::Instant::now();
    let facets = ask_app_facets(repo);
    insights_document_from_facets_with_options(repo, asking, facets, include_coverage)
}

/// [`insights_document_from_facets_with_options`] without coverage, as the
/// facet-reuse tests drive it.
#[cfg(test)]
pub(crate) fn insights_document_from_facets(
    repo: &str,
    started: std::time::Instant,
    facets_result: Result<crate::insights::AppFacets, String>,
) -> Value {
    insights_document_from_facets_with_options(repo, started, facets_result, false)
}

fn attach_coverage(repo: &str, snapshot: &mut crate::insights::InsightsSnapshot) {
    let started = std::time::Instant::now();
    let facet = crate::insights::CoverageFacet::scan(repo);
    let cov_ms = started.elapsed().as_millis() as u64;
    snapshot.coverage = Some(facet);
    snapshot.stages_ms.coverage = Some(cov_ms);
    snapshot.duration_ms = snapshot.duration_ms.saturating_add(cov_ms);
}

fn insights_document_from_facets_with_options(
    repo: &str,
    started: std::time::Instant,
    facets_result: Result<crate::insights::AppFacets, String>,
    include_coverage: bool,
) -> Value {
    let fallback = |why: String| {
        let asked_ms = started.elapsed().as_millis() as u64;
        log::debug!(target: "mcp", "insights: scanning here, the app did not: {why}");
        let mut snapshot = crate::insights::snapshot(repo);
        snapshot.stages_ms.app_ask = Some(asked_ms);
        // The whole call, as on the served path, whose clock starts at the ask.
        snapshot.duration_ms = snapshot.duration_ms.saturating_add(asked_ms);
        if include_coverage {
            attach_coverage(repo, &mut snapshot);
        }
        unserved_document(&snapshot, &why)
    };
    let facets = match facets_result {
        Ok(facets) => facets,
        Err(why) => return fallback(why),
    };
    let age_ms = facets.age_ms;
    match crate::insights::snapshot_from_app_partial(
        repo,
        started,
        crate::insights::SNAPSHOT_DEADLINE,
        facets,
    ) {
        Ok(mut snapshot) => {
            if include_coverage {
                attach_coverage(repo, &mut snapshot);
            }
            served_document(&snapshot, age_ms)
        }
        Err(why) => fallback(why),
    }
}

#[cfg(target_os = "macos")]
fn ask_app_facets(repo: &str) -> Result<crate::insights::AppFacets, String> {
    let profile = crate::browser::profile_dir()
        .ok_or_else(|| "no profile directory to find the app in".to_string())?;
    ask_app_facets_in(&profile, repo, std::time::Duration::from_secs(2))
}

#[cfg(not(target_os = "macos"))]
fn ask_app_facets(_repo: &str) -> Result<crate::insights::AppFacets, String> {
    Err("only the macOS app answers an insights read".into())
}

#[cfg(target_os = "macos")]
fn ask_app_facets_in(
    profile: &std::path::Path,
    repo: &str,
    deadline: std::time::Duration,
) -> Result<crate::insights::AppFacets, String> {
    use crate::desktop::instance::{reach_owner, Request};
    use std::sync::atomic::{AtomicU64, Ordering};

    static NEXT_REQ: AtomicU64 = AtomicU64::new(1);
    let owner =
        reach_owner(profile, deadline).ok_or_else(|| "no GitPulse is answering".to_string())?;
    let seq = NEXT_REQ.fetch_add(1, Ordering::Relaxed);
    let request = Request::InsightsRead {
        id: format!("mcp-insights-{}-{seq}", std::process::id()),
        repo: repo.to_string(),
    };
    let answer = owner.insights(&request, deadline)?;
    let facets: crate::insights::AppFacets = serde_json::from_value(answer)
        .map_err(|error| format!("the answer is malformed: {error}"))?;
    let asked_about =
        std::fs::canonicalize(repo).map_err(|error| format!("cannot resolve {repo}: {error}"))?;
    if std::path::Path::new(&facets.repo) != asked_about {
        return Err(format!(
            "the app answered about {}, not {}",
            facets.repo,
            asked_about.display()
        ));
    }
    let max_age_ms = 2 * crate::insights::APP_FACETS_TTL.as_millis() as u64;
    if facets.age_ms > max_age_ms {
        return Err(format!(
            "the app's answer is {} ms old; {max_age_ms} is the most believed",
            facets.age_ms
        ));
    }
    Ok(facets)
}

/// The most of the app's refusal the document carries: enough for the reason,
/// not a payload of its own.
const APP_UNSERVED_MAX_CHARS: usize = 300;

/// The insights document of a snapshot this process made because the app did
/// not serve one, with the reason as `app_unserved`.
pub(crate) fn unserved_document(snapshot: &crate::insights::InsightsSnapshot, why: &str) -> Value {
    let mut document = json!(snapshot);
    if let Some(object) = document.as_object_mut() {
        let mut reason: String = why.chars().take(APP_UNSERVED_MAX_CHARS).collect();
        if why.chars().nth(APP_UNSERVED_MAX_CHARS).is_some() {
            reason.push('…');
        }
        object.insert("app_unserved".to_string(), json!(reason));
    }
    document
}

/// The insights document of a snapshot the app supplied: the snapshot, plus
/// `served_by: {source: "app", age_ms}`, which the tool's output schema
/// declares. `age_ms` is the age of the oldest read the git facets stand on, so
/// a reader can tell this document from a scan made at call time: a collision
/// reported absent may be up to that old.
pub(crate) fn served_document(snapshot: &crate::insights::InsightsSnapshot, age_ms: u64) -> Value {
    let mut document = json!(snapshot);
    if let Some(object) = document.as_object_mut() {
        object.insert(
            "served_by".to_string(),
            json!({ "source": "app", "age_ms": age_ms }),
        );
    }
    document
}

/// Maximum number of remote-tracking branches returned inline in status and
/// stack summaries so payloads stay well below [`MAX_DOCUMENT_BYTES`].
pub(crate) const REMOTE_BRANCH_CAP: usize = 64;

/// Sort remote-tracking branches newest-first (by `last_commit_timestamp`),
/// breaking ties alphabetically by name for deterministic previews.
pub(crate) fn sort_remote_branches(branches: &mut [&crate::engine::git_reader::BranchInfo]) {
    branches.sort_by(|a, b| {
        b.last_commit_timestamp
            .cmp(&a.last_commit_timestamp)
            .then_with(|| a.name.cmp(&b.name))
    });
}

/// Compact wire summary for one remote-tracking branch.
pub(crate) fn remote_branch_summary(branch: &crate::engine::git_reader::BranchInfo) -> Value {
    json!({
        "name": branch.name,
        "remote_name": branch.remote_name,
        "tip_commit_id": branch.tip_commit_id,
        "last_commit_timestamp": branch.last_commit_timestamp,
        "last_author": branch.last_author,
        "last_summary": branch.last_summary,
        "commits_ahead_of_base": branch.commits_ahead_of_base,
        "commits_behind_base": branch.commits_behind_base,
    })
}

/// Repository ref inventory for [`status_document`]. Fails independently like
/// the `worktrees` facet so a Git ref read error never blocks the rest of the
/// status response.
fn refs_facet(repo: &str) -> Value {
    let result = (|| -> Result<Value, crate::ipc_error::CommandError> {
        let validated = crate::engine::git_cli::validate_repo_git_safe(repo)?;
        let branches = crate::engine::GitReader::list_branches(repo)?;
        let tag_list = crate::engine::GitReader::list_tags(repo)?;
        let configured_remotes = crate::engine::git_reader::configured_remote_names(&validated);

        let local_branch_count = branches.iter().filter(|b| !b.is_remote).count();
        let mut remotes: Vec<_> = branches.iter().filter(|b| b.is_remote).collect();
        let remote_branch_count = remotes.len();
        sort_remote_branches(&mut remotes);

        let remote_branches: Vec<Value> = remotes
            .into_iter()
            .take(REMOTE_BRANCH_CAP)
            .map(remote_branch_summary)
            .collect();

        Ok(json!({
            "ok": true,
            "local_branch_count": local_branch_count,
            "remote_branch_count": remote_branch_count,
            "tag_count": tag_list.tags.len(),
            "configured_remotes": configured_remotes,
            "truncated": remote_branch_count > REMOTE_BRANCH_CAP || tag_list.truncated,
            "remote_branches": remote_branches,
        }))
    })();

    match result {
        Ok(value) => value,
        Err(error) => json!({
            "ok": false,
            "error": error.message(),
            "local_branch_count": 0,
            "remote_branch_count": 0,
            "tag_count": 0,
            "configured_remotes": [],
            "truncated": false,
            "remote_branches": [],
        }),
    }
}

/// The composed repository status document.
///
/// The tool dispatch calls this too — it is the one shape that genuinely had
/// two would-be owners.
pub fn status_document(repo: &str) -> Result<Value, String> {
    const WORKTREE_CAP: usize = 64;
    // The read-only variant: the creating one opens the database (which makes
    // it) and runs the legacy consolidation (which migrates rows), neither of
    // which a tool annotated `readOnlyHint: true` may do to someone's repo.
    // `?` is the repository boundary: an untrusted, missing or unrelated path
    // is refused whole. A ledger that exists but cannot be read is not that —
    // `status_readonly` reports it inside the ledger facet (`recording: false`
    // plus `error`), so the worktree and code-graph facets still answer.
    let ledger_status = crate::ledger::bindings::repository_status_readonly(repo)
        .map_err(|error| error.to_string())?;
    let codeintel_status = crate::codeintel::status(repo);
    let worktrees = match crate::engine::worktree::list_worktrees_scanned(
        repo,
        crate::engine::worktree::ScanDepth::Dirty,
    ) {
        Ok(list) => {
            let total = list.len();
            let items: Vec<Value> = list
                .into_iter()
                .take(WORKTREE_CAP)
                .map(|w| {
                    json!({
                        "path": w.path,
                        "name": w.name,
                        "branch": w.branch,
                        "is_main": w.is_main,
                        "is_bare": w.is_bare,
                        "dirty_files": w.dirty_files,
                    })
                })
                .collect();
            json!({
                "ok": true,
                "count": total,
                "truncated": total > WORKTREE_CAP,
                "items": items,
            })
        }
        // A scan that could not run is reported as such. An empty `items` with
        // `ok: true` would read as "this repository has no worktrees".
        Err(error) => json!({
            "ok": false,
            "error": error.message(),
            "count": 0,
            "truncated": false,
            "items": [],
        }),
    };
    let refs = refs_facet(repo);
    Ok(json!({
        "repo_path": repo,
        "ledger": ledger_status,
        "codeintel": codeintel_status,
        "worktrees": worktrees,
        "refs": refs,
        "features": features_facet(),
    }))
}

/// The features the person turned off (read-only). A config that cannot be
/// read is `unreadable` with nothing listed, never "nothing is off".
fn features_facet() -> Value {
    let view = crate::tool_config::features_view();
    json!({ "disabled": view.disabled, "unreadable": view.unreadable })
}

/// Cached forge snapshot document, shared by `waylode_forge_snapshot` and the
/// `forge` resource facet (`waylode://forge{+repo_path}`). Pure local disk read.
pub fn forge_snapshot_document(repo: &str, max_age_s: Option<u64>) -> Result<Value, String> {
    let response = crate::github::snapshot::read_forge_snapshot(repo, max_age_s)?;
    serde_json::to_value(response).map_err(|e| format!("serialize forge snapshot response: {e}"))
}

fn coverage_document(repo: &str) -> Result<Value, ReadError> {
    let report = crate::analyzer::coverage::CoverageScanner::scan(repo)
        .map_err(|error| ReadError::Internal(error.into_message()))?;
    // Counted before the facet caps the list, so a reader can tell how many
    // files the capped `files` array stands for.
    let files_total = report.files.len();
    let summary = crate::insights::CoverageFacet::from_report(report);
    Ok(json!({
        "repo_path": repo,
        "ok": summary.ok,
        "overall": summary.overall,
        "languages": summary.languages,
        "artifacts": summary.artifacts,
        "families": summary.families,
        "files_total": files_total,
        "files": summary.files,
        "truncated": summary.truncated,
        "limit_notices": summary.limit_notices,
    }))
}

pub(super) fn repo_facet(facet: &str, repo: &str) -> Result<Value, ReadError> {
    match facet {
        "insights" => Ok(insights_document(repo)),
        "status" => status_document(repo).map_err(ReadError::Internal),
        "collisions" => Ok(json!(crate::insights::collision_risk(repo))),
        "elsewhere" => Ok(json!(crate::insights::dirty_elsewhere(repo))),
        "changes" => Ok(json!(crate::insights::active_changes(repo, None, None))),
        "context" => Ok(json!(crate::insights::change_context(repo, None))),
        "ledger" => {
            let (address, caveat) = crate::ledger::bindings::repository_read_target(repo)
                .map_err(|error| ReadError::Internal(error.to_string()))?;
            ledger_query_page(
                &address.anchor,
                &crate::ledger::EventQuery {
                    limit: super::LEDGER_DEFAULT_LIMIT,
                    ..crate::ledger::EventQuery::default()
                },
                caveat,
            )
            .map_err(ReadError::Internal)
        }
        "tasks" => {
            let address = crate::ledger::bindings::repository_address_readonly(repo)
                .map_err(|error| ReadError::Internal(error.to_string()))?;
            Ok(json!(crate::tasks::view(&address.anchor)))
        }
        "codeintel" => Ok(json!(crate::codeintel::status(repo))),
        "campaign" => crate::engine::campaign_formal::audit_repo_campaign(repo, None, None)
            .map(|report| json!(report))
            .map_err(|error| ReadError::Internal(error.into_message())),
        "peers" => {
            let peers = crate::engine::agent_bus::list_reconciled_peers(repo)
                .map_err(|error| ReadError::Internal(error.into_message()))?;
            Ok(json!({
                "repo_path": repo,
                "total": peers.len(),
                "peers": peers,
            }))
        }
        "threads" => {
            let mut threads = crate::engine::agent_bus::list_inbox_threads(repo, None, None)
                .map_err(|error| ReadError::Internal(error.into_message()))?;
            for thread in &mut threads {
                crate::engine::agent_bus::redact_inbox_thread(thread);
            }
            let lanes = crate::engine::agent_bus::list_lanes(repo)
                .map_err(|error| ReadError::Internal(error.into_message()))?;
            Ok(json!({
                "repo_path": repo,
                "total": threads.len(),
                "threads": threads,
                "lanes": lanes,
            }))
        }
        "handoffs" => {
            let mut handoffs = crate::engine::agent_bus::list_work_handoffs(repo, None, None)
                .map_err(|error| ReadError::Internal(error.into_message()))?;
            for handoff in &mut handoffs {
                crate::engine::agent_bus::redact_work_handoff(handoff);
            }
            Ok(json!({
                "repo_path": repo,
                "total": handoffs.len(),
                "handoffs": handoffs,
            }))
        }
        "radar" => {
            let report = crate::engine::agent_bus::scan_parallel_agent_radar(repo)
                .map_err(|error| ReadError::Internal(error.into_message()))?;
            Ok(json!(report))
        }
        "blast" => Ok(json!(crate::codeintel::blast::blast_report(
            repo, None, None, None
        ))),
        "forge" => forge_snapshot_document(repo, None).map_err(ReadError::Internal),
        "refs" => super::refs_document(repo).map_err(ReadError::Internal),
        "coverage" => coverage_document(repo),
        other => Err(ReadError::NotFound(format!(
            "no facet named {other:?}; known: [{}]",
            facet_names().join(", ")
        ))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::procguard::LockedSpawn;

    /// Every `"name" =>` match arm in this file.
    fn dispatch_arms() -> std::collections::BTreeSet<String> {
        include_str!("resources.rs")
            .lines()
            .filter_map(|line| {
                let (name, tail) = line.trim().strip_prefix('"')?.split_once('"')?;
                tail.trim_start()
                    .starts_with("=>")
                    .then(|| name.to_string())
            })
            .collect()
    }

    #[test]
    fn every_advertised_template_has_a_read_arm_and_the_reverse() {
        // Derived, not hand-listed: a facet added to FACETS without a match arm
        // — or an arm left behind after a facet was withdrawn — fails here
        // rather than at a client's first read.
        let advertised: std::collections::BTreeSet<String> =
            facet_names().into_iter().map(str::to_string).collect();
        let arms = dispatch_arms();
        assert!(
            advertised.len() >= 8,
            "scan found only {}",
            advertised.len()
        );
        for facet in &advertised {
            assert!(
                arms.contains(facet),
                "{facet} is advertised with no read arm"
            );
        }
        let server: std::collections::BTreeSet<String> =
            SERVER_DOCS.iter().map(|d| d.name.to_string()).collect();
        for arm in &arms {
            assert!(
                advertised.contains(arm) || server.contains(arm),
                "{arm} is dispatched but advertised nowhere"
            );
        }
    }

    #[test]
    fn every_listed_server_document_has_a_read_arm_and_the_reverse() {
        let arms = dispatch_arms();
        for doc in SERVER_DOCS {
            assert!(
                arms.contains(doc.name),
                "{} is listed with no read arm",
                doc.name
            );
        }
    }

    #[test]
    fn listed_resources_are_addressable_by_the_uri_they_advertise() {
        for resource in list() {
            let target = resource["uri"].as_str().unwrap();
            assert!(
                matches!(uri::parse(target), Ok(Target::Server(_))),
                "{target} does not parse"
            );
            assert!(read(target).is_ok(), "{target} does not read");
        }
    }

    #[test]
    fn every_template_expands_to_a_uri_that_parses_back_to_its_facet() {
        for template in templates() {
            let raw = template["uriTemplate"].as_str().unwrap();
            let name = template["name"].as_str().unwrap();
            // The only variable is `{+repo_path}`; expanding it by hand is what
            // a client does, so it is what the test does.
            let expanded = raw.replace("{+repo_path}", &uri::encode_path("/tmp/example repo"));
            match uri::parse(&expanded).expect("expands to a valid URI") {
                Target::Repo { facet, path } => {
                    assert_eq!(facet, name);
                    assert_eq!(path, "/tmp/example repo");
                }
                other => panic!("{other:?}"),
            }
        }
    }

    #[test]
    fn an_unknown_facet_names_the_ones_that_exist() {
        let error = read("waylode://not_a_facet/tmp/x").expect_err("unknown facet");
        assert!(matches!(error, ReadError::NotFound(_)));
        assert!(error.message().contains("insights"), "{}", error.message());
    }

    #[test]
    fn a_traversal_uri_is_refused_before_any_backend_runs() {
        let error = read("waylode://insights/tmp/../../etc").expect_err("traversal");
        assert!(matches!(error, ReadError::NotFound(_)));
        assert!(error.message().contains(".."), "{}", error.message());
    }

    #[test]
    fn a_missing_repository_is_an_error_never_an_empty_contents_array() {
        // The spec forbids answering a non-existent resource with `[]`: a client
        // cannot tell that from a resource that exists and is empty.
        let error = read("waylode://status/no/such/repo").expect_err("missing repo");
        assert!(matches!(error, ReadError::Internal(_)));
        assert!(!error.message().is_empty());
    }

    #[test]
    fn an_oversized_document_is_labelled_truncated_and_stops_claiming_to_be_json() {
        let big = json!({ "blob": "x".repeat(MAX_DOCUMENT_BYTES + 1024) });
        let content = text_content("waylode://server/manifest", big);
        let text = content["text"].as_str().unwrap();
        assert!(text.contains("… truncated"), "truncation is not announced");
        assert_eq!(content["mimeType"], "text/plain");
        assert!(text.len() < MAX_DOCUMENT_BYTES + 4096);
    }

    /// The frame is measured on the wire, where JSON escaping grows a quote or
    /// a control character 2-6x. A document capped on its raw length always
    /// overflowed the frame once escaped, which ended the session.
    #[test]
    fn a_document_that_escapes_to_more_than_the_frame_is_delivered_truncated() {
        const FRAME: usize = 4 * 1024 * 1024;
        for payload in [
            "\"".repeat(3 * 1024 * 1024),
            "\u{1}".repeat(3 * 1024 * 1024),
            "é".repeat(3 * 1024 * 1024),
            "😀".repeat(1024 * 1024 + 7),
        ] {
            let contents = vec![text_content(
                "waylode://insights/tmp/x",
                json!({ "blob": payload }),
            )];
            let response = super::super::JsonRpcResponse {
                jsonrpc: "2.0",
                id: json!(1),
                result: Some(json!({ "resultType": "complete", "contents": contents })),
                error: None,
            };
            let wire = serde_json::to_string(&response).unwrap().len() + 1;
            assert!(
                wire <= FRAME,
                "a truncated document is {wire} bytes on the wire"
            );
            assert!(
                contents[0]["text"]
                    .as_str()
                    .unwrap()
                    .contains("… truncated"),
                "the truncation is not announced"
            );
        }
        // The manifest is far below the cap and stays whole JSON.
        let manifest = read("waylode://server/manifest").expect("manifest reads");
        assert_eq!(manifest[0]["uri"], "waylode://server/manifest");
        assert_eq!(manifest[0]["mimeType"], "application/json");
        // Reading via the legacy scheme echoes the requested scheme back.
        let legacy = read("gitpulse://server/manifest").expect("legacy manifest reads");
        assert_eq!(legacy[0]["uri"], "gitpulse://server/manifest");
        assert_eq!(legacy[0]["text"], manifest[0]["text"]);
    }

    /// A row written before the append cap existed can hold a megabyte in one
    /// field. The page that carries it is bounded per row, not per page.
    #[test]
    fn a_ledger_row_stored_before_the_cap_comes_back_capped() {
        use crate::ledger::{self, ActorKind, Draft, Outcome};
        use crate::procguard::LockedSpawn;
        let dir = tempfile::tempdir().expect("tempdir");
        let repo = dir.path().to_string_lossy().into_owned();
        let init = std::process::Command::new("git")
            .args(["init", "-q", &repo])
            .output_locked()
            .expect("git init");
        assert!(init.status.success(), "git init failed");
        crate::test_support::trust_repo(dir.path());
        let anchor = ledger::bindings::repository_address(&repo)
            .expect("address")
            .anchor;
        let heavy = json!({ "note": "n".repeat(1024 * 1024), "keep": "small" }).to_string();
        ledger::record(Draft {
            repo_path: anchor.clone(),
            action: "session.command".into(),
            actor_kind: Some(ActorKind::Agent),
            outcome: Some(Outcome::Ok),
            argv_json: Some(json!(["echo", "a".repeat(512 * 1024)]).to_string()),
            detail_json: Some(heavy),
            ..Default::default()
        })
        .expect("recorded");

        let page = ledger_page(&anchor, 0, 10).expect("page");
        let size = page.to_string().len();
        assert!(size < 128 * 1024, "one heavy row made a {size} byte page");
        let event = &page["events"][0];
        let argv: Value = serde_json::from_str(event["argv_json"].as_str().unwrap())
            .expect("argv_json stays JSON");
        assert!(argv.is_array(), "argv_json stays an array: {argv}");
        let detail: Value = serde_json::from_str(event["detail_json"].as_str().unwrap())
            .expect("detail_json stays JSON");
        assert_eq!(detail["keep"], "small");
        assert!(
            detail["gitpulse_truncated"]["keys"]
                .as_array()
                .is_some_and(|keys| keys.iter().any(|key| key == "note")),
            "the cut names what it removed: {detail:.200}"
        );
    }

    #[test]
    fn a_document_under_the_cap_is_untouched_json() {
        let content = text_content("waylode://server/health", json!({ "a": 1 }));
        assert_eq!(content["mimeType"], "application/json");
        let text = content["text"].as_str().unwrap();
        assert!(!text.contains("truncated"));
        assert_eq!(
            serde_json::from_str::<Value>(text).unwrap(),
            json!({ "a": 1 })
        );
    }

    #[test]
    fn the_manifest_document_reports_the_real_catalog_not_a_copy_of_it() {
        let contents = read("waylode://server/manifest").expect("manifest reads");
        let text = contents[0]["text"].as_str().unwrap();
        let parsed: Value = serde_json::from_str(text).expect("manifest is JSON");
        assert_eq!(parsed["name"], super::super::SERVER_NAME);
        assert_eq!(parsed["protocolVersion"], super::super::PROTOCOL_VERSION);
        assert_eq!(
            parsed["tools"].as_array().unwrap().len(),
            super::super::tools().len()
        );
        // The task-board tools write the task profile, the policy-gated
        // `waylode_worktree_*` tools mutate worktrees/branches under
        // `harness::guard_command`, and the desktop mailbox tools
        // (`waylode_browser_open`, `waylode_terminal_spawn`,
        // `waylode_terminal_open_file`, `waylode_terminal_send`) act on the
        // running app under repository trust and Option A session lineage;
        // the manifest names all of them honestly.
        assert_eq!(parsed["readOnly"], false);
        assert_eq!(parsed["gitWrites"], true);
        assert_eq!(
            parsed["writes"],
            json!([
                "waylode_add_task",
                "waylode_import_tasks",
                "waylode_complete_task",
                "waylode_delete_task",
                "waylode_merge_tasks",
                "waylode_worktree_create",
                "waylode_worktree_switch",
                "waylode_worktree_isolate",
                "waylode_worktree_prune",
                "waylode_worktree_cache_prune",
                "waylode_worktree_merge",
                "waylode_worktree_claim",
                "waylode_worktree_release",
                "waylode_worktree_send_message",
                "waylode_browser_open",
                "waylode_browser_patch",
                "waylode_browser_close",
                "waylode_terminal_spawn",
                "waylode_terminal_exec",
                "waylode_terminal_open_file",
                "waylode_terminal_send",
                "waylode_terminal_close",
                "waylode_terminal_adopt_pool",
                "waylode_inbox_post",
                "waylode_inbox_withdraw",
                "waylode_inbox_answer",
                "waylode_kickoff_agent",
                "waylode_agent_register",
                "waylode_agent_deregister",
                "waylode_agent_send",
                "waylode_agent_handoff",
                "waylode_agent_result",
                "waylode_agent_inbox",
                "waylode_agent_wait",
                "waylode_claim_transfer",
                "waylode_worktree_overlay_sync",
                "waylode_session_teardown",
                "waylode_worktree_merge_batch",
                "waylode_land_proposals",
                "waylode_stack_restack",
                "waylode_checkpoint_restore",
                "waylode_worktree_commit",
                "waylode_awake_session"
            ])
        );
        assert_eq!(
            parsed["storeSchemaVersion"],
            crate::codeintel::SUPPORTED_STORE_SCHEMA
        );
        assert_eq!(parsed["dcStoreSchemaVersion"], dc_store::SCHEMA_VERSION);
        assert_eq!(
            parsed["workbenchSchemaVersion"],
            dc_store::workbench::WORKBENCH_SCHEMA
        );
        // The number the linked extractor's string constant names, not a copy.
        let extract: u64 = devmap_extract::cache::EXTRACTION_SCHEMA_VERSION
            .parse()
            .expect("the extraction schema is a whole number");
        assert_eq!(parsed["extractionSchemaVersion"], json!(extract));
        assert_eq!(
            parsed["stackLeaseFormatVersion"],
            json!(devmap_query::STACK_FORMAT_VERSION)
        );
    }

    #[test]
    fn the_health_document_says_so_when_the_command_gate_is_absent() {
        let contents = read("waylode://server/health").expect("health reads");
        let text = contents[0]["text"].as_str().unwrap();
        let parsed: Value = serde_json::from_str(text).expect("health is JSON");
        let gate = parsed["commandGate"].as_str().unwrap();
        let available = parsed["harness"]["available"].as_bool().unwrap();
        // Whichever way this machine is configured, the two must agree — the
        // failure this guards is a gate reported as active because the probe
        // itself failed.
        assert_eq!(available, gate == "active", "{gate}");
    }

    #[test]
    fn server_documents_and_facets_do_not_share_a_name() {
        // `gitpulse://server/...` is parsed by the `server` authority, so a facet
        // called `server` would be unreachable.
        assert!(!facet_names().contains(&"server"));
    }

    fn trusted_repo() -> (tempfile::TempDir, String) {
        let dir = tempfile::tempdir().expect("tempdir");
        crate::test_support::git_in(dir.path(), &["init", "-q"]);
        crate::test_support::trust_repo(dir.path());
        let repo = dir.path().canonicalize().expect("canonical");
        let repo = repo.to_string_lossy().into_owned();
        (dir, repo)
    }

    fn record_events(repo: &str, count: usize) {
        for _ in 0..count {
            crate::ledger::append(crate::ledger::Draft {
                repo_path: repo.to_string(),
                action: "git.commit".to_string(),
                actor_kind: Some(crate::ledger::ActorKind::Human),
                outcome: Some(crate::ledger::Outcome::Ok),
                ..Default::default()
            })
            .expect("append");
        }
    }

    #[test]
    fn the_ledger_resource_pages_like_the_tool() {
        let (_dir, repo) = trusted_repo();
        record_events(&repo, 60);
        let page = repo_facet("ledger", &repo).expect("ledger facet");
        assert_eq!(page["returned"], 50, "{page}");
        assert_eq!(page["truncated"], true, "{page}");
        let next = page["next_cursor"].as_i64().expect("next_cursor");
        assert_eq!(next, 50);
        let rest = ledger_page(&repo, next, 50).expect("second page");
        assert_eq!(rest["returned"], 10);
        assert_eq!(rest["truncated"], false);
    }

    #[test]
    fn an_exactly_full_final_page_is_not_truncated() {
        let (_dir, repo) = trusted_repo();
        record_events(&repo, 3);
        let full = ledger_page(&repo, 0, 3).expect("page");
        assert_eq!(full["returned"], 3);
        assert_eq!(full["truncated"], false, "{full}");
        let short = ledger_page(&repo, 0, 2).expect("page");
        assert_eq!(short["truncated"], true, "{short}");
        assert_eq!(short["next_cursor"], 2);
    }

    #[test]
    fn reading_the_ledger_resource_creates_nothing() {
        let (dir, repo) = trusted_repo();
        let page = repo_facet("ledger", &repo).expect("ledger facet");
        assert_eq!(page["ok"], false, "{page}");
        assert!(
            !dir.path().join(".devcouncil").exists(),
            "a resource read created the ledger"
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_ledger_that_cannot_be_read_degrades_one_facet_not_the_status() {
        let (dir, repo) = trusted_repo();
        let state = dir.path().join(".devcouncil");
        std::fs::create_dir(&state).expect("state dir");
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&state, std::fs::Permissions::from_mode(0o700)).unwrap();
        }
        std::fs::write(
            state.join("ledger.sqlite"),
            b"this is not a sqlite database at all",
        )
        .expect("corrupt ledger");
        let status = status_document(&repo).expect("the status call must not fail whole");
        assert_eq!(status["ledger"]["recording"], false, "{status}");
        assert!(
            !status["ledger"]["error"]
                .as_str()
                .unwrap_or_default()
                .is_empty(),
            "{status}"
        );
        assert!(status["worktrees"].is_object(), "{status}");
        assert!(status["codeintel"].is_object(), "{status}");
        // A ledger that could not be read is never reported fresh.
        assert_eq!(status["ledger"]["recording_state"], "unknown", "{status}");
        assert_eq!(status["ledger"]["stale"], true, "{status}");
        assert_eq!(status["ledger"]["freshness_ok"], false, "{status}");
        assert!(status["ledger"]["as_of"].is_null(), "{status}");
    }

    #[test]
    fn the_status_reports_the_features_turned_off_and_an_unreadable_block() {
        let serial = crate::test_support::env::env_serial();
        let config_dir = tempfile::TempDir::new().unwrap();
        let config = config_dir.path().join("tools.json");
        let _env = crate::test_support::env::bind_env(&serial)
            .set(crate::tool_config::TOOL_CONFIG_ENV, &config)
            .invalidating(crate::tool_config::invalidate_cache);
        let (_dir, repo) = trusted_repo();

        std::fs::write(
            &config,
            r#"{"version":1,"features":{"disabled":["bg:ci-watch"]}}"#,
        )
        .unwrap();
        crate::tool_config::invalidate_cache();
        let status = status_document(&repo).expect("status");
        assert_eq!(
            status["features"],
            json!({"disabled": ["bg:ci-watch"], "unreadable": false}),
            "{status}"
        );

        std::fs::write(&config, r#"{"version":1,"features":{"disabled":3}}"#).unwrap();
        crate::tool_config::invalidate_cache();
        let status = status_document(&repo).expect("status");
        assert_eq!(
            status["features"],
            json!({"disabled": [], "unreadable": true}),
            "{status}"
        );
    }

    #[test]
    fn the_status_ledger_facet_is_readable_never_recording_and_labels_dropped() {
        let (_dir, repo) = trusted_repo();
        record_events(&repo, 1);

        let status = status_document(&repo).expect("status");

        let ledger = &status["ledger"];
        assert_eq!(ledger["recording"], false, "{ledger}");
        assert_eq!(ledger["recording_state"], "readable", "{ledger}");
        assert_eq!(ledger["dropped_scope"], "this_process", "{ledger}");
        assert!(ledger["as_of"].is_string(), "{ledger}");
        assert_eq!(ledger["stale"], false, "{ledger}");
    }

    #[test]
    fn insights_document_from_facets_reuses_healthy_facets_and_scans_only_missing_one() {
        let (_dir, repo) = trusted_repo();
        let full = crate::insights::snapshot(&repo);
        let partial_facets = crate::insights::AppFacets {
            repo: std::fs::canonicalize(&repo)
                .unwrap()
                .to_string_lossy()
                .into_owned(),
            age_ms: 42,
            worktrees: Some(full.worktrees.clone()),
            agents: Some(full.agents.clone()),
            changes: None,
            collisions: Some(full.collisions.clone()),
            deadline_expired: false,
            not_scanned: vec![crate::insights::NotScanned {
                facet: "changes".into(),
                reason: "app facet timed out".into(),
            }],
        };

        let doc =
            insights_document_from_facets(&repo, std::time::Instant::now(), Ok(partial_facets));
        assert_eq!(
            doc["served_by"],
            json!({ "source": "app", "age_ms": 42 }),
            "{doc}"
        );
        assert!(doc.get("app_unserved").is_none(), "{doc}");
        assert_eq!(doc["changes"]["ok"], true, "{doc}");
        assert!(
            doc["stages_ms"]["main_status"].is_u64(),
            "missing changes facet should be scanned locally: {doc}"
        );
        assert!(
            doc["stages_ms"].get("worktree_status").is_none(),
            "healthy worktrees/collisions facets should be reused without rescanning: {doc}"
        );

        let all_missing = crate::insights::AppFacets {
            repo: repo.clone(),
            age_ms: 10,
            worktrees: None,
            agents: None,
            changes: None,
            collisions: None,
            deadline_expired: true,
            not_scanned: vec![crate::insights::NotScanned {
                facet: "all".into(),
                reason: "busy".into(),
            }],
        };
        let fallback =
            insights_document_from_facets(&repo, std::time::Instant::now(), Ok(all_missing));
        assert!(fallback.get("served_by").is_none(), "{fallback}");
        assert!(
            fallback["app_unserved"]
                .as_str()
                .is_some_and(|why| why.contains("busy")),
            "{fallback}"
        );
        assert_eq!(fallback["worktrees"]["ok"], true, "{fallback}");
    }

    #[test]
    fn status_document_reports_refs_counts_configured_remotes_and_truncation() {
        let (dir, repo) = trusted_repo();
        crate::engine::git_cli::git_text(
            dir.path(),
            &[
                "-c",
                "user.name=Test",
                "-c",
                "user.email=test@example.com",
                "commit",
                "--allow-empty",
                "-m",
                "init",
            ],
        )
        .expect("initial commit");
        let head = crate::engine::git_cli::git_text(dir.path(), &["rev-parse", "HEAD"])
            .expect("HEAD oid")
            .trim()
            .to_string();
        crate::engine::git_cli::git_text(
            dir.path(),
            &[
                "remote",
                "add",
                "origin",
                "https://example.invalid/repo.git",
            ],
        )
        .expect("add remote");
        crate::engine::git_cli::git_text(dir.path(), &["branch", "feature/alpha"])
            .expect("create local branch");
        crate::engine::git_cli::git_text(dir.path(), &["tag", "v1.0.0"]).expect("tag 1");
        crate::engine::git_cli::git_text(dir.path(), &["tag", "v1.1.0"]).expect("tag 2");

        // Create 66 remote-tracking refs (> REMOTE_BRANCH_CAP = 64) via one update-ref stdin batch.
        let mut batch = String::new();
        for i in 0..66 {
            batch.push_str(&format!(
                "update refs/remotes/origin/remote-{i:02} {head}\n"
            ));
        }
        let mut child = std::process::Command::new("git")
            .arg("-C")
            .arg(dir.path())
            .args(["update-ref", "--stdin"])
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::piped())
            .spawn_locked()
            .expect("spawn git update-ref");
        {
            use std::io::Write;
            child
                .stdin
                .as_mut()
                .expect("stdin")
                .write_all(batch.as_bytes())
                .expect("write update-ref batch");
        }
        let out = child.wait_with_output().expect("wait git update-ref");
        assert!(
            out.status.success(),
            "update-ref failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );

        let status = status_document(&repo).expect("status_document");
        let refs = &status["refs"];
        assert_eq!(refs["ok"], true, "{refs}");
        assert!(refs.get("error").is_none(), "{refs}");
        assert_eq!(refs["local_branch_count"], 2, "{refs}");
        assert_eq!(refs["remote_branch_count"], 66, "{refs}");
        assert_eq!(refs["tag_count"], 2, "{refs}");
        assert_eq!(refs["configured_remotes"], json!(["origin"]), "{refs}");
        assert_eq!(refs["truncated"], true, "{refs}");
        let preview = refs["remote_branches"].as_array().expect("remote_branches");
        assert_eq!(preview.len(), REMOTE_BRANCH_CAP, "{refs}");
        assert_eq!(preview[0]["remote_name"], "origin", "{preview:?}");
        assert_eq!(preview[0]["tip_commit_id"], head, "{preview:?}");

        // Verify the waylode://status resource returns the same refs facet.
        let via_facet = repo_facet("status", &repo).expect("repo_facet status");
        assert_eq!(via_facet["refs"]["remote_branch_count"], 66, "{via_facet}");
        assert_eq!(via_facet["refs"]["truncated"], true, "{via_facet}");
    }

    #[test]
    fn status_document_degrades_refs_facet_when_git_ref_scan_fails() {
        let (dir, repo) = trusted_repo();
        crate::engine::git_cli::git_text(
            dir.path(),
            &[
                "-c",
                "user.name=Test",
                "-c",
                "user.email=test@example.com",
                "commit",
                "--allow-empty",
                "-m",
                "init",
            ],
        )
        .expect("initial commit");
        // Point a loose tag ref at a missing object OID so GitReader::list_tags
        // fails while repository_status_readonly, worktrees, codeintel, and
        // features stay healthy.
        let tags_dir = dir.path().join(".git").join("refs").join("tags");
        std::fs::create_dir_all(&tags_dir).expect("refs/tags dir");
        std::fs::write(
            tags_dir.join("broken"),
            "0000000000000000000000000000000000000001\n",
        )
        .expect("dangling tag ref");

        let status = status_document(&repo).expect("status_document must not fail whole");
        let refs = &status["refs"];
        assert_eq!(refs["ok"], false, "{refs}");
        assert!(
            !refs["error"].as_str().unwrap_or_default().is_empty(),
            "failing ref scan must report an error message: {refs}"
        );
        assert_eq!(refs["local_branch_count"], 0, "{refs}");
        assert_eq!(refs["remote_branch_count"], 0, "{refs}");
        assert_eq!(refs["tag_count"], 0, "{refs}");
        assert_eq!(refs["truncated"], false, "{refs}");
        assert_eq!(refs["remote_branches"], json!([]), "{refs}");
        assert!(status["ledger"].is_object(), "{status}");
        assert!(status["codeintel"].is_object(), "{status}");
        assert!(status["worktrees"].is_object(), "{status}");
        assert!(status["features"].is_object(), "{status}");
    }

    #[test]
    fn forge_resource_and_tool_serve_cached_snapshot_locally_with_freshness() {
        let (_dir, repo) = trusted_repo();
        let uri = format!("waylode://forge{repo}");

        // Cold repository with no cached snapshot: available: false, stale: true.
        let cold_contents = read(&uri).expect("read cold forge resource");
        assert_eq!(cold_contents[0]["mimeType"], "application/json");
        let cold: Value = serde_json::from_str(cold_contents[0]["text"].as_str().unwrap()).unwrap();
        assert_eq!(cold["ok"], true);
        assert_eq!(cold["available"], false);
        assert_eq!(cold["stale"], true);
        assert!(cold["as_of"].is_null());

        // Desktop app persists a sanitized GitHub snapshot locally.
        let ctx = crate::github::GitHubContext {
            available: true,
            cli_present: true,
            host: "github.com".into(),
            owner: "acme".into(),
            repo: "waylode".into(),
            html_url: "https://github.com/acme/waylode".into(),
            remote_name: String::new(),
            remotes: Vec::new(),
            pull_requests: vec![crate::github::PullRequestInfo {
                number: 17,
                title: "Expose local forge snapshot".into(),
                state: "OPEN".into(),
                head_ref: "feat/forge".into(),
                base_ref: "main".into(),
                url: "https://github.com/acme/waylode/pull/17".into(),
                is_draft: false,
                ci_status: "SUCCESS".into(),
                created_at: "2026-12-09T10:00:00Z".into(),
                updated_at: "2026-12-09T10:05:00Z".into(),
                review_decision: "APPROVED".into(),
                first_review_at: "2026-12-09T10:02:00Z".into(),
                is_cross_repository: false,
                head_owner: "acme".into(),
            }],
            prs_truncated: false,
            prs_total_count: None,
            prs_has_more: false,
            prs_next_cursor: None,
            prs_error: None,
            issues: Vec::new(),
            issues_truncated: false,
            issues_total_count: None,
            issues_has_more: false,
            issues_next_cursor: None,
            issues_error: Some("issues not polled".into()),
            workflow_runs: Vec::new(),
            runs_error: None,
            runs_truncated: false,
            runs_total_count: None,
            runs_has_more: false,
            runs_next_cursor: None,
            releases: Vec::new(),
            releases_truncated: false,
            releases_total_count: None,
            releases_has_more: false,
            releases_next_cursor: None,
            releases_error: None,
            error: None,
            warnings: vec!["issues not polled".into()],
        };
        crate::github::snapshot::persist_forge_context(
            &repo,
            crate::github::forge::ForgeKind::GitHub,
            &ctx,
        )
        .expect("persist snapshot");

        // Resource read and MCP tool both serve the cached snapshot offline.
        let warm_contents = read(&uri).expect("read warm forge resource");
        let warm: Value = serde_json::from_str(warm_contents[0]["text"].as_str().unwrap()).unwrap();
        assert_eq!(warm["ok"], true);
        assert_eq!(warm["available"], true);
        assert_eq!(warm["stale"], false);
        assert_eq!(warm["provider"], "git_hub");
        assert!(warm["as_of"].is_string());
        assert_eq!(warm["snapshot"]["pull_requests"][0]["number"], 17);
        assert_eq!(warm["snapshot"]["issues_error"], "issues not polled");

        let req: super::super::JsonRpcRequest = serde_json::from_value(json!({
            "jsonrpc": "2.0",
            "id": 42,
            "method": "tools/call",
            "params": {
                "name": "waylode_forge_snapshot",
                "arguments": { "repo_path": repo, "max_age_s": 900 }
            }
        }))
        .expect("valid request");
        let mut era = super::super::Era::Legacy;
        let rpc_resp = super::super::process_request(req, &mut era).expect("rpc response");
        let parsed_rpc = serde_json::to_value(&rpc_resp).expect("serialize rpc");
        assert_eq!(parsed_rpc["result"]["isError"], false, "{parsed_rpc}");
        let tool_resp: Value = serde_json::from_str(
            parsed_rpc["result"]["content"][0]["text"]
                .as_str()
                .expect("tool content text"),
        )
        .expect("valid tool json");
        assert_eq!(tool_resp["ok"], true, "{tool_resp}");
        assert_eq!(tool_resp["available"], true, "{tool_resp}");
        assert_eq!(tool_resp["stale"], false, "{tool_resp}");
        assert_eq!(
            tool_resp["snapshot"]["pull_requests"][0]["number"], 17,
            "{tool_resp}"
        );
    }

    #[test]
    fn refs_resource_template_returns_exact_counts_and_bounded_first_page() {
        use crate::procguard::LockedSpawn;
        use std::io::Write;
        use std::process::{Command, Stdio};

        assert!(
            templates()
                .iter()
                .any(|t| t["uriTemplate"] == format!("{}refs{{+repo_path}}", uri::SCHEME)),
            "waylode://refs{{+repo_path}} template missing"
        );

        let dir = tempfile::tempdir().expect("tempdir");
        let repo = dir.path();
        let repo_path = repo.to_str().unwrap();
        let run = |args: &[&str]| {
            let out = Command::new("git")
                .current_dir(repo)
                .args(args)
                .output_locked()
                .expect("git");
            assert!(out.status.success(), "git {args:?}");
            String::from_utf8_lossy(&out.stdout).trim().to_string()
        };

        run(&["init", "-q", "-b", "main"]);
        run(&["config", "user.name", "Tester"]);
        run(&["config", "user.email", "tester@example.com"]);
        run(&["commit", "-q", "--allow-empty", "-m", "initial"]);
        let oid = run(&["rev-parse", "HEAD"]);
        run(&["remote", "add", "origin", "https://example.com/origin.git"]);

        let resource_uri = format!("{}refs{}", uri::SCHEME, repo_path);
        let small = read(&resource_uri).expect("read small refs resource");
        assert_eq!(small[0]["mimeType"], "application/json");
        let small_doc: Value = serde_json::from_str(small[0]["text"].as_str().unwrap()).unwrap();
        assert_eq!(small_doc["ok"], true);
        assert_eq!(small_doc["local_branch_count"], 1);
        assert_eq!(small_doc["remote_branch_count"], 0);
        assert_eq!(small_doc["tag_count"], 0);
        assert_eq!(small_doc["truncated"], false);
        assert!(small_doc["next_cursor"].is_null());

        // Seed 115 remote branches and 15 tags so the first page is bounded at 100.
        let mut child = Command::new("git")
            .current_dir(repo)
            .args(["update-ref", "--stdin"])
            .stdin(Stdio::piped())
            .spawn_locked()
            .expect("update-ref");
        {
            let stdin = child.stdin.as_mut().unwrap();
            for i in 0..115 {
                writeln!(stdin, "create refs/remotes/origin/r-{i:03} {oid}").unwrap();
            }
            for i in 0..15 {
                writeln!(stdin, "create refs/tags/v-{i:03} {oid}").unwrap();
            }
        }
        assert!(child.wait().unwrap().success());

        let bounded = read(&resource_uri).expect("read bounded refs resource");
        assert_eq!(bounded[0]["mimeType"], "application/json");
        let doc: Value = serde_json::from_str(bounded[0]["text"].as_str().unwrap()).unwrap();
        assert_eq!(doc["ok"], true);
        assert_eq!(doc["local_branch_count"], 1);
        assert_eq!(doc["remote_branch_count"], 115);
        assert_eq!(doc["tag_count"], 15);
        assert_eq!(doc["configured_remotes"], json!(["origin"]));
        assert_eq!(doc["total_matching"], 131);
        assert_eq!(doc["returned"], 100);
        assert_eq!(doc["truncated"], true);
        assert!(doc["next_cursor"].as_str().is_some_and(|c| !c.is_empty()));
    }

    #[test]
    fn threads_and_handoffs_resources_redact_preexisting_unredacted_files() {
        let (dir, repo) = trusted_repo();
        let pat = format!("ghp_{}", "0123456789abcdefghijklmnopqrstuvwxyz");
        let gpst = format!("gpst_{}", "0123456789abcdef0123456789abcdef");
        let lanes_dir = dir.path().join(".git").join("gitpulse").join("lanes");
        std::fs::create_dir_all(&lanes_dir).unwrap();

        let legacy_messages = json!({
            "version": 1,
            "next_seq": 1,
            "dropped_before_seq": 0,
            "messages": [{
                "seq": 1,
                "from_agent": "claude:lead",
                "to_agent": "agy:worker",
                "kind": "note",
                "body": format!("thread secret {pat} and {gpst}"),
                "branch": "main",
                "created_at_ms": 1_700_000_000_000u64,
                "thread_key": "thr-res-1",
                "msg_id": "res-1",
                "read_by": [],
                "hop": 1,
                "max_hops": 6
            }]
        });
        std::fs::write(
            lanes_dir.join("messages.json"),
            serde_json::to_vec(&legacy_messages).unwrap(),
        )
        .unwrap();

        let legacy_handoffs = json!({
            "version": 1,
            "handoffs": [{
                "handoff_id": "ho-res-1",
                "title": format!("Title {pat}"),
                "summary": format!("Summary {gpst}"),
                "from_peer": "claude:lead",
                "to_peer": "agy:worker",
                "status": "offered",
                "files": [],
                "symbols": [],
                "acceptance": ["Authorization: Bearer ressecret55"],
                "verification_commands": ["cargo test --token cmdsecret55"],
                "steps": ["https://u:pass55@example.com/repo"],
                "notes": format!("notes {pat}"),
                "result_summary": format!("result {gpst}"),
                "created_at_ms": 1_700_000_000_000u64,
                "updated_at_ms": 1_700_000_000_000u64,
                "thread_key": "handoff-ho-res-1",
                "seq": 1
            }]
        });
        std::fs::write(
            lanes_dir.join("handoffs.json"),
            serde_json::to_vec(&legacy_handoffs).unwrap(),
        )
        .unwrap();

        let threads_uri = format!("waylode://threads{repo}");
        let threads_out = read(&threads_uri).unwrap();
        let threads_text = serde_json::to_string(&threads_out).unwrap();
        assert!(!threads_text.contains(&pat), "{threads_text}");
        assert!(!threads_text.contains(&gpst), "{threads_text}");

        let handoffs_uri = format!("waylode://handoffs{repo}");
        let handoffs_out = read(&handoffs_uri).unwrap();
        let handoffs_text = serde_json::to_string(&handoffs_out).unwrap();
        for leaked in [
            pat.as_str(),
            gpst.as_str(),
            "ressecret55",
            "cmdsecret55",
            "pass55",
        ] {
            assert!(
                !handoffs_text.contains(leaked),
                "{leaked} leaked in waylode://handoffs: {handoffs_text}"
            );
        }
    }

    #[test]
    fn coverage_template_is_advertised_and_reads_compact_json_for_trusted_repo() {
        assert!(
            templates().iter().any(|t| {
                t["name"] == "coverage" && t["uriTemplate"] == "waylode://coverage{+repo_path}"
            }),
            "coverage template missing from templates()"
        );

        let (dir, repo) = trusted_repo();
        let src_dir = dir.path().join("src");
        std::fs::create_dir_all(&src_dir).unwrap();
        let mut lcov = String::new();
        let file_count = crate::insights::COVERAGE_FILES_CAP + 5;
        for idx in 0..file_count {
            let rel = format!("src/mod_{idx:03}.rs");
            std::fs::write(dir.path().join(&rel), "pub fn a() {}\npub fn b() {}\n").unwrap();
            let hits_second = usize::from(idx >= 2);
            lcov.push_str(&format!(
                "SF:{rel}\nDA:1,1\nDA:2,{hits_second}\nend_of_record\n"
            ));
        }
        std::fs::write(
            dir.path().join("Cargo.toml"),
            "[package]\nname = \"cov_fixture\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
        )
        .unwrap();
        assert!(std::process::Command::new("git")
            .args(["-C", &repo, "add", "."])
            .status_locked()
            .unwrap()
            .success());
        let cov_dir = dir.path().join("coverage");
        std::fs::create_dir_all(&cov_dir).unwrap();
        std::fs::write(cov_dir.join("lcov.info"), &lcov).unwrap();

        let uri = format!("waylode://coverage{}", uri::encode_path(&repo));
        let contents = read(&uri).expect("trusted coverage resource read");
        assert_eq!(contents.len(), 1);
        assert_eq!(contents[0]["mimeType"], "application/json");
        let text = contents[0]["text"].as_str().unwrap();
        assert!(text.len() < MAX_DOCUMENT_BYTES);
        let doc: Value = serde_json::from_str(text).expect("valid JSON");
        assert_eq!(doc["ok"], true, "{doc}");
        assert!(
            doc["overall"]["lines_found"].as_u64().unwrap_or(0) > 0,
            "{doc}"
        );
        assert!(!doc["languages"].as_array().unwrap().is_empty(), "{doc}");
        assert!(!doc["artifacts"].as_array().unwrap().is_empty(), "{doc}");
        assert!(!doc["families"].as_array().unwrap().is_empty(), "{doc}");
        let files = doc["files"].as_array().unwrap();
        assert_eq!(files.len(), crate::insights::COVERAGE_FILES_CAP, "{doc}");
        // Lowest coverage files come first.
        assert_eq!(files[0]["path"], "src/mod_000.rs", "{doc}");
        assert_eq!(doc["truncated"], true, "{doc}");
        assert!(
            doc["limit_notices"]
                .as_array()
                .unwrap()
                .iter()
                .any(|n| n["kept"] == crate::insights::COVERAGE_FILES_CAP
                    && n["total"] == file_count),
            "{doc}"
        );
    }

    #[test]
    fn coverage_resource_requires_explicit_repository_trust() {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path().to_string_lossy().into_owned();
        assert!(std::process::Command::new("git")
            .args(["init", "-q", &repo])
            .status_locked()
            .unwrap()
            .success());
        let uri = format!("waylode://coverage{}", uri::encode_path(&repo));
        let err = read(&uri).expect_err("untrusted repo must be refused");
        assert!(matches!(err, ReadError::Internal(_)), "{err:?}");
        assert!(
            err.message().contains("REPOSITORY_TRUST_REQUIRED"),
            "{}",
            err.message()
        );
    }
}
