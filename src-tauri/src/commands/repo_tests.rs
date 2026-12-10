use super::*;
use crate::ipc_error::IpcErrorKind;

fn init_inert_repo(dir: &std::path::Path) {
    std::fs::create_dir_all(dir.join(".git/objects")).unwrap();
    std::fs::create_dir_all(dir.join(".git/refs/heads")).unwrap();
    std::fs::write(dir.join(".git/HEAD"), "ref: refs/heads/main\n").unwrap();
    std::fs::write(
        dir.join(".git/config"),
        "[core]\n\trepositoryformatversion = 0\n\tfilemode = true\n\tbare = false\n",
    )
    .unwrap();
}

fn init_untrusted_repo(dir: &std::path::Path) {
    init_inert_repo(dir);
    std::fs::write(
        dir.join(".git/config"),
        "[core]\n\trepositoryformatversion = 0\n\tbare = false\n\tfsmonitor = /bin/true\n",
    )
    .unwrap();
}

#[test]
fn resolve_repos_batch_handles_empty_input() {
    assert!(resolve_repos_batch(Vec::new()).is_empty());
}

#[test]
fn resolve_repos_batch_preserves_order_and_isolates_trust_and_missing_errors() {
    let tmp = tempfile::tempdir().unwrap();
    let repo_a = tmp.path().join("alpha");
    let repo_b = tmp.path().join("beta");
    let untrusted = tmp.path().join("untrusted");
    let missing = tmp.path().join("missing");

    init_inert_repo(&repo_a);
    init_inert_repo(&repo_b);
    init_untrusted_repo(&untrusted);

    let inputs = vec![
        repo_a.to_string_lossy().into_owned(),
        untrusted.to_string_lossy().into_owned(),
        missing.to_string_lossy().into_owned(),
        repo_b.to_string_lossy().into_owned(),
    ];

    let results = tauri::async_runtime::block_on(cmd_resolve_repos_batch(inputs.clone())).unwrap();
    assert_eq!(results.len(), 4);
    assert_eq!(
        results.iter().map(|r| r.path.clone()).collect::<Vec<_>>(),
        inputs
    );

    // Alpha succeeded.
    assert!(results[0].error.is_none());
    let resolved_a = results[0].resolved.as_ref().expect("alpha resolved");
    assert_eq!(resolved_a.name, "alpha");
    assert!(!resolved_a.is_bare);

    // Untrusted returned a structured RepositoryTrustRequired error without failing the batch.
    assert!(results[1].resolved.is_none());
    let trust_err = results[1]
        .error
        .as_ref()
        .expect("untrusted repo should return error");
    assert_eq!(trust_err.kind, IpcErrorKind::RepositoryTrustRequired);

    // Missing path returned an unclassified error without failing beta.
    assert!(results[2].resolved.is_none());
    let missing_err = results[2]
        .error
        .as_ref()
        .expect("missing repo should return error");
    assert_eq!(missing_err.kind, IpcErrorKind::Unclassified);

    // Beta succeeded in its original slot.
    assert!(results[3].error.is_none());
    let resolved_b = results[3].resolved.as_ref().expect("beta resolved");
    assert_eq!(resolved_b.name, "beta");
    assert!(!resolved_b.is_bare);
}
