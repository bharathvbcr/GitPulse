// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

mod common;

use rusqlite::Connection;
use std::path::Path;
use waylode_lib::workspace::importers::{
    apply_workspace_import, contains_unredacted_secret, preview_workspace_imports_with_roots,
    saved_mcp_servers, BatchRepoImportItem, ImportSourceFilter, McpConflictPolicy, McpImportItem,
    WorkspaceImportApplyRequest,
};

#[test]
fn scans_the_added_clients_read_only_with_groups_and_redacted_mcps() {
    common::unmetered_spawns();
    let home = tempfile::tempdir().unwrap();
    let repos = tempfile::tempdir().unwrap();
    let repo_tower = repos.path().join("tower-repo");
    let repo_fork = repos.path().join("fork-repo");
    let repo_smerge = repos.path().join("smerge-repo");
    let repo_cond = repos.path().join("conductor-repo");
    let repo_t3 = repos.path().join("t3-repo");
    for r in [&repo_tower, &repo_fork, &repo_smerge, &repo_cond, &repo_t3] {
        std::fs::create_dir_all(r).unwrap();
    }
    let q = |p: &Path| serde_json::to_string(&p.to_string_lossy()).unwrap();

    // 1. Tower XML plist with nested folder group
    let tower_dir = home
        .path()
        .join("Library/Application Support/com.fournova.Tower3");
    std::fs::create_dir_all(&tower_dir).unwrap();
    let tower_plist = format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>children</key>
  <array>
    <dict>
      <key>name</key>
      <string>Platform</string>
      <key>children</key>
      <array>
        <dict>
          <key>name</key>
          <string>TowerApp</string>
          <key>fileURL</key>
          <string>{}</string>
        </dict>
      </array>
    </dict>
  </array>
</dict>
</plist>"#,
        url::Url::from_file_path(&repo_tower).unwrap().as_str()
    );
    let tower_file = tower_dir.join("bookmarks-v2.plist");
    std::fs::write(&tower_file, &tower_plist).unwrap();

    // 2. Fork repositories.json with group
    let fork_dir = home
        .path()
        .join("Library/Application Support/com.DanPristupov.Fork");
    std::fs::create_dir_all(&fork_dir).unwrap();
    let fork_json = format!(
        r#"{{ "repositories": [{{ "name": "Mobile", "children": [{{ "name": "ForkApp", "path": {} }}] }}] }}"#,
        q(&repo_fork)
    );
    let fork_file = fork_dir.join("repositories.json");
    std::fs::write(&fork_file, &fork_json).unwrap();

    // 3. Sublime Merge Session.sublime_session
    let smerge_dir = home.path().join(".config/sublime-merge/Local");
    std::fs::create_dir_all(&smerge_dir).unwrap();
    let smerge_json = format!(r#"{{ "recent": [{{ "path": {} }}] }}"#, q(&repo_smerge));
    std::fs::write(smerge_dir.join("Session.sublime_session"), &smerge_json).unwrap();

    // 4. GitHub Desktop is covered beside its reader, whose fixtures are private to the crate.

    // 5. Conductor SQLite DB with repo + MCP secret
    let cond_dir = home.path().join(".conductor");
    std::fs::create_dir_all(&cond_dir).unwrap();
    let cond_db = cond_dir.join("conductor.db");
    {
        let conn = Connection::open(&cond_db).unwrap();
        conn.execute(
            "CREATE TABLE repositories (path TEXT, name TEXT, workspace_name TEXT)",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO repositories VALUES (?1, 'CondRepo', 'Agents')",
            [repo_cond.to_string_lossy().as_ref()],
        )
        .unwrap();
        conn.execute(
            "CREATE TABLE mcp_servers (name TEXT, command TEXT, args TEXT)",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO mcp_servers VALUES ('cond-mcp', 'conductor-mcp', '[\"--token\", \"sk-proj-abcdefghijklmnopqrstuvwxyz123456\"]')",
            [],
        )
        .unwrap();
    }
    let cond_db_bytes = std::fs::read(&cond_db).unwrap();

    // 6. T3 Code: the table and names that pingdotgg/t3code creates
    let t3_dir = home.path().join(".t3/userdata");
    std::fs::create_dir_all(&t3_dir).unwrap();
    {
        let conn = Connection::open(t3_dir.join("statev2.sqlite")).unwrap();
        conn.execute(
            "CREATE TABLE projection_projects (project_id TEXT PRIMARY KEY, title TEXT NOT NULL, workspace_root TEXT NOT NULL, deleted_at TEXT)",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO projection_projects VALUES ('1', 'T3Repo', ?1, NULL), ('2', 'Removed', '/code/removed', '2026-01-01')",
            [repo_t3.to_string_lossy().as_ref()],
        )
        .unwrap();
    }

    let scan = |filter| {
        preview_workspace_imports_with_roots(Some(home.path()), None, filter, None).unwrap()
    };
    let mut preview = scan(ImportSourceFilter::All);
    // Opening the window scans `All`: these six wait until they are picked.
    let asked = [
        "github_desktop",
        "sublime_merge",
        "tower",
        "fork",
        "conductor",
        "t3_code",
    ];
    assert!(!preview
        .repositories
        .iter()
        .any(|r| asked.contains(&r.source.as_str())));
    assert!(!preview
        .detected_clients
        .iter()
        .any(|c| asked.contains(&c.id.as_str())));
    assert_eq!(preview.detected_clients.len(), 5);
    for source in asked {
        let picked = scan(ImportSourceFilter::parse(Some(source)).unwrap());
        assert_eq!(picked.detected_clients.len(), 1, "{source}");
        preview.repositories.extend(picked.repositories);
        preview.mcp_servers.extend(picked.mcp_servers);
        preview.warnings.extend(picked.warnings);
        preview.detected_clients.extend(picked.detected_clients);
    }

    assert!(preview.warnings.is_empty(), "{:?}", preview.warnings);
    assert!(preview.repositories.iter().any(|r| r.source == "tower"
        && r.name == "TowerApp"
        && r.group.as_deref() == Some("Platform")
        && r.exists));
    assert!(preview.repositories.iter().any(|r| r.source == "fork"
        && r.name == "ForkApp"
        && r.group.as_deref() == Some("Mobile")
        && r.exists));
    assert!(preview
        .repositories
        .iter()
        .any(|r| r.source == "sublime_merge" && r.exists));
    assert!(preview.repositories.iter().any(|r| r.source == "conductor"
        && r.name == "CondRepo"
        && r.group.as_deref() == Some("Agents")
        && r.exists));
    assert!(preview
        .repositories
        .iter()
        .any(|r| r.source == "t3_code" && r.name == "T3Repo" && r.exists));
    assert!(!preview.repositories.iter().any(|r| r.name == "Removed"));

    let cond_mcp = preview
        .mcp_servers
        .iter()
        .find(|m| m.source == "conductor" && m.name == "cond-mcp")
        .expect("conductor mcp");
    assert!(cond_mcp.redacted);
    assert!(!cond_mcp
        .args
        .iter()
        .any(|a| a.contains("abcdefghijklmnopqrstuvwxyz123456")));
    assert!(
        !cond_mcp.args.iter().any(|a| contains_unredacted_secret(a)),
        "redacted args must pass unredacted secret check: {:?}",
        cond_mcp.args
    );

    // Non-destructive proof: external files remained byte-identical
    assert_eq!(std::fs::read_to_string(&tower_file).unwrap(), tower_plist);
    assert_eq!(std::fs::read_to_string(&fork_file).unwrap(), fork_json);
    assert_eq!(std::fs::read(&cond_db).unwrap(), cond_db_bytes);
}

#[test]
fn degrades_gracefully_on_binary_plist_leveldb_malformed_and_oversized_files() {
    common::unmetered_spawns();
    let home = tempfile::tempdir().unwrap();

    let tower_dir = home
        .path()
        .join("Library/Application Support/com.fournova.Tower3");
    std::fs::create_dir_all(&tower_dir).unwrap();
    std::fs::write(tower_dir.join("bookmarks-v2.plist"), b"bplist00\x01\x02").unwrap();

    let ghd_ldb = home
        .path()
        .join(".config/GitHub Desktop/IndexedDB/file__0.indexeddb.leveldb");
    std::fs::create_dir_all(&ghd_ldb).unwrap();

    let fork_dir = home.path().join(".config/Fork");
    std::fs::create_dir_all(&fork_dir).unwrap();
    std::fs::write(fork_dir.join("repositories.json"), "{ invalid json").unwrap();

    let cond_dir = home.path().join(".conductor");
    std::fs::create_dir_all(&cond_dir).unwrap();
    std::fs::write(cond_dir.join("conductor.db"), b"not a sqlite file").unwrap();
    let big = vec![b' '; (4 * 1024 * 1024) + 64];
    std::fs::write(cond_dir.join("config.json"), &big).unwrap();

    let mut warnings = Vec::new();
    for source in ["all", "github_desktop", "tower", "fork", "conductor"] {
        let filter = ImportSourceFilter::parse(Some(source)).unwrap();
        let found =
            preview_workspace_imports_with_roots(Some(home.path()), None, filter, None).unwrap();
        warnings.extend(found.warnings);
    }

    assert!(warnings.iter().any(|w| w.contains("binary plist")));
    assert!(warnings
        .iter()
        .any(|w| w.contains("Could not read GitHub Desktop's repository list")));
    assert!(warnings.iter().any(|w| w.contains("Could not parse")));
    assert!(warnings.iter().any(|w| w.contains("import cap")));
    assert!(warnings.iter().any(|w| w.contains("SQLite")));
}

#[test]
fn apply_workspace_import_persists_mcps_skips_conflicts_and_refuses_raw_secrets() {
    common::unmetered_spawns();
    assert!(contains_unredacted_secret(
        "sk-proj-secret1234567890abcdefghij"
    ));
    assert!(!contains_unredacted_secret("waylode-mcp"));

    let dir = tempfile::tempdir().unwrap();
    let cfg_path = dir.path().join("tools.json");
    let repo_ok = dir.path().join("ok-repo");
    std::fs::create_dir_all(&repo_ok).unwrap();
    let repo_missing = dir.path().join("gone-repo");

    // Isolate tools.json to this test's tempdir
    let serial = common::env::env_serial();
    let _env = common::env::bind_env(&serial).set("WAYLODE_TOOL_CONFIG", &cfg_path);

    let first = apply_workspace_import(WorkspaceImportApplyRequest {
        repositories: vec![
            BatchRepoImportItem {
                path: repo_ok.to_string_lossy().into_owned(),
                name: Some("OkRepo".to_owned()),
                group: Some("Core".to_owned()),
                group_id: Some("/w/core".to_owned()),
            },
            BatchRepoImportItem {
                path: repo_missing.to_string_lossy().into_owned(),
                name: Some("Gone".to_owned()),
                group: None,
                group_id: None,
            },
        ],
        mcp_servers: vec![
            McpImportItem {
                name: "waylode".to_owned(),
                target_name: None,
                command: "waylode-mcp".to_owned(),
                args: vec!["--stdio".to_owned()],
                source: "cursor".to_owned(),
                on_conflict: McpConflictPolicy::Skip,
            },
            McpImportItem {
                name: "leaky".to_owned(),
                target_name: None,
                command: "node".to_owned(),
                args: vec![
                    "--api-key".to_owned(),
                    "sk-proj-secret1234567890abcdefghij".to_owned(),
                ],
                source: "codex".to_owned(),
                on_conflict: McpConflictPolicy::Skip,
            },
        ],
    })
    .unwrap();

    assert_eq!(first.validated_repositories.len(), 1);
    assert_eq!(first.missing_repositories.len(), 1);
    assert_eq!(first.imported_mcp_servers.len(), 1);
    assert_eq!(first.imported_mcp_servers[0].name, "waylode");
    assert_eq!(first.failed_mcp_servers.len(), 1);
    assert!(first.failed_mcp_servers[0].error.contains("raw credential"));

    // Second pass: duplicate defaults to Skip, explicit Rename succeeds
    let second = apply_workspace_import(WorkspaceImportApplyRequest {
        repositories: vec![],
        mcp_servers: vec![
            McpImportItem {
                name: "waylode".to_owned(),
                target_name: None,
                command: "hijack-cmd".to_owned(),
                args: vec![],
                source: "codex".to_owned(),
                on_conflict: McpConflictPolicy::Skip,
            },
            McpImportItem {
                name: "waylode".to_owned(),
                target_name: Some("waylode-codex".to_owned()),
                command: "waylode-mcp".to_owned(),
                args: vec!["--read-only".to_owned()],
                source: "codex".to_owned(),
                on_conflict: McpConflictPolicy::Rename,
            },
        ],
    })
    .unwrap();

    assert_eq!(second.skipped_mcp_servers.len(), 1);
    assert_eq!(second.skipped_mcp_servers[0].name, "waylode");
    assert_eq!(second.imported_mcp_servers.len(), 1);
    assert_eq!(second.imported_mcp_servers[0].name, "waylode-codex");

    let saved = saved_mcp_servers().unwrap();
    assert_eq!(saved.len(), 2);
    assert_eq!(saved[0].name, "waylode");
    assert_eq!(saved[0].command, "waylode-mcp");
    assert_eq!(saved[1].name, "waylode-codex");

    // A stored list this version cannot read is refused, and stays as it was.
    let mut stored: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&cfg_path).unwrap()).unwrap();
    stored["imported_mcp_servers"] = serde_json::json!({ "version": 2, "servers": ["kept"] });
    let stored = serde_json::to_string_pretty(&stored).unwrap();
    std::fs::write(&cfg_path, &stored).unwrap();
    let refused = apply_workspace_import(WorkspaceImportApplyRequest {
        repositories: vec![],
        mcp_servers: vec![McpImportItem {
            name: "another".to_owned(),
            target_name: None,
            command: "another-mcp".to_owned(),
            args: vec![],
            source: "codex".to_owned(),
            on_conflict: McpConflictPolicy::Skip,
        }],
    });
    assert!(refused.is_err());
    assert_eq!(std::fs::read_to_string(&cfg_path).unwrap(), stored);
}
