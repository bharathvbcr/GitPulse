use super::repo::resolve_repos_batch_with;
use super::*;
use crate::ipc_error::IpcErrorKind;
use crate::procguard::LockedSpawn;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

fn init_git_repo() -> tempfile::TempDir {
    let dir = tempfile::TempDir::new().expect("tempdir");
    let status = std::process::Command::new("git")
        .args(["init", "-b", "main"])
        .current_dir(dir.path())
        .status_locked()
        .expect("git init");
    assert!(status.success());
    dir
}

#[test]
fn batch_resolve_empty_input_returns_empty_vec() {
    let outcomes = tauri::async_runtime::block_on(cmd_resolve_repos_batch(Vec::new()))
        .expect("empty batch succeeds");
    assert!(outcomes.is_empty());
}

#[test]
fn batch_resolve_preserves_order_and_trust_refusal_fidelity() {
    let valid_first = init_git_repo();
    let untrusted = init_git_repo();
    crate::test_support::name_a_program(untrusted.path());
    let missing_dir = tempfile::TempDir::new().expect("tempdir");
    let missing_path = missing_dir.path().join("does-not-exist");
    let valid_last = init_git_repo();

    let paths = vec![
        valid_first.path().to_string_lossy().into_owned(),
        untrusted.path().to_string_lossy().into_owned(),
        missing_path.to_string_lossy().into_owned(),
        valid_last.path().to_string_lossy().into_owned(),
    ];

    let outcomes = tauri::async_runtime::block_on(cmd_resolve_repos_batch(paths))
        .expect("batch command succeeds");
    assert_eq!(outcomes.len(), 4);

    let first = outcomes[0].as_ref().expect("first valid repo resolves");
    assert_eq!(
        std::path::Path::new(&first.path),
        valid_first.path().canonicalize().expect("canonical first")
    );

    let refused = outcomes[1].as_ref().expect_err("untrusted repo is refused");
    assert_eq!(refused.kind, IpcErrorKind::RepositoryTrustRequired);
    let wire = serde_json::to_value(&outcomes[1]).expect("serializes");
    assert_eq!(wire["Err"]["kind"], "repository_trust_required");

    let missing = outcomes[2].as_ref().expect_err("missing repo fails");
    assert_eq!(missing.kind, IpcErrorKind::Unclassified);

    let last = outcomes[3].as_ref().expect("last valid repo resolves");
    assert_eq!(
        std::path::Path::new(&last.path),
        valid_last.path().canonicalize().expect("canonical last")
    );
}

#[test]
fn batch_resolve_bounds_concurrent_workers_and_preserves_order() {
    let active = Arc::new(AtomicUsize::new(0));
    let peak = Arc::new(AtomicUsize::new(0));
    let limit = 4usize;
    let total = 32usize;
    let inputs: Vec<String> = (0..total).map(|i| format!("/repo/{i}")).collect();

    let active_clone = Arc::clone(&active);
    let peak_clone = Arc::clone(&peak);
    let outcomes = tauri::async_runtime::block_on(resolve_repos_batch_with(
        inputs.clone(),
        limit,
        move |path| {
            let current = active_clone.fetch_add(1, Ordering::SeqCst) + 1;
            peak_clone.fetch_max(current, Ordering::SeqCst);
            std::thread::sleep(Duration::from_millis(5));
            active_clone.fetch_sub(1, Ordering::SeqCst);
            if path.ends_with("/7") {
                return Err(CommandError::typed(
                    IpcErrorKind::RepositoryTrustRequired,
                    "REPOSITORY_TRUST_REQUIRED",
                ));
            }
            Ok(ResolvedRepo {
                path: path.to_string(),
                name: path.rsplit('/').next().unwrap_or("repo").to_string(),
                is_bare: false,
                common_dir: Some(format!("{path}/.git")),
            })
        },
    ))
    .expect("bounded batch resolves");

    assert_eq!(outcomes.len(), total);
    assert_eq!(active.load(Ordering::SeqCst), 0);
    let observed_peak = peak.load(Ordering::SeqCst);
    assert!(
        observed_peak <= limit,
        "peak concurrency {observed_peak} exceeded bound {limit}"
    );
    assert!(
        observed_peak > 1,
        "expected concurrent execution across workers, observed peak {observed_peak}"
    );

    for (i, outcome) in outcomes.iter().enumerate() {
        if i == 7 {
            let err = outcome.as_ref().expect_err("index 7 refused");
            assert_eq!(err.kind, IpcErrorKind::RepositoryTrustRequired);
        } else {
            let repo = outcome.as_ref().expect("valid index");
            assert_eq!(repo.path, inputs[i]);
        }
    }
}
