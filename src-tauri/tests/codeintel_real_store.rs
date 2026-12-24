// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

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
            || reason.contains("built by an older version")
            || reason.contains("built by a newer version")
            || reason.contains("can be read only by a reader at schema")
    })
}

#[test]
fn answers_impact_from_the_real_map_in_process() {
    // A candidate schema can be tested against an isolated source checkout
    // without migrating the developer's live store and its installed readers.
    let selected_repo = std::env::var_os("GITPULSE_CODEINTEL_TEST_REPO");
    let sibling = real_repo();
    let repo = match (selected_repo.as_deref(), sibling.as_deref()) {
        (Some(path), _) => path.to_str().expect("test repository path must be UTF-8"),
        (None, Some(sibling)) => sibling,
        (None, None) => {
            eprintln!(
                "SKIPPED: no DevCouncil checkout beside this repository \
                 (set GITPULSE_CODEINTEL_TEST_REPO to a repository with a map)"
            );
            return;
        }
    };
    if !have_real_store(repo) {
        assert!(
            selected_repo.is_none(),
            "GITPULSE_CODEINTEL_TEST_REPO has no map: {repo}"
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
    // a stale index. A GITPULSE_CODEINTEL_TEST_REPO named by the caller is held
    // to the stricter rule: they asked for this map to be exercised.
    if !status.available && is_schema_mismatch(status.reason.as_deref()) {
        assert!(
            selected_repo.is_none(),
            "GITPULSE_CODEINTEL_TEST_REPO has a map this binary cannot read: {:?}",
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
