// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! What a local Mavi agent has to pass before it starts: a chat thread, a
//! race's candidate or a campaign's step.
//!
//! Three steps, in this order:
//!
//! 1. Trust, which the caller proves with a [`TrustedRepoRoot`].
//! 2. [`prepare`]: the launch preflight, when the caller asks for it, and what
//!    the agent's process is given so that its edits and pushes are checked.
//! 3. [`PreparedLaunch::admit`]: the load governor. It comes last because an
//!    "Admit anyway" for the session cap covers one launch, and a start refused
//!    for another reason must not use it up.
//!
//! Only the third step makes a [`LaunchPermit`], and `Session` starts a Codex or
//! ACP agent only with one.
//!
//! The Workbench and the terminals keep their own order of the same checks: they
//! ask the governor at more than one step (`sysload::Site`).

use crate::engine::agent_bus::run_siblings::{RunSiblings, RUN_SIBLINGS_ENV};
use crate::hooks::COLLISION_GUARD_UNATTENDED_ENV;
use crate::ipc_error::{CommandError, IpcErrorKind};
use crate::preflight_policy::{LaunchCoordinator, LaunchGateRequest};
use crate::remote::codex_app_server::CodexLaunchConfig;
use crate::repository_trust::TrustedRepoRoot;
use crate::sysload::{self, Refused, Site};
use crate::workbench::terminal_command::{apply_provider_collision_gate, COLLISION_HOOKS_PATH_ENV};
use std::path::Path;
use std::process::Command;

/// The code of a notice about an edit that other work collides with.
pub(crate) const COLLISION_BLOCKED_CODE: &str = "collision_blocked";

/// What happens when an agent's edit meets other agents' work.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum CollisionPolicy {
    /// The person is told, and asked where the agent can be made to wait.
    Interactive,
    /// Nobody is there to answer, so the edit is refused.
    UnattendedFailClosed,
    /// The agent is not checked.
    Disabled,
}

/// A local agent about to be started.
pub(crate) struct LaunchGuardRequest<'a> {
    pub trusted_repo: TrustedRepoRoot,
    pub provider: &'a str,
    /// The launch preflight to pass, if this start has to.
    pub preflight: Option<LaunchGateRequest>,
    pub collision_policy: CollisionPolicy,
    /// The race or campaign the agent is one of: its other worktrees are not
    /// counted as other agents' work.
    pub run: Option<RunSiblings>,
    /// Waylode's hook program, where it was found.
    pub hook: Option<&'a Path>,
}

/// A start that passed everything but the load governor.
#[derive(Debug)]
pub(crate) struct PreparedLaunch {
    trusted_repo: TrustedRepoRoot,
    collision_policy: CollisionPolicy,
    run: Option<RunSiblings>,
    env: Vec<(String, String)>,
}

/// Runs the preflight and works out the agent's environment. Nothing is written
/// and nothing set for [`CollisionPolicy::Disabled`].
pub(crate) fn prepare(req: LaunchGuardRequest<'_>) -> Result<PreparedLaunch, CommandError> {
    let LaunchGuardRequest {
        trusted_repo,
        provider,
        preflight,
        collision_policy,
        run,
        hook,
    } = req;
    if let Some(gate) = preflight {
        LaunchCoordinator::for_repo(&trusted_repo.path_str())
            .enforce_launch_gate_beside(&trusted_repo, gate, run.as_ref())
            .map_err(|refusal| {
                CommandError::typed(IpcErrorKind::PreflightBlocked, refusal.reason)
            })?;
    }
    let mut env = Vec::new();
    if collision_policy != CollisionPolicy::Disabled {
        // Claude Code is given its hooks as arguments instead.
        if provider != "claude" {
            env = apply_provider_collision_gate(provider, &trusted_repo, hook);
        }
        if collision_policy == CollisionPolicy::UnattendedFailClosed {
            env.push((COLLISION_GUARD_UNATTENDED_ENV.to_owned(), "1".to_owned()));
        }
        if let Some(run) = &run {
            env.push((RUN_SIBLINGS_ENV.to_owned(), run.to_env()));
        }
    }
    Ok(PreparedLaunch {
        trusted_repo,
        collision_policy,
        run,
        env,
    })
}

impl PreparedLaunch {
    /// Asks the load governor, once the start is known to be allowed otherwise.
    pub(crate) fn admit(self, site: Site, repo_path: &str) -> Result<LaunchPermit, Refused> {
        sysload::admit(site, repo_path)?;
        Ok(LaunchPermit(self))
    }

    /// Gives a Claude Code process what its hooks read.
    pub(crate) fn apply_to_command(&self, command: &mut Command) {
        for (name, value) in &self.env {
            command.env(name, value);
        }
    }
}

/// Proof that a local agent passed every step. Only [`PreparedLaunch::admit`]
/// makes one.
#[derive(Debug)]
pub(crate) struct LaunchPermit(PreparedLaunch);

impl LaunchPermit {
    /// Gives a Codex process the push check of [`CollisionPolicy`], for this
    /// process alone: the repository's own settings are not changed.
    pub(crate) fn apply_to_codex_config(&self, config: &mut CodexLaunchConfig) {
        let hooks_path: Vec<(String, String)> = self
            .0
            .env
            .iter()
            .filter(|(name, path)| name == COLLISION_HOOKS_PATH_ENV && !path.trim().is_empty())
            .map(|(_, path)| ("core.hooksPath".to_owned(), path.trim().to_owned()))
            .collect();
        config.apply_env_and_git_config(&self.0.env, &hooks_path);
    }

    /// Gives a local ACP process the collision environment overrides and
    /// per-process pre-push shim of [`CollisionPolicy`], without mutating
    /// repository `.git/config`. Respects `config.confine_ssh_env`.
    pub(crate) fn apply_to_acp_config(&self, config: &mut crate::acp::AcpLaunchConfig) {
        if config.confine_ssh_env {
            return;
        }
        let hooks_path: Vec<(String, String)> = self
            .0
            .env
            .iter()
            .filter(|(name, path)| name == COLLISION_HOOKS_PATH_ENV && !path.trim().is_empty())
            .map(|(_, path)| ("core.hooksPath".to_owned(), path.trim().to_owned()))
            .collect();
        config.apply_env_and_git_config(&self.0.env, &hooks_path);
    }

    /// The check of the edits Codex asks to make, if this thread is checked.
    pub(crate) fn codex_claim_check(&self) -> Option<crate::mavi::codex::ClaimCheck> {
        let unattended = match self.0.collision_policy {
            CollisionPolicy::Disabled => return None,
            CollisionPolicy::Interactive => false,
            CollisionPolicy::UnattendedFailClosed => true,
        };
        Some(crate::mavi::codex::ClaimCheck {
            repo_root: self.0.trusted_repo.path().to_path_buf(),
            unattended,
            run: self.0.run.clone(),
        })
    }

    /// The check of the edits an ACP agent asks to make, if this thread is checked.
    pub(crate) fn acp_claim_check(&self) -> Option<crate::mavi::codex::ClaimCheck> {
        self.codex_claim_check()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::agent_bus::{register_or_update_lane, LaunchPreflightRequest};
    use crate::sysload::{inject_governor, GovernorInput, Level};
    use crate::test_support::{env as test_env, git_in, trust_repo};

    fn repo(root: &Path) -> std::path::PathBuf {
        let repo = root.join("repo");
        std::fs::create_dir_all(&repo).unwrap();
        git_in(&repo, &["init", "-q"]);
        std::fs::write(repo.join("src.rs"), "pub fn main() {}\n").unwrap();
        git_in(&repo, &["add", "."]);
        git_in(&repo, &["commit", "-q", "-m", "init"]);
        trust_repo(&repo);
        repo
    }

    fn request<'a>(repo: &Path, policy: CollisionPolicy) -> LaunchGuardRequest<'a> {
        LaunchGuardRequest {
            trusted_repo: TrustedRepoRoot::require(repo).unwrap(),
            provider: "codex",
            preflight: None,
            collision_policy: policy,
            run: None,
            hook: None,
        }
    }

    #[test]
    fn no_permit_is_made_under_pressure() {
        let serial = test_env::env_serial();
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        let _env = test_env::bind_env(&serial).set("WAYLODE_CONFIG_DIR", root.join("cfg"));
        let repo = repo(&root);
        let prepared = || prepare(request(&repo, CollisionPolicy::Disabled)).unwrap();

        let pressed = inject_governor(GovernorInput::test_pressure(Level::Critical));
        let refused = prepared()
            .admit(Site::AgentSpawn, &repo.to_string_lossy())
            .unwrap_err();
        assert_eq!(refused.site, Site::AgentSpawn);
        drop(pressed);
        let _calm = inject_governor(GovernorInput::test_pressure(Level::Normal));
        assert!(prepared()
            .admit(Site::AgentSpawn, &repo.to_string_lossy())
            .is_ok());
    }

    /// The default for every Codex thread, race and campaign.
    #[test]
    fn an_agent_that_is_not_checked_is_given_nothing() {
        let serial = test_env::env_serial();
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        let _env = test_env::bind_env(&serial)
            .set("WAYLODE_CONFIG_DIR", root.join("cfg"))
            .set("WAYLODE_STATE_DIR", root.join("state"));
        let repo = repo(&root);
        let _calm = inject_governor(GovernorInput::test_pressure(Level::Normal));
        let hook = root.join("waylode-hook");
        let permit = prepare(LaunchGuardRequest {
            run: Some(RunSiblings::Race("race-1-0".into())),
            hook: Some(&hook),
            ..request(&repo, CollisionPolicy::Disabled)
        })
        .unwrap()
        .admit(Site::AgentSpawn, &repo.to_string_lossy())
        .unwrap();
        let mut config = CodexLaunchConfig::default_for_repo(&repo);
        let before = config.env.clone();
        permit.apply_to_codex_config(&mut config);
        assert_eq!(config.env, before);
        assert!(permit.codex_claim_check().is_none());
    }

    #[cfg(unix)]
    #[test]
    fn a_checked_codex_agent_gets_the_push_check_beside_its_own_git_settings() {
        let serial = test_env::env_serial();
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        let _env = test_env::bind_env(&serial)
            .set("WAYLODE_CONFIG_DIR", root.join("cfg"))
            .set("WAYLODE_STATE_DIR", root.join("state"));
        let repo = repo(&root);
        let hook = root.join("waylode-hook");
        crate::test_support::write_hook_stand_in(&hook);
        let _calm = inject_governor(GovernorInput::test_pressure(Level::Normal));
        let permit = prepare(LaunchGuardRequest {
            run: Some(RunSiblings::Campaign("camp-1".into())),
            hook: Some(&hook),
            ..request(&repo, CollisionPolicy::UnattendedFailClosed)
        })
        .unwrap()
        .admit(Site::AgentSpawn, &repo.to_string_lossy())
        .unwrap();
        let mut config = CodexLaunchConfig::default_for_repo(&repo);
        config.env = [
            ("GIT_CONFIG_COUNT", "1"),
            ("GIT_CONFIG_KEY_0", "user.name"),
            ("GIT_CONFIG_VALUE_0", "T"),
        ]
        .map(|(name, value)| (name.into(), value.into()))
        .to_vec();
        permit.apply_to_codex_config(&mut config);
        let value = |name: &str| {
            let mut found = config.env.iter().filter(|(key, _)| key == name);
            let value = found.next().map(|(_, value)| value.to_str().unwrap());
            assert!(found.next().is_none(), "{name} is set twice");
            value
        };
        assert_eq!(value("GIT_CONFIG_COUNT"), Some("2"));
        assert_eq!(value("GIT_CONFIG_KEY_0"), Some("user.name"));
        assert_eq!(value("GIT_CONFIG_KEY_1"), Some("core.hooksPath"));
        assert!(Path::new(value("GIT_CONFIG_VALUE_1").unwrap()).is_dir());
        assert_eq!(value(COLLISION_GUARD_UNATTENDED_ENV), Some("1"));
        assert_eq!(value(RUN_SIBLINGS_ENV), Some("campaign/camp-1"));
        let check = permit.codex_claim_check().unwrap();
        assert!(check.unattended);
        assert_eq!(check.run, Some(RunSiblings::Campaign("camp-1".into())));
    }

    #[test]
    fn the_preflight_leaves_out_the_race_and_refuses_for_other_work() {
        let serial = test_env::env_serial();
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        let _env = test_env::bind_env(&serial)
            .set("WAYLODE_CONFIG_DIR", root.join("cfg"))
            .set("WAYLODE_STATE_DIR", root.join("state"));
        let repo = repo(&root);
        let claim = |agent: &str, branch: &str, worktree: &str| {
            // A claim counts while its worktree is there.
            let worktree = root.join(worktree).to_string_lossy().into_owned();
            git_in(&repo, &["worktree", "add", "-q", "-b", branch, &worktree]);
            register_or_update_lane(
                &repo.to_string_lossy(),
                agent,
                branch,
                Some(&worktree),
                &[],
                &["src.rs".into()],
                &[],
            )
            .unwrap();
        };
        let ask = |run: Option<RunSiblings>| {
            let text = repo.to_string_lossy().into_owned();
            prepare(LaunchGuardRequest {
                preflight: Some(LaunchGateRequest {
                    preflight: LaunchPreflightRequest {
                        repo_path: text.clone(),
                        checkout_path: Some(text),
                        candidate_files: vec!["src.rs".into()],
                        ..Default::default()
                    },
                    caller: "mavi.race".into(),
                    ..Default::default()
                }),
                run,
                ..request(&repo, CollisionPolicy::UnattendedFailClosed)
            })
        };
        let race = || Some(RunSiblings::Race("race-1-0".into()));

        claim(
            "rival",
            "race/race-1-0/cand-1-claude",
            "races/race-1-0/cand-1",
        );
        assert!(ask(None).is_err(), "the fixture has no conflict");
        ask(race()).expect("a rival does not stop a candidate");

        claim("outsider", "feature/other", "other");
        let refusal = ask(race()).unwrap_err();
        assert_eq!(refusal.kind(), IpcErrorKind::PreflightBlocked);
    }
}
