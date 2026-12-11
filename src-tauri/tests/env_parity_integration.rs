//! Integration tests for `waylode::env_parity` (runs in both headless and GUI builds).

use std::collections::HashMap;
use std::fs;
use std::process::Command;
use waylode_lib::env_parity::gitignore::GitIgnoreStatus;
use waylode_lib::env_parity::parser::DotenvDocument;
use waylode_lib::env_parity::{
    is_template_filename, resolve_safe_env_path, scan_env_parity,
    write_file_atomic_preserving_permissions, ParityStatus,
};

fn init_temp_git_repo() -> tempfile::TempDir {
    let dir = tempfile::tempdir().expect("tempdir");
    let root = dir.path();
    assert!(Command::new("git")
        .args(["init", "-q"])
        .current_dir(root)
        .status()
        .expect("git init")
        .success());
    for args in [
        ["config", "user.email", "test@example.com"],
        ["config", "user.name", "Test User"],
    ] {
        assert!(Command::new("git")
            .args(args)
            .current_dir(root)
            .status()
            .expect("git config")
            .success());
    }
    fs::write(root.join("README.md"), "# Repo\n").unwrap();
    assert!(Command::new("git")
        .args(["add", "README.md"])
        .current_dir(root)
        .status()
        .unwrap()
        .success());
    assert!(Command::new("git")
        .args(["commit", "-q", "-m", "initial commit"])
        .current_dir(root)
        .status()
        .unwrap()
        .success());
    dir
}

#[test]
fn dotenv_parser_preserves_comments_blank_lines_export_and_quoting() {
    let input = "# App settings\n\nexport DB_URL=\"postgres://user:pass@localhost/db\" # primary\nAPI_KEY='secret-1'\nPLAIN=hello\nEMPTY=\n";
    let mut doc = DotenvDocument::parse(input);
    assert_eq!(doc.serialize(), input);
    assert!(doc.malformed_lines().is_empty());
    assert_eq!(
        doc.get_value("DB_URL"),
        Some((3, "postgres://user:pass@localhost/db"))
    );
    assert_eq!(doc.get_value("API_KEY"), Some((4, "secret-1")));
    assert_eq!(doc.get_value("PLAIN"), Some((5, "hello")));
    assert_eq!(doc.get_value("EMPTY"), Some((6, "")));

    assert!(doc.upsert_value("API_KEY", "rotated-key"));
    assert!(doc.upsert_value("PLAIN", "hello world # literal"));
    let out = doc.serialize();
    assert!(out.starts_with(
        "# App settings\n\nexport DB_URL=\"postgres://user:pass@localhost/db\" # primary\n"
    ));
    assert!(out.contains("API_KEY='rotated-key'\n"));
    assert!(out.contains("PLAIN=\"hello world # literal\"\n"));
    assert!(out.contains("EMPTY=\n"));
}

#[test]
fn dotenv_append_missing_keys_preserves_existing_content() {
    let input = "# Header\n\nFOO=bar\n";
    let mut doc = DotenvDocument::parse(input);
    let added = doc.append_missing_keys(&[
        "FOO".to_string(),
        "BAR".to_string(),
        "BAZ".to_string(),
        "BAR".to_string(),
    ]);
    assert_eq!(added, vec!["BAR", "BAZ"]);
    assert_eq!(doc.serialize(), "# Header\n\nFOO=bar\nBAR=\nBAZ=\n");
}

#[test]
fn path_guard_rejects_traversal_non_dotenv_and_symlinks() {
    let dir = tempfile::tempdir().unwrap();
    fs::write(dir.path().join(".env"), "A=1\n").unwrap();
    fs::write(dir.path().join("README.md"), "hi\n").unwrap();

    assert!(resolve_safe_env_path(dir.path(), ".env").is_ok());
    assert!(resolve_safe_env_path(dir.path(), "../.env").is_err());
    assert!(resolve_safe_env_path(dir.path(), "/etc/passwd").is_err());
    assert!(resolve_safe_env_path(dir.path(), "README.md").is_err());

    #[cfg(unix)]
    {
        use std::os::unix::fs::symlink;
        let outside = tempfile::tempdir().unwrap();
        let outside_env = outside.path().join(".env");
        fs::write(&outside_env, "SECRET=outside\n").unwrap();
        symlink(&outside_env, dir.path().join(".env.link")).unwrap();
        let err = resolve_safe_env_path(dir.path(), ".env.link").unwrap_err();
        assert!(err.message().to_lowercase().contains("symlink"));
    }
}

#[test]
fn atomic_write_preserves_permissions_and_comments() {
    let dir = tempfile::tempdir().unwrap();
    let env_path = dir.path().join(".env");
    fs::write(&env_path, "# keep me\nKEY=old\n").unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&env_path, fs::Permissions::from_mode(0o600)).unwrap();
    }

    let mut doc = DotenvDocument::parse(&fs::read_to_string(&env_path).unwrap());
    doc.upsert_value("KEY", "new_val");
    write_file_atomic_preserving_permissions(&env_path, &doc.serialize()).unwrap();

    assert_eq!(
        fs::read_to_string(&env_path).unwrap(),
        "# keep me\nKEY=new_val\n"
    );
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = fs::metadata(&env_path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
    }
}

#[test]
fn scan_env_parity_across_main_and_linked_worktree_zero_plaintext() {
    let repo = init_temp_git_repo();
    let root = repo.path();
    let planted_main = "sk_live_MAIN_SECRET_DO_NOT_SERIALIZE_12345";
    let planted_wt = "sk_live_WORKTREE_SECRET_DO_NOT_SERIALIZE_67890";

    fs::write(root.join(".gitignore"), ".env\n").unwrap();
    fs::write(root.join(".env.example"), "API_KEY=\nDB_URL=\nPORT=\n").unwrap();
    fs::write(
        root.join(".env"),
        format!("API_KEY={planted_main}\nDB_URL=\nEXTRA_MAIN=extra_val\n"),
    )
    .unwrap();
    fs::write(root.join(".env.local"), "API_KEY=unignored_local_secret\n").unwrap();
    fs::write(root.join(".env.tracked"), "API_KEY=tracked_secret_value\n").unwrap();

    assert!(Command::new("git")
        .args(["add", ".gitignore", ".env.example", ".env.tracked"])
        .current_dir(root)
        .status()
        .unwrap()
        .success());
    assert!(Command::new("git")
        .args(["commit", "-q", "-m", "add env files"])
        .current_dir(root)
        .status()
        .unwrap()
        .success());

    // Create a linked worktree
    let wt_parent = tempfile::tempdir().unwrap();
    let wt_path = wt_parent.path().join("feature-wt");
    assert!(Command::new("git")
        .args([
            "worktree",
            "add",
            "-q",
            "-b",
            "feat/env-test",
            wt_path.to_str().unwrap(),
        ])
        .current_dir(root)
        .status()
        .unwrap()
        .success());
    fs::write(
        wt_path.join(".env"),
        format!("API_KEY={planted_wt}\nDB_URL=postgres://localhost/wt\nPORT=3001\n"),
    )
    .unwrap();

    let report = scan_env_parity(&root.to_string_lossy()).expect("scan_env_parity");
    let json = serde_json::to_string(&report).expect("serialize");

    // Zero plaintext invariant
    assert!(!json.contains(planted_main));
    assert!(!json.contains(planted_wt));
    assert!(!json.contains("extra_val"));
    assert!(!json.contains("unignored_local_secret"));
    assert!(!json.contains("tracked_secret_value"));
    assert!(!json.contains("postgres://localhost/wt"));

    assert_eq!(report.worktrees.len(), 2);

    let main_wt = report
        .worktrees
        .iter()
        .find(|w| w.is_main)
        .expect("main wt");
    assert_eq!(main_wt.template_file.as_deref(), Some(".env.example"));
    assert_eq!(main_wt.unignored_count, 1);
    assert_eq!(main_wt.tracked_count, 1);

    let main_files: HashMap<_, _> = main_wt
        .files
        .iter()
        .map(|f| (f.relative_path.as_str(), f))
        .collect();
    assert_eq!(
        main_files[".env"].gitignore_status,
        GitIgnoreStatus::Ignored
    );
    assert_eq!(main_files[".env"].matched_count, 1); // API_KEY
    assert_eq!(main_files[".env"].empty_count, 1); // DB_URL
    assert_eq!(main_files[".env"].missing_count, 1); // PORT
    assert_eq!(main_files[".env"].extra_count, 1); // EXTRA_MAIN
    assert_eq!(
        main_files[".env.local"].gitignore_status,
        GitIgnoreStatus::Unignored
    );
    assert_eq!(
        main_files[".env.tracked"].gitignore_status,
        GitIgnoreStatus::Tracked
    );

    let linked_wt = report
        .worktrees
        .iter()
        .find(|w| !w.is_main)
        .expect("linked wt");
    assert_eq!(linked_wt.branch.as_deref(), Some("feat/env-test"));
    let linked_env = linked_wt
        .files
        .iter()
        .find(|f| f.relative_path == ".env")
        .expect("linked .env");
    assert_eq!(linked_env.gitignore_status, GitIgnoreStatus::Ignored);
    assert_eq!(linked_env.matched_count, 3);
    assert_eq!(linked_env.missing_count, 0);
    assert_eq!(linked_env.empty_count, 0);
    assert_eq!(linked_env.extra_count, 0);
    assert!(linked_env
        .keys
        .iter()
        .all(|k| k.status == ParityStatus::Matched));

    assert!(is_template_filename(".env.example"));
    assert!(is_template_filename(".env.template"));
    assert!(!is_template_filename(".env.local"));
}
