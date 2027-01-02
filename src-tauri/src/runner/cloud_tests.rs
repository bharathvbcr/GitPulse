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
                    period_ym: None,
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
        max_lifetime_s: None,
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
    // No lifetime set: 24 hours at 2 cents are reserved on top of the 10 spent,
    // and the helper is told the lifetime that was reserved.
    assert_eq!(record.reserved_cents, Some(48));
    assert_eq!(file.provision_budget.unwrap().current_spend_cents, 58);
    assert_eq!(fx.requests()[0]["params"]["max_lifetime_s"], 24 * 3600);
    assert_eq!(svc.teardown_vm(&vm.id, true).unwrap().result, "destroyed");
    // Torn down at once, it keeps one billed hour and gives back the rest.
    let after = registry::load(Some(&fx.state)).unwrap();
    assert_eq!(after.provision_budget.unwrap().current_spend_cents, 12);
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

    // 4. A lifetime on the request wins over the configured one.
    let mut shorter = req();
    shorter.max_lifetime_s = Some(3600);
    let _ = fx.prov().provision(&shorter).unwrap();
    assert_eq!(fx.requests()[1]["params"]["max_lifetime_s"], 3600);
}

/// Without a lifetime on the request, the one in `cloud-vms.json` is what the
/// budget reserves.
#[cfg(unix)]
#[test]
fn the_configured_lifetime_is_what_the_budget_reserves() {
    let fx = Fx::new();
    let mut config = fx.config();
    config.max_lifetime_s = Some(7200);
    save_config(&config_path(&fx.state), &config).unwrap();
    fx.provisioned(GOOD_KEY);
    service(&fx).provision_vm(req()).unwrap();
    let file = registry::load(Some(&fx.state)).unwrap();
    let record = file.runners[0].provisioner.clone().unwrap();
    assert_eq!(record.reserved_cents, Some(4));
    assert_eq!(file.provision_budget.unwrap().current_spend_cents, 14);
    assert_eq!(fx.requests()[0]["params"]["max_lifetime_s"], 7200);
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
    assert!(userdata.contains("  - bubblewrap\n"));
    assert!(userdata.contains("    sudo: false\n"));
    assert!(userdata.contains("apt-cache show passt"));
    assert!(userdata.contains("apt-get install -y --no-install-recommends passt || true"));
    assert!(
        userdata.len() <= 16 * 1024,
        "rendered cloud-init user-data must stay within 16 KiB EC2 limit (got {} bytes)",
        userdata.len()
    );
    assert!(userdata.contains("write_files:"));
    assert!(userdata.contains("/usr/local/share/waylode/bootstrap.sh"));
    assert!(userdata.contains("--trust-folder '/workspace'"));
    assert!(!userdata.contains("PRIVATE KEY"));
    // Even with a 4096-bit RSA public key (~750 bytes), rendered user-data stays under 16 KiB.
    let rsa_key = format!("ssh-rsa {} me@laptop", "A".repeat(724));
    let rsa_userdata =
        render_cloud_init_user_data("waylode", &rsa_key, Some("/workspace")).unwrap();
    assert!(
        rsa_userdata.len() <= 16 * 1024,
        "rendered cloud-init user-data with RSA key must stay within 16 KiB (got {} bytes)",
        rsa_userdata.len()
    );
    assert!(render_cloud_init_user_data("root", "ssh-ed25519 AAAA", None).is_err());
    assert!(
        render_cloud_init_user_data("waylode", "-----BEGIN OPENSSH PRIVATE KEY-----", None)
            .is_err()
    );

    // 4. oci_local runs podman, returns an OciExec transport pinned to the
    //    container ID, removes that ID, and maps a missing container to
    //    AlreadyGone; an oci_remote record without a container ID is refused.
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
           touch '{}/'\"$(printf 'c0ffee%058d' 0)\"\n\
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
            workdir: Some("/home/waylode".into()),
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
    // Provisioning over the pinned ssh, then exec, is covered with a fake ssh
    // in `oci_remote_*` below (this driver would run the real /usr/bin/ssh). A
    // record that does not name the container's ID is never removed by name,
    // and nothing is run on the host to find out.
    match oci_remote.teardown("oci-remote/local/gp-cloud-1") {
        Teardown::Failed(why) => assert!(why.contains("will not remove one by name"), "{why}"),
        other => panic!("an unpinned oci_remote record must not be torn down: {other:?}"),
    }
    assert!(
        !ssh_log.exists(),
        "no ssh command may run for an unpinned oci_remote record"
    );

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
            "exec -i -u waylode -w /home/waylode feed{}",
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
/// `rm -f X` removes the container X names (by ID or name) or reports it
/// missing; `exec` answers only for a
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
             if [ -f \"$state/id-$name\" ]; then\n\
               for entry in \"$state\"/name-*; do\n\
                 [ \"$(cat \"$entry\")\" = \"$name\" ] && rm -f \"$entry\"\n\
               done\n\
               rm -f \"$state/id-$name\"\n\
               exit 0\n\
             fi\n\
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
            format!("oci-local/local/{}/{runtime}/{id}", request.alias)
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
                workdir: Some("/home/waylode".into()),
            }
        );
        // Every exec goes to the pinned ID, never to the reusable name.
        let spec = out
            .registration
            .transport
            .container_via()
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
        // Teardown removes the pinned ID, never the reusable name.
        let calls = std::fs::read_to_string(state.join("calls.log")).unwrap();
        assert_eq!(calls.matches(&format!("rm -f {id}")).count(), 2, "{calls}");
        assert!(!calls.contains(&format!("rm -f {name}")), "{calls}");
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

/// A local record that pins its container is removed by that ID, and a missing
/// runtime is still a failure there, never "already gone".
#[cfg(unix)]
#[test]
fn oci_teardown_of_a_pinned_id_with_a_missing_runtime_fails() {
    let fx = Fx::new();
    let bin_dir = fx.dir.path().join("no-runtime");
    crate::test_support::write_path_stub(
        &bin_dir,
        "podman",
        "#!/bin/sh\nprintf '%s\\n' \"$*\" >> \"$(dirname \"$0\")/calls.log\"\nprintf 'sh: podman: not found\\n' >&2\nexit 127\n",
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
    let id = "e".repeat(64);
    // The runtime recorded in the id is used, not the one configured now.
    match oci.teardown(&format!("oci-local/local/gp-cloud-1/podman/{id}")) {
        Teardown::Failed(why) => assert!(why.contains("exit 127"), "{why}"),
        other => panic!("a missing runtime must fail teardown, got {other:?}"),
    }
    let calls = std::fs::read_to_string(bin_dir.join("calls.log")).unwrap();
    assert_eq!(calls.trim(), format!("rm -f {id}"));
    drop(env_bind);
    drop(serial);
}

// ------------------------------------------------ oci_remote: ssh, then exec

#[cfg(unix)]
const FAKE_SSH: &str = include_str!("testdata/fake-ssh");
#[cfg(unix)]
const FAKE_OCI_RUNTIME: &str = include_str!("testdata/fake-oci-runtime");
#[cfg(unix)]
const OTHER_KEY: &str = "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIchanged";
#[cfg(unix)]
const IMAGE: &str = "ghcr.io/bharathvbcr/waylode-headless:v0.2.0";

#[cfg(unix)]
fn write_exec(path: &Path, body: &str) {
    use std::os::unix::fs::PermissionsExt as _;
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, body).unwrap();
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
}

/// A fake host reached by `testdata/fake-ssh`, which is strict about its host
/// key (`GOOD_KEY`) and runs each remote command under `sh -c` with the fake
/// `podman` and `docker` (`testdata/fake-oci-runtime`) first on its PATH.
#[cfg(unix)]
struct FakeHost {
    ssh: PathBuf,
    runners: PathBuf,
    machine: PathBuf,
}

#[cfg(unix)]
impl FakeHost {
    fn new(fx: &Fx, alias: &str) -> Self {
        let root = fx.dir.path().join("hosts");
        let ssh = root.join("fake-ssh");
        write_exec(&ssh, FAKE_SSH);
        let runners = root.join("runners");
        let machine = runners.join(alias);
        for runtime in ["podman", "docker"] {
            write_exec(&machine.join("bin").join(runtime), FAKE_OCI_RUNTIME);
        }
        std::fs::create_dir_all(machine.join("home")).unwrap();
        std::fs::write(machine.join("hostkey"), GOOD_KEY).unwrap();
        Self {
            ssh,
            runners,
            machine,
        }
    }

    /// `(alias, remote command)` of every ssh call to any fake host.
    fn ssh_log(&self) -> Vec<(String, String)> {
        std::fs::read_to_string(self.runners.join("ssh.log"))
            .unwrap_or_default()
            .lines()
            .filter_map(|l| l.split_once('\t'))
            .map(|(a, c)| (a.to_string(), c.to_string()))
            .collect()
    }

    /// The remote commands that ran something (`ssh -G` runs nothing).
    fn commands(&self) -> Vec<String> {
        self.ssh_log()
            .into_iter()
            .map(|(_, c)| c)
            .filter(|c| !c.is_empty())
            .collect()
    }

    fn runtime_log(&self) -> String {
        std::fs::read_to_string(self.machine.join("runtime.log")).unwrap_or_default()
    }

    fn container_home(&self, id: &str) -> PathBuf {
        self.machine.join("containers").join(id).join("home")
    }

    /// The argv of the latest `exec`, as the container received it.
    fn last_exec_argv(&self) -> Vec<String> {
        let dir = self.machine.join("exec");
        let n = std::fs::read_dir(&dir).unwrap().count();
        let raw = std::fs::read(dir.join(format!("{}.argv", n - 1))).unwrap();
        raw.split(|b| *b == 0)
            .map(|w| String::from_utf8(w.to_vec()).unwrap())
            .collect::<Vec<_>>()
            .split_last()
            .map(|(last, rest)| {
                assert!(last.is_empty(), "every word ends in NUL");
                rest.to_vec()
            })
            .unwrap()
    }

    fn set_host_key(&self, key: &str) {
        std::fs::write(self.machine.join("hostkey"), key).unwrap();
    }
}

#[cfg(unix)]
fn oci_remote_cfg(fx: &Fx, runtime: &str) -> CloudConfig {
    let mut cfg = oci_cfg(PROVIDER_OCI_REMOTE, runtime);
    cfg.endpoint = Some("oci-host.internal".into());
    cfg.identity_file = Some(fx.dir.path().join("ssh/id_ed25519").display().to_string());
    cfg.host_public_key = Some(GOOD_KEY.into());
    cfg
}

#[cfg(unix)]
fn provisioner_pins(fx: &Fx, alias: &str) -> (PathBuf, PathBuf) {
    (
        fx.dir
            .path()
            .join("runner-known-hosts")
            .join(format!("oci-remote-{alias}.known_hosts")),
        fx.dir
            .path()
            .join("runner-ssh-configs")
            .join(format!("oci-remote-{alias}.ssh_config")),
    )
}

/// The remote command an `exec` into `id` starts with, as sent over ssh.
#[cfg(unix)]
fn exec_prefix(runtime: &str, id: &str) -> String {
    format!("exec '{runtime}' 'exec' '-i' '-u' 'waylode' '-w' '/home/waylode' '{id}'")
}

/// oci_remote, end to end against a fake host, for podman and docker: the
/// container is started over the pinned ssh with nothing published, pinned by
/// the ID the host's runtime printed, and torn down by that ID over the host
/// key pinned at provision. A container that later took the same name is never
/// touched.
#[cfg(unix)]
#[test]
fn oci_remote_provisions_over_pinned_ssh_and_tears_down_the_pinned_id() {
    let fx = Fx::new();
    for runtime in ["podman", "docker"] {
        let alias = format!("gp-{runtime}");
        let host = FakeHost::new(&fx, &alias);
        save_config(&config_path(&fx.state), &oci_remote_cfg(&fx, runtime)).unwrap();
        let oci = OciProvisioner::new(fx.state.clone(), true).with_ssh(host.ssh.clone());
        let mut request = req();
        request.alias = alias.clone();
        let name = format!("waylode-{alias}");
        let id = fake_container_id(&name);

        let calls_before = host.commands().len();
        let out = oci.provision(&request).unwrap();
        assert_eq!(
            out.resource_id,
            format!("oci-remote/local/{alias}/{runtime}/{id}")
        );
        assert_eq!(out.registration.alias, alias);
        assert_eq!(out.registration.host, "oci-host.internal");
        assert_eq!(out.registration.user, "waylode");
        assert_eq!(out.registration.host_public_key, GOOD_KEY);
        assert_eq!(
            out.registration.transport,
            RunnerTransport::OciRemoteExec {
                runtime: runtime.into(),
                container: id.clone(),
                user: Some("waylode".into()),
                workdir: Some("/home/waylode".into()),
            }
        );
        out.registration.validate().unwrap();

        // One ssh call: the runtime's `run`, as single-quoted words, nothing
        // mounted and nothing published.
        let commands = host.commands();
        assert_eq!(
            &commands[calls_before..],
            [format!(
                "exec '{runtime}' 'run' '-d' '--name' '{name}' '{IMAGE}' 'sleep' 'infinity'"
            )]
        );
        assert_eq!(
            host.runtime_log(),
            format!("{runtime} [run] [-d] [--name] [{name}] [{IMAGE}] [sleep] [infinity]\n")
        );
        assert!(host.container_home(&id).is_dir());
        let (known_hosts, config) = provisioner_pins(&fx, &alias);
        let pinned = std::fs::read_to_string(&known_hosts).unwrap();
        assert!(pinned.contains(GOOD_KEY), "{pinned}");
        assert!(std::fs::read_to_string(&config)
            .unwrap()
            .contains("HostName oci-host.internal"));
        {
            use std::os::unix::fs::PermissionsExt as _;
            for pin in [&known_hosts, &config] {
                let mode = std::fs::metadata(pin).unwrap().permissions().mode() & 0o777;
                assert_eq!(mode, 0o600, "{}", pin.display());
            }
        }

        // Teardown removes exactly the pinned ID, and forgets the pins.
        assert_eq!(oci.teardown(&out.resource_id), Teardown::Destroyed);
        assert_eq!(
            host.commands().last().unwrap(),
            &format!("exec '{runtime}' 'rm' '-f' '{id}'")
        );
        assert!(!host.container_home(&id).exists());
        assert!(!known_hosts.exists() && !config.exists());

        // Provisioned again, then replaced behind Waylode's back by another
        // container under the same name: teardown finds its own ID gone, says
        // so, and leaves the newcomer alone.
        let again = oci.provision(&request).unwrap();
        let containers = host.machine.join("containers");
        std::fs::remove_dir_all(containers.join(&id)).unwrap();
        let newcomer = "f".repeat(64);
        std::fs::create_dir_all(containers.join(&newcomer).join("home")).unwrap();
        std::fs::write(containers.join(format!("name-{name}")), &newcomer).unwrap();
        assert_eq!(oci.teardown(&again.resource_id), Teardown::AlreadyGone);
        assert!(
            containers.join(&newcomer).is_dir(),
            "the newcomer was removed"
        );
        assert!(!host.runtime_log().contains(&format!("[rm] [-f] [{name}]")));
    }
}

/// Every way oci_remote can be wrong fails closed: a changed host key, a
/// missing runtime, an ID that cannot be pinned, no pinned key, a record that
/// does not name its container, and pins that are gone.
#[cfg(unix)]
#[test]
fn oci_remote_refuses_a_changed_host_key_a_missing_runtime_and_an_unpinned_container() {
    let fx = Fx::new();
    let alias = req().alias;
    let host = FakeHost::new(&fx, &alias);
    let oci = OciProvisioner::new(fx.state.clone(), true).with_ssh(host.ssh.clone());
    let (known_hosts, config) = provisioner_pins(&fx, &alias);
    save_config(&config_path(&fx.state), &oci_remote_cfg(&fx, "podman")).unwrap();
    let name = format!("waylode-{alias}");
    let id = fake_container_id(&name);

    // The host answers with another key: refused in OpenSSH's words, before
    // the runtime ran, and the pins written for this attempt are removed.
    host.set_host_key(OTHER_KEY);
    let err = oci.provision(&req()).unwrap_err();
    assert!(err.contains("not the one on record"), "{err}");
    assert_eq!(host.runtime_log(), "");
    assert!(!known_hosts.exists() && !config.exists());
    host.set_host_key(GOOD_KEY);

    // Provisioned, then the host's key changes: teardown refuses, the
    // container is kept, and so are the pins it will need.
    let out = oci.provision(&req()).unwrap();
    host.set_host_key(OTHER_KEY);
    match oci.teardown(&out.resource_id) {
        Teardown::Failed(why) => assert!(why.contains("not the one on record"), "{why}"),
        other => panic!("a changed host key must fail teardown, got {other:?}"),
    }
    assert!(host.container_home(&id).is_dir());
    assert!(known_hosts.exists() && config.exists());
    host.set_host_key(GOOD_KEY);

    // The runtime is missing on the host: `exec` says "not found" (exit 127),
    // which is never "already gone".
    let real_runtime = std::fs::read(host.machine.join("bin/podman")).unwrap();
    write_exec(
        &host.machine.join("bin/podman"),
        "#!/bin/sh\necho 'sh: 1: podman: not found' >&2\nexit 127\n",
    );
    match oci.teardown(&out.resource_id) {
        Teardown::Failed(why) => assert!(why.contains("not installed"), "{why}"),
        other => panic!("a missing runtime must fail teardown, got {other:?}"),
    }
    assert!(host.container_home(&id).is_dir());
    let mut other_alias = req();
    other_alias.alias = "gp-no-runtime".into();
    let other = FakeHost::new(&fx, "gp-no-runtime");
    write_exec(
        &other.machine.join("bin/podman"),
        "#!/bin/sh\necho 'sh: 1: podman: not found' >&2\nexit 127\n",
    );
    let err = oci.provision(&other_alias).unwrap_err();
    assert!(
        err.contains("not installed") && err.contains("exit 127"),
        "{err}"
    );
    let (other_kh, other_cfg) = provisioner_pins(&fx, "gp-no-runtime");
    assert!(!other_kh.exists() && !other_cfg.exists());
    std::fs::write(host.machine.join("bin/podman"), real_runtime).unwrap();
    assert_eq!(oci.teardown(&out.resource_id), Teardown::Destroyed);

    // The runtime does not print a full ID: refused, and the container this
    // call started is removed by the name it gave it, over the same pin.
    std::fs::write(host.machine.join("BAD_ID"), "").unwrap();
    let err = oci.provision(&req()).unwrap_err();
    assert!(err.contains("cannot be pinned"), "{err}");
    assert!(host
        .commands()
        .last()
        .unwrap()
        .ends_with(&format!("'podman' 'rm' '-f' '{name}'")));
    assert!(!host.container_home(&id).exists());
    assert!(!known_hosts.exists() && !config.exists());
    std::fs::remove_file(host.machine.join("BAD_ID")).unwrap();

    // No pinned host key: refused before any ssh.
    let calls = host.ssh_log().len();
    let mut unpinned = oci_remote_cfg(&fx, "podman");
    unpinned.host_public_key = None;
    save_config(&config_path(&fx.state), &unpinned).unwrap();
    let err = oci.provision(&req()).unwrap_err();
    assert!(err.contains("never trusts"), "{err}");
    // A region that would split the resource id is refused too.
    let mut bad_region = oci_remote_cfg(&fx, "podman");
    bad_region.region = "us/east".into();
    if save_config(&config_path(&fx.state), &bad_region).is_ok() {
        assert!(oci.provision(&req()).is_err());
    }
    save_config(&config_path(&fx.state), &oci_remote_cfg(&fx, "podman")).unwrap();

    // Records that do not pin a container, or whose pins are gone, are never
    // acted on, and nothing is run on the host to find out.
    for (resource_id, says) in [
        (
            "oci-remote/local/gp-cloud-1".to_string(),
            "will not remove one by name",
        ),
        (
            "oci-remote/local/gp-cloud-1/podman/waylode-gp-cloud-1".to_string(),
            "not a valid",
        ),
        (format!("oci-remote/local/gp-cloud-1/runc/{id}"), "podman"),
        (
            format!("oci-local/local/gp-cloud-1/podman/{id}"),
            "not a valid",
        ),
        (
            format!("oci-remote/local/gp-cloud-1/podman/{id}"),
            "missing",
        ),
    ] {
        match oci.teardown(&resource_id) {
            Teardown::Failed(why) => assert!(why.contains(says), "{resource_id}: {why}"),
            other => panic!("{resource_id} must not be torn down: {other:?}"),
        }
    }
    assert_eq!(host.ssh_log().len(), calls, "a refusal ran ssh");
}

/// Every argument reaches the container as the same bytes, through the host's
/// shell and the runtime: spaces, `;`, `$()`, backticks, quotes, newlines and
/// globs are words, never commands. The names that do reach the host's shell
/// as names (runtime, container, user, alias) are refused when they are not
/// plain; a workdir is quoted like any argument.
#[cfg(unix)]
#[test]
fn oci_remote_exec_carries_hostile_arguments_as_data_and_refuses_hostile_names() {
    use crate::runner::ssh::ExecRoute;
    use crate::runner::transport::via::ViaTransport;
    let fx = Fx::new();
    let alias = "gp-inject";
    let host = FakeHost::new(&fx, alias);
    let id = "d".repeat(64);
    let canary = fx.dir.path().join("canary");
    std::fs::create_dir_all(&canary).unwrap();
    let hostile: Vec<String> = [
        "two words",
        "semi;touch PWNED_SEMI",
        "$(touch PWNED_SUB)",
        "`touch PWNED_TICK`",
        "it's",
        "\"double\" 'single'",
        "line one\nline two; touch PWNED_NL",
        "back\\slash",
        "$HOME",
        "*",
        "",
        "-rf",
        "&& touch PWNED_AND",
        "| touch PWNED_PIPE",
        "> PWNED_REDIR",
        "'; touch PWNED_QUOTE; '",
    ]
    .iter()
    .map(|s| s.to_string())
    .collect();
    let known_hosts = fx.dir.path().join("inject.known_hosts");
    std::fs::write(&known_hosts, format!("{alias} {GOOD_KEY}\n")).unwrap();
    let env = SshEnv {
        ssh: host.ssh.clone(),
        config_file: None,
        known_hosts_file: Some(known_hosts.clone()),
        control_dir: None,
    };
    for runtime in ["podman", "docker"] {
        std::fs::create_dir_all(host.container_home(&id)).unwrap();
        let via = ViaTransport::oci_exec(
            runtime,
            id.clone(),
            Some("waylode".into()),
            Some("/home/waylode".into()),
        )
        .unwrap();
        let route = ExecRoute::over_ssh(via, env.clone(), alias).unwrap();
        assert!(route.is_remote());
        let mut argv = vec!["true".to_string()];
        argv.extend(hostile.iter().cloned());
        let spec = route.build_pipe_command(&argv).unwrap();
        assert_eq!(spec.program, host.ssh.to_string_lossy());
        assert!(spec.args.iter().any(|a| a == "StrictHostKeyChecking=yes"));
        assert!(spec.args.iter().any(|a| a == "BatchMode=yes"));
        let run = crate::runner::ssh::run_transport_spec(
            &spec,
            None,
            std::time::Duration::from_secs(30),
            crate::runner::ssh::MAX_OUTPUT,
        )
        .unwrap()
        .check("the hostile exec")
        .unwrap();
        assert!(run.stdout.is_empty());
        assert_eq!(host.last_exec_argv(), argv, "{runtime}");
        assert!(host
            .commands()
            .last()
            .unwrap()
            .starts_with(&exec_prefix(runtime, &id)));

        // stdin passes through untouched as well.
        let data = "quote ' dq \" $(x) `y`\nnext line\n".as_bytes();
        let spec = route.build_pipe_command(&["cat".to_string()]).unwrap();
        let run = crate::runner::ssh::run_transport_spec(
            &spec,
            Some(data),
            std::time::Duration::from_secs(30),
            crate::runner::ssh::MAX_OUTPUT,
        )
        .unwrap()
        .check("cat")
        .unwrap();
        assert_eq!(run.stdout, data);

        // A workdir is a path, not a command: it reaches the runtime whole.
        let hostile_dir = "/home/waylode/a b;$(touch PWNED_WD)`touch PWNED_WD2`";
        let via = ViaTransport::oci_exec(
            runtime,
            id.clone(),
            Some("waylode".into()),
            Some(hostile_dir.into()),
        )
        .unwrap();
        let route = ExecRoute::over_ssh(via, env.clone(), alias).unwrap();
        let spec = route.build_pipe_command(&["pwd".to_string()]).unwrap();
        let run = crate::runner::ssh::run_transport_spec(
            &spec,
            None,
            std::time::Duration::from_secs(30),
            crate::runner::ssh::MAX_OUTPUT,
        )
        .unwrap()
        .check("pwd")
        .unwrap();
        assert!(
            String::from_utf8(run.stdout)
                .unwrap()
                .trim_end()
                .ends_with("/a b;$(touch PWNED_WD)`touch PWNED_WD2`"),
            "the workdir was not carried whole"
        );
        assert!(host
            .runtime_log()
            .contains(&format!("[-w] [{hostile_dir}]")));
    }
    let mut stack = vec![fx.dir.path().to_path_buf()];
    while let Some(dir) = stack.pop() {
        for entry in std::fs::read_dir(&dir).unwrap() {
            let entry = entry.unwrap();
            let name = entry.file_name().to_string_lossy().into_owned();
            assert!(
                !name.starts_with("PWNED"),
                "{} was created",
                entry.path().display()
            );
            if entry.file_type().unwrap().is_dir() {
                stack.push(entry.path());
            }
        }
    }

    // A changed host key refuses the exec in OpenSSH's words.
    host.set_host_key(OTHER_KEY);
    let via = ViaTransport::oci_exec("podman", id.clone(), Some("waylode".into()), None).unwrap();
    let route = ExecRoute::over_ssh(via.clone(), env.clone(), alias).unwrap();
    let spec = route.build_pipe_command(&["true".to_string()]).unwrap();
    let refused = crate::runner::ssh::run_transport_spec(
        &spec,
        None,
        std::time::Duration::from_secs(30),
        crate::runner::ssh::MAX_OUTPUT,
    )
    .unwrap()
    .check("true")
    .unwrap_err();
    assert_eq!(refused.code, Code::HostKeyChanged);
    host.set_host_key(GOOD_KEY);

    // A hop with no pinned known_hosts, or a hostile alias, is refused.
    let mut unpinned = env.clone();
    unpinned.known_hosts_file = None;
    assert_eq!(
        ExecRoute::over_ssh(via.clone(), unpinned, alias)
            .unwrap_err()
            .code,
        Code::HostKeyUnknown
    );
    for bad_alias in ["a;b", "a b", "-oProxyCommand=x", "$(x)", "a\nb"] {
        assert!(
            ExecRoute::over_ssh(via.clone(), env.clone(), bad_alias).is_err(),
            "{bad_alias:?}"
        );
    }
    // Hostile runtimes, containers, users and workdirs never become a route.
    for (runtime, container, user, workdir) in [
        ("podman;rm", id.as_str(), "waylode", "/home/waylode"),
        ("podman", "x;rm -rf ~", "waylode", "/home/waylode"),
        ("podman", "has space", "waylode", "/home/waylode"),
        ("podman", "$(x)", "waylode", "/home/waylode"),
        ("podman", "-it", "waylode", "/home/waylode"),
        ("docker", id.as_str(), "a b", "/home/waylode"),
        ("docker", id.as_str(), "x;y", "/home/waylode"),
        ("docker", id.as_str(), "waylode", "/tmp/a\nb"),
    ] {
        let transport = RunnerTransport::OciRemoteExec {
            runtime: runtime.into(),
            container: container.into(),
            user: Some(user.into()),
            workdir: Some(workdir.into()),
        };
        assert!(
            transport.container_via().is_err(),
            "{runtime:?} {container:?} {user:?} {workdir:?}"
        );
    }
    // A remote registration must pin the container by its full ID.
    let mut registration = Registration {
        alias: alias.into(),
        user: "waylode".into(),
        host: "oci-host.internal".into(),
        port: None,
        identity_file: "/k/id".into(),
        host_public_key: GOOD_KEY.into(),
        transport: RunnerTransport::OciRemoteExec {
            runtime: "podman".into(),
            container: id.clone(),
            user: Some("waylode".into()),
            workdir: Some("/home/waylode".into()),
        },
    };
    registration.validate().unwrap();
    registration.transport = RunnerTransport::OciRemoteExec {
        runtime: "podman".into(),
        container: "waylode-gp-inject".into(),
        user: Some("waylode".into()),
        workdir: Some("/home/waylode".into()),
    };
    assert!(registration
        .validate()
        .unwrap_err()
        .contains("64-character ID"));
    registration.transport = RunnerTransport::OciRemoteExec {
        runtime: "podman".into(),
        container: id.clone(),
        user: Some("waylode".into()),
        workdir: None,
    };
    registration.host_public_key = String::new();
    assert!(
        registration.validate().is_err(),
        "a remote container needs a pinned host key"
    );
}

/// Through `RunnerService`: an oci_remote runner keeps its own pinned ssh pair,
/// every command it sends is an `exec` into the pinned container (none runs on
/// the host itself), commands start in the image's home so the session files
/// and git mirror land where the runner scripts read them, git pushes and
/// fetches through the same route, and teardown removes the container and
/// every pin.
#[cfg(unix)]
#[test]
fn oci_remote_runner_probes_runs_git_and_tears_down_through_ssh_then_exec() {
    const FAKE_TMUX: &str = include_str!("testdata/fake-tmux");
    const FAKE_CLAUDE: &str = include_str!("testdata/fake-claude");
    const FAKE_DF: &str = include_str!("testdata/fake-df");
    const FAKE_LOGIN_SHELL: &str = include_str!("testdata/fake-login-shell");
    use crate::procguard::LockedSpawn as _;
    use crate::runner::ssh::ExecRoute;
    let fx = Fx::new();
    let alias = req().alias;
    let host = FakeHost::new(&fx, &alias);
    for (tool, body) in [
        ("tmux", FAKE_TMUX),
        ("claude", FAKE_CLAUDE),
        ("df", FAKE_DF),
        ("login-shell", FAKE_LOGIN_SHELL),
    ] {
        write_exec(&host.machine.join("bin").join(tool), body);
    }
    save_config(&config_path(&fx.state), &oci_remote_cfg(&fx, "podman")).unwrap();
    let svc = RunnerService::new(Deps {
        state_path: Some(fx.state.clone()),
        ssh: SshEnv {
            ssh: host.ssh.clone(),
            config_file: None,
            known_hosts_file: None,
            control_dir: None,
        },
        multiplexing_note: None,
        confirm: Arc::new(|_, _| true),
        clock: Arc::new(|| 1_700_000_000_000),
        max_bundle_bytes: 1024 * 1024,
        provisioner: Some(Arc::new(
            OciProvisioner::new(fx.state.clone(), true).with_ssh(host.ssh.clone()),
        )),
        tokens: Arc::new(crate::runner::mac_signin::NoTokens),
    });
    let view = svc.provision_vm(req()).unwrap();
    let id = fake_container_id(&format!("waylode-{alias}"));
    let stored = registry::load(Some(&fx.state))
        .unwrap()
        .runners
        .into_iter()
        .find(|r| r.id == view.id)
        .unwrap();
    assert_eq!(
        stored.transport,
        RunnerTransport::OciRemoteExec {
            runtime: "podman".into(),
            container: id.clone(),
            user: Some("waylode".into()),
            workdir: Some("/home/waylode".into()),
        }
    );
    assert_eq!(
        stored.target,
        format!("waylode@oci-host.internal:22 podman://{id}")
    );
    // The runner's own pinned pair, beside runners.json, never the person's.
    let runner_kh = PathBuf::from(stored.ssh.known_hosts_file.clone().unwrap());
    let runner_cfg = PathBuf::from(stored.ssh.config_file.clone().unwrap());
    assert_eq!(
        runner_kh,
        fx.dir
            .path()
            .join("runner-known-hosts")
            .join(format!("{}.known_hosts", view.id))
    );
    assert!(std::fs::read_to_string(&runner_kh)
        .unwrap()
        .contains(GOOD_KEY));
    assert!(runner_cfg.is_file());

    let after_provision = host.commands().len();
    let probe = svc.probe(&view.id).unwrap();
    assert!(probe.ready, "the probe ran inside the container: {probe:?}");
    let commands = host.commands();
    assert!(commands.len() > after_provision);
    for command in &commands[after_provision..] {
        assert!(
            command.starts_with(&format!("{} ", exec_prefix("podman", &id))),
            "a command ran outside the container: {command}"
        );
    }
    let home = host.container_home(&id);
    assert!(
        home.join(".waylode-runner").is_dir(),
        "the probe's state is in the container"
    );
    assert!(
        !host.machine.join("home/.waylode-runner").exists(),
        "nothing of the runner's is on the host itself"
    );

    // Commands start in the container's home, which is $HOME there: the
    // relative session and mirror paths Waylode writes are where the scripts
    // read them.
    let runner = registry::load(Some(&fx.state))
        .unwrap()
        .runners
        .into_iter()
        .find(|r| r.id == view.id)
        .unwrap();
    let route = ExecRoute::over_ssh(
        runner.transport.container_via().unwrap().unwrap(),
        SshEnv {
            ssh: host.ssh.clone(),
            config_file: Some(runner_cfg.clone()),
            known_hosts_file: Some(runner_kh.clone()),
            control_dir: None,
        },
        &alias,
    )
    .unwrap();
    let spec = route
        .build_pipe_command(&[
            "/bin/sh".into(),
            "-c".into(),
            "pwd -P; cd \"$HOME\" && pwd -P".into(),
        ])
        .unwrap();
    let run = crate::runner::ssh::run_transport_spec(
        &spec,
        None,
        std::time::Duration::from_secs(30),
        crate::runner::ssh::MAX_OUTPUT,
    )
    .unwrap()
    .check("where")
    .unwrap();
    let text = String::from_utf8(run.stdout).unwrap();
    let lines: Vec<&str> = text.lines().collect();
    assert_eq!(lines.len(), 2, "{text}");
    assert_eq!(lines[0], lines[1], "the exec starts outside $HOME");
    assert_eq!(Path::new(lines[0]), home.canonicalize().unwrap());

    // Git through the same route: core.sshCommand is the runner's pinned ssh,
    // and the pack programs run behind the runtime's exec in the container.
    let tools = runner.tools.clone().expect("the probe recorded tools");
    let mirror = home.join(".waylode-runner/mirrors/k.git");
    let git = |dir: &Path, args: &[&str]| {
        let out = std::process::Command::new("git")
            .current_dir(dir)
            .args(args)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env(
                "GIT_CONFIG_GLOBAL",
                crate::test_support::env::hermetic::pinned_git_config(),
            )
            .output_locked()
            .unwrap();
        assert!(
            out.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8(out.stdout).unwrap()
    };
    std::fs::create_dir_all(&mirror).unwrap();
    git(&mirror, &["init", "-q", "--bare"]);
    let local = fx.dir.path().join("laptop-repo");
    std::fs::create_dir_all(&local).unwrap();
    git(&local, &["init", "-q"]);
    std::fs::write(local.join("f.txt"), "work\n").unwrap();
    git(&local, &["add", "f.txt"]);
    git(
        &local,
        &[
            "-c",
            "user.name=t",
            "-c",
            "user.email=t@e",
            "commit",
            "-qm",
            "c",
        ],
    );
    let head = git(&local, &["rev-parse", "HEAD"]).trim().to_string();
    let (command, variant) = route.git_transport().unwrap();
    assert_eq!(variant, "ssh.variant=ssh");
    let receive = route.git_program(&tools.git_receive_pack).unwrap();
    assert!(receive.starts_with(&format!(
        "'podman' 'exec' '-i' '-u' 'waylode' '-w' '/home/waylode' '{id}' "
    )));
    let url = format!("{alias}:.waylode-runner/mirrors/k.git");
    git(
        &local,
        &[
            "-c",
            &format!("core.sshCommand={command}"),
            "-c",
            variant,
            "-c",
            "protocol.ssh.allow=always",
            "push",
            "-q",
            &format!("--receive-pack={receive}"),
            &url,
            "HEAD:refs/heads/main",
        ],
    );
    assert_eq!(
        git(&mirror, &["rev-parse", "refs/heads/main"]).trim(),
        head,
        "the push landed in the container's mirror"
    );
    let upload = route.git_program(&tools.git_upload_pack).unwrap();
    let fetched = git(
        &local,
        &[
            "-c",
            &format!("core.sshCommand={command}"),
            "-c",
            variant,
            "-c",
            "protocol.ssh.allow=always",
            "ls-remote",
            &format!("--upload-pack={upload}"),
            &url,
        ],
    );
    assert!(
        fetched.contains(&format!("{head}\trefs/heads/main")),
        "{fetched}"
    );
    assert!(!host.machine.join("home/.waylode-runner").exists());

    // Teardown: the container and both pairs of pins are gone.
    assert_eq!(svc.teardown_vm(&view.id, true).unwrap().result, "destroyed");
    assert!(!host.container_home(&id).exists());
    assert!(!runner_kh.exists() && !runner_cfg.exists());
    let (prov_kh, prov_cfg) = provisioner_pins(&fx, &alias);
    assert!(!prov_kh.exists() && !prov_cfg.exists());
}

/// A second oci_remote provision under an alias whose container is still up
/// is refused before any ssh, and leaves that container's pins as they were,
/// so its own teardown still reaches it over the key pinned for it.
#[cfg(unix)]
#[test]
fn oci_remote_never_overwrites_the_pins_a_live_container_needs() {
    let fx = Fx::new();
    let alias = req().alias;
    let host = FakeHost::new(&fx, &alias);
    save_config(&config_path(&fx.state), &oci_remote_cfg(&fx, "docker")).unwrap();
    let oci = OciProvisioner::new(fx.state.clone(), true).with_ssh(host.ssh.clone());
    let first = oci.provision(&req()).unwrap();
    let (known_hosts, config) = provisioner_pins(&fx, &alias);
    let pinned = (
        std::fs::read(&known_hosts).unwrap(),
        std::fs::read(&config).unwrap(),
    );

    // The same alias, now pointed at another host with another key.
    let mut moved = oci_remote_cfg(&fx, "docker");
    moved.endpoint = Some("elsewhere.internal".into());
    moved.host_public_key = Some(OTHER_KEY.into());
    save_config(&config_path(&fx.state), &moved).unwrap();
    let calls = host.ssh_log().len();
    let err = oci.provision(&req()).unwrap_err();
    assert!(err.contains("has not been torn down"), "{err}");
    assert_eq!(host.ssh_log().len(), calls, "the refused provision ran ssh");
    assert_eq!(
        (
            std::fs::read(&known_hosts).unwrap(),
            std::fs::read(&config).unwrap()
        ),
        pinned,
        "the live container's pins changed"
    );

    assert_eq!(oci.teardown(&first.resource_id), Teardown::Destroyed);
    assert!(!known_hosts.exists() && !config.exists());
}
