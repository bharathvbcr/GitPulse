//! CLI entry point for `dcgrep`, shared between the standalone binary and
//! embedded test shims.

use std::io::Read;
use std::process::ExitCode;

use dc_proc::cli::{collect_args, is_version_arg, version_object};

use crate::{
    HealthCapabilities, HealthLimits, HealthResponse, IDENTITY, IndexRequest, ListRequest,
    MAX_LIST_RESULTS, MAX_MAX_RESULTS, MAX_REQUEST_BYTES, RankedRequest, Request, SCHEMA_VERSION,
    build_index, list_files, ranked_engines, ranked_search, ranked_vocabularies, search,
};

pub const COMPONENT_ID: &str = "dcgrep";

/// Runs the `dcgrep` CLI, reading a JSON request from stdin when required and
/// writing one JSON response object to stdout.
pub fn main() -> ExitCode {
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

/// Builds the structured `health` response for this build.
pub fn health_response() -> HealthResponse {
    HealthResponse {
        ok: true,
        id: COMPONENT_ID.to_string(),
        component: IDENTITY.to_string(),
        version: env!("CARGO_PKG_VERSION").to_string(),
        searcher: IDENTITY.to_string(),
        schema_version: SCHEMA_VERSION,
        engine: "ripgrep".to_string(),
        index_engine: "tgrep-core".to_string(),
        ranked_engines: ranked_engines().into_iter().map(str::to_string).collect(),
        ranked_vocabularies: ranked_vocabularies()
            .into_iter()
            .map(str::to_string)
            .collect(),
        limits: HealthLimits {
            max_results: MAX_MAX_RESULTS,
            max_list_results: MAX_LIST_RESULTS,
        },
        capabilities: Some(HealthCapabilities {
            fixed_strings: true,
            include_hidden: true,
            preserve_whitespace: true,
            include_oversized: true,
            include_symlinks: true,
            precompose_unicode: true,
            include_devcouncil: true,
            ignore_dot_ignore: true,
            include_git_tracked: true,
        }),
    }
}

fn run() -> Result<String, String> {
    let args = collect_args()?;
    run_args(&args)
}

/// Dispatches a `dcgrep` invocation given collected CLI arguments (excluding argv[0]).
pub fn run_args(args: &[String]) -> Result<String, String> {
    if args.iter().any(|arg| is_version_arg(arg)) {
        return Ok(version_object(
            COMPONENT_ID,
            IDENTITY,
            env!("CARGO_PKG_VERSION"),
            &[],
        ));
    }
    match args.first().map(String::as_str) {
        Some("health") => render(&health_response()),
        Some("search") | None => run_search(),
        Some("files") => run_list(),
        Some("index") => run_index(),
        Some("rank") => run_rank(),
        Some(other) => Err(format!(
            "unknown command {other:?} (search, files, index, rank, health, --version, -V, -v, version)"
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
        .take(MAX_REQUEST_BYTES + 1)
        .read_to_string(&mut raw)
        .map_err(|err| format!("could not read the request from stdin: {err}"))?;
    if read as u64 > MAX_REQUEST_BYTES {
        return Err(format!(
            "request is larger than the {MAX_REQUEST_BYTES}-byte limit"
        ));
    }
    if raw.trim().is_empty() {
        return Err("no request on stdin".to_string());
    }
    Ok(raw)
}

fn run_search() -> Result<String, String> {
    let raw = read_request()?;
    let request: Request = serde_json::from_str(&raw)
        .map_err(|err| format!("request is not valid JSON for this schema: {err}"))?;
    let response = search(&request)?;
    render(&response)
}

fn run_list() -> Result<String, String> {
    let raw = read_request()?;
    let request: ListRequest = serde_json::from_str(&raw)
        .map_err(|err| format!("request is not valid JSON for this schema: {err}"))?;
    let response = list_files(&request)?;
    render(&response)
}

fn run_rank() -> Result<String, String> {
    let raw = read_request()?;
    let request: RankedRequest = serde_json::from_str(&raw)
        .map_err(|err| format!("request is not valid JSON for this schema: {err}"))?;
    let response = ranked_search(&request)?;
    render(&response)
}

fn run_index() -> Result<String, String> {
    let raw = read_request()?;
    let request: IndexRequest = serde_json::from_str(&raw)
        .map_err(|err| format!("request is not valid JSON for this schema: {err}"))?;
    let response = build_index(&request)?;
    render(&response)
}

fn render<T: serde::Serialize>(value: &T) -> Result<String, String> {
    serde_json::to_string(value)
        .map_err(|err| format!("result could not be rendered as JSON: {err}"))
}
