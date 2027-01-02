// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

mod common;

use rusqlite::Connection;
use std::path::Path;
use waylode_lib::workspace::importers::{
    active_imported_mcp_servers, apply_workspace_import, contains_unredacted_secret,
    imported_sessions_storage_paths, preview_workspace_imports_with_roots, saved_mcp_servers,
    saved_portable_settings, set_saved_mcp_server_enabled, BatchRepoImportItem, ImportSourceFilter,
    McpConflictPolicy, McpImportItem, SessionImportItem, SettingImportItem,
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
    // Opening the window scans `All`: these seven wait until they are picked.
    let asked = [
        "github_desktop",
        "sublime_merge",
        "tower",
        "fork",
        "conductor",
        "t3_code",
        "orca",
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
                enabled: false,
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
                enabled: false,
            },
        ],
        settings: vec![],
        sessions: vec![],
    })
    .unwrap();

    assert_eq!(first.validated_repositories.len(), 1);
    assert_eq!(first.missing_repositories.len(), 1);
    assert_eq!(first.imported_mcp_servers.len(), 1);
    assert_eq!(first.imported_mcp_servers[0].name, "waylode");
    assert!(!first.imported_mcp_servers[0].enabled);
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
                enabled: false,
            },
            McpImportItem {
                name: "waylode".to_owned(),
                target_name: Some("waylode-codex".to_owned()),
                command: "waylode-mcp".to_owned(),
                args: vec!["--read-only".to_owned()],
                source: "codex".to_owned(),
                on_conflict: McpConflictPolicy::Rename,
                enabled: false,
            },
        ],
        settings: vec![],
        sessions: vec![],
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
    assert!(!saved[0].enabled);
    assert_eq!(saved[1].name, "waylode-codex");

    // Opt-in MCP activation: nothing is active until explicitly enabled.
    assert!(active_imported_mcp_servers().is_empty());
    let enabled = set_saved_mcp_server_enabled("waylode", true).unwrap();
    assert!(enabled.iter().any(|s| s.name == "waylode" && s.enabled));
    let active = active_imported_mcp_servers();
    assert_eq!(active.len(), 1);
    assert_eq!(active[0].name, "waylode");
    let disabled = set_saved_mcp_server_enabled("waylode", false).unwrap();
    assert!(disabled.iter().any(|s| s.name == "waylode" && !s.enabled));
    assert!(active_imported_mcp_servers().is_empty());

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
            enabled: false,
        }],
        settings: vec![],
        sessions: vec![],
    });
    assert!(refused.is_err());
    assert_eq!(std::fs::read_to_string(&cfg_path).unwrap(), stored);
}

#[test]
fn orca_tower_fork_and_sublime_real_client_fixtures_preserve_group_identity_and_safety() {
    common::unmetered_spawns();
    let home = tempfile::tempdir().unwrap();
    let repos = tempfile::tempdir().unwrap();
    let repo_a = repos.path().join("alpha");
    let repo_b = repos.path().join("beta");
    let repo_orca = repos.path().join("orca-app");
    for r in [&repo_a, &repo_b, &repo_orca] {
        std::fs::create_dir_all(r).unwrap();
    }
    let q = |p: &Path| serde_json::to_string(&p.to_string_lossy()).unwrap();

    // Orca versioned profiles JSON with nested repos, MCP server (with secret), and portable settings
    let orca_profiles = home.path().join(".config/orca/profiles");
    std::fs::create_dir_all(&orca_profiles).unwrap();
    let orca_json = format!(
        r#"{{
  "schemaVersion": 2,
  "workspaces": [
    {{
      "name": "Agents",
      "repositories": [{{ "name": "OrcaApp", "path": {} }}]
    }}
  ],
  "mcpServers": {{
    "orca-helper": {{
      "command": "npx",
      "args": ["-y", "orca-mcp", "--token", "sk-proj-abcdefghijklmnopqrstuvwxyz123456"]
    }}
  }},
  "settings": {{
    "theme": "dark",
    "terminalFontSize": 14,
    "diffWordWrap": true,
    "sidebarSide": "right",
    "trustedFolders": ["/etc"]
  }}
}}"#,
        q(&repo_orca)
    );
    let orca_file = orca_profiles.join("default-v2.json");
    std::fs::write(&orca_file, &orca_json).unwrap();

    // Tower plist with two same-named nested folders ("Services") under different parents
    let tower_dir = home
        .path()
        .join("Library/Application Support/com.fournova.Tower3");
    std::fs::create_dir_all(&tower_dir).unwrap();
    let tower_plist = format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<plist version="1.0"><dict><key>children</key><array>
  <dict><key>name</key><string>Cloud</string><key>children</key><array>
    <dict><key>name</key><string>Services</string><key>children</key><array>
      <dict><key>name</key><string>Alpha</string><key>fileURL</key><string>{}</string></dict>
    </array></dict>
  </array></dict>
  <dict><key>name</key><string>Edge</string><key>children</key><array>
    <dict><key>name</key><string>Services</string><key>children</key><array>
      <dict><key>name</key><string>Beta</string><key>fileURL</key><string>{}</string></dict>
    </array></dict>
  </array></dict>
</array></dict></plist>"#,
        url::Url::from_file_path(&repo_a).unwrap().as_str(),
        url::Url::from_file_path(&repo_b).unwrap().as_str(),
    );
    std::fs::write(tower_dir.join("bookmarks-v2.plist"), &tower_plist).unwrap();

    // Sublime Merge session containing an invalid UTF-8 byte sequence in one path
    let smerge_dir = home.path().join(".config/sublime-merge/Local");
    std::fs::create_dir_all(&smerge_dir).unwrap();
    let mut bad_session = format!(
        r#"{{ "recent": [{{ "path": {} }}, {{ "path": ""#,
        q(&repo_a)
    )
    .into_bytes();
    bad_session.extend_from_slice(b"/tmp/bad-\xff-repo\" }] }");
    std::fs::write(smerge_dir.join("Session.sublime_session"), &bad_session).unwrap();

    // All does not scan Orca
    let all_preview = preview_workspace_imports_with_roots(
        Some(home.path()),
        None,
        ImportSourceFilter::All,
        None,
    )
    .unwrap();
    assert!(!all_preview.repositories.iter().any(|r| r.source == "orca"));

    // Picked Orca finds repo, redacted MCP, and portable settings (ignoring trustedFolders)
    let orca_preview = preview_workspace_imports_with_roots(
        Some(home.path()),
        None,
        ImportSourceFilter::Orca,
        None,
    )
    .unwrap();
    assert!(orca_preview.repositories.iter().any(|r| r.source == "orca"
        && r.name == "OrcaApp"
        && r.group.as_deref() == Some("Agents")));
    let orca_mcp = orca_preview
        .mcp_servers
        .iter()
        .find(|m| m.source == "orca" && m.name == "orca-helper")
        .expect("orca mcp");
    assert!(orca_mcp.redacted);
    assert!(!orca_mcp.args.iter().any(|a| contains_unredacted_secret(a)));
    assert!(orca_preview
        .settings
        .iter()
        .any(|s| s.target_key == "theme" && s.value == "dark"));
    assert!(orca_preview
        .settings
        .iter()
        .any(|s| s.target_key == "terminalFontSize" && s.value == 14));
    assert!(!orca_preview
        .settings
        .iter()
        .any(|s| s.target_key == "trustedFolders"));
    // Non-destructive proof
    assert_eq!(std::fs::read_to_string(&orca_file).unwrap(), orca_json);

    // Tower keeps two same-named nested folders ("Services") distinct by group_id
    let tower_preview = preview_workspace_imports_with_roots(
        Some(home.path()),
        None,
        ImportSourceFilter::Tower,
        None,
    )
    .unwrap();
    let alpha = tower_preview
        .repositories
        .iter()
        .find(|r| r.name == "Alpha")
        .expect("alpha");
    let beta = tower_preview
        .repositories
        .iter()
        .find(|r| r.name == "Beta")
        .expect("beta");
    assert_eq!(alpha.group.as_deref(), Some("Services"));
    assert_eq!(beta.group.as_deref(), Some("Services"));
    assert_ne!(alpha.group_id, beta.group_id);

    // Sublime Merge skips non-UTF-8 path with a warning
    let smerge_preview = preview_workspace_imports_with_roots(
        Some(home.path()),
        None,
        ImportSourceFilter::SublimeMerge,
        None,
    )
    .unwrap();
    assert!(smerge_preview.repositories.iter().any(|r| r.exists));
    assert!(!smerge_preview
        .repositories
        .iter()
        .any(|r| r.path.contains('\u{FFFD}')));
    assert!(smerge_preview
        .warnings
        .iter()
        .any(|w| w.contains("not valid text")));
}

#[test]
fn extracts_and_applies_portable_settings_and_redacted_readonly_sessions() {
    common::unmetered_spawns();
    let home = tempfile::tempdir().unwrap();
    let state_dir = tempfile::tempdir().unwrap();
    let cfg_path = state_dir.path().join("tools.json");

    // VS Code settings.json with portable + security keys
    let vscode_dir = home.path().join(".config/Code/User");
    std::fs::create_dir_all(&vscode_dir).unwrap();
    std::fs::write(
        vscode_dir.join("settings.json"),
        r#"{
  "workbench.colorTheme": "Default Light Modern",
  "terminal.integrated.fontSize": 15,
  "editor.tabSize": 2,
  "diffEditor.wordWrap": "on",
  "diffEditor.renderSideBySide": true,
  "workbench.sideBar.location": "right",
  "editor.fontFamily": "'JetBrains Mono', monospace",
  "security.workspace.trust.enabled": false
}"#,
    )
    .unwrap();

    // Claude Code JSONL session with a secret that must be redacted
    let claude_proj = home.path().join(".claude/projects/-tmp-demo");
    std::fs::create_dir_all(&claude_proj).unwrap();
    std::fs::write(
        claude_proj.join("session-123.jsonl"),
        concat!(
            r#"{"type":"user","cwd":"/tmp/demo","timestamp":"2026-12-20T10:00:00Z","message":{"content":"Debug auth token ghp_1234567890abcdefghijklmnopqrstuvwxyz"}}"#,
            "\n",
            r#"{"type":"assistant","cwd":"/tmp/demo","timestamp":"2026-12-20T10:01:00Z","message":{"content":[{"type":"text","text":"Rotated credential and fixed the parser."}]}}"#,
            "\n"
        ),
    )
    .unwrap();

    // T3 Code statev2.sqlite with threads & messages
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
            "CREATE TABLE projection_threads (thread_id TEXT PRIMARY KEY, project_id TEXT, title TEXT, updated_at TEXT, deleted_at TEXT)",
            [],
        )
        .unwrap();
        conn.execute(
            "CREATE TABLE projection_messages (message_id TEXT PRIMARY KEY, thread_id TEXT, role TEXT, content TEXT, created_at TEXT)",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO projection_projects VALUES ('p1', 'Demo', '/tmp/demo', NULL)",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO projection_threads VALUES ('th-1', 'p1', 'Refactor importer', '1700000000000', NULL)",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO projection_messages VALUES ('m1', 'th-1', 'user', 'Check sk-proj-abcdefghijklmnopqrstuvwxyz123456 handling', '1')",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO projection_messages VALUES ('m2', 'th-1', 'assistant', 'Secret redaction verified in transcript archive.', '2')",
            [],
        )
        .unwrap();
    }

    // Preview VS Code settings
    let vscode_preview = preview_workspace_imports_with_roots(
        Some(home.path()),
        None,
        ImportSourceFilter::Vscode,
        None,
    )
    .unwrap();
    assert!(vscode_preview
        .settings
        .iter()
        .any(|s| s.target_key == "theme" && s.value == "light"));
    assert!(vscode_preview
        .settings
        .iter()
        .any(|s| s.target_key == "terminalFontSize" && s.value == 15));
    assert!(vscode_preview
        .settings
        .iter()
        .any(|s| s.target_key == "tabWidth" && s.value == 2));
    assert!(vscode_preview
        .settings
        .iter()
        .any(|s| s.target_key == "diffLayout" && s.value == "split"));
    assert!(vscode_preview
        .settings
        .iter()
        .any(|s| s.target_key == "fontMono" && s.value == "'JetBrains Mono', monospace"));
    assert!(!vscode_preview
        .settings
        .iter()
        .any(|s| s.target_key.contains("trust")));

    // Preview Claude Code sessions
    let claude_preview = preview_workspace_imports_with_roots(
        Some(home.path()),
        None,
        ImportSourceFilter::ClaudeCode,
        None,
    )
    .unwrap();
    assert_eq!(claude_preview.sessions.len(), 1);
    let claude_sess = &claude_preview.sessions[0];
    assert_eq!(claude_sess.source, "claude_code");
    assert_eq!(claude_sess.turn_count, 1);
    assert!(claude_sess.redacted);
    assert!(!claude_sess
        .transcript_body
        .contains("1234567890abcdefghijklmnopqrstuvwxyz"));

    // Preview T3 Code sessions
    let t3_preview = preview_workspace_imports_with_roots(
        Some(home.path()),
        None,
        ImportSourceFilter::T3Code,
        None,
    )
    .unwrap();
    assert_eq!(t3_preview.sessions.len(), 1);
    let t3_sess = &t3_preview.sessions[0];
    assert_eq!(t3_sess.source, "t3_code");
    assert_eq!(t3_sess.title, "Refactor importer");
    assert!(t3_sess.redacted);
    assert!(!t3_sess
        .transcript_body
        .contains("abcdefghijklmnopqrstuvwxyz123456"));

    // Apply portable settings (including a disallowed security key) and archived sessions
    let serial = common::env::env_serial();
    let _env = common::env::bind_env(&serial).set("WAYLODE_TOOL_CONFIG", &cfg_path);

    // With the conversation index off, which is the default, a session is
    // archived and none of its text is indexed.
    let unindexed = apply_workspace_import(WorkspaceImportApplyRequest {
        repositories: vec![],
        mcp_servers: vec![],
        settings: vec![],
        sessions: vec![SessionImportItem {
            id: "not-indexed".to_owned(),
            source: "t3_code".to_owned(),
            title: "Not indexed".to_owned(),
            repo_path: None,
            updated_at_ms: 1,
            turn_count: 1,
            preview_excerpt: "redaction".to_owned(),
            transcript_body: "redaction".to_owned(),
        }],
    })
    .unwrap();
    assert_eq!(unindexed.imported_sessions.len(), 1);
    assert!(!imported_sessions_storage_paths().unwrap().1.exists());
    waylode_lib::tool_config::update(|cfg| {
        cfg.mavi_conversation_index = true;
        Ok(())
    })
    .unwrap();

    let receipt = apply_workspace_import(WorkspaceImportApplyRequest {
        repositories: vec![],
        mcp_servers: vec![],
        settings: vec![
            SettingImportItem {
                source: "vscode".to_owned(),
                source_key: "workbench.colorTheme".to_owned(),
                target_key: "theme".to_owned(),
                value: serde_json::json!("light"),
            },
            SettingImportItem {
                source: "vscode".to_owned(),
                source_key: "trustedFolders".to_owned(),
                target_key: "trustedFolders".to_owned(),
                value: serde_json::json!(["/tmp"]),
            },
        ],
        sessions: vec![
            SessionImportItem {
                id: claude_sess.id.clone(),
                source: claude_sess.source.clone(),
                title: claude_sess.title.clone(),
                repo_path: claude_sess.repo_path.clone(),
                updated_at_ms: claude_sess.updated_at_ms,
                turn_count: claude_sess.turn_count,
                preview_excerpt: claude_sess.preview_excerpt.clone(),
                transcript_body: claude_sess.transcript_body.clone(),
            },
            SessionImportItem {
                id: t3_sess.id.clone(),
                source: t3_sess.source.clone(),
                title: t3_sess.title.clone(),
                repo_path: t3_sess.repo_path.clone(),
                updated_at_ms: t3_sess.updated_at_ms,
                turn_count: t3_sess.turn_count,
                preview_excerpt: t3_sess.preview_excerpt.clone(),
                transcript_body: t3_sess.transcript_body.clone(),
            },
        ],
    })
    .unwrap();

    assert_eq!(receipt.imported_settings.len(), 1);
    assert_eq!(receipt.imported_settings[0].target_key, "theme");
    assert_eq!(receipt.failed_settings.len(), 1);
    assert_eq!(receipt.failed_settings[0].target_key, "trustedFolders");
    assert_eq!(
        saved_portable_settings().unwrap().get("theme"),
        Some(&serde_json::json!("light"))
    );
    assert!(!saved_portable_settings()
        .unwrap()
        .contains_key("trustedFolders"));

    assert_eq!(receipt.imported_sessions.len(), 2);
    assert!(receipt.failed_sessions.is_empty());

    // Verify archived session JSON is strictly read-only and non-resumable
    let archive_json: serde_json::Value = serde_json::from_str(
        &std::fs::read_to_string(&receipt.imported_sessions[0].archive_path).unwrap(),
    )
    .unwrap();
    assert_eq!(archive_json["read_only"], serde_json::json!(true));
    assert_eq!(archive_json["resumable"], serde_json::json!(false));

    // Verify searchable in Mavi's transcript FTS5 index
    let (_archive_dir, index_db) = imported_sessions_storage_paths().unwrap();
    let conn = Connection::open(&index_db).unwrap();
    let hits: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM mavi_transcript_fts WHERE mavi_transcript_fts MATCH 'redaction'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(hits, 1);

    // Re-importing the same session is skipped cleanly
    let dup = apply_workspace_import(WorkspaceImportApplyRequest {
        repositories: vec![],
        mcp_servers: vec![],
        settings: vec![SettingImportItem {
            source: "vscode".to_owned(),
            source_key: "workbench.colorTheme".to_owned(),
            target_key: "theme".to_owned(),
            value: serde_json::json!("light"),
        }],
        sessions: vec![SessionImportItem {
            id: t3_sess.id.clone(),
            source: t3_sess.source.clone(),
            title: t3_sess.title.clone(),
            repo_path: t3_sess.repo_path.clone(),
            updated_at_ms: t3_sess.updated_at_ms,
            turn_count: t3_sess.turn_count,
            preview_excerpt: t3_sess.preview_excerpt.clone(),
            transcript_body: t3_sess.transcript_body.clone(),
        }],
    })
    .unwrap();
    assert_eq!(dup.skipped_settings.len(), 1);
    assert_eq!(dup.skipped_sessions.len(), 1);
}
