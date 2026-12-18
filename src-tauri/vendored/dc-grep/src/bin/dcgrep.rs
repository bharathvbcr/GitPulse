//! `dcgrep` — repository search, over a JSON-on-stdio boundary.
//!
//! Same contract as `dcstore` and `dcverify`, for the same reason: the Go
//! execution plane crosses to Rust by process rather than by cgo, so
//! `CGO_ENABLED=0`, simple cross-compilation and the single static binary all
//! survive, and a crash in the search engine cannot take the agent loop with it.
//!
//! It reads one JSON request on stdin and prints one JSON object on stdout.
//! A search it could not run is exit 2 with an error, never an empty match
//! list: an empty list means "this search ran and matched nothing", and no
//! caller may be allowed to read "could not run" as that.

use std::io::Read;
use std::process::ExitCode;

use dc_grep::{
    CompactRequest, HealthCapabilities, HealthLimits, HealthResponse, IDENTITY, IndexRequest,
    ListRequest, RankedRequest, Request, SCHEMA_VERSION,
};
use dc_proc::cli::{collect_args, is_version_arg, version_object};

fn main() -> ExitCode {
    match run() {
        Ok(json) => {
            dc_proc::respond!("{json}");
            ExitCode::SUCCESS
        }
        Err(message) => {
            // Hand-rolled rather than serialised, because this is the path
            // taken when serialisation itself is what failed.
            dc_proc::respond!(
                "{{\"ok\":false,\"error\":{}}}",
                serde_json::to_string(&message)
                    .unwrap_or_else(|_| "\"error message was not renderable\"".to_string())
            );
            ExitCode::from(2)
        }
    }
}

const COMPONENT_ID: &str = "dcgrep";

const HELP_TEXT: &str = "\
dcgrep — repository search over a JSON-on-stdio boundary

Usage:
  dcgrep [COMMAND]

Commands:
  search     Search repository files (reads one JSON Request on stdin; default)
  files      List searchable files (reads one JSON ListRequest on stdin)
  index      Build or refresh the search index (reads one JSON IndexRequest on stdin)
  compact    Compact segmented index and reclaim tombstoned space (reads one JSON CompactRequest on stdin)
  rank       Rank files by query relevance (reads one JSON RankedRequest on stdin)
  health     Report binary identity, schema version, limits, and capabilities
  version    Print build version JSON (--version, -V, -v, version)
  help       Print this help message (--help, -h, help)";

fn run() -> Result<String, String> {
    let args = collect_args()?;
    if args.iter().any(|arg| is_version_arg(arg)) {
        let schema_version = SCHEMA_VERSION.to_string();
        let cache_schema = dc_grep::CACHE_SCHEMA.to_string();
        return Ok(version_object(
            COMPONENT_ID,
            IDENTITY,
            env!("CARGO_PKG_VERSION"),
            &[
                ("schema_version", &schema_version),
                ("cache_schema", &cache_schema),
            ],
        ));
    }
    match args.first().map(String::as_str) {
        Some("--help" | "-h" | "help") => Ok(HELP_TEXT.to_string()),
        // The ranked fields are what this build *can* read, taken from the one
        // list next to the enum rather than written out here. They were single
        // literals saying "bm25" and "code-v1", which stopped being true the
        // moment a learned index could be published: health would have denied
        // a capability the same binary was exercising.
        // `limits` is reported because the other side of this boundary keeps
        // its own copies of these numbers, and a copy that drifts low is
        // invisible: the caller asks for everything, receives a prefix under a
        // flag it is not obliged to read, and believes it has the whole tree.
        // Reporting them lets that be asserted rather than assumed.
        Some("health") => render(&HealthResponse {
            ok: true,
            id: COMPONENT_ID,
            component: IDENTITY,
            version: env!("CARGO_PKG_VERSION"),
            searcher: IDENTITY,
            schema_version: SCHEMA_VERSION,
            engine: "ripgrep",
            index_engine: "tgrep-core",
            ranked_engines: dc_grep::ranked_engines().to_vec(),
            ranked_vocabularies: dc_grep::ranked_vocabularies().to_vec(),
            limits: HealthLimits {
                max_results: dc_grep::MAX_MAX_RESULTS,
                max_list_results: dc_grep::MAX_LIST_RESULTS,
            },
            capabilities: HealthCapabilities {
                fixed_strings: true,
                include_hidden: true,
                preserve_whitespace: true,
                include_oversized: true,
                include_symlinks: true,
                precompose_unicode: true,
                include_devcouncil: true,
                ignore_dot_ignore: true,
                include_git_tracked: true,
                exclude_paths: true,
            },
        }),
        Some("search") | None => search(),
        Some("files") => list(),
        Some("index") => index(),
        Some("compact") => compact(),
        Some("rank") => rank(),
        Some(other) => Err(format!(
            "unknown command {other:?} (search, files, index, compact, rank, health, --help, -h, help, --version, -V, -v, version)"
        )),
    }
}

/// Reads one request from stdin, bounded.
///
/// Bounded during the read rather than checked after it. An unbounded
/// `read_to_string` let a 64 MiB request produce a 75 MiB resident set before
/// anything looked at it, and nothing on this side decides how much a caller
/// may send.
///
/// One byte over the limit is taken so the cap can be *detected*: a reader
/// stopped exactly at the limit cannot tell a request that fit from one that
/// was truncated, and a truncated request is very likely still valid JSON with
/// a shorter pattern in it — which would run a search nobody asked for.
fn read_request() -> Result<String, String> {
    let mut raw = String::new();
    let read = std::io::stdin()
        .take(dc_grep::MAX_REQUEST_BYTES + 1)
        .read_to_string(&mut raw)
        .map_err(|err| format!("could not read the request from stdin: {err}"))?;
    if read as u64 > dc_grep::MAX_REQUEST_BYTES {
        return Err(format!(
            "request is larger than the {}-byte limit",
            dc_grep::MAX_REQUEST_BYTES
        ));
    }
    if raw.trim().is_empty() {
        return Err("no request on stdin".to_string());
    }
    Ok(raw)
}

fn search() -> Result<String, String> {
    let raw = read_request()?;
    let request: Request = serde_json::from_str(&raw)
        .map_err(|err| format!("request is not valid JSON for this schema: {err}"))?;
    let response = dc_grep::search(&request)?;
    serde_json::to_string(&response)
        .map_err(|err| format!("result could not be rendered as JSON: {err}"))
}

/// Lists the files a search would open.
///
/// It shares `read_request` with `search` rather than repeating the bound,
/// because a cap that two call sites each implement is a cap one of them will
/// eventually be missing.
fn list() -> Result<String, String> {
    let raw = read_request()?;
    let request: ListRequest = serde_json::from_str(&raw)
        .map_err(|err| format!("request is not valid JSON for this schema: {err}"))?;
    let response = dc_grep::list_files(&request)?;
    serde_json::to_string(&response)
        .map_err(|err| format!("result could not be rendered as JSON: {err}"))
}

/// Ranks files by how much they are about the query, rather than by whether
/// they contain it.
///
/// A separate command from `search` and not a mode of it, because the two
/// answer different questions and return different shapes: `search` returns
/// lines that definitely contain something, `rank` returns files that are
/// probably about something. Folding them into one reply would give every
/// caller a field that is meaningful in one mode and absent in the other,
/// which is the shape a caller eventually reads without checking which mode
/// produced it.
fn rank() -> Result<String, String> {
    let raw = read_request()?;
    let request: RankedRequest = serde_json::from_str(&raw)
        .map_err(|err| format!("request is not valid JSON for this schema: {err}"))?;
    let response = dc_grep::ranked_search(&request)?;
    serde_json::to_string(&response)
        .map_err(|err| format!("result could not be rendered as JSON: {err}"))
}

/// Renders a value as JSON, so the health line's lists are escaped by the same
/// serialiser every other response goes through rather than by concatenation.
fn render<T: serde::Serialize>(value: &T) -> Result<String, String> {
    serde_json::to_string(value)
        .map_err(|err| format!("result could not be rendered as JSON: {err}"))
}

fn index() -> Result<String, String> {
    let raw = read_request()?;
    let request: IndexRequest = serde_json::from_str(&raw)
        .map_err(|err| format!("request is not valid JSON for this schema: {err}"))?;
    let response = dc_grep::build_index(&request)?;
    serde_json::to_string(&response)
        .map_err(|err| format!("result could not be rendered as JSON: {err}"))
}

fn compact() -> Result<String, String> {
    let raw = read_request()?;
    let request: CompactRequest = serde_json::from_str(&raw)
        .map_err(|err| format!("request is not valid JSON for this schema: {err}"))?;
    let response = dc_grep::compact_index(&request)?;
    serde_json::to_string(&response)
        .map_err(|err| format!("result could not be rendered as JSON: {err}"))
}
