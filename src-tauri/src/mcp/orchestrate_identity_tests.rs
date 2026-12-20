// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Which owner key `gitpulse-mcp` orchestrates as when it has no terminal
//! credentials: `mcp-<pid>`, or the Mavi thread key the host put in
//! `GITPULSE_ORCHESTRATE_CALLER`.

use crate::terminal::orchestrate::{ORCHESTRATE_CALLER_ENV, SESSION_TOKEN_ENV};
use crate::test_support::env::{bind_env, env_serial};

const THREAD: &str = "0f8e2b9a-1c3d-4e5f-8a6b-7c8d9e0f1a2b";

fn trusted_repo() -> (tempfile::TempDir, String) {
    let dir = tempfile::tempdir().expect("tempdir");
    crate::test_support::git_in(dir.path(), &["init", "-q"]);
    crate::test_support::trust_repo(dir.path());
    let repo = dir.path().canonicalize().expect("canonical");
    let repo = repo.to_string_lossy().into_owned();
    (dir, repo)
}

#[test]
fn a_mavi_agents_caller_variable_names_its_thread_as_the_external_owner() {
    let (_dir, repo) = trusted_repo();
    let serial = env_serial();
    let _env = bind_env(&serial)
        .remove(crate::terminal::TERMINAL_SESSION_ENV)
        .remove(crate::alerts::bridge::SESSION_ENV)
        .remove(SESSION_TOKEN_ENV)
        .set(ORCHESTRATE_CALLER_ENV, format!("ext-mavi-{THREAD}"));

    let (_, sid, tok, external) =
        super::resolve_orchestrate_context(&repo, None, None).expect("resolve");
    assert_eq!((sid, tok), (None, None));
    assert_eq!(
        external.as_deref(),
        Some(format!("ext-mavi-{THREAD}").as_str())
    );
}

#[test]
fn an_invalid_caller_variable_is_refused_not_replaced_by_mcp_pid() {
    let (_dir, repo) = trusted_repo();
    let serial = env_serial();
    for bad in ["ext-1234", "mcp-9", "ext-mavi-not-a-uuid", "someone-else"] {
        let _env = bind_env(&serial)
            .remove(crate::terminal::TERMINAL_SESSION_ENV)
            .remove(crate::alerts::bridge::SESSION_ENV)
            .remove(SESSION_TOKEN_ENV)
            .set(ORCHESTRATE_CALLER_ENV, bad);
        let err = super::resolve_orchestrate_context(&repo, None, None)
            .expect_err("an invalid caller variable must fail loudly");
        assert!(err.contains(ORCHESTRATE_CALLER_ENV), "{bad}: {err}");
    }
}

#[test]
fn terminal_credentials_outrank_the_caller_variable() {
    let (_dir, repo) = trusted_repo();
    let serial = env_serial();
    let _env = bind_env(&serial)
        .remove(crate::terminal::TERMINAL_SESSION_ENV)
        .remove(crate::alerts::bridge::SESSION_ENV)
        .remove(SESSION_TOKEN_ENV)
        .set(ORCHESTRATE_CALLER_ENV, format!("ext-mavi-{THREAD}"));

    let (_, sid, tok, external) =
        super::resolve_orchestrate_context(&repo, Some("term-1-abc".into()), Some("tok".into()))
            .expect("resolve");
    assert_eq!(sid.as_deref(), Some("term-1-abc"));
    assert_eq!(tok.as_deref(), Some("tok"));
    assert_eq!(external, None);
}

#[test]
fn without_the_variable_the_standalone_caller_is_still_mcp_pid() {
    let (_dir, repo) = trusted_repo();
    let serial = env_serial();
    let _env = bind_env(&serial)
        .remove(crate::terminal::TERMINAL_SESSION_ENV)
        .remove(crate::alerts::bridge::SESSION_ENV)
        .remove(SESSION_TOKEN_ENV)
        .remove(ORCHESTRATE_CALLER_ENV);
    let (_, _, _, external) =
        super::resolve_orchestrate_context(&repo, None, None).expect("resolve");
    assert_eq!(external, Some(format!("mcp-{}", std::process::id())));
}

/// The standalone caller key is read from the environment too, so it must be
/// read in the same locked read as the terminal credentials. Binders that
/// spin on an invalid key (as the "refused" test above does) must never be
/// observed by a resolution that runs while the variable is unbound.
///
/// A resolution can only race a binder that is queued on the environment lock
/// when it lets go, so the binders keep it busy; each yields after its turn so
/// the resolving thread gets the lock too. Without the yield and the time
/// bound, Windows CI ran this loop into its 600 s test timeout (run
/// 46832361744). The loop is bounded by time as well as count, and too few
/// resolutions is a failure that prints its numbers, never a pass that raced
/// nothing.
///
/// The floor is set by how often the bug shows, not by a runner's speed. With
/// the standalone key read outside the locked read (b06970974 reverted), 209
/// to 285 of 20000 resolutions read a binder's key on macOS, about 1 in 100,
/// so 1000 resolutions miss it with odds under 1 in 20000. A Windows runner
/// resolves about 30 a second under the binders (1747 in 60 s, run
/// 46944056764, where the old floor of 2000 failed a correct build), so the
/// budget gives it some 3500, three times the floor.
#[test]
fn the_standalone_caller_is_never_read_from_another_tests_binding() {
    const RESOLUTIONS: usize = 20_000;
    const AT_LEAST: usize = 1_000;
    const BUDGET: std::time::Duration = std::time::Duration::from_secs(120);
    let (_dir, repo) = trusted_repo();
    let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let binders: Vec<_> = (0..3)
        .map(|_| {
            let stop = std::sync::Arc::clone(&stop);
            std::thread::spawn(move || {
                while !stop.load(std::sync::atomic::Ordering::SeqCst) {
                    let serial = env_serial();
                    let _env = bind_env(&serial).set(ORCHESTRATE_CALLER_ENV, "ext-1234");
                    drop(_env);
                    drop(serial);
                    std::thread::yield_now();
                }
            })
        })
        .collect();
    let started = std::time::Instant::now();
    let mut resolved = 0usize;
    let mut refused = Vec::new();
    while resolved < RESOLUTIONS && started.elapsed() < BUDGET {
        if let Err(e) = super::resolve_orchestrate_context(&repo, None, None) {
            refused.push(e);
        }
        resolved += 1;
    }
    let elapsed = started.elapsed();
    stop.store(true, std::sync::atomic::Ordering::SeqCst);
    for b in binders {
        b.join().expect("binder thread");
    }
    eprintln!("{resolved} resolutions against 3 binders in {elapsed:?}");
    assert!(
        refused.is_empty(),
        "{} of {resolved} resolutions read another test's caller binding, first: {:?}",
        refused.len(),
        refused.first()
    );
    assert!(
        resolved >= AT_LEAST,
        "only {resolved} resolutions in {elapsed:?} (at least {AT_LEAST} are needed to have raced the binders)"
    );
}
