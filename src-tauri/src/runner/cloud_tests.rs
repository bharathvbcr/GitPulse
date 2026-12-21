// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! The AWS adapter against a fake `gitpulse-cloud` (`cloud_testdata/`), never a
//! real AWS call.

// Windows: the `#[cfg(unix)]` tests build `Fx`, whose `cloud-vms.json` names a
// `identity_file` that `CloudConfig::validate` requires to be a `/`-rooted path
// of `is_recorded_path` characters (a Windows temp path is neither), and whose
// helper is a POSIX shell script. Remote runners are unsupported on Windows
// (`service::platform_supported`; a provision there is refused before the
// helper runs, pinned in `runner_tests`). Everything that
// builds an `Fx` is gated, so on Windows its helpers are unused.
#![cfg_attr(not(unix), allow(dead_code, unused_imports))]

use super::*;
use crate::runner::error::Code;
use crate::runner::provision::BudgetCapConfig;
use crate::runner::registry::{self, RunnersFile};
use crate::runner::service::{Deps, RunnerService};
use crate::runner::ssh::SshEnv;
#[cfg(unix)]
use std::time::Instant;
use tempfile::TempDir;

const FAKE: &str = include_str!("cloud_testdata/fake-gitpulse-cloud");
const GOOD_KEY: &str = "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIexample";
const INSTANCE: &str = "i-0abc1234def567890";

struct Fx {
    dir: TempDir,
    helper: PathBuf,
    state: PathBuf,
}

impl Fx {
    /// A helper copy, a valid config, a key pair and a budget cap.
    fn new() -> Self {
        let dir = TempDir::new().unwrap();
        let helper = dir.path().join("gitpulse-cloud");
        std::fs::write(&helper, FAKE).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            std::fs::set_permissions(&helper, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        let ssh = dir.path().join("ssh");
        std::fs::create_dir(&ssh).unwrap();
        std::fs::write(ssh.join("id_ed25519"), "PRIVATE-KEY-MUST-NEVER-BE-SENT\n").unwrap();
        std::fs::write(
            ssh.join("id_ed25519.pub"),
            "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIlaptop me@laptop\n",
        )
        .unwrap();
        let state = dir.path().join(registry::FILE_NAME);
        let fx = Self { dir, helper, state };
        save_config(&config_path(&fx.state), &fx.config()).unwrap();
        fx.set_budget(Some(500), 10);
        fx
    }

    fn config(&self) -> CloudConfig {
        CloudConfig {
            version: 1,
            provider: "aws".into(),
            profile: Some("byok-test".into()),
            region: "us-east-1".into(),
            identity_file: Some(
                self.dir
                    .path()
                    .join("ssh/id_ed25519")
                    .to_str()
                    .unwrap()
                    .into(),
            ),
            user: None,
            owner_tag: "bharath".into(),
            monthly_budget_cap_cents: 0,
            arch: None,
            subnet_id: None,
            security_group_ids: vec![],
            instance_type: None,
            idle_destroy_after_s: None,
            max_lifetime_s: None,
            endpoint: None,
            host_public_key: None,
            oci_image: None,
            oci_runtime: None,
        }
    }

    fn set_budget(&self, cap: Option<u64>, spent: u64) {
        registry::save(
            Some(&self.state),
            &RunnersFile {
                version: registry::VERSION,
                runners: vec![],
                provision_budget: cap.map(|monthly_cap_cents| BudgetCapConfig {
                    monthly_cap_cents,
                    current_spend_cents: spent,
                    hard_stop: Some(true),
                }),
            },
        )
        .unwrap();
    }

    fn answer(&self, op: &str, body: &str, exit: i32) {
        std::fs::write(
            self.dir.path().join(format!("{op}.out")),
            format!("{body}\n"),
        )
        .unwrap();
        std::fs::write(self.dir.path().join(format!("{op}.exit")), exit.to_string()).unwrap();
    }

    fn provisioned(&self, key: &str) {
        self.answer(
            "provision",
            &format!(
                r#"{{"v":1,"ok":true,"op":"provision","result":{{"alias":"gp-cloud-1","user":"gitpulse","host":"203.0.113.7","host_public_key":"{key}","instance_id":"{INSTANCE}","region":"us-east-1","hourly_cost_cents":2}}}}"#
            ),
            0,
        );
    }

    fn failed(&self, op: &str, code: &str, message: &str, extra: &str, exit: i32) {
        self.answer(
            op,
            &format!(r#"{{"v":1,"ok":false,"op":"{op}","error":{{"code":"{code}","message":"{message}"{extra}}}}}"#),
            exit,
        );
    }

    fn requests(&self) -> Vec<Value> {
        std::fs::read_to_string(self.dir.path().join("requests.log"))
            .unwrap_or_default()
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect()
    }

    fn prov(&self) -> CloudProvisioner {
        CloudProvisioner::new(self.helper.clone(), self.state.clone()).with_timeouts(
            30,
            30,
            Duration::from_secs(5),
        )
    }
}

fn req() -> ProvisionRequest {
    ProvisionRequest {
        alias: "gp-cloud-1".into(),
        label: "Cloud Box".into(),
        kind: "ephemeral_cloud".into(),
        size: "small".into(),
        region: "us-east-1".into(),
        idle_destroy_after_s: 3600,
        estimated_hourly_cents: 2,
    }
}

#[test]
fn sizes_map_through_an_allowlist() {
    assert_eq!(instance_type("small", "arm64").unwrap(), "t4g.small");
    assert_eq!(instance_type("large", "x86_64").unwrap(), "t3.xlarge");
    for bad in ["", "huge", "t4g.small", "small; rm", "SMALL"] {
        assert!(instance_type(bad, "arm64").is_err(), "{bad}");
    }
    assert!(instance_type("small", "riscv").is_err());
}

#[cfg(unix)]
#[test]
fn config_is_checked_field_by_field() {
    let fx = Fx::new();
    assert!(fx.config().validate().is_ok());
    let mut cases: Vec<(&str, CloudConfig)> = Vec::new();
    for (name, edit) in [
        (
            "profile",
            (|c: &mut CloudConfig| c.profile = Some("a b; c".into())) as fn(&mut CloudConfig),
        ),
        ("empty profile", |c| c.profile = Some(String::new())),
        ("region", |c| c.region = "us east".into()),
        ("region path", |c| c.region = "../x".into()),
        ("relative key", |c| {
            c.identity_file = Some("id_ed25519".into())
        }),
        ("dotdot key", |c| {
            c.identity_file = Some("/Users/a/../b/id".into())
        }),
        ("quoted key", |c| {
            c.identity_file = Some("/Users/a/'id".into())
        }),
        ("root", |c| c.user = Some("root".into())),
        ("user", |c| c.user = Some("a;b".into())),
        ("owner", |c| c.owner_tag = String::new()),
        ("arch", |c| c.arch = Some("mips".into())),
        ("subnet", |c| c.subnet_id = Some("default".into())),
        ("sg", |c| c.security_group_ids = vec!["sg-xyz".into()]),
        ("version", |c| c.version = 2),
    ] {
        let mut c = fx.config();
        edit(&mut c);
        cases.push((name, c));
    }
    for (name, c) in cases {
        assert!(c.validate().is_err(), "{name} was accepted");
    }
    let mut ok = fx.config();
    ok.subnet_id = Some("subnet-0123456789abcdef0".into());
    ok.security_group_ids = vec!["sg-0123456789abcdef0".into()];
    ok.validate().unwrap();
}

#[cfg(unix)]
#[test]
fn config_round_trips_and_an_unusable_file_is_an_error_not_absence() {
    let fx = Fx::new();
    let path = config_path(&fx.state);
    assert_eq!(load_config(&path).unwrap(), fx.config());
    std::fs::write(&path, b"{ not json").unwrap();
    assert!(load_config(&path).unwrap_err().contains(CONFIG_FILE));
    std::fs::write(&path, vec![b' '; 20_000]).unwrap();
    assert!(load_config(&path).is_err());
    let mut bad = fx.config();
    bad.region = "nope".into();
    assert!(save_config(&path, &bad).is_err());
}

#[cfg(unix)]
#[test]
fn helper_resolution_prefers_the_explicit_path_and_never_falls_back_from_it() {
    let fx = Fx::new();
    assert_eq!(
        resolve_helper(Some(fx.helper.clone().into()), None),
        Some(fx.helper.clone())
    );
    // Explicitly pointed at a non-executable file: nothing, not the one beside the exe.
    let plain_file = fx.dir.path().join("data");
    std::fs::write(&plain_file, "x").unwrap();
    assert_eq!(
        resolve_helper(
            Some(plain_file.into()),
            Some(&fx.dir.path().join("gitpulse"))
        ),
        None
    );
    // Beside the executable.
    assert_eq!(
        resolve_helper(None, Some(&fx.dir.path().join("gitpulse"))),
        Some(fx.helper.clone())
    );
    assert_eq!(
        resolve_helper(Some("".into()), Some(&fx.dir.path().join("gitpulse"))),
        Some(fx.helper.clone())
    );
    assert_eq!(
        resolve_helper(None, Some(Path::new("/nonexistent/gitpulse"))),
        None
    );
    assert_eq!(resolve_helper(None, None), None);
}

#[cfg(unix)]
#[test]
fn it_is_configured_only_with_a_helper_a_state_dir_and_a_valid_config() {
    let fx = Fx::new();
    assert!(configured(Some(&fx.state), Some(fx.helper.clone())).is_some());
    assert!(
        configured(Some(&fx.state), None).is_none(),
        "no helper binary"
    );
    assert!(
        configured(None, Some(fx.helper.clone())).is_none(),
        "no state dir"
    );
    std::fs::remove_file(config_path(&fx.state)).unwrap();
    assert!(
        configured(Some(&fx.state), Some(fx.helper.clone())).is_none(),
        "no config"
    );
    std::fs::write(config_path(&fx.state), b"{}").unwrap();
    assert!(
        configured(Some(&fx.state), Some(fx.helper.clone())).is_none(),
        "unusable config"
    );
    // Configuring after the fact takes effect on the next call, no restart.
    save_config(&config_path(&fx.state), &fx.config()).unwrap();
    assert!(configured(Some(&fx.state), Some(fx.helper.clone())).is_some());
}

#[cfg(unix)]
#[test]
fn provision_sends_the_contract_request_and_maps_the_registration() {
    let fx = Fx::new();
    fx.provisioned(GOOD_KEY);
    let outcome = fx.prov().provision(&req()).unwrap();
    assert_eq!(outcome.resource_id, format!("us-east-1/{INSTANCE}"));
    assert_eq!(outcome.hourly_cost_cents, 2);
    let reg = &outcome.registration;
    assert_eq!(
        (reg.alias.as_str(), reg.user.as_str(), reg.host.as_str()),
        ("gp-cloud-1", "gitpulse", "203.0.113.7")
    );
    assert_eq!(reg.host_public_key, GOOD_KEY);
    assert_eq!(
        reg.identity_file.as_str(),
        fx.config().identity_file.as_deref().unwrap()
    );
    reg.validate().unwrap();

    let sent = fx.requests();
    assert_eq!(sent.len(), 1);
    let r = &sent[0];
    assert_eq!(
        (
            r["v"].as_u64(),
            r["op"].as_str(),
            r["region"].as_str(),
            r["profile"].as_str()
        ),
        (
            Some(1),
            Some("provision"),
            Some("us-east-1"),
            Some("byok-test")
        )
    );
    assert_eq!(r["timeout_s"].as_u64(), Some(30));
    let p = &r["params"];
    assert_eq!(p["instance_type"], "t4g.small");
    assert_eq!(p["arch"], "arm64");
    assert_eq!(p["user"], "gitpulse");
    assert_eq!(p["owner_tag"], "bharath");
    assert_eq!(p["idle_destroy_after_s"], 3600);
    assert_eq!(p["estimated_hourly_cents"], 2);
    assert_eq!(p["monthly_cap_cents"], 500);
    assert_eq!(p["current_spend_cents"], 10);
    assert!(p["client_token"]
        .as_str()
        .is_some_and(|t| t.starts_with("gp-") && t.len() == 27));
    assert_eq!(
        p["public_key"],
        "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIlaptop me@laptop"
    );
    let raw = std::fs::read_to_string(fx.dir.path().join("requests.log")).unwrap();
    assert!(
        !raw.contains("PRIVATE-KEY"),
        "the private key must never be sent"
    );
}

#[cfg(unix)]
#[test]
fn two_provisions_never_share_a_launch_token() {
    let fx = Fx::new();
    fx.provisioned(GOOD_KEY);
    fx.prov().provision(&req()).unwrap();
    fx.prov().provision(&req()).unwrap();
    let sent = fx.requests();
    assert_ne!(
        sent[0]["params"]["client_token"],
        sent[1]["params"]["client_token"]
    );
}

#[cfg(unix)]
#[test]
fn provision_without_a_cap_or_in_another_region_never_runs_the_helper() {
    let fx = Fx::new();
    fx.provisioned(GOOD_KEY);
    fx.set_budget(None, 0);
    let error = fx.prov().provision(&req()).unwrap_err();
    assert!(error.contains("budget cap"), "{error}");
    fx.set_budget(Some(0), 0);
    assert!(fx.prov().provision(&req()).is_err());
    fx.set_budget(Some(500), 0);
    let mut elsewhere = req();
    elsewhere.region = "eu-west-2".into();
    let error = fx.prov().provision(&elsewhere).unwrap_err();
    assert!(error.contains("configured region"), "{error}");
    let mut sized = req();
    sized.size = "t4g.metal".into();
    assert!(fx.prov().provision(&sized).is_err());
    let mut aliased = req();
    aliased.alias = "-oProxyCommand=x".into();
    assert!(fx.prov().provision(&aliased).is_err());
    assert!(
        fx.requests().is_empty(),
        "the helper must not have been run"
    );
}

#[cfg(unix)]
#[test]
fn a_missing_public_key_stops_before_the_helper() {
    let fx = Fx::new();
    std::fs::remove_file(fx.dir.path().join("ssh/id_ed25519.pub")).unwrap();
    let error = fx.prov().provision(&req()).unwrap_err();
    assert!(error.contains("public key"), "{error}");
    assert!(fx.requests().is_empty());
}

#[cfg(unix)]
#[test]
fn helper_errors_surface_with_the_instance_that_may_still_bill() {
    let fx = Fx::new();
    fx.failed("provision", "budget_exceeded", "cap exceeded", "", 3);
    let error = fx.prov().provision(&req()).unwrap_err();
    assert!(
        error.contains("cap exceeded") && error.contains("budget_exceeded"),
        "{error}"
    );

    fx.failed(
        "provision",
        "host_key_unavailable",
        "no key",
        &format!(r#","instance_id":"{INSTANCE}","cleaned_up":true"#),
        4,
    );
    let error = fx.prov().provision(&req()).unwrap_err();
    assert!(error.contains("has been terminated"), "{error}");

    fx.failed(
        "provision",
        "host_key_unavailable",
        "no key",
        &format!(r#","instance_id":"{INSTANCE}","cleaned_up":false"#),
        4,
    );
    let error = fx.prov().provision(&req()).unwrap_err();
    assert!(
        error.contains("may still be running")
            && error.contains(INSTANCE)
            && error.contains("us-east-1"),
        "{error}"
    );
}

#[cfg(unix)]
#[test]
fn an_unusable_helper_answer_is_a_failure_never_a_registration() {
    let fx = Fx::new();
    // Not JSON.
    fx.answer("provision", "boom", 0);
    assert!(fx
        .prov()
        .provision(&req())
        .unwrap_err()
        .contains("not JSON"));
    // Nothing at all.
    fx.answer("provision", "", 1);
    assert!(fx.prov().provision(&req()).is_err());
    // Success claimed with a failing exit status.
    fx.provisioned(GOOD_KEY);
    std::fs::write(fx.dir.path().join("provision.exit"), "4").unwrap();
    assert!(fx
        .prov()
        .provision(&req())
        .unwrap_err()
        .contains("exited 4"));
    // A different contract version.
    fx.answer("provision", r#"{"v":2,"ok":true,"result":{}}"#, 0);
    assert!(fx
        .prov()
        .provision(&req())
        .unwrap_err()
        .contains("contract version"));
    // Success without the fields that matter.
    fx.answer(
        "provision",
        r#"{"v":1,"ok":true,"result":{"alias":"gp-cloud-1"}}"#,
        0,
    );
    assert!(fx
        .prov()
        .provision(&req())
        .unwrap_err()
        .contains("missing fields"));
    // An answer about another VM.
    fx.answer(
        "provision",
        &format!(r#"{{"v":1,"ok":true,"result":{{"alias":"other","user":"u","host":"h","host_public_key":"{GOOD_KEY}","instance_id":"{INSTANCE}","region":"us-east-1"}}}}"#),
        0,
    );
    assert!(fx
        .prov()
        .provision(&req())
        .unwrap_err()
        .contains("different VM"));
}

#[cfg(unix)]
#[test]
fn an_oversized_answer_is_refused() {
    let fx = Fx::new();
    std::fs::write(fx.dir.path().join("flood"), "").unwrap();
    let error = fx.prov().provision(&req()).unwrap_err();
    assert!(
        error.contains("refused") || error.contains("larger") || error.contains("exceeded"),
        "{error}"
    );
}

#[cfg(unix)]
#[test]
fn the_helper_is_killed_at_its_deadline() {
    let fx = Fx::new();
    std::fs::write(fx.dir.path().join("provision.sleep"), "20").unwrap();
    let prov = CloudProvisioner::new(fx.helper.clone(), fx.state.clone()).with_timeouts(
        1,
        1,
        Duration::from_millis(700),
    );
    let started = Instant::now();
    let error = prov.provision(&req()).unwrap_err();
    assert!(
        started.elapsed() < crate::test_support::coverage_relaxed(Duration::from_secs(10)),
        "not bounded: {:?}",
        started.elapsed()
    );
    assert!(error.contains("did not finish"), "{error}");
}

#[cfg(unix)]
#[test]
fn teardown_runs_in_the_region_the_vm_is_in_and_maps_the_answer() {
    let fx = Fx::new();
    fx.answer("teardown", &format!(r#"{{"v":1,"ok":true,"op":"teardown","result":{{"instance_id":"{INSTANCE}","result":"destroyed"}}}}"#), 0);
    assert_eq!(
        fx.prov().teardown(&format!("eu-west-2/{INSTANCE}")),
        Teardown::Destroyed
    );
    let sent = fx.requests();
    assert_eq!(sent[0]["op"], "teardown");
    assert_eq!(
        sent[0]["region"], "eu-west-2",
        "the region comes from the resource id, not the config"
    );
    assert_eq!(sent[0]["params"]["instance_id"], INSTANCE);

    fx.answer("teardown", &format!(r#"{{"v":1,"ok":true,"op":"teardown","result":{{"instance_id":"{INSTANCE}","result":"already_gone"}}}}"#), 0);
    assert_eq!(
        fx.prov().teardown(&format!("us-east-1/{INSTANCE}")),
        Teardown::AlreadyGone
    );

    fx.failed("teardown", "not_managed", "not tagged", "", 3);
    assert!(
        matches!(fx.prov().teardown(&format!("us-east-1/{INSTANCE}")), Teardown::Failed(m) if m.contains("not tagged"))
    );

    fx.answer(
        "teardown",
        r#"{"v":1,"ok":true,"result":{"result":"maybe"}}"#,
        0,
    );
    assert!(matches!(
        fx.prov().teardown(&format!("us-east-1/{INSTANCE}")),
        Teardown::Failed(_)
    ));
}

#[cfg(unix)]
#[test]
fn teardown_of_a_foreign_resource_id_runs_nothing() {
    let fx = Fx::new();
    let before = fx.requests().len();
    for id in [
        "",
        INSTANCE,
        "42",
        "us-east-1/",
        "us-east-1/i-1; rm",
        "../x/i-0abc1234def567890",
        "us-east-1/vol-0abc1234def567890",
    ] {
        assert!(
            matches!(fx.prov().teardown(id), Teardown::Failed(_)),
            "{id:?}"
        );
    }
    assert_eq!(fx.requests().len(), before);
}

#[cfg(unix)]
#[test]
fn the_helper_never_sees_gitpulse_variables() {
    let fx = Fx::new();
    fx.provisioned(GOOD_KEY);
    fx.prov().provision(&req()).unwrap();
    let seen = std::fs::read_to_string(fx.dir.path().join("env.log")).unwrap_or_default();
    assert!(seen.trim().is_empty(), "the helper inherited {seen:?}");
}

fn service(fx: &Fx) -> RunnerService {
    RunnerService::new(Deps {
        state_path: Some(fx.state.clone()),
        ssh: SshEnv {
            ssh: PathBuf::from("/usr/bin/false"),
            config_file: None,
            known_hosts_file: None,
            control_dir: None,
        },
        multiplexing_note: None,
        confirm: Arc::new(|_, _| true),
        clock: Arc::new(|| 1_700_000_000_000),
        max_bundle_bytes: 1024 * 1024,
        provisioner: Some(Arc::new(fx.prov())),
        tokens: Arc::new(crate::runner::mac_signin::NoTokens),
    })
}

#[cfg(unix)]
#[test]
fn provision_and_teardown_through_the_service() {
    let fx = Fx::new();
    fx.provisioned(GOOD_KEY);
    fx.answer(
        "teardown",
        &format!(
            r#"{{"v":1,"ok":true,"result":{{"instance_id":"{INSTANCE}","result":"destroyed"}}}}"#
        ),
        0,
    );
    let svc = service(&fx);
    let vm = svc.provision_vm(req()).unwrap();
    let file = registry::load(Some(&fx.state)).unwrap();
    let record = file.runners[0].provisioner.clone().unwrap();
    assert_eq!(record.kind, KIND);
    assert_eq!(record.resource_id, format!("us-east-1/{INSTANCE}"));
    assert_eq!(file.provision_budget.unwrap().current_spend_cents, 12);
    assert_eq!(svc.teardown_vm(&vm.id, true).unwrap().result, "destroyed");
    let sent = fx.requests();
    assert_eq!(sent.last().unwrap()["op"], "teardown");
}

#[cfg(unix)]
#[test]
fn a_vm_that_cannot_be_registered_is_destroyed_not_left_billing() {
    let fx = Fx::new();
    // The helper hands back a VM whose host key is unusable: the registry
    // refuses it, and the instance that was just created must be torn down.
    fx.provisioned("garbage");
    fx.answer(
        "teardown",
        &format!(
            r#"{{"v":1,"ok":true,"result":{{"instance_id":"{INSTANCE}","result":"destroyed"}}}}"#
        ),
        0,
    );
    let svc = service(&fx);
    let error = svc.provision_vm(req()).unwrap_err();
    assert_eq!(error.code(), Some(Code::HostKeyUnknown));
    let sent = fx.requests();
    assert_eq!(sent.len(), 2, "provision, then teardown: {sent:?}");
    assert_eq!(sent[1]["op"], "teardown");
    assert_eq!(sent[1]["params"]["instance_id"], INSTANCE);
    assert!(registry::load(Some(&fx.state)).unwrap().runners.is_empty());
    assert!(!error.message().contains("could not be destroyed"));
}

#[cfg(unix)]
#[test]
fn a_failed_cleanup_is_said_aloud() {
    let fx = Fx::new();
    fx.provisioned("garbage");
    fx.failed("teardown", "aws_error", "throttled", "", 4);
    let error = service(&fx).provision_vm(req()).unwrap_err();
    assert_eq!(error.code(), Some(Code::HostKeyUnknown));
    let message = error.message();
    assert!(
        message.contains("could not be destroyed") && message.contains("cloud console"),
        "{message}"
    );
}

#[cfg(unix)]
#[test]
fn unified_cloud_vms_config_accepts_both_schemas_and_reconciles_instance_type_with_arch() {
    // 1. UI-saved schema (with provider, monthly_budget_cap_cents, instance_type, idle_destroy_after_s, max_lifetime_s)
    //    parses cleanly via cloud::load_config AND reconciles arch = x86_64 from t3.large.
    let fx = Fx::new();
    let ui_json = serde_json::json!({
        "version": 1,
        "provider": "aws",
        "region": "us-east-1",
        "profile": "byok-test",
        "owner_tag": "bharath",
        "monthly_budget_cap_cents": 2500,
        "identity_file": fx.dir.path().join("ssh/id_ed25519"),
        "instance_type": "t3.large",
        "idle_destroy_after_s": 1800,
        "max_lifetime_s": 7200
    });
    std::fs::write(
        config_path(&fx.state),
        serde_json::to_vec(&ui_json).unwrap(),
    )
    .unwrap();
    let loaded = load_config(&config_path(&fx.state)).unwrap();
    assert_eq!(
        loaded.resolved_instance_type_and_arch("small").unwrap(),
        ("t3.large".into(), "x86_64".into())
    );

    // 2. Mismatched arch + instance_type is refused.
    let mut bad = loaded.clone();
    bad.arch = Some("arm64".into());
    assert!(bad.validate().is_err());
    assert!(bad.resolved_instance_type_and_arch("small").is_err());

    // 3. Provision passes reconciled instance_type and max_lifetime_s.
    fx.provisioned(GOOD_KEY);
    let _ = fx.prov().provision(&req()).unwrap();
    let sent = fx.requests();
    assert_eq!(sent[0]["params"]["instance_type"], "t3.large");
    assert_eq!(sent[0]["params"]["arch"], "x86_64");
    assert_eq!(sent[0]["params"]["max_lifetime_s"], 7200);
}

/// The hourly figure the budget counts comes from the instance type the
/// request resolves to, not from what the caller typed.
#[cfg(unix)]
#[test]
fn the_hourly_estimate_comes_from_the_resolved_instance_type() {
    let fx = Fx::new();
    let mut config = fx.config();
    config.instance_type = None;
    save_config(&config_path(&fx.state), &config).unwrap();
    for (size, cents) in [("small", 2), ("medium", 7), ("large", 14)] {
        let mut asked = req();
        asked.size = size.into();
        asked.estimated_hourly_cents = 1;
        assert_eq!(fx.prov().hourly_cents(&asked), Ok(cents), "{size}");
    }
    // An explicit instance type in the table is priced from it, whatever the size or estimate.
    config.instance_type = Some("t3.large".into());
    config.arch = Some("x86_64".into());
    save_config(&config_path(&fx.state), &config).unwrap();
    let mut asked = req();
    asked.estimated_hourly_cents = 1;
    assert_eq!(fx.prov().hourly_cents(&asked), Ok(9));
}

/// An instance type outside the table is refused unless the caller supplies an
/// estimate: it is never priced at a default.
#[cfg(unix)]
#[test]
fn an_unpriced_instance_type_needs_the_callers_estimate() {
    let fx = Fx::new();
    let mut config = fx.config();
    config.instance_type = Some("m7i.4xlarge".into());
    save_config(&config_path(&fx.state), &config).unwrap();
    let mut asked = req();
    asked.estimated_hourly_cents = 0;
    let refused = fx.prov().hourly_cents(&asked).unwrap_err();
    assert!(
        refused.contains("m7i.4xlarge") && refused.contains("no price"),
        "{refused}"
    );
    asked.estimated_hourly_cents = 81;
    assert_eq!(fx.prov().hourly_cents(&asked), Ok(81));
}

#[cfg(unix)]
#[test]
fn registry_dispatches_all_supported_drivers_and_enforces_pinned_host_keys() {
    let fx = Fx::new();
    let id_file = fx
        .dir
        .path()
        .join("ssh/id_ed25519")
        .to_str()
        .unwrap()
        .to_string();

    // 1. aws_ec2 requires helper binary; without it, fails closed to None (UnconfiguredProvisioner).
    let mut aws_ec2_cfg = fx.config();
    aws_ec2_cfg.provider = PROVIDER_AWS_EC2.into();
    save_config(&config_path(&fx.state), &aws_ec2_cfg).unwrap();
    assert!(configured(Some(&fx.state), None).is_none());
    let aws_driver = configured(Some(&fx.state), Some(fx.helper.clone())).unwrap();
    assert_eq!(aws_driver.kind(), PROVIDER_AWS_EC2);

    // 2. ssh_generic works without AWS helper, requires pinned host key.
    let ssh_cfg = CloudConfig {
        version: 1,
        provider: PROVIDER_SSH_GENERIC.into(),
        region: "eu-central".into(),
        profile: None,
        owner_tag: "team:infra".into(),
        monthly_budget_cap_cents: 0,
        identity_file: Some(id_file.clone()),
        user: Some("waylode".into()),
        arch: Some("x86_64".into()),
        subnet_id: None,
        security_group_ids: vec![],
        instance_type: None,
        idle_destroy_after_s: Some(1800),
        max_lifetime_s: None,
        endpoint: Some("build-box.internal".into()),
        host_public_key: Some(GOOD_KEY.into()),
        oci_image: None,
        oci_runtime: None,
    };
    save_config(&config_path(&fx.state), &ssh_cfg).unwrap();
    let ssh_driver = configured(Some(&fx.state), None).unwrap();
    assert_eq!(ssh_driver.kind(), PROVIDER_SSH_GENERIC);
    let ssh_out = ssh_driver.provision(&req()).unwrap();
    assert_eq!(ssh_out.registration.host, "build-box.internal");
    assert_eq!(ssh_out.registration.host_public_key, GOOD_KEY);
    assert_eq!(
        ssh_driver.teardown(&ssh_out.resource_id),
        Teardown::Destroyed
    );

    // Missing pinned host key is refused (no TOFU).
    let mut no_key_ssh = ssh_cfg.clone();
    no_key_ssh.host_public_key = None;
    save_config(&config_path(&fx.state), &no_key_ssh).unwrap();
    let err = ssh_driver.provision(&req()).unwrap_err();
    assert!(err.contains("first connection"), "{err}");

    // 3. cloud_init dispatches, stages user-data + meta-data with embedded bootstrap.sh,
    //    and never embeds secrets.
    let mut ci_cfg = ssh_cfg.clone();
    ci_cfg.provider = PROVIDER_CLOUD_INIT.into();
    save_config(&config_path(&fx.state), &ci_cfg).unwrap();
    let ci_driver = configured(Some(&fx.state), None).unwrap();
    assert_eq!(ci_driver.kind(), PROVIDER_CLOUD_INIT);
    let ci_out = ci_driver.provision(&req()).unwrap();
    assert!(ci_out.resource_id.starts_with("cloud-init/"));
    let staged_dir = fx.dir.path().join("cloud-init").join(&req().alias);
    let ci_yaml_path = cloud_init_user_data_path(&fx.state, &req().alias).unwrap();
    assert_eq!(ci_yaml_path, staged_dir.join("user-data"));
    let staged_user_data = std::fs::read_to_string(&ci_yaml_path).unwrap();
    let staged_meta_data = std::fs::read_to_string(staged_dir.join("meta-data")).unwrap();
    assert!(staged_user_data.starts_with("#cloud-config"));
    assert!(staged_user_data.contains("write_files:"));
    assert!(staged_user_data.contains("path: /usr/local/share/waylode/bootstrap.sh"));
    assert!(staged_user_data.contains("permissions: '0755'"));
    assert!(staged_user_data.contains("xz-utils"));
    assert!(!staged_user_data.contains("PRIVATE-KEY"));
    assert!(staged_meta_data.contains("instance-id:"));
    assert!(staged_meta_data.contains("local-hostname: gp-cloud-1"));
    assert_eq!(ci_driver.teardown(&ci_out.resource_id), Teardown::Destroyed);
    assert!(!ci_yaml_path.exists());

    let userdata = render_cloud_init_user_data(
        "waylode",
        "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIlaptop me@laptop",
        Some("/workspace"),
    )
    .unwrap();
    assert!(userdata.starts_with("#cloud-config"));
    assert!(userdata.contains("write_files:"));
    assert!(userdata.contains("/usr/local/share/waylode/bootstrap.sh"));
    assert!(userdata.contains("--trust-folder '/workspace'"));
    assert!(!userdata.contains("PRIVATE KEY"));
    assert!(render_cloud_init_user_data("root", "ssh-ed25519 AAAA", None).is_err());
    assert!(
        render_cloud_init_user_data("waylode", "-----BEGIN OPENSSH PRIVATE KEY-----", None)
            .is_err()
    );

    // 4. oci_local runs podman, returns an OciExec transport pinned to the
    //    container ID, and maps a missing container to AlreadyGone; oci_remote
    //    refuses to provision (it has no transport into a remote container).
    let bin_dir = fx.dir.path().join("mock-bin");
    let containers_dir = fx.dir.path().join("mock-containers");
    std::fs::create_dir_all(&bin_dir).unwrap();
    std::fs::create_dir_all(&containers_dir).unwrap();
    let podman_log = fx.dir.path().join("podman.log");
    let ssh_log = fx.dir.path().join("ssh.log");

    let podman_script = format!(
        "#!/bin/sh\n\
         echo \"$*\" >> '{}'\n\
         sub=\"$1\"; shift\n\
         if [ \"$sub\" = \"run\" ]; then\n\
           name=\"\"\n\
           while [ $# -gt 0 ]; do\n\
             if [ \"$1\" = \"--name\" ]; then name=\"$2\"; shift 2; continue; fi\n\
             shift\n\
           done\n\
           touch '{}/'\"$name\"\n\
           printf 'c0ffee%058d\\n' 0\n\
           exit 0\n\
         elif [ \"$sub\" = \"rm\" ]; then\n\
           for arg in \"$@\"; do name=\"$arg\"; done\n\
           if [ -f '{}/'\"$name\" ]; then\n\
             rm -f '{}/'\"$name\"\n\
             exit 0\n\
           else\n\
             echo \"Error: no container with name or ID $name found: no such container\" >&2\n\
             exit 125\n\
           fi\n\
         fi\n\
         exit 0\n",
        podman_log.display(),
        containers_dir.display(),
        containers_dir.display(),
        containers_dir.display(),
    );
    crate::test_support::write_path_stub(&bin_dir, "podman", &podman_script, "");

    let ssh_script = format!(
        "#!/bin/sh\n\
         echo \"$*\" >> '{}'\n\
         exit 0\n",
        ssh_log.display(),
    );
    crate::test_support::write_path_stub(&bin_dir, "ssh", &ssh_script, "");

    let serial = crate::test_support::env::env_serial();
    let orig_path = std::env::var("PATH").unwrap_or_default();
    let env_bind = crate::test_support::env::bind_env(&serial)
        .set("PATH", format!("{}:{orig_path}", bin_dir.display()));

    let mut oci_local_cfg = ssh_cfg.clone();
    oci_local_cfg.provider = PROVIDER_OCI_LOCAL.into();
    oci_local_cfg.region = "local".into();
    oci_local_cfg.endpoint = None;
    oci_local_cfg.identity_file = None;
    oci_local_cfg.host_public_key = None;
    oci_local_cfg.oci_runtime = Some("podman".into());
    oci_local_cfg.oci_image = Some("ghcr.io/bharathvbcr/waylode-headless:v0.2.0".into());
    save_config(&config_path(&fx.state), &oci_local_cfg).unwrap();
    let oci_local = configured(Some(&fx.state), None).unwrap();
    assert_eq!(oci_local.kind(), PROVIDER_OCI_LOCAL);
    let oci_local_out = oci_local.provision(&req()).unwrap();
    assert_eq!(oci_local_out.registration.host, "127.0.0.1");
    assert_eq!(
        oci_local_out.registration.transport,
        RunnerTransport::OciExec {
            runtime: "podman".into(),
            container: format!("c0ffee{}", "0".repeat(58)),
            user: Some("waylode".into()),
            workdir: Some("/home/waylode/workspace".into()),
        }
    );
    let podman_calls = std::fs::read_to_string(&podman_log).unwrap();
    assert!(podman_calls.contains("run -d --name waylode-gp-cloud-1"));
    assert!(podman_calls.contains(":/home/waylode/workspace"));
    assert!(podman_calls.contains("sleep infinity"));
    assert_eq!(
        oci_local.teardown(&oci_local_out.resource_id),
        Teardown::Destroyed
    );
    // Second teardown of the already-removed container maps to AlreadyGone.
    assert_eq!(
        oci_local.teardown(&oci_local_out.resource_id),
        Teardown::AlreadyGone
    );

    let mut oci_remote_cfg = ssh_cfg.clone();
    oci_remote_cfg.provider = PROVIDER_OCI_REMOTE.into();
    oci_remote_cfg.region = "local".into();
    oci_remote_cfg.endpoint = Some("oci-host.internal".into());
    oci_remote_cfg.oci_runtime = Some("docker".into());
    oci_remote_cfg.oci_image = Some("ghcr.io/bharathvbcr/waylode-headless:v0.2.0".into());
    save_config(&config_path(&fx.state), &oci_remote_cfg).unwrap();
    let oci_remote = configured(Some(&fx.state), None).unwrap();
    assert_eq!(oci_remote.kind(), PROVIDER_OCI_REMOTE);
    // Registering the host would run agents outside any container, so
    // provisioning is refused before anything runs on that host.
    let err = oci_remote.provision(&req()).unwrap_err();
    assert!(err.contains("oci_remote cannot provision docker"), "{err}");
    assert!(
        !ssh_log.exists(),
        "no ssh command may run for a refused oci_remote"
    );
    // A container left by an earlier oci_remote is still removed over pinned ssh.
    assert_eq!(
        oci_remote.teardown("oci-remote/local/gp-cloud-1"),
        Teardown::Destroyed
    );
    let ssh_calls = std::fs::read_to_string(&ssh_log).unwrap();
    assert!(ssh_calls.contains("StrictHostKeyChecking=yes"));
    assert!(ssh_calls.contains("waylode@oci-host.internal"));
    assert!(ssh_calls.contains("docker"));

    drop(env_bind);
    drop(serial);

    // Reject unallowlisted OCI runtime.
    let mut bad_rt = oci_local_cfg;
    bad_rt.oci_runtime = Some("runc;rm".into());
    assert!(bad_rt.validate().is_err());
}

#[cfg(unix)]
#[test]
fn oci_local_runner_probes_over_exec_pipe_without_ssh_config_or_known_hosts() {
    let fx = Fx::new();
    let bin_dir = fx.dir.path().join("mock-bin");
    std::fs::create_dir_all(&bin_dir).unwrap();
    let exec_log = fx.dir.path().join("podman-exec.log");

    // Mock podman that handles `run`, `exec` (answering the probe script), and `rm`.
    let podman_script = format!(
        "#!/bin/sh\n\
         echo \"$*\" >> '{}'\n\
         sub=\"$1\"; shift\n\
         if [ \"$sub\" = \"run\" ]; then\n\
           printf 'feed%060d\\n' 0\n\
           exit 0\n\
         elif [ \"$sub\" = \"exec\" ]; then\n\
           # Consume stdin (probe script) and emit the expected probe marker output.\n\
           cat >/dev/null\n\
           printf 'WAYLODE-PROBE-BEGIN v1\\n'\n\
           printf 'os=Linux\\n'\n\
           printf 'arch=x86_64\\n'\n\
           printf 'login_path=/usr/local/bin:/usr/bin:/bin\\n'\n\
           printf 'login_path_helpers=ok\\n'\n\
           printf 'git_path=/usr/bin/git\\n'\n\
           printf 'git_version=git version 2.43.0\\n'\n\
           printf 'git_receive_pack=/usr/lib/git-core/git-receive-pack\\n'\n\
           printf 'git_upload_pack=/usr/lib/git-core/git-upload-pack\\n'\n\
           printf 'tmux_path=/usr/bin/tmux\\n'\n\
           printf 'tmux_version=tmux 3.4\\n'\n\
           printf 'waylode_ptyd_path=/usr/local/bin/waylode-ptyd\\n'\n\
           printf 'waylode_ptyd_version=0.2.0\\n'\n\
           printf 'waylode_ptyd_connect=yes\\n'\n\
           printf 'claude_path=/usr/local/bin/claude\\n'\n\
           printf 'claude_version=1.0.0\\n'\n\
           printf 'free_kib=52428800\\n'\n\
           printf 'runner_dir=ok\\n'\n\
           printf 'WAYLODE-PROBE-END\\n'\n\
           exit 0\n\
         elif [ \"$sub\" = \"rm\" ]; then\n\
           exit 0\n\
         fi\n\
         exit 0\n",
        exec_log.display(),
    );
    crate::test_support::write_path_stub(&bin_dir, "podman", &podman_script, "");

    let serial = crate::test_support::env::env_serial();
    let orig_path = std::env::var("PATH").unwrap_or_default();
    let env_bind = crate::test_support::env::bind_env(&serial)
        .set("PATH", format!("{}:{orig_path}", bin_dir.display()));

    let oci_local_cfg = CloudConfig {
        version: 1,
        provider: PROVIDER_OCI_LOCAL.into(),
        region: "local".into(),
        profile: None,
        owner_tag: "bharath".into(),
        monthly_budget_cap_cents: 0,
        identity_file: None,
        user: Some("waylode".into()),
        arch: Some("x86_64".into()),
        subnet_id: None,
        security_group_ids: vec![],
        instance_type: None,
        idle_destroy_after_s: Some(1800),
        max_lifetime_s: None,
        endpoint: None,
        host_public_key: None,
        oci_image: Some("ghcr.io/bharathvbcr/waylode-headless:v0.2.0".into()),
        oci_runtime: Some("podman".into()),
    };
    save_config(&config_path(&fx.state), &oci_local_cfg).unwrap();
    let driver = configured(Some(&fx.state), None).unwrap();

    // RunnerService has ssh=/usr/bin/false and NO ssh_config or known_hosts_file.
    let svc = RunnerService::new(Deps {
        state_path: Some(fx.state.clone()),
        ssh: SshEnv {
            ssh: PathBuf::from("/usr/bin/false"),
            config_file: None,
            known_hosts_file: None,
            control_dir: None,
        },
        multiplexing_note: None,
        confirm: Arc::new(|_, _| true),
        clock: Arc::new(|| 1_700_000_000_000),
        max_bundle_bytes: 1024 * 1024,
        provisioner: Some(driver),
        tokens: Arc::new(crate::runner::mac_signin::NoTokens),
    });

    let vm = svc.provision_vm(req()).unwrap();
    let saved = registry::load(Some(&fx.state)).unwrap();
    assert_eq!(saved.runners[0].ssh.config_file, None);
    assert_eq!(saved.runners[0].ssh.known_hosts_file, None);
    assert!(matches!(
        saved.runners[0].transport,
        RunnerTransport::OciExec { .. }
    ));

    let probe = svc.probe(&vm.id).unwrap();
    assert!(
        probe.ready,
        "probe should succeed over podman exec: {probe:?}"
    );
    let after_probe = registry::load(Some(&fx.state)).unwrap();
    assert_eq!(
        after_probe.runners[0]
            .tools
            .as_ref()
            .and_then(|t| t.waylode_ptyd.as_deref()),
        Some("/usr/local/bin/waylode-ptyd")
    );

    let log = std::fs::read_to_string(&exec_log).unwrap();
    // The exec targets the pinned container ID, not the container name.
    assert!(
        log.contains(&format!(
            "exec -i -u waylode -w /home/waylode/workspace feed{}",
            "0".repeat(60)
        )),
        "{log}"
    );

    let torn = svc.teardown_vm(&vm.id, true).unwrap();
    assert_eq!(torn.result, "destroyed");

    drop(env_bind);
    drop(serial);
}

/// A fake `podman`/`docker` for the exec-transport tests. `run -d --name N`
/// records N and prints a 64-hex ID derived from N; an existing N is a name
/// collision (exit 125); a `BAD_ID` marker makes `run` print a short ID.
/// `rm -f N` removes N or reports it missing; `exec` answers only for a
/// recorded ID. Every call is appended to `<state>/calls.log`.
#[cfg(unix)]
fn write_fake_oci_runtime(bin_dir: &Path, runtime: &str) -> PathBuf {
    let state = bin_dir.join(format!("{runtime}-state"));
    std::fs::create_dir_all(&state).unwrap();
    let script = format!(
        "#!/bin/sh\n\
         state='{state}'\n\
         printf '%s\\n' \"$*\" >> \"$state/calls.log\"\n\
         sub=\"$1\"; shift\n\
         case \"$sub\" in\n\
           run)\n\
             name=''\n\
             while [ $# -gt 0 ]; do\n\
               if [ \"$1\" = '--name' ]; then name=\"$2\"; shift 2; continue; fi\n\
               shift\n\
             done\n\
             if [ -f \"$state/name-$name\" ]; then\n\
               printf 'Error: the container name \"%s\" is already in use\\n' \"$name\" >&2\n\
               exit 125\n\
             fi\n\
             id=$(printf '%s' \"$name\" | od -An -tx1 | tr -d ' \\n')\n\
             id=$(printf '%s%064d' \"$id\" 0 | cut -c1-64)\n\
             printf '%s' \"$id\" > \"$state/name-$name\"\n\
             : > \"$state/id-$id\"\n\
             if [ -f \"$state/BAD_ID\" ]; then printf 'cid-%s\\n' \"$name\"; else printf '%s\\n' \"$id\"; fi\n\
             ;;\n\
           rm)\n\
             for arg in \"$@\"; do name=\"$arg\"; done\n\
             if [ ! -f \"$state/name-$name\" ]; then\n\
               printf 'Error: No such container: %s\\n' \"$name\" >&2\n\
               exit 1\n\
             fi\n\
             rm -f \"$state/id-$(cat \"$state/name-$name\")\" \"$state/name-$name\"\n\
             ;;\n\
           exec)\n\
             for arg in \"$@\"; do\n\
               if [ -f \"$state/id-$arg\" ]; then cat >/dev/null; exit 0; fi\n\
             done\n\
             printf 'Error: no such container\\n' >&2\n\
             exit 125\n\
             ;;\n\
           *) exit 2 ;;\n\
         esac\n",
        state = state.display(),
    );
    crate::test_support::write_path_stub(bin_dir, runtime, &script, "");
    state
}

#[cfg(unix)]
fn fake_container_id(name: &str) -> String {
    let hex: String = name.bytes().map(|b| format!("{b:02x}")).collect();
    format!("{hex:0<64}")[..64].to_string()
}

#[cfg(unix)]
fn oci_cfg(provider: &str, runtime: &str) -> CloudConfig {
    CloudConfig {
        version: 1,
        provider: provider.into(),
        region: "local".into(),
        profile: None,
        owner_tag: "team:infra".into(),
        monthly_budget_cap_cents: 0,
        identity_file: None,
        user: Some("waylode".into()),
        arch: Some("x86_64".into()),
        subnet_id: None,
        security_group_ids: vec![],
        instance_type: None,
        idle_destroy_after_s: Some(1800),
        max_lifetime_s: None,
        endpoint: None,
        host_public_key: None,
        oci_image: Some("ghcr.io/bharathvbcr/waylode-headless:v0.2.0".into()),
        oci_runtime: Some(runtime.into()),
    }
}

/// No argument of a container launch may publish a port or join another
/// network: the exec transport needs no listener at all.
#[cfg(unix)]
fn assert_publishes_nothing(argv: &[String]) {
    for arg in argv {
        assert!(
            !(arg == "-p"
                || arg == "-P"
                || arg.starts_with("-p=")
                || arg.starts_with("--publish")
                || arg.starts_with("--network")
                || arg.starts_with("--net")
                || arg == "--expose"),
            "container launch must not publish or network anything: {argv:?}"
        );
    }
}

/// Replaces #2265's `oci_provisioner_runs_podman_and_docker_pins_host_key_and_tears_down`
/// for the exec transport. The SSH assertions become their exec equivalents:
/// the loopback-only `-p 127.0.0.1:<port>:2222` bind becomes "no port is
/// published at all", the `authorized_keys` mount and host-key pin become a
/// pin on the container ID the launch reported, and the bad-host-key refusal
/// that removed the container becomes a bad-ID refusal that removes it.
#[cfg(unix)]
#[test]
fn oci_provisioner_runs_podman_and_docker_over_exec_pins_the_container_id_and_tears_down() {
    let fx = Fx::new();
    let bin_dir = fx.dir.path().join("fake-oci");
    std::fs::create_dir_all(&bin_dir).unwrap();
    let serial = crate::test_support::env::env_serial();
    let orig_path = std::env::var("PATH").unwrap_or_default();
    let env_bind = crate::test_support::env::bind_env(&serial)
        .set("PATH", format!("{}:{orig_path}", bin_dir.display()));

    for runtime in ["podman", "docker"] {
        let state = write_fake_oci_runtime(&bin_dir, runtime);
        save_config(
            &config_path(&fx.state),
            &oci_cfg(PROVIDER_OCI_LOCAL, runtime),
        )
        .unwrap();
        let oci = OciProvisioner::new(fx.state.clone(), false);
        let mut request = req();
        request.alias = format!("{}-{runtime}", req().alias);
        let name = format!("waylode-{}", request.alias);
        let id = fake_container_id(&name);

        let out = oci.provision(&request).unwrap();
        assert_eq!(
            out.resource_id,
            format!("oci-local/local/{}", request.alias)
        );
        assert_eq!(out.registration.host, "127.0.0.1");
        assert_eq!(out.registration.port, None);
        assert_eq!(out.registration.identity_file, "");
        assert_eq!(out.registration.host_public_key, "");
        assert_eq!(
            out.registration.transport,
            RunnerTransport::OciExec {
                runtime: runtime.into(),
                container: id.clone(),
                user: Some("waylode".into()),
                workdir: Some("/home/waylode/workspace".into()),
            }
        );
        // Every exec goes to the pinned ID, never to the reusable name.
        let spec = out
            .registration
            .transport
            .to_via_transport()
            .unwrap()
            .unwrap()
            .build_pipe_command(&["true".to_string()])
            .unwrap();
        assert_eq!(spec.program, runtime);
        assert!(spec.args.contains(&id), "{:?}", spec.args);
        assert!(!spec.args.contains(&name), "{:?}", spec.args);

        let calls = std::fs::read_to_string(state.join("calls.log")).unwrap();
        let run_line = calls.lines().find(|l| l.starts_with("run ")).unwrap();
        let workspace = oci.workspace_dir(&name);
        assert!(
            run_line.starts_with(&format!("run -d --name {name} ")),
            "{run_line}"
        );
        assert!(
            run_line.contains(&format!(
                "-v {}:/home/waylode/workspace",
                workspace.display()
            )),
            "{run_line}"
        );
        assert!(run_line.ends_with("sleep infinity"), "{run_line}");
        let run_argv: Vec<String> = run_line.split(' ').map(str::to_string).collect();
        assert_publishes_nothing(&run_argv);
        assert!(workspace.is_dir());

        assert_eq!(oci.teardown(&out.resource_id), Teardown::Destroyed);
        assert_eq!(oci.teardown(&out.resource_id), Teardown::AlreadyGone);
        let calls = std::fs::read_to_string(state.join("calls.log")).unwrap();
        assert_eq!(
            calls.matches(&format!("rm -f {name}")).count(),
            2,
            "{calls}"
        );
    }

    // The argv for both providers publishes nothing.
    let local = OciProvisioner::new(fx.state.clone(), false);
    let remote = OciProvisioner::new(fx.state.clone(), true);
    for runtime in ["podman", "docker"] {
        let cfg = oci_cfg(PROVIDER_OCI_LOCAL, runtime);
        assert_publishes_nothing(&local.run_argv(&cfg, "waylode-x").unwrap());
        assert_publishes_nothing(&remote.run_argv(&cfg, "waylode-x").unwrap());
    }

    // Through RunnerService: no ssh_config, no known_hosts, target names the ID.
    let podman_state = bin_dir.join("podman-state");
    save_config(
        &config_path(&fx.state),
        &oci_cfg(PROVIDER_OCI_LOCAL, "podman"),
    )
    .unwrap();
    let svc = RunnerService::new(Deps {
        state_path: Some(fx.state.clone()),
        ssh: SshEnv {
            ssh: PathBuf::from("/usr/bin/false"),
            config_file: None,
            known_hosts_file: None,
            control_dir: None,
        },
        multiplexing_note: None,
        confirm: Arc::new(|_, _| true),
        clock: Arc::new(|| 1_700_000_000_000),
        max_bundle_bytes: 1024 * 1024,
        provisioner: Some(Arc::new(OciProvisioner::new(fx.state.clone(), false))),
        tokens: Arc::new(crate::runner::mac_signin::NoTokens),
    });
    let mut svc_req = req();
    svc_req.alias = "gp-oci-svc".into();
    let view = svc.provision_vm(svc_req.clone()).unwrap();
    let stored = registry::load(Some(&fx.state))
        .unwrap()
        .runners
        .into_iter()
        .find(|r| r.id == view.id)
        .unwrap();
    let svc_id = fake_container_id("waylode-gp-oci-svc");
    assert_eq!(stored.target, format!("podman://{svc_id}"));
    assert_eq!(stored.ssh.config_file, None);
    assert_eq!(stored.ssh.known_hosts_file, None);
    assert_eq!(svc.teardown_vm(&view.id, true).unwrap().result, "destroyed");
    assert!(!podman_state.join("name-waylode-gp-oci-svc").exists());

    // A name collision refuses and never removes the container it collided with.
    save_config(
        &config_path(&fx.state),
        &oci_cfg(PROVIDER_OCI_LOCAL, "podman"),
    )
    .unwrap();
    std::fs::write(podman_state.join("name-waylode-gp-taken"), "someone-else").unwrap();
    let mut taken = req();
    taken.alias = "gp-taken".into();
    let err = local.provision(&taken).unwrap_err();
    assert!(err.contains("already in use"), "{err}");
    assert!(podman_state.join("name-waylode-gp-taken").exists());
    let calls = std::fs::read_to_string(podman_state.join("calls.log")).unwrap();
    assert!(!calls.contains("rm -f waylode-gp-taken"), "{calls}");

    // A launch that does not report a full ID fails closed and removes the
    // container it started.
    std::fs::write(podman_state.join("BAD_ID"), "").unwrap();
    let mut bad = req();
    bad.alias = "gp-bad-id".into();
    let err = local.provision(&bad).unwrap_err();
    assert!(err.contains("cannot be pinned"), "{err}");
    let calls = std::fs::read_to_string(podman_state.join("calls.log")).unwrap();
    assert!(calls.contains("rm -f waylode-gp-bad-id"), "{calls}");
    assert!(!podman_state.join("name-waylode-gp-bad-id").exists());
    std::fs::remove_file(podman_state.join("BAD_ID")).unwrap();

    // oci_remote refuses before any runtime or ssh command runs.
    let before = std::fs::read_to_string(podman_state.join("calls.log")).unwrap();
    let mut remote_cfg = oci_cfg(PROVIDER_OCI_REMOTE, "podman");
    remote_cfg.endpoint = Some("oci-host.internal".into());
    remote_cfg.identity_file = Some(fx.dir.path().join("ssh/id_ed25519").display().to_string());
    remote_cfg.host_public_key = Some(GOOD_KEY.into());
    save_config(&config_path(&fx.state), &remote_cfg).unwrap();
    let err = remote.provision(&req()).unwrap_err();
    assert!(err.contains("oci_remote cannot provision podman"), "{err}");
    assert_eq!(
        std::fs::read_to_string(podman_state.join("calls.log")).unwrap(),
        before
    );

    drop(env_bind);
    drop(serial);
}

/// `sh: docker: not found` means the runtime is missing, not the container:
/// the container may still be running, so teardown must not call it gone.
#[cfg(unix)]
#[test]
fn oci_teardown_with_a_missing_runtime_fails_instead_of_reporting_already_gone() {
    let fx = Fx::new();
    let bin_dir = fx.dir.path().join("no-runtime");
    crate::test_support::write_path_stub(
        &bin_dir,
        "docker",
        "#!/bin/sh\nprintf 'sh: docker: not found\\n' >&2\nexit 127\n",
        "",
    );
    let serial = crate::test_support::env::env_serial();
    let orig_path = std::env::var("PATH").unwrap_or_default();
    let env_bind = crate::test_support::env::bind_env(&serial)
        .set("PATH", format!("{}:{orig_path}", bin_dir.display()));
    save_config(
        &config_path(&fx.state),
        &oci_cfg(PROVIDER_OCI_LOCAL, "docker"),
    )
    .unwrap();
    let oci = OciProvisioner::new(fx.state.clone(), false);
    match oci.teardown("oci-local/local/gp-cloud-1") {
        Teardown::Failed(why) => assert!(why.contains("exit 127"), "{why}"),
        other => panic!("a missing runtime must fail teardown, got {other:?}"),
    }
    drop(env_bind);
    drop(serial);
}
