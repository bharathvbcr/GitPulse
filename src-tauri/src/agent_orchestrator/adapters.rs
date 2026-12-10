//! Unified `AgentAdapter` trait and concrete adapters for all 6 coding agent launchers:
//! Claude Code, Antigravity, Cursor, Codex, OpenCode, and Grok.

use super::types::*;
use super::OrchestratorEnv;
use crate::agent_connect::{
    apply_link, cap, claude_plugin_list, claude_plugin_server_from_list, cursor_has_devmap,
    devmap_integrate_args, devmap_integrate_server_spec, has_coinstalled_devmap, inspect_link,
    is_legacy_mcp_command, json_file_servers, json_servers_have_devmap, link_path,
    registration_for, remove_mcp_server_from_json, upsert_mcp_server_in_json, ConnectActionState,
    PluginServer, Registration, LEGACY_SERVER_NAME, SERVER_NAME,
};
use crate::devmap::{IntegrationHost, IntegrationPlan};
use std::path::{Path, PathBuf};

/// Claude Code marketplace + plugin identifiers for Waylode.
pub const CLAUDE_MARKETPLACE_SOURCE: &str = "bharathvbcr/GitPulse";
pub const CLAUDE_PLUGIN_ID: &str = "waylode@waylode";

/// Declarative reconciliation contract implemented by every supported coding agent.
pub trait AgentAdapter: Send + Sync {
    fn id(&self) -> AgentId;

    /// Inspect machine and optional repository state without mutating disk.
    fn detect(&self, env: &OrchestratorEnv) -> DetectedAgentState;

    /// Compute desired declarative target state from detected state and preferences.
    fn desired_state(
        &self,
        env: &OrchestratorEnv,
        detected: &DetectedAgentState,
        prefs: &AgentPreferences,
    ) -> DesiredAgentState;

    /// Build a previewable diff separating Global machine changes from Repository changes.
    fn diff(
        &self,
        env: &OrchestratorEnv,
        detected: &DetectedAgentState,
        desired: &DesiredAgentState,
    ) -> AgentDiff;

    /// Apply only the user-approved layers from `diff`.
    fn reconcile(
        &self,
        env: &OrchestratorEnv,
        diff: &AgentDiff,
        selected_layers: &[ReconciliationLayer],
    ) -> Vec<ReconcileOperationResult>;

    /// Re-detect and verify post-reconciliation health.
    fn verify(&self, env: &OrchestratorEnv, prefs: &AgentPreferences) -> AgentVerification {
        let detected = self.detect(env);
        let desired = self.desired_state(env, &detected, prefs);
        let diff = self.diff(env, &detected, &desired);
        let pending_global = diff.global_changes.iter().filter(|c| !c.blocked).count();
        let pending_repo = diff.repo_changes.iter().filter(|c| !c.blocked).count();
        let healthy = !matches!(diff.status, AgentRowStatus::Conflicted)
            && pending_global == 0
            && pending_repo == 0;
        let summary = if healthy {
            format!("{} verified healthy.", self.id().label())
        } else {
            format!(
                "{} still has {} global and {} repo pending change(s).",
                self.id().label(),
                pending_global,
                pending_repo
            )
        };
        AgentVerification {
            id: self.id(),
            healthy,
            summary,
        }
    }
}

/// Returns all 6 adapters in canonical Agent Setup Hub display order.
pub fn all_adapters() -> Vec<Box<dyn AgentAdapter>> {
    vec![
        Box::new(ClaudeAdapter),
        Box::new(AntigravityAdapter),
        Box::new(CursorAdapter),
        Box::new(CodexAdapter),
        Box::new(OpenCodeAdapter),
        Box::new(GrokAdapter),
    ]
}

/// Looks up one adapter by [`AgentId`].
pub fn adapter_for(id: AgentId) -> Box<dyn AgentAdapter> {
    match id {
        AgentId::Claude => Box::new(ClaudeAdapter),
        AgentId::Antigravity => Box::new(AntigravityAdapter),
        AgentId::Cursor => Box::new(CursorAdapter),
        AgentId::Codex => Box::new(CodexAdapter),
        AgentId::OpenCode => Box::new(OpenCodeAdapter),
        AgentId::Grok => Box::new(GrokAdapter),
    }
}

// ---------------------------------------------------------------------------
// Shared layer helpers (binaries + repo integration)
// ---------------------------------------------------------------------------

fn tilde_display(home: &Path, path: &Path) -> String {
    if let Ok(rel) = path.strip_prefix(home) {
        format!("~/{}", rel.to_string_lossy().replace('\\', "/"))
    } else {
        path.to_string_lossy().into_owned()
    }
}

fn plan_binary_links(env: &OrchestratorEnv, agent: AgentId) -> Vec<PlannedChange> {
    let mut changes = Vec::new();
    let pairs: [(&str, &Result<PathBuf, String>); 2] = [
        ("waylode-mcp", &env.connect.mcp),
        ("waylode-hook", &env.connect.hook),
    ];
    for (name, source_res) in pairs {
        let Ok(source) = source_res else {
            continue;
        };
        let dest = link_path(&env.connect.home, name);
        let (state, detail, commands) = inspect_link(&dest, source);
        match state {
            ConnectActionState::Done => {}
            ConnectActionState::Todo => changes.push(PlannedChange {
                id: format!("binaries:{}:{name}", agent.as_str()),
                layer: ReconciliationLayer::Binaries,
                scope: ChangeScope::Global,
                target: tilde_display(&env.connect.home, &dest),
                badge: "+ symlink".into(),
                detail,
                blocked: false,
                commands,
            }),
            ConnectActionState::Blocked => changes.push(PlannedChange {
                id: format!("binaries:{}:{name}", agent.as_str()),
                layer: ReconciliationLayer::Binaries,
                scope: ChangeScope::Global,
                target: tilde_display(&env.connect.home, &dest),
                badge: "blocked".into(),
                detail,
                blocked: true,
                commands,
            }),
        }
    }
    changes
}

fn reconcile_binary_links(
    env: &OrchestratorEnv,
    agent: AgentId,
    diff: &AgentDiff,
) -> Vec<ReconcileOperationResult> {
    let mut results = Vec::new();
    for change in diff
        .global_changes
        .iter()
        .filter(|c| c.layer == ReconciliationLayer::Binaries && !c.blocked)
    {
        let name = change.id.rsplit(':').next().unwrap_or("waylode-mcp");
        let source = if name == "waylode-mcp" {
            &env.connect.mcp
        } else {
            &env.connect.hook
        };
        let dest = link_path(&env.connect.home, name);
        let res = match source {
            Ok(src) => apply_link(&dest, src),
            Err(e) => Err(e.clone()),
        };
        results.push(match res {
            Ok(()) => ReconcileOperationResult {
                agent,
                layer: ReconciliationLayer::Binaries,
                id: change.id.clone(),
                ok: true,
                message: format!("Linked {name} into ~/.local/bin."),
            },
            Err(e) => ReconcileOperationResult {
                agent,
                layer: ReconciliationLayer::Binaries,
                id: change.id.clone(),
                ok: false,
                message: cap(&e),
            },
        });
    }
    results
}

fn repo_plan_to_changes_and_badge(
    agent: AgentId,
    plan: Option<&IntegrationPlan>,
) -> (Vec<PlannedChange>, Vec<String>, LayerBadge) {
    let Some(plan) = plan else {
        return (
            Vec::new(),
            Vec::new(),
            LayerBadge {
                status: LayerStatus::None,
                label: "No repo open".into(),
                toggleable: false,
                enabled: None,
                actionable: false,
                applicable: true,
            },
        );
    };
    if !plan.available {
        return (
            Vec::new(),
            Vec::new(),
            LayerBadge {
                status: LayerStatus::None,
                label: "Unavailable".into(),
                toggleable: false,
                enabled: None,
                actionable: false,
                applicable: true,
            },
        );
    }

    let mut repo_changes = Vec::new();
    let repo_root = Path::new(&plan.repo);
    for (idx, entry) in plan.entries.iter().enumerate() {
        if entry.outside_repo || !entry.changed {
            continue;
        }
        let rel = Path::new(&entry.path)
            .strip_prefix(repo_root)
            .map(|p| p.to_string_lossy().replace('\\', "/"))
            .unwrap_or_else(|_| entry.path.clone());
        let badge = match entry.disposition.as_str() {
            "created" => "+ added",
            "updated" => "~ updated",
            other if other.contains("create") || other.contains("add") => "+ added",
            _ => "~ updated",
        };
        repo_changes.push(PlannedChange {
            id: format!("repo:{}:{idx}", agent.as_str()),
            layer: ReconciliationLayer::Repo,
            scope: ChangeScope::Repo,
            target: rel,
            badge: badge.into(),
            detail: entry
                .note
                .clone()
                .unwrap_or_else(|| format!("{} ({})", entry.disposition, entry.path)),
            blocked: false,
            commands: Vec::new(),
        });
    }

    let count = repo_changes.len();
    let badge = if count == 0 {
        LayerBadge {
            status: LayerStatus::Ready,
            label: "Synced".into(),
            toggleable: false,
            enabled: None,
            actionable: false,
            applicable: true,
        }
    } else {
        LayerBadge {
            status: LayerStatus::NeedsSync,
            label: format!("{count} update{}", if count == 1 { "" } else { "s" }),
            toggleable: false,
            enabled: None,
            actionable: true,
            applicable: true,
        }
    };

    (repo_changes, plan.protected.clone(), badge)
}

fn reconcile_repo_host(
    env: &OrchestratorEnv,
    agent: AgentId,
    host: IntegrationHost,
) -> Vec<ReconcileOperationResult> {
    let Some(repo_path) = env.repo_path.as_deref() else {
        return Vec::new();
    };
    let outcome = (env.repo_apply)(repo_path, host);
    let ok = outcome.available && outcome.applied;
    let message = if ok {
        format!("Applied repository integration for {}.", agent.label())
    } else {
        outcome.reason.unwrap_or_else(|| {
            format!(
                "Could not apply repository integration for {}.",
                agent.label()
            )
        })
    };
    vec![ReconcileOperationResult {
        agent,
        layer: ReconciliationLayer::Repo,
        id: format!("repo:{}:apply", agent.as_str()),
        ok,
        message,
    }]
}

fn summarize_row_status(
    detected: bool,
    plugin: &LayerBadge,
    mcp: &LayerBadge,
    global_changes: &[PlannedChange],
    repo_changes: &[PlannedChange],
) -> AgentRowStatus {
    if matches!(plugin.status, LayerStatus::Conflicted)
        || matches!(mcp.status, LayerStatus::Conflicted)
    {
        return AgentRowStatus::Conflicted;
    }
    let has_actionable =
        global_changes.iter().any(|c| !c.blocked) || repo_changes.iter().any(|c| !c.blocked);
    if has_actionable {
        return AgentRowStatus::NeedsSync;
    }
    if !detected {
        return AgentRowStatus::NotDetected;
    }
    AgentRowStatus::Ready
}

// ---------------------------------------------------------------------------
// 1. Claude Code Adapter
// ---------------------------------------------------------------------------

pub struct ClaudeAdapter;

impl AgentAdapter for ClaudeAdapter {
    fn id(&self) -> AgentId {
        AgentId::Claude
    }

    fn detect(&self, env: &OrchestratorEnv) -> DetectedAgentState {
        let cli_program_path = (env.connect.find_tool)("claude");
        let mcp_str = env
            .connect
            .mcp
            .as_ref()
            .map(|p| p.to_string_lossy().into_owned())
            .unwrap_or_default();

        let mut plugin_installed = false;
        let mut plugin_id = None;
        let mut legacy_plugin_id = None;
        let mut mcp_registered = false;
        let mut mcp_current = false;
        let mut mcp_scope = None;
        let mut mcp_different_command = None;
        let mut legacy_mcp_present = false;
        let mut legacy_mcp_scope = None;
        let mut coinstalled_devmap = false;
        let mut notes = Vec::new();

        if let Some(program) = cli_program_path.as_deref() {
            let plugins = claude_plugin_list(program, env.connect.runner).ok();
            if let Some(ref list) = plugins {
                match claude_plugin_server_from_list(list) {
                    PluginServer::Provided(id) => {
                        plugin_installed = true;
                        plugin_id = Some(id);
                    }
                    PluginServer::Legacy {
                        id,
                        has_waylode_plugin,
                    } => {
                        plugin_installed = has_waylode_plugin;
                        if has_waylode_plugin {
                            plugin_id = Some(CLAUDE_PLUGIN_ID.into());
                        }
                        legacy_plugin_id = Some(id);
                    }
                    PluginServer::None => {}
                    PluginServer::Unknown(msg) => notes.push(msg),
                }
            }

            coinstalled_devmap = has_coinstalled_devmap(
                &env.connect,
                IntegrationHost::Claude,
                program,
                plugins.as_deref(),
            );

            match registration_for(
                IntegrationHost::Claude,
                SERVER_NAME,
                program,
                env.connect.runner,
                &mcp_str,
            ) {
                Registration::Absent => {}
                Registration::Current { scope } => {
                    mcp_registered = true;
                    mcp_current = true;
                    mcp_scope = scope.map(str::to_string);
                }
                Registration::Different { command, scope } => {
                    mcp_registered = true;
                    mcp_current = false;
                    mcp_scope = scope.map(str::to_string);
                    mcp_different_command = Some(command);
                }
                Registration::Unknown(msg) => notes.push(msg),
            }

            match registration_for(
                IntegrationHost::Claude,
                LEGACY_SERVER_NAME,
                program,
                env.connect.runner,
                &mcp_str,
            ) {
                Registration::Current { scope } => {
                    legacy_mcp_present = true;
                    legacy_mcp_scope = scope.map(str::to_string);
                }
                Registration::Different { command, scope } if is_legacy_mcp_command(&command) => {
                    legacy_mcp_present = true;
                    legacy_mcp_scope = scope.map(str::to_string);
                }
                _ => {}
            }
        }

        let repo_plan = env
            .repo_path
            .as_deref()
            .map(|repo| (env.repo_preview)(repo, IntegrationHost::Claude));

        DetectedAgentState {
            id: AgentId::Claude,
            cli_program_path,
            config_detected: env.connect.home.join(".claude.json").is_file()
                || env.connect.home.join(".claude").is_dir(),
            plugin_installed,
            plugin_id,
            legacy_plugin_id,
            plugin_marker_ok: true,
            plugin_foreign_dir: false,
            mcp_registered,
            mcp_current,
            mcp_scope,
            mcp_different_command,
            legacy_mcp_present,
            legacy_mcp_scope,
            has_coinstalled_devmap: coinstalled_devmap,
            devmap_dedup_needed: false,
            repo_plan,
            notes,
        }
    }

    fn desired_state(
        &self,
        _env: &OrchestratorEnv,
        detected: &DetectedAgentState,
        _prefs: &AgentPreferences,
    ) -> DesiredAgentState {
        let present = detected.cli_program_path.is_some();
        // Claude Code prefers the unified `waylode@waylode` plugin, which provides
        // both MCP tools and PreToolUse/PostToolUse hooks. Any bare `waylode` MCP
        // registration alongside the plugin is a duplicate that must be removed
        // atomically in the same reconciliation pass.
        DesiredAgentState {
            id: AgentId::Claude,
            want_binaries: present,
            prefer_plugin: true,
            plugin_enabled: present,
            want_bare_mcp: false,
            remove_bare_mcp_duplicate: present && detected.mcp_registered,
            remove_legacy: present
                && (detected.legacy_plugin_id.is_some() || detected.legacy_mcp_present),
            want_repo_integration: detected.repo_plan.is_some(),
        }
    }

    fn diff(
        &self,
        env: &OrchestratorEnv,
        detected: &DetectedAgentState,
        desired: &DesiredAgentState,
    ) -> AgentDiff {
        let mut global_changes = Vec::new();
        let present = detected.cli_program_path.is_some();

        if desired.want_binaries {
            global_changes.extend(plan_binary_links(env, AgentId::Claude));
        }

        // Plugin layer
        if desired.plugin_enabled && !detected.plugin_installed {
            global_changes.push(PlannedChange {
                id: "plugin:claude:install".into(),
                layer: ReconciliationLayer::Plugin,
                scope: ChangeScope::Global,
                target: format!("claude plugin install {CLAUDE_PLUGIN_ID}"),
                badge: "+ plugin".into(),
                detail: format!(
                    "Adds marketplace {CLAUDE_MARKETPLACE_SOURCE} and installs {CLAUDE_PLUGIN_ID} (MCP + hooks + skills)."
                ),
                blocked: false,
                commands: Vec::new(),
            });
        }
        if let Some(ref legacy_id) = detected.legacy_plugin_id {
            global_changes.push(PlannedChange {
                id: "plugin:claude:remove-legacy".into(),
                layer: ReconciliationLayer::Plugin,
                scope: ChangeScope::Global,
                target: format!("claude plugin uninstall {legacy_id}"),
                badge: "- legacy".into(),
                detail: format!("Removes legacy GitPulse plugin {legacy_id}."),
                blocked: false,
                commands: Vec::new(),
            });
        }

        // MCP layer (atomic duplicate removal when plugin is preferred)
        if desired.remove_bare_mcp_duplicate {
            let scope = detected.mcp_scope.as_deref().unwrap_or("user");
            global_changes.push(PlannedChange {
                id: "mcp:claude:remove-duplicate".into(),
                layer: ReconciliationLayer::Mcp,
                scope: ChangeScope::Global,
                target: format!("claude mcp remove {SERVER_NAME} -s {scope}"),
                badge: "- remove duplicate".into(),
                detail: "Removes bare `waylode` MCP entry so the Claude Code plugin is the single server provider.".into(),
                blocked: false,
                commands: Vec::new(),
            });
        }
        if detected.legacy_mcp_present {
            let scope = detected.legacy_mcp_scope.as_deref().unwrap_or("user");
            global_changes.push(PlannedChange {
                id: "mcp:claude:remove-legacy".into(),
                layer: ReconciliationLayer::Mcp,
                scope: ChangeScope::Global,
                target: format!("claude mcp remove {LEGACY_SERVER_NAME} -s {scope}"),
                badge: "- legacy".into(),
                detail: "Removes legacy `gitpulse` MCP registration.".into(),
                blocked: false,
                commands: Vec::new(),
            });
        }

        let (repo_changes, protected_files, repo_badge) =
            repo_plan_to_changes_and_badge(AgentId::Claude, detected.repo_plan.as_ref());

        let plugin_badge = if !present {
            LayerBadge {
                status: LayerStatus::None,
                label: "CLI not found".into(),
                toggleable: false,
                enabled: None,
                actionable: false,
                applicable: true,
            }
        } else if detected.plugin_installed && detected.legacy_plugin_id.is_none() {
            LayerBadge {
                status: LayerStatus::Ready,
                label: detected
                    .plugin_id
                    .clone()
                    .unwrap_or_else(|| CLAUDE_PLUGIN_ID.into()),
                toggleable: false,
                enabled: Some(true),
                actionable: false,
                applicable: true,
            }
        } else {
            LayerBadge {
                status: LayerStatus::NeedsSync,
                label: format!("Install {CLAUDE_PLUGIN_ID}"),
                toggleable: false,
                enabled: Some(false),
                actionable: true,
                applicable: true,
            }
        };

        let mcp_badge = if !present {
            LayerBadge::none()
        } else if desired.remove_bare_mcp_duplicate || detected.legacy_mcp_present {
            LayerBadge {
                status: LayerStatus::Conflicted,
                label: "Remove duplicate".into(),
                toggleable: false,
                enabled: None,
                actionable: true,
                applicable: true,
            }
        } else {
            LayerBadge {
                status: LayerStatus::Ready,
                label: "Plugin-managed".into(),
                toggleable: false,
                enabled: None,
                actionable: false,
                applicable: true,
            }
        };

        let hooks_badge = LayerBadge {
            status: if present {
                LayerStatus::Ready
            } else {
                LayerStatus::None
            },
            label: if present {
                "Ready".into()
            } else {
                "None".into()
            },
            toggleable: false,
            enabled: None,
            actionable: false,
            applicable: true,
        };

        let status = summarize_row_status(
            present || detected.config_detected,
            &plugin_badge,
            &mcp_badge,
            &global_changes,
            &repo_changes,
        );

        AgentDiff {
            id: AgentId::Claude,
            detected: detected.clone(),
            desired: desired.clone(),
            global_changes,
            repo_changes,
            protected_files,
            notes: detected.notes.clone(),
            plugin: plugin_badge,
            mcp: mcp_badge,
            hooks: hooks_badge,
            repo: repo_badge,
            status,
        }
    }

    fn reconcile(
        &self,
        env: &OrchestratorEnv,
        diff: &AgentDiff,
        selected_layers: &[ReconciliationLayer],
    ) -> Vec<ReconcileOperationResult> {
        let mut results = Vec::new();
        if selected_layers.contains(&ReconciliationLayer::Binaries) {
            results.extend(reconcile_binary_links(env, AgentId::Claude, diff));
        }

        let program = diff.detected.cli_program_path.as_deref();
        if selected_layers.contains(&ReconciliationLayer::Plugin) {
            if let Some(prog) = program {
                if !diff.detected.plugin_installed && diff.desired.plugin_enabled {
                    let add_mp = env.connect.runner.run(
                        prog,
                        &[
                            "plugin".into(),
                            "marketplace".into(),
                            "add".into(),
                            CLAUDE_MARKETPLACE_SOURCE.into(),
                        ],
                    );
                    let install = match add_mp {
                        Ok(_) => env.connect.runner.run(
                            prog,
                            &["plugin".into(), "install".into(), CLAUDE_PLUGIN_ID.into()],
                        ),
                        Err(e) => Err(e),
                    };
                    results.push(match install {
                        Ok(run) if run.success => ReconcileOperationResult {
                            agent: AgentId::Claude,
                            layer: ReconciliationLayer::Plugin,
                            id: "plugin:claude:install".into(),
                            ok: true,
                            message: format!("Installed {CLAUDE_PLUGIN_ID}."),
                        },
                        Ok(run) => ReconcileOperationResult {
                            agent: AgentId::Claude,
                            layer: ReconciliationLayer::Plugin,
                            id: "plugin:claude:install".into(),
                            ok: false,
                            message: cap(&run.output),
                        },
                        Err(e) => ReconcileOperationResult {
                            agent: AgentId::Claude,
                            layer: ReconciliationLayer::Plugin,
                            id: "plugin:claude:install".into(),
                            ok: false,
                            message: cap(&e),
                        },
                    });
                }
                if let Some(ref legacy_id) = diff.detected.legacy_plugin_id {
                    let run = env.connect.runner.run(
                        prog,
                        &["plugin".into(), "uninstall".into(), legacy_id.clone()],
                    );
                    results.push(match run {
                        Ok(r) if r.success => ReconcileOperationResult {
                            agent: AgentId::Claude,
                            layer: ReconciliationLayer::Plugin,
                            id: "plugin:claude:remove-legacy".into(),
                            ok: true,
                            message: format!("Removed legacy plugin {legacy_id}."),
                        },
                        Ok(r) => ReconcileOperationResult {
                            agent: AgentId::Claude,
                            layer: ReconciliationLayer::Plugin,
                            id: "plugin:claude:remove-legacy".into(),
                            ok: false,
                            message: cap(&r.output),
                        },
                        Err(e) => ReconcileOperationResult {
                            agent: AgentId::Claude,
                            layer: ReconciliationLayer::Plugin,
                            id: "plugin:claude:remove-legacy".into(),
                            ok: false,
                            message: cap(&e),
                        },
                    });
                }
            }
        }

        if selected_layers.contains(&ReconciliationLayer::Mcp) {
            if let Some(prog) = program {
                if diff.desired.remove_bare_mcp_duplicate {
                    let scope = diff.detected.mcp_scope.as_deref().unwrap_or("user");
                    let run = env.connect.runner.run(
                        prog,
                        &[
                            "mcp".into(),
                            "remove".into(),
                            SERVER_NAME.into(),
                            "-s".into(),
                            scope.into(),
                        ],
                    );
                    results.push(match run {
                        Ok(r) if r.success => ReconcileOperationResult {
                            agent: AgentId::Claude,
                            layer: ReconciliationLayer::Mcp,
                            id: "mcp:claude:remove-duplicate".into(),
                            ok: true,
                            message: "Removed duplicate bare `waylode` MCP registration.".into(),
                        },
                        Ok(r) => ReconcileOperationResult {
                            agent: AgentId::Claude,
                            layer: ReconciliationLayer::Mcp,
                            id: "mcp:claude:remove-duplicate".into(),
                            ok: false,
                            message: cap(&r.output),
                        },
                        Err(e) => ReconcileOperationResult {
                            agent: AgentId::Claude,
                            layer: ReconciliationLayer::Mcp,
                            id: "mcp:claude:remove-duplicate".into(),
                            ok: false,
                            message: cap(&e),
                        },
                    });
                }
                if diff.detected.legacy_mcp_present {
                    let scope = diff.detected.legacy_mcp_scope.as_deref().unwrap_or("user");
                    let run = env.connect.runner.run(
                        prog,
                        &[
                            "mcp".into(),
                            "remove".into(),
                            LEGACY_SERVER_NAME.into(),
                            "-s".into(),
                            scope.into(),
                        ],
                    );
                    results.push(match run {
                        Ok(r) if r.success => ReconcileOperationResult {
                            agent: AgentId::Claude,
                            layer: ReconciliationLayer::Mcp,
                            id: "mcp:claude:remove-legacy".into(),
                            ok: true,
                            message: "Removed legacy `gitpulse` MCP registration.".into(),
                        },
                        Ok(r) => ReconcileOperationResult {
                            agent: AgentId::Claude,
                            layer: ReconciliationLayer::Mcp,
                            id: "mcp:claude:remove-legacy".into(),
                            ok: false,
                            message: cap(&r.output),
                        },
                        Err(e) => ReconcileOperationResult {
                            agent: AgentId::Claude,
                            layer: ReconciliationLayer::Mcp,
                            id: "mcp:claude:remove-legacy".into(),
                            ok: false,
                            message: cap(&e),
                        },
                    });
                }
            }
        }

        if selected_layers.contains(&ReconciliationLayer::Repo) {
            results.extend(reconcile_repo_host(
                env,
                AgentId::Claude,
                IntegrationHost::Claude,
            ));
        }
        results
    }
}

// ---------------------------------------------------------------------------
// 2. Antigravity Adapter
// ---------------------------------------------------------------------------

pub struct AntigravityAdapter;

impl AntigravityAdapter {
    fn resolve_cfg(env: &OrchestratorEnv) -> Result<PathBuf, String> {
        crate::workbench::agy_plugin::resolve_antigravity_config_dir(
            Some(&env.connect.home),
            env.connect.antigravity_home.as_deref(),
        )
    }
}

impl AgentAdapter for AntigravityAdapter {
    fn id(&self) -> AgentId {
        AgentId::Antigravity
    }

    fn detect(&self, env: &OrchestratorEnv) -> DetectedAgentState {
        let cli_program_path = (env.connect.find_tool)("agy");
        let cfg_res = Self::resolve_cfg(env);
        let mut config_detected = false;
        let mut plugin_installed = false;
        let mut plugin_marker_ok = false;
        let mut plugin_foreign_dir = false;
        let mut legacy_plugin_id = None;
        let mut mcp_registered = false;
        let mut mcp_current = false;
        let mut legacy_mcp_present = false;
        let mut has_devmap = false;
        let mut notes = Vec::new();

        if let Ok(ref cfg) = cfg_res {
            config_detected = cfg.exists() || cfg.parent().is_some_and(|p| p.exists());
            let plugin_dir = cfg.join("plugins").join("waylode");
            if let Ok(meta) = std::fs::symlink_metadata(&plugin_dir) {
                if meta.file_type().is_symlink() {
                    plugin_foreign_dir = true;
                    notes.push(format!(
                        "{} is a symlink and will not be overwritten.",
                        plugin_dir.display()
                    ));
                } else if meta.is_dir() {
                    let marker = plugin_dir.join(crate::workbench::agy_plugin::PRODUCER_MARKER);
                    if marker.is_file() {
                        plugin_marker_ok = true;
                        plugin_installed = plugin_dir.join("plugin.json").is_file();
                    } else {
                        plugin_foreign_dir = true;
                        notes.push(format!(
                            "{} lacks .waylode-managed marker and will not be overwritten.",
                            plugin_dir.display()
                        ));
                    }
                }
            }
            let legacy_dir = cfg.join("plugins").join("gitpulse");
            if legacy_dir
                .join(crate::workbench::agy_plugin::LEGACY_PRODUCER_MARKER)
                .is_file()
            {
                legacy_plugin_id = Some("gitpulse".into());
            }

            let mcp_config = cfg.join("mcp_config.json");
            if let Some(servers) = json_file_servers(&mcp_config) {
                if servers.contains_key(SERVER_NAME) {
                    mcp_registered = true;
                    mcp_current = true;
                }
                if servers.contains_key(LEGACY_SERVER_NAME) {
                    legacy_mcp_present = true;
                }
                has_devmap = json_servers_have_devmap(&servers);
            }
        } else if let Err(err) = cfg_res {
            notes.push(err);
        }

        let repo_plan = env
            .repo_path
            .as_deref()
            .map(|repo| (env.repo_preview)(repo, IntegrationHost::Antigravity));

        DetectedAgentState {
            id: AgentId::Antigravity,
            cli_program_path,
            config_detected,
            plugin_installed,
            plugin_id: plugin_installed.then(|| "waylode".into()),
            legacy_plugin_id,
            plugin_marker_ok,
            plugin_foreign_dir,
            mcp_registered,
            mcp_current,
            mcp_scope: None,
            mcp_different_command: None,
            legacy_mcp_present,
            legacy_mcp_scope: None,
            has_coinstalled_devmap: has_devmap,
            devmap_dedup_needed: false,
            repo_plan,
            notes,
        }
    }

    fn desired_state(
        &self,
        _env: &OrchestratorEnv,
        detected: &DetectedAgentState,
        prefs: &AgentPreferences,
    ) -> DesiredAgentState {
        let present = detected.cli_program_path.is_some() || detected.config_detected;
        let plugin_enabled = prefs.antigravity_plugin_enabled;
        DesiredAgentState {
            id: AgentId::Antigravity,
            want_binaries: present,
            prefer_plugin: plugin_enabled,
            plugin_enabled,
            want_bare_mcp: present && !plugin_enabled,
            remove_bare_mcp_duplicate: plugin_enabled && detected.mcp_registered,
            remove_legacy: detected.legacy_plugin_id.is_some() || detected.legacy_mcp_present,
            want_repo_integration: detected.repo_plan.is_some(),
        }
    }

    fn diff(
        &self,
        env: &OrchestratorEnv,
        detected: &DetectedAgentState,
        desired: &DesiredAgentState,
    ) -> AgentDiff {
        let mut global_changes = Vec::new();
        let present = detected.cli_program_path.is_some() || detected.config_detected;

        if desired.want_binaries {
            global_changes.extend(plan_binary_links(env, AgentId::Antigravity));
        }

        let plugin_target = Self::resolve_cfg(env)
            .map(|c| tilde_display(&env.connect.home, &c.join("plugins").join("waylode")))
            .unwrap_or_else(|_| "~/.gemini/config/plugins/waylode".into());

        // Plugin layer
        if detected.plugin_foreign_dir {
            global_changes.push(PlannedChange {
                id: "plugin:antigravity:protected".into(),
                layer: ReconciliationLayer::Plugin,
                scope: ChangeScope::Global,
                target: plugin_target.clone(),
                badge: "protected".into(),
                detail: "User-authored directory or symlink without .waylode-managed marker; left alone.".into(),
                blocked: true,
                commands: Vec::new(),
            });
        } else if desired.plugin_enabled && !detected.plugin_installed {
            global_changes.push(PlannedChange {
                id: "plugin:antigravity:sync".into(),
                layer: ReconciliationLayer::Plugin,
                scope: ChangeScope::Global,
                target: plugin_target.clone(),
                badge: "+ manifest".into(),
                detail: "Stages managed Agent Plugins 1.0.0 bundle (plugin.json, hooks.json, mcp.json, skills).".into(),
                blocked: false,
                commands: Vec::new(),
            });
        } else if !desired.plugin_enabled && detected.plugin_installed && detected.plugin_marker_ok
        {
            global_changes.push(PlannedChange {
                id: "plugin:antigravity:remove".into(),
                layer: ReconciliationLayer::Plugin,
                scope: ChangeScope::Global,
                target: plugin_target.clone(),
                badge: "- remove".into(),
                detail: "Removes Waylode-managed Antigravity plugin bundle (verified .waylode-managed marker).".into(),
                blocked: false,
                commands: Vec::new(),
            });
        }

        if detected.legacy_plugin_id.is_some() {
            global_changes.push(PlannedChange {
                id: "plugin:antigravity:remove-legacy".into(),
                layer: ReconciliationLayer::Plugin,
                scope: ChangeScope::Global,
                target: "~/.gemini/config/plugins/gitpulse".into(),
                badge: "- legacy".into(),
                detail: "Removes legacy .gitpulse-managed Antigravity plugin directory.".into(),
                blocked: false,
                commands: Vec::new(),
            });
        }

        // MCP layer (atomic duplicate removal when plugin is enabled)
        let mcp_cfg_display = Self::resolve_cfg(env)
            .map(|c| tilde_display(&env.connect.home, &c.join("mcp_config.json")))
            .unwrap_or_else(|_| "~/.gemini/config/mcp_config.json".into());

        if desired.remove_bare_mcp_duplicate {
            global_changes.push(PlannedChange {
                id: "mcp:antigravity:remove-duplicate".into(),
                layer: ReconciliationLayer::Mcp,
                scope: ChangeScope::Global,
                target: mcp_cfg_display.clone(),
                badge: "- remove duplicate".into(),
                detail: "Removes duplicate bare `waylode` entry from mcp_config.json so the Antigravity plugin is the single provider.".into(),
                blocked: false,
                commands: Vec::new(),
            });
        } else if desired.want_bare_mcp && !detected.mcp_registered {
            global_changes.push(PlannedChange {
                id: "mcp:antigravity:register".into(),
                layer: ReconciliationLayer::Mcp,
                scope: ChangeScope::Global,
                target: mcp_cfg_display.clone(),
                badge: "+ register".into(),
                detail: "Registers bare `waylode` MCP server in Antigravity mcp_config.json."
                    .into(),
                blocked: false,
                commands: Vec::new(),
            });
        }

        if detected.legacy_mcp_present {
            global_changes.push(PlannedChange {
                id: "mcp:antigravity:remove-legacy".into(),
                layer: ReconciliationLayer::Mcp,
                scope: ChangeScope::Global,
                target: mcp_cfg_display,
                badge: "- legacy".into(),
                detail: "Removes legacy `gitpulse` entry from Antigravity mcp_config.json.".into(),
                blocked: false,
                commands: Vec::new(),
            });
        }

        let (repo_changes, protected_files, repo_badge) =
            repo_plan_to_changes_and_badge(AgentId::Antigravity, detected.repo_plan.as_ref());

        let plugin_badge = if detected.plugin_foreign_dir {
            LayerBadge {
                status: LayerStatus::Blocked,
                label: "Protected".into(),
                toggleable: false,
                enabled: Some(false),
                actionable: false,
                applicable: true,
            }
        } else if desired.plugin_enabled && detected.plugin_installed {
            LayerBadge {
                status: LayerStatus::Ready,
                label: "Synced".into(),
                toggleable: true,
                enabled: Some(true),
                actionable: false,
                applicable: true,
            }
        } else if desired.plugin_enabled {
            LayerBadge {
                status: LayerStatus::NeedsSync,
                label: "Needs sync".into(),
                toggleable: true,
                enabled: Some(true),
                actionable: true,
                applicable: true,
            }
        } else {
            LayerBadge {
                status: if detected.plugin_installed {
                    LayerStatus::NeedsSync
                } else {
                    LayerStatus::None
                },
                label: "Disabled".into(),
                toggleable: true,
                enabled: Some(false),
                actionable: detected.plugin_installed,
                applicable: true,
            }
        };

        let mcp_badge = if desired.remove_bare_mcp_duplicate || detected.legacy_mcp_present {
            LayerBadge {
                status: LayerStatus::Conflicted,
                label: "Remove duplicate".into(),
                toggleable: false,
                enabled: None,
                actionable: true,
                applicable: true,
            }
        } else if desired.plugin_enabled {
            LayerBadge {
                status: LayerStatus::Ready,
                label: "Plugin-managed".into(),
                toggleable: false,
                enabled: None,
                actionable: false,
                applicable: true,
            }
        } else if detected.mcp_registered {
            LayerBadge {
                status: LayerStatus::Ready,
                label: "Connected".into(),
                toggleable: false,
                enabled: None,
                actionable: false,
                applicable: true,
            }
        } else {
            LayerBadge {
                status: LayerStatus::NeedsSync,
                label: "Needs register".into(),
                toggleable: false,
                enabled: None,
                actionable: true,
                applicable: true,
            }
        };

        let hooks_badge = LayerBadge {
            status: if desired.plugin_enabled {
                LayerStatus::Ready
            } else {
                LayerStatus::None
            },
            label: if desired.plugin_enabled {
                "PostToolUse".into()
            } else {
                "None".into()
            },
            toggleable: false,
            enabled: None,
            actionable: false,
            applicable: true,
        };

        let status = summarize_row_status(
            present,
            &plugin_badge,
            &mcp_badge,
            &global_changes,
            &repo_changes,
        );

        AgentDiff {
            id: AgentId::Antigravity,
            detected: detected.clone(),
            desired: desired.clone(),
            global_changes,
            repo_changes,
            protected_files,
            notes: detected.notes.clone(),
            plugin: plugin_badge,
            mcp: mcp_badge,
            hooks: hooks_badge,
            repo: repo_badge,
            status,
        }
    }

    fn reconcile(
        &self,
        env: &OrchestratorEnv,
        diff: &AgentDiff,
        selected_layers: &[ReconciliationLayer],
    ) -> Vec<ReconcileOperationResult> {
        let mut results = Vec::new();
        if selected_layers.contains(&ReconciliationLayer::Binaries) {
            results.extend(reconcile_binary_links(env, AgentId::Antigravity, diff));
        }

        if selected_layers.contains(&ReconciliationLayer::Plugin)
            && !diff.detected.plugin_foreign_dir
        {
            let mcp_bin = env.connect.mcp.as_deref().ok();
            let hook_bin = env.connect.hook.as_deref().ok();
            let res = crate::workbench::agy_plugin::sync_under_home_with(
                Some(&env.connect.home),
                env.connect.antigravity_home.as_deref(),
                diff.desired.plugin_enabled,
                mcp_bin,
                hook_bin,
            );
            results.push(match res {
                Ok(()) => ReconcileOperationResult {
                    agent: AgentId::Antigravity,
                    layer: ReconciliationLayer::Plugin,
                    id: if diff.desired.plugin_enabled {
                        "plugin:antigravity:sync".into()
                    } else {
                        "plugin:antigravity:remove".into()
                    },
                    ok: true,
                    message: if diff.desired.plugin_enabled {
                        "Synced Antigravity plugin bundle.".into()
                    } else {
                        "Removed managed Antigravity plugin bundle.".into()
                    },
                },
                Err(e) => ReconcileOperationResult {
                    agent: AgentId::Antigravity,
                    layer: ReconciliationLayer::Plugin,
                    id: "plugin:antigravity:sync".into(),
                    ok: false,
                    message: cap(&e),
                },
            });
        }

        if selected_layers.contains(&ReconciliationLayer::Mcp) {
            if let Ok(cfg) = Self::resolve_cfg(env) {
                let mcp_cfg = cfg.join("mcp_config.json");
                if diff.desired.remove_bare_mcp_duplicate {
                    let res = remove_mcp_server_from_json(&mcp_cfg, SERVER_NAME);
                    results.push(match res {
                        Ok(()) => ReconcileOperationResult {
                            agent: AgentId::Antigravity,
                            layer: ReconciliationLayer::Mcp,
                            id: "mcp:antigravity:remove-duplicate".into(),
                            ok: true,
                            message: "Removed duplicate bare `waylode` entry from Antigravity mcp_config.json.".into(),
                        },
                        Err(e) => ReconcileOperationResult {
                            agent: AgentId::Antigravity,
                            layer: ReconciliationLayer::Mcp,
                            id: "mcp:antigravity:remove-duplicate".into(),
                            ok: false,
                            message: cap(&e),
                        },
                    });
                } else if diff.desired.want_bare_mcp && !diff.detected.mcp_registered {
                    let res = match env.connect.mcp.as_ref() {
                        Ok(mcp) => upsert_mcp_server_in_json(
                            &mcp_cfg,
                            SERVER_NAME,
                            &mcp.to_string_lossy(),
                            false,
                            diff.detected.has_coinstalled_devmap,
                        ),
                        Err(e) => Err(e.clone()),
                    };
                    results.push(match res {
                        Ok(()) => ReconcileOperationResult {
                            agent: AgentId::Antigravity,
                            layer: ReconciliationLayer::Mcp,
                            id: "mcp:antigravity:register".into(),
                            ok: true,
                            message: "Registered `waylode` in Antigravity mcp_config.json.".into(),
                        },
                        Err(e) => ReconcileOperationResult {
                            agent: AgentId::Antigravity,
                            layer: ReconciliationLayer::Mcp,
                            id: "mcp:antigravity:register".into(),
                            ok: false,
                            message: cap(&e),
                        },
                    });
                }
                if diff.detected.legacy_mcp_present {
                    let res = remove_mcp_server_from_json(&mcp_cfg, LEGACY_SERVER_NAME);
                    results.push(match res {
                        Ok(()) => ReconcileOperationResult {
                            agent: AgentId::Antigravity,
                            layer: ReconciliationLayer::Mcp,
                            id: "mcp:antigravity:remove-legacy".into(),
                            ok: true,
                            message:
                                "Removed legacy `gitpulse` entry from Antigravity mcp_config.json."
                                    .into(),
                        },
                        Err(e) => ReconcileOperationResult {
                            agent: AgentId::Antigravity,
                            layer: ReconciliationLayer::Mcp,
                            id: "mcp:antigravity:remove-legacy".into(),
                            ok: false,
                            message: cap(&e),
                        },
                    });
                }
            }
        }

        if selected_layers.contains(&ReconciliationLayer::Repo) {
            results.extend(reconcile_repo_host(
                env,
                AgentId::Antigravity,
                IntegrationHost::Antigravity,
            ));
        }
        results
    }
}

// ---------------------------------------------------------------------------
// 3. Cursor Adapter
// ---------------------------------------------------------------------------

pub struct CursorAdapter;

impl AgentAdapter for CursorAdapter {
    fn id(&self) -> AgentId {
        AgentId::Cursor
    }

    fn detect(&self, env: &OrchestratorEnv) -> DetectedAgentState {
        let cli_program_path = (env.connect.find_tool)("cursor");
        let cursor_dir = env.connect.home.join(".cursor");
        let cursor_mcp = cursor_dir.join("mcp.json");
        let local_plugin = cursor_dir.join("plugins/local/waylode/.cursor-plugin/plugin.json");
        let legacy_plugin = cursor_dir.join("plugins/local/gitpulse");

        let config_detected = cursor_dir.is_dir() || cursor_mcp.is_file();
        let plugin_installed = local_plugin.is_file();
        let legacy_plugin_id = legacy_plugin
            .join(crate::workbench::agy_plugin::LEGACY_PRODUCER_MARKER)
            .is_file()
            .then(|| "gitpulse".into());

        let mcp_str = env
            .connect
            .mcp
            .as_ref()
            .map(|p| p.to_string_lossy().into_owned())
            .unwrap_or_default();

        let mut mcp_registered = false;
        let mut mcp_current = false;
        let mut legacy_mcp_present = false;
        if let Some(servers) = json_file_servers(&cursor_mcp) {
            if let Some(entry) = servers.get(SERVER_NAME) {
                mcp_registered = true;
                mcp_current = entry
                    .get("command")
                    .and_then(|c| c.as_str())
                    .is_some_and(|c| c == mcp_str || c.ends_with("waylode-mcp"));
            }
            if servers.contains_key(LEGACY_SERVER_NAME) {
                legacy_mcp_present = true;
            }
        }

        let has_devmap = cursor_has_devmap(&env.connect, &cursor_mcp);
        let repo_plan = env
            .repo_path
            .as_deref()
            .map(|repo| (env.repo_preview)(repo, IntegrationHost::Cursor));

        DetectedAgentState {
            id: AgentId::Cursor,
            cli_program_path,
            config_detected,
            plugin_installed,
            plugin_id: plugin_installed.then(|| "waylode".into()),
            legacy_plugin_id,
            plugin_marker_ok: true,
            plugin_foreign_dir: false,
            mcp_registered,
            mcp_current,
            mcp_scope: None,
            mcp_different_command: None,
            legacy_mcp_present,
            legacy_mcp_scope: None,
            has_coinstalled_devmap: has_devmap,
            devmap_dedup_needed: false,
            repo_plan,
            notes: Vec::new(),
        }
    }

    fn desired_state(
        &self,
        _env: &OrchestratorEnv,
        detected: &DetectedAgentState,
        _prefs: &AgentPreferences,
    ) -> DesiredAgentState {
        let present = detected.cli_program_path.is_some() || detected.config_detected;
        let prefer_plugin = detected.plugin_installed;
        DesiredAgentState {
            id: AgentId::Cursor,
            want_binaries: present,
            prefer_plugin,
            plugin_enabled: prefer_plugin,
            want_bare_mcp: present && !prefer_plugin,
            remove_bare_mcp_duplicate: prefer_plugin && detected.mcp_registered,
            remove_legacy: detected.legacy_plugin_id.is_some() || detected.legacy_mcp_present,
            want_repo_integration: detected.repo_plan.is_some(),
        }
    }

    fn diff(
        &self,
        env: &OrchestratorEnv,
        detected: &DetectedAgentState,
        desired: &DesiredAgentState,
    ) -> AgentDiff {
        let mut global_changes = Vec::new();
        let present = detected.cli_program_path.is_some() || detected.config_detected;

        if desired.want_binaries {
            global_changes.extend(plan_binary_links(env, AgentId::Cursor));
        }

        if detected.legacy_plugin_id.is_some() {
            global_changes.push(PlannedChange {
                id: "plugin:cursor:remove-legacy".into(),
                layer: ReconciliationLayer::Plugin,
                scope: ChangeScope::Global,
                target: "~/.cursor/plugins/local/gitpulse".into(),
                badge: "- legacy".into(),
                detail: "Removes legacy .gitpulse-managed Cursor local plugin.".into(),
                blocked: false,
                commands: Vec::new(),
            });
        }

        if desired.remove_bare_mcp_duplicate {
            global_changes.push(PlannedChange {
                id: "mcp:cursor:remove-duplicate".into(),
                layer: ReconciliationLayer::Mcp,
                scope: ChangeScope::Global,
                target: "~/.cursor/mcp.json".into(),
                badge: "- remove duplicate".into(),
                detail: "Removes duplicate `waylode` entry from ~/.cursor/mcp.json because the local Cursor plugin already provides it.".into(),
                blocked: false,
                commands: Vec::new(),
            });
        } else if desired.want_bare_mcp && (!detected.mcp_registered || !detected.mcp_current) {
            global_changes.push(PlannedChange {
                id: "mcp:cursor:register".into(),
                layer: ReconciliationLayer::Mcp,
                scope: ChangeScope::Global,
                target: "~/.cursor/mcp.json".into(),
                badge: if detected.mcp_registered {
                    "~ updated"
                } else {
                    "+ register"
                }
                .into(),
                detail: "Writes `waylode` MCP server entry in ~/.cursor/mcp.json.".into(),
                blocked: false,
                commands: Vec::new(),
            });
        }

        if detected.legacy_mcp_present {
            global_changes.push(PlannedChange {
                id: "mcp:cursor:remove-legacy".into(),
                layer: ReconciliationLayer::Mcp,
                scope: ChangeScope::Global,
                target: "~/.cursor/mcp.json".into(),
                badge: "- legacy".into(),
                detail: "Removes legacy `gitpulse` entry from ~/.cursor/mcp.json.".into(),
                blocked: false,
                commands: Vec::new(),
            });
        }

        let (repo_changes, protected_files, repo_badge) =
            repo_plan_to_changes_and_badge(AgentId::Cursor, detected.repo_plan.as_ref());

        let plugin_badge = if detected.plugin_installed {
            LayerBadge {
                status: LayerStatus::Ready,
                label: "Local plugin".into(),
                toggleable: false,
                enabled: Some(true),
                actionable: false,
                applicable: true,
            }
        } else {
            LayerBadge::none()
        };

        let mcp_badge = if !present {
            LayerBadge::none()
        } else if desired.remove_bare_mcp_duplicate || detected.legacy_mcp_present {
            LayerBadge {
                status: LayerStatus::Conflicted,
                label: "Remove duplicate".into(),
                toggleable: false,
                enabled: None,
                actionable: true,
                applicable: true,
            }
        } else if desired.prefer_plugin {
            LayerBadge {
                status: LayerStatus::Ready,
                label: "Plugin-managed".into(),
                toggleable: false,
                enabled: None,
                actionable: false,
                applicable: true,
            }
        } else if detected.mcp_registered && detected.mcp_current {
            LayerBadge {
                status: LayerStatus::Ready,
                label: "Connected".into(),
                toggleable: false,
                enabled: None,
                actionable: false,
                applicable: true,
            }
        } else {
            LayerBadge {
                status: LayerStatus::NeedsSync,
                label: "Needs register".into(),
                toggleable: false,
                enabled: None,
                actionable: true,
                applicable: true,
            }
        };

        let hooks_badge = LayerBadge::none();
        let status = summarize_row_status(
            present,
            &plugin_badge,
            &mcp_badge,
            &global_changes,
            &repo_changes,
        );

        AgentDiff {
            id: AgentId::Cursor,
            detected: detected.clone(),
            desired: desired.clone(),
            global_changes,
            repo_changes,
            protected_files,
            notes: detected.notes.clone(),
            plugin: plugin_badge,
            mcp: mcp_badge,
            hooks: hooks_badge,
            repo: repo_badge,
            status,
        }
    }

    fn reconcile(
        &self,
        env: &OrchestratorEnv,
        diff: &AgentDiff,
        selected_layers: &[ReconciliationLayer],
    ) -> Vec<ReconcileOperationResult> {
        let mut results = Vec::new();
        if selected_layers.contains(&ReconciliationLayer::Binaries) {
            results.extend(reconcile_binary_links(env, AgentId::Cursor, diff));
        }

        if selected_layers.contains(&ReconciliationLayer::Plugin)
            && diff.detected.legacy_plugin_id.is_some()
        {
            let legacy_dir = env.connect.home.join(".cursor/plugins/local/gitpulse");
            let res = crate::workbench::agy_plugin::cleanup_legacy_plugin_dir(&legacy_dir);
            results.push(match res {
                Ok(_) => ReconcileOperationResult {
                    agent: AgentId::Cursor,
                    layer: ReconciliationLayer::Plugin,
                    id: "plugin:cursor:remove-legacy".into(),
                    ok: true,
                    message: "Removed legacy Cursor plugin.".into(),
                },
                Err(e) => ReconcileOperationResult {
                    agent: AgentId::Cursor,
                    layer: ReconciliationLayer::Plugin,
                    id: "plugin:cursor:remove-legacy".into(),
                    ok: false,
                    message: cap(&e),
                },
            });
        }

        if selected_layers.contains(&ReconciliationLayer::Mcp) {
            let cursor_mcp = env.connect.home.join(".cursor/mcp.json");
            if diff.desired.remove_bare_mcp_duplicate {
                let res = remove_mcp_server_from_json(&cursor_mcp, SERVER_NAME);
                results.push(match res {
                    Ok(()) => ReconcileOperationResult {
                        agent: AgentId::Cursor,
                        layer: ReconciliationLayer::Mcp,
                        id: "mcp:cursor:remove-duplicate".into(),
                        ok: true,
                        message: "Removed duplicate `waylode` entry from ~/.cursor/mcp.json."
                            .into(),
                    },
                    Err(e) => ReconcileOperationResult {
                        agent: AgentId::Cursor,
                        layer: ReconciliationLayer::Mcp,
                        id: "mcp:cursor:remove-duplicate".into(),
                        ok: false,
                        message: cap(&e),
                    },
                });
            } else if diff.desired.want_bare_mcp
                && (!diff.detected.mcp_registered || !diff.detected.mcp_current)
            {
                let res = match env.connect.mcp.as_ref() {
                    Ok(mcp) => upsert_mcp_server_in_json(
                        &cursor_mcp,
                        SERVER_NAME,
                        &mcp.to_string_lossy(),
                        true,
                        diff.detected.has_coinstalled_devmap,
                    ),
                    Err(e) => Err(e.clone()),
                };
                results.push(match res {
                    Ok(()) => ReconcileOperationResult {
                        agent: AgentId::Cursor,
                        layer: ReconciliationLayer::Mcp,
                        id: "mcp:cursor:register".into(),
                        ok: true,
                        message: "Registered `waylode` in ~/.cursor/mcp.json.".into(),
                    },
                    Err(e) => ReconcileOperationResult {
                        agent: AgentId::Cursor,
                        layer: ReconciliationLayer::Mcp,
                        id: "mcp:cursor:register".into(),
                        ok: false,
                        message: cap(&e),
                    },
                });
            }
            if diff.detected.legacy_mcp_present {
                let res = remove_mcp_server_from_json(&cursor_mcp, LEGACY_SERVER_NAME);
                results.push(match res {
                    Ok(()) => ReconcileOperationResult {
                        agent: AgentId::Cursor,
                        layer: ReconciliationLayer::Mcp,
                        id: "mcp:cursor:remove-legacy".into(),
                        ok: true,
                        message: "Removed legacy `gitpulse` entry from ~/.cursor/mcp.json.".into(),
                    },
                    Err(e) => ReconcileOperationResult {
                        agent: AgentId::Cursor,
                        layer: ReconciliationLayer::Mcp,
                        id: "mcp:cursor:remove-legacy".into(),
                        ok: false,
                        message: cap(&e),
                    },
                });
            }
        }

        if selected_layers.contains(&ReconciliationLayer::Repo) {
            results.extend(reconcile_repo_host(
                env,
                AgentId::Cursor,
                IntegrationHost::Cursor,
            ));
        }
        results
    }
}

// ---------------------------------------------------------------------------
// 4. Codex Adapter
// ---------------------------------------------------------------------------

pub struct CodexAdapter;

impl AgentAdapter for CodexAdapter {
    fn id(&self) -> AgentId {
        AgentId::Codex
    }

    fn detect(&self, env: &OrchestratorEnv) -> DetectedAgentState {
        let cli_program_path = (env.connect.find_tool)("codex");
        let mcp_str = env
            .connect
            .mcp
            .as_ref()
            .map(|p| p.to_string_lossy().into_owned())
            .unwrap_or_default();

        let mut mcp_registered = false;
        let mut mcp_current = false;
        let mut mcp_different_command = None;
        let mut legacy_mcp_present = false;
        let mut has_devmap = false;
        let mut notes = Vec::new();

        if let Some(program) = cli_program_path.as_deref() {
            has_devmap =
                has_coinstalled_devmap(&env.connect, IntegrationHost::Codex, program, None);
            match registration_for(
                IntegrationHost::Codex,
                SERVER_NAME,
                program,
                env.connect.runner,
                &mcp_str,
            ) {
                Registration::Absent => {}
                Registration::Current { .. } => {
                    mcp_registered = true;
                    mcp_current = true;
                }
                Registration::Different { command, .. } => {
                    mcp_registered = true;
                    mcp_current = false;
                    mcp_different_command = Some(command);
                }
                Registration::Unknown(msg) => notes.push(msg),
            }
            match registration_for(
                IntegrationHost::Codex,
                LEGACY_SERVER_NAME,
                program,
                env.connect.runner,
                &mcp_str,
            ) {
                Registration::Current { .. } => legacy_mcp_present = true,
                Registration::Different { command, .. } if is_legacy_mcp_command(&command) => {
                    legacy_mcp_present = true;
                }
                _ => {}
            }
        }

        let repo_plan = env
            .repo_path
            .as_deref()
            .map(|repo| (env.repo_preview)(repo, IntegrationHost::Codex));

        DetectedAgentState {
            id: AgentId::Codex,
            cli_program_path,
            config_detected: env.connect.home.join(".codex").is_dir(),
            plugin_installed: false,
            plugin_id: None,
            legacy_plugin_id: None,
            plugin_marker_ok: false,
            plugin_foreign_dir: false,
            mcp_registered,
            mcp_current,
            mcp_scope: None,
            mcp_different_command,
            legacy_mcp_present,
            legacy_mcp_scope: None,
            has_coinstalled_devmap: has_devmap,
            devmap_dedup_needed: false,
            repo_plan,
            notes,
        }
    }

    fn desired_state(
        &self,
        _env: &OrchestratorEnv,
        detected: &DetectedAgentState,
        _prefs: &AgentPreferences,
    ) -> DesiredAgentState {
        let present = detected.cli_program_path.is_some();
        DesiredAgentState {
            id: AgentId::Codex,
            want_binaries: present,
            prefer_plugin: false,
            plugin_enabled: false,
            want_bare_mcp: present,
            remove_bare_mcp_duplicate: false,
            remove_legacy: present && detected.legacy_mcp_present,
            want_repo_integration: detected.repo_plan.is_some(),
        }
    }

    fn diff(
        &self,
        env: &OrchestratorEnv,
        detected: &DetectedAgentState,
        desired: &DesiredAgentState,
    ) -> AgentDiff {
        let mut global_changes = Vec::new();
        let present = detected.cli_program_path.is_some();

        if desired.want_binaries {
            global_changes.extend(plan_binary_links(env, AgentId::Codex));
        }

        if desired.want_bare_mcp && !detected.mcp_registered {
            let mcp_cmd = env
                .connect
                .mcp
                .as_ref()
                .map(|p| p.to_string_lossy().into_owned())
                .unwrap_or_else(|_| "waylode-mcp".into());
            global_changes.push(PlannedChange {
                id: "mcp:codex:register".into(),
                layer: ReconciliationLayer::Mcp,
                scope: ChangeScope::Global,
                target: format!("codex mcp add {SERVER_NAME} -- {mcp_cmd}"),
                badge: "+ register".into(),
                detail: "Registers `waylode` MCP server with Codex CLI.".into(),
                blocked: false,
                commands: Vec::new(),
            });
        } else if let Some(ref other_cmd) = detected.mcp_different_command {
            global_changes.push(PlannedChange {
                id: "mcp:codex:conflict".into(),
                layer: ReconciliationLayer::Mcp,
                scope: ChangeScope::Global,
                target: format!("codex mcp get {SERVER_NAME}"),
                badge: "blocked".into(),
                detail: format!("Registered with another binary ({other_cmd}); left alone."),
                blocked: true,
                commands: vec![format!("codex mcp remove {SERVER_NAME}")],
            });
        }

        if detected.legacy_mcp_present {
            global_changes.push(PlannedChange {
                id: "mcp:codex:remove-legacy".into(),
                layer: ReconciliationLayer::Mcp,
                scope: ChangeScope::Global,
                target: format!("codex mcp remove {LEGACY_SERVER_NAME}"),
                badge: "- legacy".into(),
                detail: "Removes legacy `gitpulse` MCP registration from Codex.".into(),
                blocked: false,
                commands: Vec::new(),
            });
        }

        let (repo_changes, protected_files, repo_badge) =
            repo_plan_to_changes_and_badge(AgentId::Codex, detected.repo_plan.as_ref());

        let plugin_badge = LayerBadge::none();
        let mcp_badge = if !present {
            LayerBadge::none()
        } else if detected.mcp_different_command.is_some() {
            LayerBadge {
                status: LayerStatus::Blocked,
                label: "Custom binary".into(),
                toggleable: false,
                enabled: None,
                actionable: false,
                applicable: true,
            }
        } else if detected.mcp_registered && detected.mcp_current && !detected.legacy_mcp_present {
            LayerBadge {
                status: LayerStatus::Ready,
                label: "Connected".into(),
                toggleable: false,
                enabled: None,
                actionable: false,
                applicable: true,
            }
        } else {
            LayerBadge {
                status: LayerStatus::NeedsSync,
                label: "Needs register".into(),
                toggleable: false,
                enabled: None,
                actionable: true,
                applicable: true,
            }
        };

        let hooks_badge = LayerBadge {
            status: LayerStatus::Ready,
            label: "Session flag".into(),
            toggleable: false,
            enabled: None,
            actionable: false,
            applicable: true,
        };

        let status = summarize_row_status(
            present || detected.config_detected,
            &plugin_badge,
            &mcp_badge,
            &global_changes,
            &repo_changes,
        );

        AgentDiff {
            id: AgentId::Codex,
            detected: detected.clone(),
            desired: desired.clone(),
            global_changes,
            repo_changes,
            protected_files,
            notes: detected.notes.clone(),
            plugin: plugin_badge,
            mcp: mcp_badge,
            hooks: hooks_badge,
            repo: repo_badge,
            status,
        }
    }

    fn reconcile(
        &self,
        env: &OrchestratorEnv,
        diff: &AgentDiff,
        selected_layers: &[ReconciliationLayer],
    ) -> Vec<ReconcileOperationResult> {
        let mut results = Vec::new();
        if selected_layers.contains(&ReconciliationLayer::Binaries) {
            results.extend(reconcile_binary_links(env, AgentId::Codex, diff));
        }

        if selected_layers.contains(&ReconciliationLayer::Mcp) {
            if let Some(prog) = diff.detected.cli_program_path.as_deref() {
                if diff.desired.want_bare_mcp && !diff.detected.mcp_registered {
                    let mcp_str = match env.connect.mcp.as_ref() {
                        Ok(p) => p.to_string_lossy().into_owned(),
                        Err(e) => {
                            results.push(ReconcileOperationResult {
                                agent: AgentId::Codex,
                                layer: ReconciliationLayer::Mcp,
                                id: "mcp:codex:register".into(),
                                ok: false,
                                message: e.clone(),
                            });
                            return results;
                        }
                    };
                    let mut args = vec!["mcp".into(), "add".into(), SERVER_NAME.into()];
                    if diff.detected.has_coinstalled_devmap {
                        args.extend(["--env".into(), "WAYLODE_MCP_NO_DEVMAP=1".into()]);
                    }
                    args.extend(["--".into(), mcp_str]);
                    let run = env.connect.runner.run(prog, &args);
                    results.push(match run {
                        Ok(r) if r.success => ReconcileOperationResult {
                            agent: AgentId::Codex,
                            layer: ReconciliationLayer::Mcp,
                            id: "mcp:codex:register".into(),
                            ok: true,
                            message: "Registered `waylode` with Codex.".into(),
                        },
                        Ok(r) => ReconcileOperationResult {
                            agent: AgentId::Codex,
                            layer: ReconciliationLayer::Mcp,
                            id: "mcp:codex:register".into(),
                            ok: false,
                            message: cap(&r.output),
                        },
                        Err(e) => ReconcileOperationResult {
                            agent: AgentId::Codex,
                            layer: ReconciliationLayer::Mcp,
                            id: "mcp:codex:register".into(),
                            ok: false,
                            message: cap(&e),
                        },
                    });
                }
                if diff.detected.legacy_mcp_present {
                    let run = env.connect.runner.run(
                        prog,
                        &["mcp".into(), "remove".into(), LEGACY_SERVER_NAME.into()],
                    );
                    results.push(match run {
                        Ok(r) if r.success => ReconcileOperationResult {
                            agent: AgentId::Codex,
                            layer: ReconciliationLayer::Mcp,
                            id: "mcp:codex:remove-legacy".into(),
                            ok: true,
                            message: "Removed legacy `gitpulse` MCP registration from Codex."
                                .into(),
                        },
                        Ok(r) => ReconcileOperationResult {
                            agent: AgentId::Codex,
                            layer: ReconciliationLayer::Mcp,
                            id: "mcp:codex:remove-legacy".into(),
                            ok: false,
                            message: cap(&r.output),
                        },
                        Err(e) => ReconcileOperationResult {
                            agent: AgentId::Codex,
                            layer: ReconciliationLayer::Mcp,
                            id: "mcp:codex:remove-legacy".into(),
                            ok: false,
                            message: cap(&e),
                        },
                    });
                }
            }
        }

        if selected_layers.contains(&ReconciliationLayer::Repo) {
            results.extend(reconcile_repo_host(
                env,
                AgentId::Codex,
                IntegrationHost::Codex,
            ));
        }
        results
    }
}

// ---------------------------------------------------------------------------
// 5. OpenCode Adapter
// ---------------------------------------------------------------------------

pub struct OpenCodeAdapter;

impl OpenCodeAdapter {
    fn config_path(home: &Path) -> PathBuf {
        home.join(".config").join("opencode").join("opencode.json")
    }

    fn has_waylode_mcp(path: &Path) -> bool {
        let Ok(raw) = std::fs::read_to_string(path) else {
            return false;
        };
        let Ok(val) = serde_json::from_str::<serde_json::Value>(&raw) else {
            return false;
        };
        val.get("mcp")
            .and_then(|m| m.as_object())
            .is_some_and(|m| m.contains_key(SERVER_NAME))
            || val
                .get("mcpServers")
                .and_then(|m| m.as_object())
                .is_some_and(|m| m.contains_key(SERVER_NAME))
    }
}

impl AgentAdapter for OpenCodeAdapter {
    fn id(&self) -> AgentId {
        AgentId::OpenCode
    }

    fn detect(&self, env: &OrchestratorEnv) -> DetectedAgentState {
        let cli_program_path = (env.connect.find_tool)("opencode");
        let cfg_path = Self::config_path(&env.connect.home);
        let config_detected = cfg_path.is_file() || cfg_path.parent().is_some_and(|p| p.is_dir());
        let mcp_registered = Self::has_waylode_mcp(&cfg_path);

        DetectedAgentState {
            id: AgentId::OpenCode,
            cli_program_path,
            config_detected,
            plugin_installed: false,
            plugin_id: None,
            legacy_plugin_id: None,
            plugin_marker_ok: false,
            plugin_foreign_dir: false,
            mcp_registered,
            mcp_current: mcp_registered,
            mcp_scope: Some("user".into()),
            mcp_different_command: None,
            legacy_mcp_present: false,
            legacy_mcp_scope: None,
            has_coinstalled_devmap: false,
            devmap_dedup_needed: false,
            repo_plan: None,
            notes: Vec::new(),
        }
    }

    fn desired_state(
        &self,
        _env: &OrchestratorEnv,
        detected: &DetectedAgentState,
        _prefs: &AgentPreferences,
    ) -> DesiredAgentState {
        let present = detected.cli_program_path.is_some() || detected.config_detected;
        DesiredAgentState {
            id: AgentId::OpenCode,
            want_binaries: present,
            prefer_plugin: false,
            plugin_enabled: false,
            want_bare_mcp: present,
            remove_bare_mcp_duplicate: false,
            remove_legacy: false,
            want_repo_integration: false,
        }
    }

    fn diff(
        &self,
        env: &OrchestratorEnv,
        detected: &DetectedAgentState,
        desired: &DesiredAgentState,
    ) -> AgentDiff {
        let mut global_changes = Vec::new();
        let present = detected.cli_program_path.is_some() || detected.config_detected;

        if desired.want_binaries {
            global_changes.extend(plan_binary_links(env, AgentId::OpenCode));
        }

        let devmap_bin = (env.connect.find_tool)("devmap");
        if desired.want_bare_mcp && !detected.mcp_registered {
            let blocked = devmap_bin.is_none();
            let mcp_cmd = env
                .connect
                .mcp
                .as_ref()
                .map(|p| p.to_string_lossy().into_owned())
                .unwrap_or_else(|_| "waylode-mcp".into());
            let spec = devmap_integrate_server_spec(&mcp_cmd);
            let args = devmap_integrate_args("opencode", true);
            global_changes.push(PlannedChange {
                id: "mcp:opencode:integrate".into(),
                layer: ReconciliationLayer::Mcp,
                scope: ChangeScope::Global,
                target: "~/.config/opencode/opencode.json".into(),
                badge: if blocked { "needs devmap" } else { "+ integrate" }.into(),
                detail: if blocked {
                    "Install `devmap` (or copy opencode.json from the manifests drawer) to wire OpenCode.".into()
                } else {
                    "Registers `waylode` in OpenCode user config via `devmap integrate opencode --servers-only`.".into()
                },
                blocked,
                commands: if blocked {
                    vec![format!("printf '%s\\n' '{spec}' | devmap {}", args.join(" "))]
                } else {
                    Vec::new()
                },
            });
        }

        let plugin_badge = LayerBadge::none();
        let mcp_badge = if !present {
            LayerBadge::none()
        } else if detected.mcp_registered {
            LayerBadge {
                status: LayerStatus::Ready,
                label: "Connected".into(),
                toggleable: false,
                enabled: None,
                actionable: false,
                applicable: true,
            }
        } else {
            LayerBadge {
                status: LayerStatus::NeedsSync,
                label: "Needs integrate".into(),
                toggleable: false,
                enabled: None,
                actionable: devmap_bin.is_some(),
                applicable: true,
            }
        };

        let hooks_badge = LayerBadge::none();
        let repo_badge = LayerBadge {
            status: LayerStatus::None,
            label: if env.repo_path.is_some() {
                "Global only".into()
            } else {
                "No repo open".into()
            },
            toggleable: false,
            enabled: None,
            actionable: false,
            applicable: false,
        };

        let status = summarize_row_status(present, &plugin_badge, &mcp_badge, &global_changes, &[]);

        AgentDiff {
            id: AgentId::OpenCode,
            detected: detected.clone(),
            desired: desired.clone(),
            global_changes,
            repo_changes: Vec::new(),
            protected_files: Vec::new(),
            notes: detected.notes.clone(),
            plugin: plugin_badge,
            mcp: mcp_badge,
            hooks: hooks_badge,
            repo: repo_badge,
            status,
        }
    }

    fn reconcile(
        &self,
        env: &OrchestratorEnv,
        diff: &AgentDiff,
        selected_layers: &[ReconciliationLayer],
    ) -> Vec<ReconcileOperationResult> {
        let mut results = Vec::new();
        if selected_layers.contains(&ReconciliationLayer::Binaries) {
            results.extend(reconcile_binary_links(env, AgentId::OpenCode, diff));
        }

        if selected_layers.contains(&ReconciliationLayer::Mcp)
            && diff.desired.want_bare_mcp
            && !diff.detected.mcp_registered
        {
            if let (Some(devmap_prog), Ok(mcp)) =
                ((env.connect.find_tool)("devmap"), env.connect.mcp.as_ref())
            {
                let args = devmap_integrate_args("opencode", true);
                let payload = devmap_integrate_server_spec(&mcp.to_string_lossy());
                let res = (env.stdin_runner)(&devmap_prog, &args, &payload);
                results.push(match res {
                    Ok(r) if r.success => ReconcileOperationResult {
                        agent: AgentId::OpenCode,
                        layer: ReconciliationLayer::Mcp,
                        id: "mcp:opencode:integrate".into(),
                        ok: true,
                        message: "Integrated `waylode` with OpenCode.".into(),
                    },
                    Ok(r) => ReconcileOperationResult {
                        agent: AgentId::OpenCode,
                        layer: ReconciliationLayer::Mcp,
                        id: "mcp:opencode:integrate".into(),
                        ok: false,
                        message: cap(&r.output),
                    },
                    Err(e) => ReconcileOperationResult {
                        agent: AgentId::OpenCode,
                        layer: ReconciliationLayer::Mcp,
                        id: "mcp:opencode:integrate".into(),
                        ok: false,
                        message: cap(&e),
                    },
                });
            }
        }
        results
    }
}

// ---------------------------------------------------------------------------
// 6. Grok Adapter (CLI-only terminal launcher)
// ---------------------------------------------------------------------------

pub struct GrokAdapter;

impl AgentAdapter for GrokAdapter {
    fn id(&self) -> AgentId {
        AgentId::Grok
    }

    fn detect(&self, env: &OrchestratorEnv) -> DetectedAgentState {
        let cli_program_path = (env.connect.find_tool)("grok");
        DetectedAgentState {
            id: AgentId::Grok,
            cli_program_path,
            config_detected: false,
            plugin_installed: false,
            plugin_id: None,
            legacy_plugin_id: None,
            plugin_marker_ok: false,
            plugin_foreign_dir: false,
            mcp_registered: false,
            mcp_current: false,
            mcp_scope: None,
            mcp_different_command: None,
            legacy_mcp_present: false,
            legacy_mcp_scope: None,
            has_coinstalled_devmap: false,
            devmap_dedup_needed: false,
            repo_plan: None,
            notes: vec![
                "Grok is a first-class terminal launcher in Waylode; it uses session launch flags and does not require MCP server or plugin registration.".into(),
            ],
        }
    }

    fn desired_state(
        &self,
        _env: &OrchestratorEnv,
        _detected: &DetectedAgentState,
        _prefs: &AgentPreferences,
    ) -> DesiredAgentState {
        DesiredAgentState {
            id: AgentId::Grok,
            want_binaries: false,
            prefer_plugin: false,
            plugin_enabled: false,
            want_bare_mcp: false,
            remove_bare_mcp_duplicate: false,
            remove_legacy: false,
            want_repo_integration: false,
        }
    }

    fn diff(
        &self,
        _env: &OrchestratorEnv,
        detected: &DetectedAgentState,
        desired: &DesiredAgentState,
    ) -> AgentDiff {
        let present = detected.cli_program_path.is_some();
        AgentDiff {
            id: AgentId::Grok,
            detected: detected.clone(),
            desired: desired.clone(),
            global_changes: Vec::new(),
            repo_changes: Vec::new(),
            protected_files: Vec::new(),
            notes: detected.notes.clone(),
            plugin: LayerBadge::none(),
            mcp: LayerBadge {
                status: LayerStatus::None,
                label: "CLI only".into(),
                toggleable: false,
                enabled: None,
                actionable: false,
                applicable: false,
            },
            hooks: LayerBadge {
                status: if present {
                    LayerStatus::Ready
                } else {
                    LayerStatus::None
                },
                label: "Session flag".into(),
                toggleable: false,
                enabled: None,
                actionable: false,
                applicable: true,
            },
            repo: LayerBadge::not_applicable(),
            status: if present {
                AgentRowStatus::CliOnly
            } else {
                AgentRowStatus::NotDetected
            },
        }
    }

    fn reconcile(
        &self,
        _env: &OrchestratorEnv,
        _diff: &AgentDiff,
        _selected_layers: &[ReconciliationLayer],
    ) -> Vec<ReconcileOperationResult> {
        Vec::new()
    }
}
