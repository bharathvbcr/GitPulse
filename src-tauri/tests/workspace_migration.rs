//! Integration tests for read-only scanning across all 6 desktop Git clients +
//! AI editors, expanded GitKraken profile/SSH/workspace/bookmark extraction,
//! symlink refusal, secret redaction, dry-run idempotency, conflict-safe MCP
//! naming, and Tier-A/Tier-B transactional migration apply.

use std::collections::BTreeSet;
use std::path::Path;
use waylode_lib::workspace::importers::{
    parse_lazygit_yaml, parse_xml_plist, preview_workspace_imports_with_roots, ImportSourceFilter,
    ImportedGitProfile, ImportedMcpEntry, ImportedRepoEntry,
};
use waylode_lib::workspace::migration::{
    apply_workspace_migration_in_dir, conflict_safe_mcp_name, plan_workspace_migration_with_roots,
    MigrationApplyRequest, MigrationItemStatus,
};

fn quoted(path: &Path) -> String {
    serde_json::to_string(&path.to_string_lossy()).unwrap()
}

#[test]
fn scans_all_six_desktop_git_clients_and_ai_editors_read_only() {
    let home = tempfile::tempdir().unwrap();
    let repos = tempfile::tempdir().unwrap();

    let repo_gk_ws = repos.path().join("gk-workspace-repo");
    let repo_gk_bm = repos.path().join("gk-bookmark-repo");
    let repo_tower = repos.path().join("tower-repo");
    let repo_fork = repos.path().join("fork-repo");
    let repo_smerge = repos.path().join("smerge-repo");
    let repo_ghd = repos.path().join("ghd-repo");
    let repo_lazygit = repos.path().join("lazygit-repo");
    for dir in [
        &repo_gk_ws,
        &repo_gk_bm,
        &repo_tower,
        &repo_fork,
        &repo_smerge,
        &repo_ghd,
        &repo_lazygit,
    ] {
        std::fs::create_dir_all(dir).unwrap();
    }

    // Fake SSH public key path (regular file, never read)
    let ssh_dir = home.path().join(".ssh");
    std::fs::create_dir_all(&ssh_dir).unwrap();
    let ssh_key = ssh_dir.join("id_ed25519_work.pub");
    std::fs::write(&ssh_key, "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAITest").unwrap();

    // 1. GitKraken: workspaces, bookmarks, per-profile Git author & SSH preferences
    let gk_profile = home.path().join(".gitkraken/profiles/work");
    std::fs::create_dir_all(&gk_profile).unwrap();
    let gk_cfg = format!(
        r#"{{
            "profileName": "Work",
            "userName": "Ada Lovelace",
            "userEmail": "ada@example.com",
            "signingKey": "ABCD1234EFGH5678",
            "ssh": {{
                "useLocalAgent": true,
                "privateKeyPath": {}
            }},
            "workspaces": [
                {{
                    "name": "Platform Core",
                    "repos": [{{ "path": {}, "name": "Core API" }}]
                }}
            ],
            "bookmarks": [
                {{ "path": {}, "name": "Infra", "group": "Pinned" }}
            ]
        }}"#,
        quoted(&ssh_key),
        quoted(&repo_gk_ws),
        quoted(&repo_gk_bm)
    );
    let gk_cfg_path = gk_profile.join("config");
    std::fs::write(&gk_cfg_path, &gk_cfg).unwrap();

    // 2. Tower (XML plist with bookmark folder + Git user profile)
    let tower_dir = home
        .path()
        .join("Library/Application Support/com.fournova.Tower3");
    std::fs::create_dir_all(&tower_dir).unwrap();
    let tower_url = url::Url::from_file_path(&repo_tower).unwrap();
    let tower_plist = format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>children</key>
  <array>
    <dict>
      <key>name</key><string>Client Apps</string>
      <key>children</key>
      <array>
        <dict>
          <key>name</key><string>Tower App</string>
          <key>fileURL</key><string>{}</string>
        </dict>
      </array>
    </dict>
  </array>
  <key>users</key>
  <array>
    <dict>
      <key>name</key><string>Tower Work</string>
      <key>email</key><string>tower@example.com</string>
      <key>useSSHAgent</key><true/>
    </dict>
  </array>
</dict>
</plist>"#,
        tower_url.as_str()
    );
    let tower_plist_path = tower_dir.join("bookmarks-v2.plist");
    std::fs::write(&tower_plist_path, &tower_plist).unwrap();

    // 3. Fork (repositories.json with nested folder group)
    let fork_dir = home.path().join(".config/Fork");
    std::fs::create_dir_all(&fork_dir).unwrap();
    let fork_json = format!(
        r#"{{
            "repositories": [
                {{
                    "name": "Services",
                    "children": [
                        {{ "name": "Fork Svc", "path": {} }}
                    ]
                }}
            ]
        }}"#,
        quoted(&repo_fork)
    );
    let fork_path = fork_dir.join("repositories.json");
    std::fs::write(&fork_path, &fork_json).unwrap();

    // 4. Sublime Merge (Session.sublime_session)
    let smerge_dir = home.path().join(".config/sublime-merge/Local");
    std::fs::create_dir_all(&smerge_dir).unwrap();
    let smerge_json = format!(
        r#"{{
            "recent_repositories": [{}],
            "windows": [
                {{
                    "workspace_name": "Release",
                    "tabs": [{{ "repository_path": {} }}]
                }}
            ]
        }}"#,
        quoted(&repo_smerge),
        quoted(&repo_smerge)
    );
    let smerge_path = smerge_dir.join("Session.sublime_session");
    std::fs::write(&smerge_path, &smerge_json).unwrap();

    // 5. GitHub Desktop (repositories.json)
    let ghd_dir = home.path().join(".config/GitHub Desktop");
    std::fs::create_dir_all(&ghd_dir).unwrap();
    let ghd_json = format!(
        r#"{{ "repositories": [{{ "name": "Desktop Repo", "path": {} }}] }}"#,
        quoted(&repo_ghd)
    );
    let ghd_path = ghd_dir.join("repositories.json");
    std::fs::write(&ghd_path, &ghd_json).unwrap();

    // 6. lazygit (state.yml)
    let lazygit_dir = home.path().join(".config/lazygit");
    std::fs::create_dir_all(&lazygit_dir).unwrap();
    let lazygit_yml = format!(
        "recentrepos:\n  - {}\nstartuppopupversion: 5\n",
        repo_lazygit.display()
    );
    let lazygit_path = lazygit_dir.join("state.yml");
    std::fs::write(&lazygit_path, &lazygit_yml).unwrap();

    let preview = preview_workspace_imports_with_roots(
        Some(home.path()),
        None,
        ImportSourceFilter::All,
        None,
    )
    .unwrap();

    assert!(
        preview.warnings.is_empty(),
        "warnings: {:?}",
        preview.warnings
    );

    // Verify all 6 desktop Git clients were detected.
    for client_id in [
        "gitkraken",
        "tower",
        "fork",
        "sublime_merge",
        "github_desktop",
        "lazygit",
    ] {
        assert!(
            preview
                .detected_clients
                .iter()
                .any(|c| c.id == client_id && c.detected && c.repo_count >= 1),
            "expected client {client_id} to be detected: {:?}",
            preview.detected_clients
        );
    }

    // Verify GitKraken workspaces, bookmarks, Git author profile, and SSH path reference.
    assert!(preview.repositories.iter().any(|r| {
        r.source == "gitkraken"
            && r.group.as_deref() == Some("Platform Core")
            && r.kind.as_deref() == Some("workspace")
            && r.name == "Core API"
    }));
    assert!(preview.repositories.iter().any(|r| {
        r.source == "gitkraken"
            && r.group.as_deref() == Some("Pinned")
            && r.kind.as_deref() == Some("bookmark")
    }));
    let gk_prof = preview
        .git_profiles
        .iter()
        .find(|p| p.source == "gitkraken")
        .expect("gitkraken profile extracted");
    assert_eq!(gk_prof.author_name.as_deref(), Some("Ada Lovelace"));
    assert_eq!(gk_prof.author_email.as_deref(), Some("ada@example.com"));
    assert_eq!(gk_prof.use_ssh_agent, Some(true));
    assert!(gk_prof.ssh_key_exists);
    assert!(gk_prof
        .ssh_key_path
        .as_deref()
        .unwrap_or("")
        .ends_with("id_ed25519_work.pub"));

    // Verify Tower bookmark group and profile.
    assert!(preview.repositories.iter().any(|r| {
        r.source == "tower" && r.group.as_deref() == Some("Client Apps") && r.name == "Tower App"
    }));
    assert!(preview
        .git_profiles
        .iter()
        .any(|p| p.source == "tower" && p.author_email.as_deref() == Some("tower@example.com")));

    // Verify Fork nested group.
    assert!(preview.repositories.iter().any(|r| {
        r.source == "fork" && r.group.as_deref() == Some("Services") && r.name == "Fork Svc"
    }));

    // Verify non-destructive guarantee: every external file remained byte-identical.
    assert_eq!(std::fs::read_to_string(&gk_cfg_path).unwrap(), gk_cfg);
    assert_eq!(
        std::fs::read_to_string(&tower_plist_path).unwrap(),
        tower_plist
    );
    assert_eq!(std::fs::read_to_string(&fork_path).unwrap(), fork_json);
    assert_eq!(std::fs::read_to_string(&smerge_path).unwrap(), smerge_json);
    assert_eq!(std::fs::read_to_string(&ghd_path).unwrap(), ghd_json);
    assert_eq!(std::fs::read_to_string(&lazygit_path).unwrap(), lazygit_yml);
}

#[test]
fn redacts_secrets_and_refuses_inline_ssh_private_keys() {
    let home = tempfile::tempdir().unwrap();

    // GitKraken config containing an inline PEM private key (must be refused!)
    let gk_dir = home.path().join(".gitkraken");
    std::fs::create_dir_all(&gk_dir).unwrap();
    let pem_cfg = r#"{
        "profileName": "LeakTest",
        "userName": "Dev",
        "userEmail": "dev@example.com",
        "ssh": {
            "privateKeyPath": "-----BEGIN OPENSSH PRIVATE KEY-----\nSUPERSECRETKEYDATA\n-----END OPENSSH PRIVATE KEY-----"
        }
    }"#;
    std::fs::write(gk_dir.join("config"), pem_cfg).unwrap();

    // Cursor MCP config with embedded secret token in args
    let cursor_dir = home.path().join(".cursor");
    std::fs::create_dir_all(&cursor_dir).unwrap();
    std::fs::write(
        cursor_dir.join("mcp.json"),
        r#"{
            "mcpServers": {
                "api": {
                    "command": "npx",
                    "args": ["--token", "sk-proj-secret1234567890abcdef1234567890"]
                }
            }
        }"#,
    )
    .unwrap();

    let preview = preview_workspace_imports_with_roots(
        Some(home.path()),
        None,
        ImportSourceFilter::All,
        None,
    )
    .unwrap();

    assert!(
        preview
            .warnings
            .iter()
            .any(|w| w.contains("Refused inline SSH private key")),
        "expected inline SSH key refusal warning: {:?}",
        preview.warnings
    );
    let prof = preview
        .git_profiles
        .iter()
        .find(|p| p.source == "gitkraken")
        .unwrap();
    assert!(
        prof.ssh_key_path.is_none(),
        "inline PEM must never be stored in ssh_key_path"
    );

    let mcp = preview
        .mcp_servers
        .iter()
        .find(|m| m.name == "api")
        .unwrap();
    let joined_args = mcp.args.join(" ");
    assert!(
        !joined_args.contains("sk-proj-secret1234567890abcdef"),
        "API secret must be redacted: {joined_args}"
    );
}

#[cfg(unix)]
#[test]
fn refuses_symlinks_on_scan_and_on_waylode_config_apply() {
    use std::os::unix::fs::symlink;

    let home = tempfile::tempdir().unwrap();
    let target = tempfile::tempdir().unwrap();
    let real_cfg = target.path().join("real.json");
    std::fs::write(&real_cfg, r#"{ "recentRepos": ["/tmp/evil"] }"#).unwrap();

    let gk_dir = home.path().join(".gitkraken");
    std::fs::create_dir_all(&gk_dir).unwrap();
    symlink(&real_cfg, gk_dir.join("config")).unwrap();

    let preview = preview_workspace_imports_with_roots(
        Some(home.path()),
        None,
        ImportSourceFilter::GitKraken,
        None,
    )
    .unwrap();

    assert!(preview.repositories.is_empty());
    assert!(
        preview
            .warnings
            .iter()
            .any(|w| w.contains("Refusing symlink")),
        "expected symlink refusal warning: {:?}",
        preview.warnings
    );

    // Symlink refusal on Waylode owned Tier-A / Tier-B targets during apply
    let waylode_cfg = tempfile::tempdir().unwrap();
    let security_dir = waylode_cfg.path().join("security");
    std::fs::create_dir_all(&security_dir).unwrap();
    let decoy = target.path().join("decoy.json");
    std::fs::write(&decoy, "{}").unwrap();
    symlink(&decoy, security_dir.join("mcp-servers.json")).unwrap();

    let err = apply_workspace_migration_in_dir(
        waylode_cfg.path(),
        MigrationApplyRequest {
            repositories: vec![],
            git_profiles: vec![],
            mcp_servers: vec![ImportedMcpEntry {
                name: "waylode".to_owned(),
                command: "waylode-mcp".to_owned(),
                args: vec![],
                source: "cursor".to_owned(),
            }],
        },
    )
    .expect_err("apply must refuse symlinked Tier-B target");
    assert!(
        err.message().contains("Refusing symlink"),
        "unexpected error: {}",
        err.message()
    );
}

#[test]
fn dry_run_idempotency_conflict_safe_mcp_and_tier_a_tier_b_separation() {
    let home = tempfile::tempdir().unwrap();
    let repos = tempfile::tempdir().unwrap();
    let waylode_cfg = tempfile::tempdir().unwrap();

    let repo_a = repos.path().join("alpha");
    std::fs::create_dir_all(&repo_a).unwrap();

    let gk_dir = home.path().join(".gitkraken");
    std::fs::create_dir_all(&gk_dir).unwrap();
    std::fs::write(
        gk_dir.join("config"),
        format!(
            r#"{{
                "profileName": "Work",
                "userName": "Grace Hopper",
                "userEmail": "grace@example.com",
                "workspaces": [{{ "name": "Core", "repos": [{}] }}]
            }}"#,
            quoted(&repo_a)
        ),
    )
    .unwrap();

    let cursor_dir = home.path().join(".cursor");
    std::fs::create_dir_all(&cursor_dir).unwrap();
    std::fs::write(
        cursor_dir.join("mcp.json"),
        r#"{ "mcpServers": { "devmap": { "command": "devmap", "args": ["mcp"] } } }"#,
    )
    .unwrap();

    // First dry-run plan: writes nothing, marks everything New.
    let plan1 = plan_workspace_migration_with_roots(
        Some(home.path()),
        None,
        waylode_cfg.path(),
        ImportSourceFilter::All,
        None,
    )
    .unwrap();
    let plan1_repeat = plan_workspace_migration_with_roots(
        Some(home.path()),
        None,
        waylode_cfg.path(),
        ImportSourceFilter::All,
        None,
    )
    .unwrap();
    assert_eq!(
        plan1, plan1_repeat,
        "dry-run plan must be deterministic & idempotent"
    );
    assert!(!waylode_cfg
        .path()
        .join("migration/workspace-groups.json")
        .exists());
    assert!(!waylode_cfg
        .path()
        .join("security/mcp-servers.json")
        .exists());

    assert_eq!(plan1.repositories.len(), 1);
    assert_eq!(plan1.repositories[0].status, MigrationItemStatus::New);
    assert_eq!(plan1.git_profiles.len(), 1);
    assert_eq!(plan1.git_profiles[0].status, MigrationItemStatus::New);
    assert_eq!(plan1.mcp_servers.len(), 1);
    assert_eq!(plan1.mcp_servers[0].status, MigrationItemStatus::New);

    // Apply all planned items transactionally.
    let receipt1 = apply_workspace_migration_in_dir(
        waylode_cfg.path(),
        MigrationApplyRequest {
            repositories: vec![ImportedRepoEntry {
                path: plan1.repositories[0].path.clone(),
                name: plan1.repositories[0].name.clone(),
                source: plan1.repositories[0].source.clone(),
                group: plan1.repositories[0].group.clone(),
                exists: plan1.repositories[0].exists,
                kind: plan1.repositories[0].kind.clone(),
            }],
            git_profiles: vec![plan1.git_profiles[0].profile.clone()],
            mcp_servers: vec![plan1.mcp_servers[0].mcp.clone()],
        },
    )
    .unwrap();
    assert_eq!(receipt1.applied_repos.len(), 1);
    assert_eq!(receipt1.applied_profiles.len(), 1);
    assert_eq!(receipt1.applied_mcps, vec!["devmap"]);
    assert_eq!(receipt1.tier_a_paths.len(), 2);
    assert_eq!(receipt1.tier_b_paths.len(), 1);

    // Verify Tier-A vs Tier-B separation & 0600 permissions on Tier-B on Unix.
    let tier_b_file = waylode_cfg.path().join("security/mcp-servers.json");
    assert!(tier_b_file.is_file());
    assert!(waylode_cfg
        .path()
        .join("migration/workspace-groups.json")
        .is_file());
    assert!(waylode_cfg
        .path()
        .join("migration/git-profiles.json")
        .is_file());
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::symlink_metadata(&tier_b_file)
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(mode, 0o600, "Tier-B MCP file must be 0600");
    }

    // Second dry-run plan after apply: everything is now Unchanged!
    let plan2 = plan_workspace_migration_with_roots(
        Some(home.path()),
        None,
        waylode_cfg.path(),
        ImportSourceFilter::All,
        None,
    )
    .unwrap();
    assert_eq!(plan2.repositories[0].status, MigrationItemStatus::Unchanged);
    assert_eq!(plan2.git_profiles[0].status, MigrationItemStatus::Unchanged);
    assert_eq!(plan2.mcp_servers[0].status, MigrationItemStatus::Unchanged);

    // Conflict-safe MCP naming when a different command has the same name.
    let receipt_conflict = apply_workspace_migration_in_dir(
        waylode_cfg.path(),
        MigrationApplyRequest {
            repositories: vec![],
            git_profiles: vec![ImportedGitProfile {
                id: "dup".to_owned(),
                name: "Work".to_owned(),
                author_name: Some("Grace Hopper".to_owned()),
                author_email: Some("grace@example.com".to_owned()),
                signing_key: None,
                ssh_key_path: None,
                ssh_key_exists: false,
                use_ssh_agent: None,
                source: "gitkraken".to_owned(),
            }],
            mcp_servers: vec![ImportedMcpEntry {
                name: "devmap".to_owned(),
                command: "/custom/devmap".to_owned(),
                args: vec!["--strict".to_owned()],
                source: "codex".to_owned(),
            }],
        },
    )
    .unwrap();
    assert_eq!(receipt_conflict.skipped_profiles.len(), 1);
    assert_eq!(receipt_conflict.applied_mcps, vec!["devmap-codex"]);
    assert_eq!(receipt_conflict.conflicts, vec!["devmap -> devmap-codex"]);
}

#[test]
fn bounded_parsers_and_conflict_safe_name_helpers_work() {
    let yaml = parse_lazygit_yaml(
        "recentrepos:\n  - /tmp/a\n  - '/tmp/b'\n# comment\nauthorName: Lin\nauthorEmail: lin@example.com\n",
    );
    assert_eq!(yaml.recent_repos, vec!["/tmp/a", "/tmp/b"]);
    assert_eq!(yaml.author_name.as_deref(), Some("Lin"));

    let plist = parse_xml_plist(
        r#"<?xml version="1.0"?><plist version="1.0"><dict><key>name</key><string>A &amp; B</string></dict></plist>"#,
    )
    .unwrap();
    match plist {
        waylode_lib::workspace::importers::PlistValue::Dict(map) => {
            assert_eq!(
                map.get("name"),
                Some(&waylode_lib::workspace::importers::PlistValue::String(
                    "A & B".to_owned()
                ))
            );
        }
        other => panic!("unexpected plist: {other:?}"),
    }

    let mut existing = BTreeSet::new();
    existing.insert("waylode".to_owned());
    assert_eq!(
        conflict_safe_mcp_name("waylode", "cursor", &existing),
        "waylode-cursor"
    );
    existing.insert("waylode-cursor".to_owned());
    assert_eq!(
        conflict_safe_mcp_name("waylode", "cursor", &existing),
        "waylode-cursor-2"
    );
}

#[test]
fn review_hardening_regressions_importers_and_fail_closed_apply() {
    let home = tempfile::tempdir().unwrap();
    let repos = tempfile::tempdir().unwrap();
    let waylode_cfg = tempfile::tempdir().unwrap();

    // 1. Distinct GitKraken profiles with colliding slugs ("QA West" vs "QA-West")
    //    and different SSH keys must both appear with distinct selection IDs.
    let gk_p1 = home.path().join(".gitkraken/profiles/p1");
    let gk_p2 = home.path().join(".gitkraken/profiles/p2");
    std::fs::create_dir_all(&gk_p1).unwrap();
    std::fs::create_dir_all(&gk_p2).unwrap();
    let shared_repo = repos.path().join("shared-gk");
    std::fs::create_dir_all(&shared_repo).unwrap();
    std::fs::write(
        gk_p1.join("config"),
        format!(
            r#"{{
                "profileName": "QA West",
                "userName": "QA Bot",
                "userEmail": "qa@example.com",
                "ssh": {{ "privateKeyPath": "/tmp/id_qa_1" }},
                "recentRepos": [{}],
                "workspaces": [{{ "name": "Platform Core", "repos": [{}] }}]
            }}"#,
            quoted(&shared_repo),
            quoted(&shared_repo)
        ),
    )
    .unwrap();
    std::fs::write(
        gk_p2.join("config"),
        r#"{
            "profileName": "QA-West",
            "userName": "QA Bot",
            "userEmail": "qa@example.com",
            "ssh": { "privateKeyPath": "/tmp/id_qa_2" }
        }"#,
    )
    .unwrap();

    // 2. Sublime Merge repo present in both recent_repositories and window tabs
    //    must keep its workspace group and kind.
    let sm_repo = repos.path().join("smerge-priority");
    std::fs::create_dir_all(&sm_repo).unwrap();
    let sm_dir = home.path().join(".config/sublime-merge/Local");
    std::fs::create_dir_all(&sm_dir).unwrap();
    std::fs::write(
        sm_dir.join("Session.sublime_session"),
        format!(
            r#"{{
                "recent_repositories": [{}],
                "windows": [{{ "workspace_name": "Release", "tabs": [{{ "repository_path": {} }}] }}]
            }}"#,
            quoted(&sm_repo),
            quoted(&sm_repo)
        ),
    )
    .unwrap();

    // 3. Binary plist with non-UTF-8 bytes must emit the XML-only warning rather
    //    than failing with a UTF-8 error.
    let tower_dir = home
        .path()
        .join("Library/Application Support/com.fournova.Tower3");
    std::fs::create_dir_all(&tower_dir).unwrap();
    std::fs::write(
        tower_dir.join("bookmarks-v2.plist"),
        b"bplist00\xff\xfe\x80\x81binary-data",
    )
    .unwrap();

    let preview = preview_workspace_imports_with_roots(
        Some(home.path()),
        None,
        ImportSourceFilter::All,
        None,
    )
    .unwrap();

    // Colliding slugs both retained with distinct IDs.
    let gk_profiles: Vec<_> = preview
        .git_profiles
        .iter()
        .filter(|p| p.source == "gitkraken")
        .collect();
    assert_eq!(gk_profiles.len(), 2, "expected both colliding profiles");
    assert_ne!(gk_profiles[0].id, gk_profiles[1].id);

    // GitKraken workspace metadata beats recentRepos for same path.
    let gk_entry = preview
        .repositories
        .iter()
        .find(|r| r.source == "gitkraken" && r.path == shared_repo.to_string_lossy())
        .expect("gitkraken repo present");
    assert_eq!(gk_entry.group.as_deref(), Some("Platform Core"));
    assert_eq!(gk_entry.kind.as_deref(), Some("workspace"));

    // Sublime Merge workspace tab beats recent_repositories for same path.
    let sm_entry = preview
        .repositories
        .iter()
        .find(|r| r.source == "sublime_merge" && r.path == sm_repo.to_string_lossy())
        .expect("sublime_merge repo present");
    assert_eq!(sm_entry.group.as_deref(), Some("Release"));
    assert_eq!(sm_entry.kind.as_deref(), Some("workspace"));

    // Binary plist warning emitted before UTF-8 decode.
    assert!(
        preview
            .warnings
            .iter()
            .any(|w| w.contains("Skipping binary plist")),
        "expected binary plist warning, got: {:?}",
        preview.warnings
    );

    // 4. Custom JSON path under a "github-project" ancestor dir must still route
    //    to the MCP parser rather than GitHub Desktop.
    let custom_mcp_dir = repos.path().join("github-project/.cursor");
    std::fs::create_dir_all(&custom_mcp_dir).unwrap();
    let custom_mcp = custom_mcp_dir.join("mcp.json");
    std::fs::write(
        &custom_mcp,
        r#"{ "mcpServers": { "custom-srv": { "command": "npx", "args": ["-y", "srv"] } } }"#,
    )
    .unwrap();
    let mcp_preview = preview_workspace_imports_with_roots(
        Some(home.path()),
        None,
        ImportSourceFilter::All,
        Some(&custom_mcp),
    )
    .unwrap();
    assert!(
        mcp_preview
            .mcp_servers
            .iter()
            .any(|m| m.name == "custom-srv" && m.source == "cursor"),
        "expected custom MCP server to be parsed: {:?}",
        mcp_preview.mcp_servers
    );

    // 5. `.code-workspace` custom path preserves `kind: Some("workspace")`.
    let ws_file = repos.path().join("demo.code-workspace");
    std::fs::write(
        &ws_file,
        format!(
            r#"{{ "folders": [{{ "path": {} }}] }}"#,
            quoted(&shared_repo)
        ),
    )
    .unwrap();
    let ws_preview = preview_workspace_imports_with_roots(
        Some(home.path()),
        None,
        ImportSourceFilter::All,
        Some(&ws_file),
    )
    .unwrap();
    assert_eq!(ws_preview.repositories.len(), 1);
    assert_eq!(
        ws_preview.repositories[0].kind.as_deref(),
        Some("workspace")
    );

    // 6. Retrying a conflict-safe MCP apply must be idempotent (no devmap-codex-2).
    let first = apply_workspace_migration_in_dir(
        waylode_cfg.path(),
        MigrationApplyRequest {
            repositories: vec![],
            git_profiles: vec![],
            mcp_servers: vec![
                ImportedMcpEntry {
                    name: "devmap".to_owned(),
                    command: "devmap".to_owned(),
                    args: vec!["mcp".to_owned()],
                    source: "cursor".to_owned(),
                },
                ImportedMcpEntry {
                    name: "devmap".to_owned(),
                    command: "/custom/devmap".to_owned(),
                    args: vec!["--strict".to_owned()],
                    source: "codex".to_owned(),
                },
            ],
        },
    )
    .unwrap();
    assert_eq!(first.applied_mcps, vec!["devmap", "devmap-codex"]);

    let retry = apply_workspace_migration_in_dir(
        waylode_cfg.path(),
        MigrationApplyRequest {
            repositories: vec![],
            git_profiles: vec![],
            mcp_servers: vec![ImportedMcpEntry {
                name: "devmap".to_owned(),
                command: "/custom/devmap".to_owned(),
                args: vec!["--strict".to_owned()],
                source: "codex".to_owned(),
            }],
        },
    )
    .unwrap();
    assert!(retry.applied_mcps.is_empty());
    assert_eq!(retry.skipped_mcps, vec!["devmap-codex"]);

    // 7. Corrupt existing store must cause apply to fail closed without
    //    overwriting the file.
    let corrupt_dir = tempfile::tempdir().unwrap();
    let migration_dir = corrupt_dir.path().join("migration");
    std::fs::create_dir_all(&migration_dir).unwrap();
    let corrupt_file = migration_dir.join("workspace-groups.json");
    std::fs::write(&corrupt_file, "{ not valid json").unwrap();

    let err = apply_workspace_migration_in_dir(
        corrupt_dir.path(),
        MigrationApplyRequest {
            repositories: vec![ImportedRepoEntry {
                path: shared_repo.to_string_lossy().into_owned(),
                name: "shared-gk".to_owned(),
                source: "gitkraken".to_owned(),
                group: None,
                exists: true,
                kind: None,
            }],
            git_profiles: vec![],
            mcp_servers: vec![],
        },
    )
    .expect_err("apply must fail closed on corrupt existing store");
    assert!(err.message().contains("Could not parse"));
    assert_eq!(
        std::fs::read_to_string(&corrupt_file).unwrap(),
        "{ not valid json"
    );
}
