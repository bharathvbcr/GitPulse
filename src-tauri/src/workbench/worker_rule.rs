// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Which profile worker a check, or a call that names no model, goes to. A
//! worker keeps the model it was started with, so what counts is the live one
//! and not only what Manvi says now.

use super::auto_verify::{
    NOT_INSTALLED, NOT_SENT, OTHER_MODEL, OUTDATED, UNPINNED_LOCAL, UNREADABLE_MODEL,
};
use super::{reconcile, WorkbenchError, WorkbenchState, WorkerFingerprint};
use crate::harness::manvi_use::ManviStatus;
use crate::harness::sidecar::{ModelSelection, ProfileConnection};
use std::sync::Arc;

/// What Manvi's choice asks of the worker.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum ModelChoice {
    /// A worker started on this local model.
    Local(ModelSelection),
    /// A worker that names no model and was started while Manvi's choice read
    /// as `record`. With `accepts_named` a worker started on a named model will
    /// do too.
    Default {
        record: Option<String>,
        accepts_named: bool,
        /// Cloud is the chosen model, so a live Claude worker stays.
        keeps_claude: bool,
    },
    /// Why nothing is known to be right.
    Unknown(&'static str),
    /// Local is chosen and no worker can be started on it. A worker that names
    /// no model may run its critic on a tier Manvi's config puts in the cloud,
    /// so no check goes to one.
    UnpinnedLocal { record: Option<String> },
}

impl ModelChoice {
    pub(super) fn of(status: Option<&ManviStatus>) -> Self {
        let Some(manvi) = status else {
            return Self::Unknown(UNREADABLE_MODEL);
        };
        match manvi.state.as_str() {
            "ready" | "not_chosen" => {}
            "not_installed" => return Self::Unknown(NOT_INSTALLED),
            "needs_update" => return Self::Unknown(OUTDATED),
            _ => return Self::Unknown(UNREADABLE_MODEL),
        }
        if manvi.state == "ready" && manvi.mode == "local" {
            if let Some(local @ ModelSelection::Local { .. }) = &manvi.typed {
                return Self::Local(local.clone());
            }
        }
        // A choice made in the environment is not what a server, started
        // without those variables, goes by.
        let from = if manvi.provider_from == "env" {
            "env|"
        } else {
            ""
        };
        let record = Some(format!(
            "{from}{}|{}|{}|{}",
            manvi.mode, manvi.provider, manvi.local_base_url, manvi.model
        ));
        if manvi.state == "ready" && manvi.mode == "local" {
            return Self::UnpinnedLocal { record };
        }
        Self::Default {
            record,
            accepts_named: manvi.state == "not_chosen" || manvi.mode == "cloud",
            keeps_claude: manvi.state == "ready" && manvi.mode == "cloud",
        }
    }
}

impl WorkbenchState {
    /// The live worker if `keep` takes it, else a new one for `selection`.
    /// With `refusal` a worker that hosts runs is not replaced. No process is
    /// started here: the worker starts it at its first call.
    pub(super) fn slot(
        &self,
        selection: Option<ModelSelection>,
        record: Option<String>,
        keep: impl Fn(&WorkerFingerprint, &ProfileConnection) -> bool,
        refusal: Option<(&'static str, &'static str)>,
    ) -> Result<Arc<ProfileConnection>, WorkbenchError> {
        self.check_open()?;
        let path = self.profile_path()?;
        let mut guard = crate::supervisor::lock_or_recover(&self.0.worker);
        if let Some((fingerprint, live)) = guard.as_ref() {
            if keep(fingerprint, live) {
                return Ok(Arc::clone(live));
            }
            // A worker too busy to say what it hosts is kept as well.
            if let Some((code, message)) = refusal {
                if !live.hosted_runs().is_some_and(|runs| runs.is_empty()) {
                    return Err(WorkbenchError::new(code, message));
                }
            }
        }
        if let Some((_, previous)) = guard.take() {
            if !previous.retire() {
                log::warn!(target: "workbench", "profile worker retire could not acquire the active request; prior generation may remain unresolved");
            }
        }
        // Only the app's own profile hosts its agent runtime outside this
        // process (and only when the person chose that); a state with a
        // test-supplied profile never reads the machine's settings, like its
        // run limit.
        let mut hosting = if self.0.path.is_none() {
            crate::harness::hosted::HostPlan::from_settings()
        } else {
            None
        };
        if let Some(plan) = hosting.as_mut() {
            plan.default_use = record.clone();
        }
        let connection = ProfileConnection::new_hosting(path.clone(), selection.clone(), hosting)
            .map_err(|error| super::worker_error(&path, error))?;
        let connection = Arc::new(connection.started_for(record));
        reconcile::watch_lost_runs(self, &connection);
        *guard = Some((selection, Arc::clone(&connection)));
        Ok(connection)
    }

    /// The worker a check may be sent to.
    pub(super) fn verification_worker(
        &self,
        choice: ModelChoice,
    ) -> Result<Arc<ProfileConnection>, WorkbenchError> {
        let refusal = Some((
            OTHER_MODEL,
            "Manvi is busy on another model, so nothing was sent. Try again when its runs have ended.",
        ));
        match choice {
            ModelChoice::Unknown(why) => Err(WorkbenchError::new(NOT_SENT, why)),
            ModelChoice::UnpinnedLocal { .. } => Err(WorkbenchError::new(NOT_SENT, UNPINNED_LOCAL)),
            ModelChoice::Local(local) => self.slot(
                Some(local.clone()),
                None,
                |fingerprint, _| fingerprint.as_ref() == Some(&local),
                refusal,
            ),
            ModelChoice::Default {
                record,
                accepts_named,
                ..
            } => self.slot(
                None,
                record.clone(),
                |fingerprint, live| match fingerprint {
                    Some(_) => accepts_named,
                    None => record.is_some() && live.default_use() == record.as_deref(),
                },
                refusal,
            ),
        }
    }

    /// The worker for a call that names no model. It never takes a local
    /// worker's place with a cloud one, and never ends runs.
    pub(super) fn unnamed_worker(
        &self,
        choice: ModelChoice,
    ) -> Result<Arc<ProfileConnection>, WorkbenchError> {
        let refusal = Some((
            "busy",
            "Manvi is still running agents on another model. Try again when they have ended.",
        ));
        match choice {
            ModelChoice::Local(local) => self.slot(
                Some(local.clone()),
                None,
                |fingerprint, _| fingerprint.as_ref() == Some(&local),
                refusal,
            ),
            ModelChoice::Default {
                record,
                keeps_claude,
                ..
            } => self.slot(
                None,
                record,
                |fingerprint, _| {
                    keeps_claude || !matches!(fingerprint, Some(ModelSelection::Claude { .. }))
                },
                refusal,
            ),
            ModelChoice::UnpinnedLocal { record } => self.slot(
                None,
                record,
                |fingerprint, _| !matches!(fingerprint, Some(ModelSelection::Claude { .. })),
                refusal,
            ),
            ModelChoice::Unknown(_) => self.slot(None, None, |_, _| true, refusal),
        }
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::super::auto_verify::StartedBy;
    use super::*;
    use crate::harness::sidecar::{bind_test_binary, test_serial};
    use serde_json::json;

    fn local(model: &str) -> ModelSelection {
        ModelSelection::Local {
            base_url: "http://127.0.0.1:8000/v1".into(),
            model: model.into(),
        }
    }

    fn manvi(state: &str, mode: &str, typed: Option<ModelSelection>) -> ManviStatus {
        ManviStatus {
            state: state.into(),
            mode: mode.into(),
            typed,
            ..ManviStatus::default()
        }
    }

    fn of(state: &str, mode: &str, typed: Option<ModelSelection>) -> ModelChoice {
        ModelChoice::of(Some(&manvi(state, mode, typed)))
    }

    /// A state whose worker is a stand-in that answers every call, so that a
    /// run can be planted in it.
    fn with_host(f: impl FnOnce(&WorkbenchState)) {
        use std::os::unix::fs::PermissionsExt;
        let serial = test_serial();
        let dir = tempfile::tempdir().unwrap();
        let script = dir.path().join("manvi");
        std::fs::write(
            &script,
            r#"#!/bin/sh
promise='"withholds_provider_credentials":true,"withheld_provider_env":["ANTHROPIC_API_KEY"],"accepts_credential_fd":1'
if [ "$1" = version ]; then printf '{%s}\n' "$promise"; exit 0; fi
while IFS= read -r line; do
  id=$(printf '%s' "$line" | sed -n 's/^{"id":"\([0-9]*\)".*/\1/p')
  case "$line" in
    *'"op":"hello"'*) printf '{"id":"%s","ok":true,"result":{"protocol":1,"ops":["hello","work.runs.managed.prepare"],"posture":"host",%s}}\n' "$id" "$promise" ;;
    *) printf '{"id":"%s","ok":true,"result":{"ok":true}}\n' "$id" ;;
  esac
done
"#,
        )
        .unwrap();
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o700)).unwrap();
        let _binary = bind_test_binary(&serial, script.to_str().unwrap());
        let host = WorkbenchState::for_profile(&dir.path().join("profile.sqlite"));
        f(&host);
        host.retire_worker();
    }

    fn plant_run(host: &WorkbenchState, selection: ModelSelection) {
        host.worker_call(
            "work.runs.managed.prepare",
            json!({ "id": "run-1" }),
            Some(selection),
        )
        .unwrap();
    }

    fn code(result: Result<Arc<ProfileConnection>, WorkbenchError>) -> Option<String> {
        result.err().map(|e| e.code)
    }

    #[test]
    fn what_manvi_says_decides_the_worker() {
        assert_eq!(
            of("ready", "local", Some(local("m"))),
            ModelChoice::Local(local("m"))
        );
        assert!(matches!(
            of("ready", "local", None),
            ModelChoice::UnpinnedLocal { record: Some(_) }
        ));
        for (state, mode, named) in [
            ("ready", "bedrock", false),
            ("ready", "other", false),
            ("ready", "cloud", true),
            ("not_chosen", "cloud", true),
        ] {
            assert!(
                matches!(
                    of(state, mode, None),
                    ModelChoice::Default { record: Some(_), accepts_named, .. } if accepts_named == named
                ),
                "{state} {mode}"
            );
        }
        for state in ["failed", ""] {
            assert_eq!(
                of(state, "", None),
                ModelChoice::Unknown(UNREADABLE_MODEL),
                "{state}"
            );
        }
        assert_eq!(of("needs_update", "", None), ModelChoice::Unknown(OUTDATED));
        assert_eq!(
            of("not_installed", "", None),
            ModelChoice::Unknown(NOT_INSTALLED)
        );
        assert_eq!(
            ModelChoice::of(None),
            ModelChoice::Unknown(UNREADABLE_MODEL)
        );
    }

    #[test]
    fn a_press_goes_by_the_choice_it_was_judged_on_not_an_older_one() {
        with_host(|host| {
            let live = host
                .verification_worker(of("not_chosen", "cloud", None))
                .unwrap();
            let used = host
                .verification_target(
                    StartedBy::Person,
                    Ok(None),
                    || Some(manvi("not_chosen", "cloud", None)),
                    || manvi("ready", "local", Some(local("m"))),
                )
                .unwrap();
            assert!(!Arc::ptr_eq(&live, &used));
            assert!(matches!(
                &*crate::supervisor::lock_or_recover(&host.0.worker),
                Some((Some(on), _)) if *on == local("m")
            ));
        });
    }

    #[test]
    fn a_default_worker_started_under_another_choice_is_not_used() {
        with_host(|host| {
            let cloud = of("ready", "cloud", None);
            let before = host.verification_worker(cloud.clone()).unwrap();
            let same = host.verification_worker(cloud).unwrap();
            assert!(Arc::ptr_eq(&before, &same));
            let bedrock = of("ready", "bedrock", None);
            let after = host.verification_worker(bedrock).unwrap();
            assert!(!Arc::ptr_eq(&before, &after));
        });
        with_host(|host| {
            plant_run(host, local("m"));
            assert_eq!(
                code(host.verification_worker(of("ready", "bedrock", None))),
                Some(OTHER_MODEL.to_string())
            );
        });
    }

    #[test]
    fn a_local_choice_without_a_model_to_hold_it_to_is_not_checked() {
        with_host(|host| {
            let refused = host.verification_worker(of("ready", "local", None));
            assert_eq!(
                refused.err().map(|e| (e.code, e.message)),
                Some((NOT_SENT.to_string(), UNPINNED_LOCAL.to_string()))
            );
        });
    }

    #[test]
    fn a_failed_read_sends_nothing_even_with_a_stored_yes() {
        with_host(|host| {
            let live = host
                .verification_worker(of("ready", "cloud", None))
                .unwrap();
            let refused = host.verification_target(
                StartedBy::Automatic,
                Ok(Some(true)),
                || Some(manvi("failed", "", None)),
                || panic!("an automatic check asks once"),
            );
            assert_eq!(code(refused), Some(NOT_SENT.to_string()));
            assert!(Arc::ptr_eq(&live, &host.current_worker().unwrap()));
        });
    }

    #[test]
    fn a_call_that_names_no_model_keeps_a_claude_worker_only_when_cloud_is_chosen() {
        with_host(|host| {
            let claude = ModelSelection::Claude {
                model: "claude-sonnet-5-5".into(),
            };
            // No process is started until a call is made.
            let live = host.worker(Some(claude)).unwrap();
            let kept = host.unnamed_worker(of("ready", "cloud", None)).unwrap();
            assert!(Arc::ptr_eq(&live, &kept));
            let other = host
                .unnamed_worker(of("not_chosen", "cloud", None))
                .unwrap();
            assert!(!Arc::ptr_eq(&live, &other));
        });
    }

    #[test]
    fn a_call_that_names_no_model_keeps_a_local_worker_and_its_runs() {
        with_host(|host| {
            plant_run(host, local("m"));
            let live = host.current_worker().unwrap();
            for choice in [
                ModelChoice::Local(local("m")),
                of("ready", "cloud", None),
                ModelChoice::Unknown(UNREADABLE_MODEL),
            ] {
                let used = host.unnamed_worker(choice.clone()).unwrap();
                assert!(Arc::ptr_eq(&live, &used), "{choice:?}");
            }
            host.worker_call("work.enhancements.wake", json!({}), None)
                .ok();
            assert!(Arc::ptr_eq(&live, &host.current_worker().unwrap()));
            assert_eq!(
                code(host.unnamed_worker(ModelChoice::Local(local("other")))),
                Some("busy".to_string())
            );
        });
    }
}
