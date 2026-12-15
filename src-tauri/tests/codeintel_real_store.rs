//! Phase 5's claim, against DevCouncil's real code map.
//!
//! The spike proved the crates link and answer. This proves the module built on
//! them answers the same way, in-process, with no daemon and no socket — and
//! that it says so honestly when there is no map to read.
//!
//! Skipped loudly rather than silently when the real store is absent: a test
//! that passes by finding nothing is the failure mode this project is about.

mod common;

use waylode_lib::codeintel;

/// DevCouncil's own repository, which carries a built map: the checkout beside
/// this one, found by walking up from this crate so a worktree under
/// `.claude/worktrees/` finds it as well as a plain checkout does.
fn real_repo() -> Option<String> {
    let crate_dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
    waylode_lib::tool_install::find_sibling(
        waylode_lib::tool_install::ExternalTool::Devmap,
        crate_dir,
    )
    .map(|path| {
        path.to_str()
            .expect("DevCouncil path must be UTF-8")
            .to_owned()
    })
}

fn have_real_store(repo: &str) -> bool {
    codeintel::devmap_db_path(repo).exists()
}

/// The store's own refusal of a schema it does not read, in either direction.
fn is_schema_mismatch(reason: Option<&str>) -> bool {
    reason.is_some_and(|reason| {
        reason.contains("is not supported by this binary")
            || reason.contains("this build reads")
            || reason.contains("can be read only by a reader at schema")
    })
}

fn is_ci() -> bool {
    std::env::var("CI")
        .ok()
        .is_some_and(|v| v.eq_ignore_ascii_case("true") || v == "1")
}

#[test]
fn answers_impact_from_the_real_map_in_process() {
    // A candidate schema can be tested against an isolated source checkout
    // without migrating the developer's live store and its installed readers.
    let ci = is_ci();
    let selected_repo = std::env::var_os("GITPULSE_CODEINTEL_TEST_REPO");
    let sibling = real_repo();
    let repo = match (selected_repo.as_deref(), sibling.as_deref()) {
        (Some(path), _) => path.to_str().expect("test repository path must be UTF-8"),
        (None, Some(sibling)) => sibling,
        (None, None) => {
            assert!(
                !ci,
                "CI=true requires GITPULSE_CODEINTEL_TEST_REPO to point to a repository with a built DevMap store"
            );
            eprintln!(
                "SKIPPED: no DevCouncil checkout beside this repository \
                 (set GITPULSE_CODEINTEL_TEST_REPO to a repository with a map)"
            );
            return;
        }
    };
    if !have_real_store(repo) {
        assert!(
            !ci && selected_repo.is_none(),
            "missing DevMap store at {} (CI={ci}, GITPULSE_CODEINTEL_TEST_REPO={:?})",
            codeintel::devmap_db_path(repo).display(),
            selected_repo
        );
        eprintln!(
            "SKIPPED: no devmap store at {}",
            codeintel::devmap_db_path(repo).display()
        );
        return;
    }

    common::trust_repo(std::path::Path::new(repo));
    let status = codeintel::status(repo);
    // A map one schema behind this binary is an environment fact, not a
    // regression: the store refuses it by design and only `devmap build` (which
    // rewrites a checkout this test does not own) can fix it. Say so as loudly
    // as the missing-map skip does and return, instead of failing the suite on
    // a stale index. A GITPULSE_CODEINTEL_TEST_REPO named by the caller (or any
    // CI run) is held to the stricter rule: they asked for this map to be exercised.
    if !status.available && is_schema_mismatch(status.reason.as_deref()) {
        assert!(
            !ci && selected_repo.is_none(),
            "DevMap store at {repo} has a schema this binary cannot read: {:?}",
            status.reason
        );
        eprintln!(
            "NOT COVERED: the real-map impact check did not run. {repo}'s map is on another \
             schema than this binary reads ({:?}). Rebuild it with `devmap build` there, or \
             set GITPULSE_CODEINTEL_TEST_REPO to a repository with a current map.",
            status.reason
        );
        return;
    }
    assert!(
        status.available,
        "the map is on disk but unreadable: {:?}",
        status.reason
    );
    assert!(
        status.generation_id.is_some(),
        "a readable map has a generation"
    );
    eprintln!(
        "codeintel status: generation={:?} files={:?} edges={:?} source_fresh={:?} analyzer_fresh={:?} is_fresh={:?} reason={:?}",
        status.generation_id,
        status.total_files,
        status.total_edges,
        status.source_freshness,
        status.analyzer_freshness,
        status.is_fresh,
        status.freshness_reason
    );

    let started = std::time::Instant::now();
    let hits = codeintel::search(repo, "StoreQueryEngine", Some(2000));
    let elapsed = started.elapsed();
    assert!(
        hits.available,
        "search reported unavailable: {:?}",
        hits.reason
    );
    eprintln!(
        "search(StoreQueryEngine): {} hits of {} total in {:?}",
        hits.items.len(),
        hits.total,
        elapsed
    );
    assert!(
        !hits.items.is_empty(),
        "the real map contains this symbol; the query found nothing"
    );

    let impact = codeintel::impact(repo, "StoreQueryEngine", Some(2000));
    assert!(
        impact.available,
        "impact reported unavailable: {:?}",
        impact.reason
    );
    eprintln!("impact(StoreQueryEngine): {} edges", impact.items.len());

    let layered = codeintel::impact_layered(repo, "StoreQueryEngine", Some(2000));
    assert!(
        layered.available,
        "impact_layered reported unavailable: {:?}",
        layered.reason
    );
    assert!(
        layered.edges.available,
        "impact_layered edges reported unavailable: {:?}",
        layered.edges.reason
    );
    assert!(
        layered.blast_radius.layers.available,
        "impact_layered blast_radius layers reported unavailable: {:?}",
        layered.blast_radius.layers.reason
    );
    eprintln!(
        "impact_layered(StoreQueryEngine): {} edges, {} total_impacted",
        layered.edges.items.len(),
        layered.blast_radius.total_impacted
    );

    let affected = codeintel::affected_tests(
        repo,
        &["StoreQueryEngine".to_string()],
        Some(2000),
        codeintel::WalkBounds::default(),
    );
    assert!(
        affected.available,
        "affected_tests reported unavailable: {:?}",
        affected.reason
    );
    assert!(
        affected.tests.available,
        "affected_tests items reported unavailable: {:?}",
        affected.tests.reason
    );
    eprintln!(
        "affected_tests(StoreQueryEngine): {} tests (fail_closed={})",
        affected.tests.items.len(),
        affected.fail_closed
    );

    let suspects = codeintel::suspects(repo, "StoreQueryEngine", "HEAD~1", Some(3));
    assert!(
        suspects.response.available,
        "suspects reported unavailable: {:?}",
        suspects.response.reason
    );
    eprintln!(
        "suspects(StoreQueryEngine, HEAD~1): {} items",
        suspects.response.items.len()
    );
}

#[test]
fn a_repository_with_no_map_says_so_rather_than_answering_emptily() {
    // The distinction the `available` flag exists for: "no map here" must never
    // render as "this symbol has no callers".
    let dir = tempfile::tempdir().expect("tempdir");
    let repo = dir.path().to_str().expect("utf8");

    let status = codeintel::status(repo);
    assert!(!status.available);
    assert!(status.reason.is_some(), "an absent map must explain itself");

    let hits = codeintel::search(repo, "anything", Some(2000));
    assert!(
        !hits.available,
        "an absent map must not report a clean empty result"
    );
    assert!(hits.items.is_empty());
    assert!(hits.reason.is_some());

    // ...and querying must not have created a database as a side effect.
    assert!(
        !codeintel::devmap_db_path(repo).exists(),
        "a read created a store, which turns 'never indexed' into 'indexed and empty'"
    );
}
