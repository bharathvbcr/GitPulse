// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Holds a thread's next turn to the spend caps, once the person turned on
//! stopping agents at them. A turn that is running is not ended here: its hooks
//! hold it to the same caps.

use super::session::MaviTarget;
use crate::insights::spend::{self, Refusal};

const REMOTE_NOTICE: &str = "The daily spend cap isn't checked for a thread on an SSH host: its usage isn't read here. Only this thread's own cost is held to the per-session cap.";

/// Whether the person turned on stopping agents at a cap they set. Settings that
/// cannot be read hold nothing back.
pub(super) fn applies() -> bool {
    matches!(
        spend::load_enforcement_in_dir(spend::effective_config_dir().as_deref()),
        Ok(Some(_))
    )
}

/// Whether a thread at `target` may take another turn. `Ok(Some)` is a notice:
/// the turn goes on without everything having been checked.
///
/// `conversation` is the id its usage is recorded under, and `live_cost_usd`
/// what the agent itself reported, which is ahead of the record. `catch_up`
/// reads the usage added since first; it can take seconds.
pub(super) fn check(
    target: &MaviTarget,
    conversation: &str,
    live_cost_usd: f64,
    catch_up: bool,
) -> Result<Option<String>, Refusal> {
    let config_dir = spend::effective_config_dir();
    let caps = spend::load_enforcement_in_dir(config_dir.as_deref());
    if matches!(caps, Ok(None)) {
        return Ok(None);
    }
    if let Some(refusal) = caps
        .as_ref()
        .ok()
        .and_then(Option::as_ref)
        .and_then(|caps| spend::session_refusal(caps, live_cost_usd))
    {
        return Err(refusal);
    }
    match target {
        MaviTarget::Local { root } if catch_up => spend::gate_app_start_fresh(root, conversation),
        MaviTarget::Local { root } => spend::gate_app_start(root, conversation),
        MaviTarget::Ssh { .. } => match caps {
            Ok(Some(caps)) if caps.daily_cap_usd.is_some() => Ok(Some(REMOTE_NOTICE.to_owned())),
            Ok(_) => Ok(None),
            // No folder here to judge: only what is wrong with the settings.
            Err(_) => spend::gate_app_start("", conversation),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::env::{bind_env, env_serial};

    fn remote() -> MaviTarget {
        MaviTarget::Ssh {
            host: "box".into(),
            dir: "/srv/app".into(),
            runner_id: None,
        }
    }

    #[test]
    fn a_remote_thread_is_held_to_its_own_cost_only_and_says_so() {
        let serial = env_serial();
        let dir = tempfile::tempdir().unwrap();
        let _env = bind_env(&serial)
            .set(
                crate::tool_config::TOOL_CONFIG_ENV,
                dir.path().join("tools.json"),
            )
            .invalidating(crate::tool_config::invalidate_cache);
        let save = |enforce: bool, daily: Option<f64>| {
            spend::save_breaker_config_in_dir(
                dir.path(),
                &spend::SpendBreakerConfig {
                    enabled: true,
                    daily_cap_usd: daily,
                    session_cap_usd: Some(5.0),
                    enforce,
                },
            )
            .unwrap();
        };

        // Nobody turned it on: nothing is said, whatever it cost.
        assert!(!applies());
        assert_eq!(check(&remote(), "s", 99.0, true), Ok(None));
        save(false, Some(25.0));
        assert!(!applies());
        assert_eq!(check(&remote(), "s", 99.0, true), Ok(None));

        save(true, Some(25.0));
        assert!(applies());
        assert!(check(&remote(), "s", 5.0, true).is_err());
        let notice = check(&remote(), "s", 4.9, true).unwrap();
        assert_eq!(notice.as_deref(), Some(REMOTE_NOTICE));
        save(true, None);
        assert_eq!(check(&remote(), "s", 4.9, true), Ok(None));

        // Settings that cannot be read refuse nothing.
        std::fs::write(dir.path().join("spend-breakers.json"), "{ not json").unwrap();
        assert!(!applies());
        assert!(check(&remote(), "s", 99.0, true).unwrap().is_some());
    }
}
