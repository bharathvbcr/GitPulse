//! The `completions` capability: argument autocompletion for prompts and
//! resource templates.
//!
//! [Completion](https://modelcontextprotocol.io/specification/2026-07-28/server/utilities/completion)
//! caps a response at 100 values and asks for relevance ordering.
//!
//! Only `repo_path` is completable, and the suggestions are the repository this
//! server process is running inside plus that repository's worktrees. That is a
//! deliberately narrow source: GitPulse keeps no registry of repositories a user
//! has opened, and a completion list assembled by scanning the disk would be
//! both slow and a directory-listing oracle for anything that can reach this
//! server. Offering nothing is the honest answer where there is nothing to
//! offer; it is never confused with a failure, which is a JSON-RPC error.

use serde_json::{json, Value};

/// Spec ceiling. Values beyond it are counted in `total` and flagged by
/// `hasMore`, never dropped silently.
pub const MAX_VALUES: usize = 100;

pub fn capability() -> Value {
    json!({})
}

#[derive(Debug)]
pub enum CompleteError {
    InvalidParams(String),
}

impl CompleteError {
    pub fn message(&self) -> &str {
        match self {
            Self::InvalidParams(m) => m,
        }
    }
}

/// Answer one `completion/complete`.
pub fn complete(params: &Value) -> Result<Value, CompleteError> {
    let reference = params.get("ref").ok_or_else(|| {
        CompleteError::InvalidParams("missing ref: expected ref/prompt or ref/resource".into())
    })?;
    let argument = params.get("argument").ok_or_else(|| {
        CompleteError::InvalidParams("missing argument: expected { name, value }".into())
    })?;
    let argument_name = argument
        .get("name")
        .and_then(Value::as_str)
        .ok_or_else(|| CompleteError::InvalidParams("argument.name must be a string".into()))?;
    // An absent value is an empty prefix — the very first keystroke, where a
    // client asks for everything.
    let prefix = argument.get("value").and_then(Value::as_str).unwrap_or("");

    let accepted = match reference.get("type").and_then(Value::as_str) {
        Some("ref/prompt") => {
            let name = reference
                .get("name")
                .and_then(Value::as_str)
                .ok_or_else(|| CompleteError::InvalidParams("ref.name must be a string".into()))?;
            let arguments = super::prompts::argument_names(name);
            if arguments.is_empty() {
                return Err(CompleteError::InvalidParams(format!(
                    "no prompt named {name:?}; known: [{}]",
                    super::prompts::names().join(", ")
                )));
            }
            arguments
        }
        Some("ref/resource") => {
            let uri = reference
                .get("uri")
                .and_then(Value::as_str)
                .ok_or_else(|| CompleteError::InvalidParams("ref.uri must be a string".into()))?;
            template_arguments(uri)?
        }
        Some(other) => {
            return Err(CompleteError::InvalidParams(format!(
                "unknown ref type {other:?}; expected ref/prompt or ref/resource"
            )))
        }
        None => {
            return Err(CompleteError::InvalidParams(
                "ref.type must be a string".into(),
            ))
        }
    };

    // An argument the reference does not have is the client's mistake, and
    // answering it with an empty list would look like "nothing matches".
    if !accepted.contains(&argument_name) {
        return Err(CompleteError::InvalidParams(format!(
            "no argument named {argument_name:?} on that reference; accepted: [{}]",
            accepted.join(", ")
        )));
    }

    let matches: Vec<String> = match argument_name {
        // The worktree list is the worktrees family's data: withheld while it is off.
        "repo_path" => repo_path_matches(
            prefix,
            crate::tool_config::mcp_worktree_listing_allowed(),
            cached_worktrees,
        ),
        "name" => super::facade::enabled_canonical_tool_names()
            .into_iter()
            .filter(|name| name.starts_with(prefix))
            .collect(),
        // Reachable only if a prompt gains an argument with no source here; an
        // empty list is the truthful answer, not an error.
        _ => Vec::new(),
    };

    let total = matches.len();
    let values: Vec<String> = matches.into_iter().take(MAX_VALUES).collect();
    Ok(json!({
        "completion": {
            "values": values,
            "total": total,
            "hasMore": total > MAX_VALUES,
        }
    }))
}

/// The arguments a resource template exposes, or an error naming the templates
/// that exist.
fn template_arguments(uri: &str) -> Result<Vec<&'static str>, CompleteError> {
    // A client completing a template sends the template itself
    // (`waylode://insights{+repo_path}`), while one completing a partially
    // typed URI sends the concrete form (`waylode://insights/Users/...`).
    // Legacy `gitpulse://` URIs are accepted identically during transition.
    // The facet is what precedes the first `/` or `{` in either.
    let facet = uri
        .strip_prefix(super::uri::SCHEME)
        .or_else(|| uri.strip_prefix(super::uri::LEGACY_SCHEME))
        .map(|rest| rest.split(['/', '{']).next().unwrap_or_default())
        .unwrap_or_default();
    if facet == "tools" {
        return Ok(vec!["name"]);
    }
    if super::resources::facet_names().contains(&facet) {
        // A facet whose family is off is not completed, as it is not read.
        if let Some(refusal) = crate::tool_config::mcp_resource_refusal(facet) {
            return Err(CompleteError::InvalidParams(refusal));
        }
        Ok(vec!["repo_path"])
    } else {
        Err(CompleteError::InvalidParams(format!(
            "no resource template for {uri:?}; templates are {}<facet>{{+repo_path}} with facet in [{}]",
            super::uri::SCHEME,
            super::resources::facet_names().join(", ")
        )))
    }
}

/// How long a worktree listing is reused for completion.
///
/// Completion fires per keystroke. Spawning `git worktree list` each time
/// measured at 12.4 ms p50 — three orders of magnitude past the ~µs the rest of
/// the protocol layer costs, and squarely in the range a user feels while
/// typing. A short window collapses a whole typing burst into one spawn while
/// staying far below the lifetime of a worktree, so a newly added one shows up
/// on the next word rather than the next session.
const SUGGESTION_TTL: std::time::Duration = std::time::Duration::from_secs(2);

type WorktreeCache = std::sync::Mutex<Option<(std::time::Instant, Vec<String>)>>;
type WorktreeScans = crate::singleflight::SingleFlight<(), Vec<String>>;

/// The worktree paths this process last saw, and when.
fn cached_worktrees() -> Vec<String> {
    static CACHE: WorktreeCache = std::sync::Mutex::new(None);
    static SCANS: std::sync::OnceLock<WorktreeScans> = std::sync::OnceLock::new();
    worktrees_cached_by(&CACHE, SCANS.get_or_init(Default::default), scan_worktrees)
}

/// [`cached_worktrees`] over an explicit cache, with the scan injected. The
/// cache lock is held only to read or write the entry, never across the `git`
/// spawn: a keystroke burst shares one scan instead of queueing behind it, and
/// nothing else waits on a slow one.
fn worktrees_cached_by(
    cache: &WorktreeCache,
    scans: &WorktreeScans,
    scan: impl FnOnce() -> Vec<String>,
) -> Vec<String> {
    let fresh = || {
        crate::supervisor::lock_or_recover(cache)
            .as_ref()
            .filter(|(at, _)| at.elapsed() < SUGGESTION_TTL)
            .map(|(_, paths)| paths.clone())
    };
    if let Some(paths) = fresh() {
        return paths;
    }
    scans.run((), || {
        let found = scan();
        *crate::supervisor::lock_or_recover(cache) =
            Some((std::time::Instant::now(), found.clone()));
        found
    })
}

fn scan_worktrees() -> Vec<String> {
    let Ok(cwd) = std::env::current_dir() else {
        return Vec::new();
    };
    let Some(root) = cwd.to_str() else {
        return Vec::new();
    };
    match crate::engine::worktree::list_worktrees_lite(root) {
        Ok(worktrees) => worktrees.into_iter().map(|w| w.path).collect(),
        // Not a repository, or the scan failed. Either way there is nothing to
        // suggest; the client sees an empty list, which is what it would see
        // from a repository with no worktrees.
        Err(_) => Vec::new(),
    }
}

/// Repository paths worth suggesting: the repository containing this process's
/// working directory, and every worktree attached to it. Production goes
/// through [`repo_path_matches`], which also honours the worktrees family.
#[cfg(test)]
fn repo_path_suggestions(prefix: &str) -> Vec<String> {
    rank_suggestions(cached_worktrees(), prefix)
}

/// The suggestions, or none at all while the worktrees family is off: the
/// listing is not even scanned then.
fn repo_path_matches(
    prefix: &str,
    worktrees_allowed: bool,
    scan: impl FnOnce() -> Vec<String>,
) -> Vec<String> {
    if !worktrees_allowed {
        return Vec::new();
    }
    rank_suggestions(scan(), prefix)
}

fn rank_suggestions(mut found: Vec<String>, prefix: &str) -> Vec<String> {
    found.sort();
    found.dedup();

    let needle = prefix.to_lowercase();
    let mut ranked: Vec<String> = found
        .into_iter()
        .filter(|path| path.to_lowercase().contains(&needle))
        .collect();
    // Prefix matches before interior matches, then shortest first: the
    // repository root outranks its own worktrees, which is the common answer.
    ranked.sort_by_key(|path| {
        let starts = !path.to_lowercase().starts_with(&needle);
        (starts, path.len(), path.clone())
    });
    ranked
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ok(params: Value) -> Value {
        complete(&params).expect("completes")
    }

    #[test]
    fn a_prompt_argument_completes_with_a_bounded_well_formed_result() {
        let result = ok(json!({
            "ref": { "type": "ref/prompt", "name": "waylode_preflight" },
            "argument": { "name": "repo_path", "value": "" }
        }));
        let completion = &result["completion"];
        let values = completion["values"].as_array().unwrap();
        assert!(values.len() <= MAX_VALUES);
        assert!(completion["total"].is_number());
        assert!(completion["hasMore"].is_boolean());
        assert_eq!(
            completion["hasMore"],
            json!(completion["total"].as_u64().unwrap() as usize > MAX_VALUES)
        );
        for value in values {
            assert!(value.is_string());
        }
        // Legacy prompt name completes identically.
        let legacy = ok(json!({
            "ref": { "type": "ref/prompt", "name": "gitpulse_preflight" },
            "argument": { "name": "repo_path", "value": "" }
        }));
        assert_eq!(legacy, result);
    }

    #[test]
    fn a_resource_template_reference_completes_the_same_argument() {
        let result = ok(json!({
            "ref": { "type": "ref/resource", "uri": "waylode://insights{+repo_path}" },
            "argument": { "name": "repo_path", "value": "" }
        }));
        assert!(result["completion"]["values"].is_array());
        let legacy = ok(json!({
            "ref": { "type": "ref/resource", "uri": "gitpulse://insights{+repo_path}" },
            "argument": { "name": "repo_path", "value": "" }
        }));
        assert_eq!(legacy, result);
    }

    #[test]
    fn an_absent_argument_value_is_an_empty_prefix_not_an_error() {
        let result = ok(json!({
            "ref": { "type": "ref/prompt", "name": "waylode_preflight" },
            "argument": { "name": "repo_path" }
        }));
        assert!(result["completion"]["values"].is_array());
    }

    #[test]
    fn an_unknown_prompt_is_invalid_params_and_names_the_real_ones() {
        let error = complete(&json!({
            "ref": { "type": "ref/prompt", "name": "nope" },
            "argument": { "name": "repo_path", "value": "" }
        }))
        .expect_err("unknown prompt");
        assert!(error.message().contains("waylode_preflight"));
    }

    #[test]
    fn an_unknown_template_is_invalid_params_and_names_the_facets() {
        let error = complete(&json!({
            "ref": { "type": "ref/resource", "uri": "waylode://nope{+repo_path}" },
            "argument": { "name": "repo_path", "value": "" }
        }))
        .expect_err("unknown template");
        assert!(error.message().contains("insights"));
    }

    #[test]
    fn an_argument_the_reference_does_not_have_errors_rather_than_returning_nothing() {
        // An empty list here would read as "no matches" for an argument that
        // does not exist at all.
        let error = complete(&json!({
            "ref": { "type": "ref/prompt", "name": "waylode_preflight" },
            "argument": { "name": "not_an_argument", "value": "" }
        }))
        .expect_err("unknown argument");
        assert!(error.message().contains("accepted: [repo_path]"));
    }

    #[test]
    fn malformed_requests_say_which_part_is_missing() {
        for (params, needle) in [
            (json!({}), "missing ref"),
            (
                json!({ "ref": { "type": "ref/prompt", "name": "waylode_preflight" } }),
                "missing argument",
            ),
            (
                json!({ "ref": { "type": "ref/other" }, "argument": { "name": "x" } }),
                "unknown ref type",
            ),
            (
                json!({ "ref": {}, "argument": { "name": "x" } }),
                "ref.type",
            ),
            (
                json!({ "ref": { "type": "ref/prompt" }, "argument": { "name": "x" } }),
                "ref.name",
            ),
            (
                json!({ "ref": { "type": "ref/resource" }, "argument": { "name": "x" } }),
                "ref.uri",
            ),
            (
                json!({ "ref": { "type": "ref/prompt", "name": "waylode_preflight" }, "argument": { "value": "x" } }),
                "argument.name",
            ),
        ] {
            let error = complete(&params).expect_err("malformed");
            assert!(
                error.message().contains(needle),
                "expected {needle:?} in {:?}",
                error.message()
            );
        }
    }

    #[test]
    fn suggestions_are_absolute_paths_that_the_resource_uri_round_trips() {
        // Whatever this machine offers must be usable verbatim as `repo_path`.
        for value in repo_path_suggestions("") {
            let target = super::super::uri::repo_uri("insights", &value);
            match super::super::uri::parse(&target).expect("suggestion makes a valid URI") {
                super::super::uri::Target::Repo { path, .. } => assert_eq!(path, value),
                other => panic!("{other:?}"),
            }
        }
    }

    #[test]
    fn both_the_template_form_and_a_partly_typed_uri_resolve_to_the_same_facet() {
        // A client may send either. Splitting only on `/` read the whole of
        // `insights{+repo_path}` as the facet name and refused the template.
        for uri in [
            "waylode://insights{+repo_path}",
            "waylode://insights",
            "waylode://insights/Users/me/half-typed",
            "gitpulse://insights{+repo_path}",
            "gitpulse://insights",
            "gitpulse://insights/Users/me/half-typed",
        ] {
            assert_eq!(template_arguments(uri).unwrap(), vec!["repo_path"], "{uri}");
        }
    }

    #[test]
    fn repeated_completions_do_not_respawn_git_for_every_keystroke() {
        // Completion fires per keystroke. The first call may spawn `git
        // worktree list`; the ones behind it inside the TTL must not, and they
        // must answer identically — a cache that returned a different list
        // mid-word would be worse than the spawn it saved.
        let first = repo_path_suggestions("");
        let started = std::time::Instant::now();
        for _ in 0..50 {
            assert_eq!(repo_path_suggestions(""), first);
        }
        let per_call = started.elapsed() / 50;
        // A spawn is milliseconds; a clone of a short Vec is microseconds. The
        // bound is loose on purpose so a loaded CI machine does not fail this
        // for reasons unrelated to whether a subprocess ran.
        assert!(
            per_call < std::time::Duration::from_millis(2),
            "{per_call:?} per completion — the worktree scan is not being reused"
        );
    }

    /// The defect: the cache lock was held across the `git` spawn, so every
    /// keystroke's completion queued behind a slow scan.
    #[test]
    fn a_slow_worktree_scan_is_shared_and_does_not_hold_the_cache() {
        let cache: WorktreeCache = std::sync::Mutex::new(None);
        let scans = WorktreeScans::default();
        let runs = std::sync::atomic::AtomicUsize::new(0);
        let slow = || {
            runs.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            std::thread::sleep(std::time::Duration::from_millis(500));
            vec!["/repo".to_owned()]
        };
        std::thread::scope(|scope| {
            let first = scope.spawn(|| worktrees_cached_by(&cache, &scans, slow));
            std::thread::sleep(std::time::Duration::from_millis(100));
            // The cache itself answers at once while the scan runs.
            let started = std::time::Instant::now();
            assert!(crate::supervisor::lock_or_recover(&cache).is_none());
            assert!(
                started.elapsed()
                    < crate::test_support::coverage_relaxed(std::time::Duration::from_millis(100))
            );
            let second = worktrees_cached_by(&cache, &scans, || panic!("a second scan ran"));
            assert_eq!(second, vec!["/repo".to_owned()]);
            assert_eq!(first.join().unwrap(), second);
        });
        assert_eq!(runs.load(std::sync::atomic::Ordering::SeqCst), 1);
        // Inside the TTL the entry answers without a scan.
        assert_eq!(
            worktrees_cached_by(&cache, &scans, || panic!("rescanned inside the TTL")),
            vec!["/repo".to_owned()]
        );
    }

    #[test]
    fn a_prefix_that_matches_nothing_yields_an_empty_list_not_an_error() {
        let result = ok(json!({
            "ref": { "type": "ref/prompt", "name": "gitpulse_preflight" },
            "argument": { "name": "repo_path", "value": "zzz-no-such-path-zzz" }
        }));
        assert_eq!(result["completion"]["values"], json!([]));
        assert_eq!(result["completion"]["total"], 0);
        assert_eq!(result["completion"]["hasMore"], false);
    }

    #[test]
    fn worktree_paths_are_not_offered_while_the_worktrees_family_is_off() {
        let found = || vec!["/r".to_string(), "/r/wt-a".to_string()];
        assert_eq!(repo_path_matches("", true, found), vec!["/r", "/r/wt-a"]);
        let never_scanned = || -> Vec<String> { panic!("the worktree list must not be scanned") };
        assert!(repo_path_matches("", false, never_scanned).is_empty());
        assert!(repo_path_matches("/r", false, never_scanned).is_empty());
    }
}
