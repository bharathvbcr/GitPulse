mod common;

use std::fs;
use std::process::Command;
// Only the symlink test below, which is Unix-only, reads and writes through `io`.
#[cfg(unix)]
use waylode_lib::env_parity::io;
use waylode_lib::env_parity::{gitignore, parser};
use waylode_lib::procguard::LockedSpawn;

#[test]
fn dotenv_parser_preserves_comments_blank_lines_and_export() {
    common::unmetered_spawns();
    let input = "# App config\nexport PORT=8080\n\nSECRET_TOKEN=\"abc def\"\n# end\n";
    let parsed = parser::parse_dotenv(input);
    assert_eq!(parsed.len(), 2);
    assert_eq!(parsed[0].key, "PORT");
    assert_eq!(parsed[0].value, "8080");
    assert_eq!(parsed[1].key, "SECRET_TOKEN");
    assert_eq!(parsed[1].value, "abc def");

    let updated = parser::update_key_in_content(input, "PORT", "9090");
    assert_eq!(
        updated,
        "# App config\nexport PORT=9090\n\nSECRET_TOKEN=\"abc def\"\n# end\n"
    );

    let (synced, added) =
        parser::append_missing_keys(&updated, &["PORT".to_string(), "NEW_KEY".to_string()]);
    assert_eq!(added, vec!["NEW_KEY".to_string()]);
    assert!(synced.ends_with("NEW_KEY=\n"));
    assert!(synced.contains("# App config"));
    assert!(synced.contains("# end"));
}

#[test]
fn gitignore_verifier_classifies_tracked_ignored_and_unignored() {
    common::unmetered_spawns();
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();

    assert!(Command::new("git")
        .args(["init", "-q"])
        .current_dir(root)
        .status_locked()
        .unwrap()
        .success());

    fs::write(root.join(".gitignore"), ".env.local\n").unwrap();
    fs::write(root.join(".env.example"), "A=\nB=\n").unwrap();
    fs::write(root.join(".env.local"), "A=1\n").unwrap();
    fs::write(root.join(".env"), "A=1\n").unwrap();

    assert!(Command::new("git")
        .args(["add", ".gitignore", ".env.example"])
        .current_dir(root)
        .status_locked()
        .unwrap()
        .success());

    let statuses = gitignore::check_gitignore_statuses(
        root,
        &[
            ".env.example".to_string(),
            ".env.local".to_string(),
            ".env".to_string(),
        ],
    );

    assert_eq!(
        statuses.get(".env.example"),
        Some(&gitignore::GitignoreStatus::Tracked)
    );
    assert_eq!(
        statuses.get(".env.local"),
        Some(&gitignore::GitignoreStatus::Ignored)
    );
    assert_eq!(
        statuses.get(".env"),
        Some(&gitignore::GitignoreStatus::Unignored)
    );
}

#[cfg(unix)]
#[test]
fn io_refuses_symlinks_and_path_traversal_and_writes_atomically() {
    common::unmetered_spawns();
    use std::os::unix::fs::symlink;
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let outside = tmp.path().join("outside.env");
    fs::write(&outside, "TOP_SECRET=keep\n").unwrap();
    symlink(&outside, root.join(".env.symlink")).unwrap();

    assert!(io::read_env_file_safe(root, ".env.symlink").is_err());
    assert!(io::write_env_file_atomic(root, ".env.symlink", "TOP_SECRET=bad\n").is_err());
    assert!(io::resolve_contained_env_path(root, "../outside.env").is_err());
    assert_eq!(fs::read_to_string(&outside).unwrap(), "TOP_SECRET=keep\n");

    let env_path = root.join(".env");
    fs::write(&env_path, "# keep\nKEY=old\n").unwrap();
    let updated = parser::update_key_in_content("# keep\nKEY=old\n", "KEY", "new val");
    io::write_env_file_atomic(root, ".env", &updated).unwrap();
    assert_eq!(
        fs::read_to_string(&env_path).unwrap(),
        "# keep\nKEY=\"new val\"\n"
    );
}
