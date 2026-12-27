// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! End-to-end integration tests for SSH-backed OCI (`podman`/`docker`),
//! self-contained `cloud-init`, and `Registration::port` propagation.

#![cfg_attr(not(unix), allow(dead_code, unused_imports))]

mod common;

use std::path::{Path, PathBuf};
use std::sync::Arc;
use tempfile::TempDir;
use waylode_lib::runner::cloud::{
    cloud_init_user_data_path, config_path, render_cloud_init_user_data, save_config, CloudConfig,
    CloudInitProvisioner, OciProvisioner,
};
use waylode_lib::runner::provision::{
    BudgetCapConfig, ProvisionRequest, Provisioner, Registration, RunnerTransport, Teardown,
    PROVIDER_CLOUD_INIT, PROVIDER_OCI_LOCAL, PROVIDER_OCI_REMOTE,
};
use waylode_lib::runner::registry::{self, RunnersFile};
use waylode_lib::runner::service::{Deps, RunnerService};
use waylode_lib::runner::ssh::SshEnv;

const GOOD_KEY: &str = "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIexample";

fn sample_req(alias: &str) -> ProvisionRequest {
    ProvisionRequest {
        alias: alias.into(),
        label: "Headless Runner".into(),
        kind: "ephemeral_cloud".into(),
        size: "small".into(),
        region: "local".into(),
        idle_destroy_after_s: 1800,
        estimated_hourly_cents: 5,
        max_lifetime_s: None,
    }
}

fn setup_state_dir() -> (TempDir, PathBuf, String) {
    let dir = TempDir::new().unwrap();
    let ssh_dir = dir.path().join("ssh");
    std::fs::create_dir(&ssh_dir).unwrap();
    std::fs::write(ssh_dir.join("id_ed25519"), "PRIVATE-KEY-NEVER-EMBEDDED\n").unwrap();
    std::fs::write(
        ssh_dir.join("id_ed25519.pub"),
        "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIlaptop dev@workstation\n",
    )
    .unwrap();
    let state = dir.path().join(registry::FILE_NAME);
    registry::save(
        Some(&state),
        &RunnersFile {
            version: registry::VERSION,
            runners: vec![],
            provision_budget: Some(BudgetCapConfig {
                monthly_cap_cents: 500,
                current_spend_cents: 0,
                hard_stop: Some(true),
                period_ym: None,
            }),
        },
    )
    .unwrap();
    let id_file = ssh_dir.join("id_ed25519").to_str().unwrap().to_string();
    (dir, state, id_file)
}

#[cfg(unix)]
fn write_fake_oci_binary(dir: &Path, name: &str, host_key: &str) -> PathBuf {
    use std::os::unix::fs::PermissionsExt as _;
    let bin = dir.join(name);
    let state_dir = dir.join(format!("{name}-containers"));
    std::fs::create_dir_all(&state_dir).unwrap();
    let log_file = dir.join(format!("{name}.log"));
    let script = format!(
        "#!/bin/sh\n\
         set -eu\n\
         printf '%s\\n' \"$*\" >> '{log}'\n\
         cmd=\"${{1:-}}\"\n\
         shift || true\n\
         case \"$cmd\" in\n\
           run)\n\
             cname=''\n\
             while [ $# -gt 0 ]; do\n\
               if [ \"$1\" = '--name' ]; then cname=\"${{2:-}}\"; shift 2; continue; fi\n\
               shift\n\
             done\n\
             printf '%s\\n' '{key}' > '{state}'/\"$cname\"\n\
             printf '%s\\n' \"$cname\" > '{state}'/\"$(printf 'abc%061d' 0)\"\n\
             printf 'abc%061d\\n' 0\n\
             ;;\n\
           exec)\n\
             cname=\"${{1:-}}\"\n\
             if [ ! -f '{state}'/\"$cname\" ]; then\n\
               printf 'Error: no such container: %s\\n' \"$cname\" >&2\n\
               exit 1\n\
             fi\n\
             cat '{state}'/\"$cname\"\n\
             ;;\n\
           rm)\n\
             cname=''\n\
             for arg in \"$@\"; do cname=\"$arg\"; done\n\
             if [ ! -f '{state}'/\"$cname\" ]; then\n\
               printf 'Error: No such container: %s\\n' \"$cname\" >&2\n\
               exit 1\n\
             fi\n\
             case \"$cname\" in\n\
               abc*) rm -f '{state}'/\"$(cat '{state}'/\"$cname\")\" ;;\n\
             esac\n\
             rm -f '{state}'/\"$cname\"\n\
             printf '%s\\n' \"$cname\"\n\
             ;;\n\
           *)\n\
             printf 'unexpected subcommand: %s\\n' \"$cmd\" >&2\n\
             exit 2\n\
             ;;\n\
         esac\n",
        log = log_file.display(),
        key = host_key,
        state = state_dir.display(),
    );
    std::fs::write(&bin, script).unwrap();
    std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o755)).unwrap();
    log_file
}

#[test]
fn registration_port_defaults_to_22_and_validates_bounds() {
    common::unmetered_spawns();
    let mut reg = Registration {
        alias: "oci-1".into(),
        user: "waylode".into(),
        host: "127.0.0.1".into(),
        port: None,
        identity_file: "/home/dev/.ssh/id_ed25519".into(),
        host_public_key: GOOD_KEY.into(),
        transport: RunnerTransport::Ssh,
    };
    assert_eq!(reg.effective_port(), 22);
    assert!(reg.validate().is_ok());

    reg.port = Some(22220);
    assert_eq!(reg.effective_port(), 22220);
    assert!(reg.validate().is_ok());

    reg.port = Some(0);
    assert!(reg.validate().is_err());
}

#[cfg(unix)]
#[test]
fn cloud_init_provisioner_writes_self_contained_user_data_and_cleans_up() {
    common::unmetered_spawns();
    let (_dir, state, id_file) = setup_state_dir();
    let cfg = CloudConfig {
        version: 1,
        provider: PROVIDER_CLOUD_INIT.into(),
        region: "eu-central".into(),
        profile: None,
        owner_tag: "team:infra".into(),
        monthly_budget_cap_cents: 0,
        identity_file: Some(id_file),
        user: Some("waylode".into()),
        arch: Some("x86_64".into()),
        subnet_id: None,
        security_group_ids: vec![],
        instance_type: None,
        idle_destroy_after_s: Some(1800),
        max_lifetime_s: None,
        endpoint: Some("vm.internal".into()),
        host_public_key: Some(GOOD_KEY.into()),
        oci_image: None,
        oci_runtime: None,
    };
    save_config(&config_path(&state), &cfg).unwrap();

    let prov = CloudInitProvisioner::new(state.clone());
    let req = sample_req("ci-runner-1");
    let out = prov.provision(&req).unwrap();
    assert_eq!(out.resource_id, "cloud-init/eu-central/ci-runner-1");
    assert_eq!(out.registration.effective_port(), 22);

    let yaml_path = cloud_init_user_data_path(&state, &req.alias).unwrap();
    let yaml = std::fs::read_to_string(&yaml_path).unwrap();
    assert!(yaml.starts_with("#cloud-config"));
    assert!(yaml.contains("xz-utils"));
    assert!(yaml.contains("write_files:"));
    assert!(yaml.contains("path: /usr/local/share/waylode/bootstrap.sh"));
    assert!(yaml.contains("permissions: '0755'"));
    assert!(yaml.contains("waylode-suite-${VERSION}-${SUITE_TARGET}.tar.gz"));
    assert!(yaml.contains("Waylode_${VERSION}_SHA256SUMS.txt"));
    assert!(!yaml.contains("PRIVATE-KEY-NEVER-EMBEDDED"));

    let rendered = render_cloud_init_user_data(
        "waylode",
        "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIlaptop dev@workstation",
        Some("/workspace"),
    )
    .unwrap();
    assert!(rendered.contains("--trust-folder '/workspace'"));

    // The nesting, not only the words: with the indentation lost this is still valid
    // YAML, in which the user has no key and bootstrap.sh is an empty file.
    let top_level: Vec<&str> = rendered
        .lines()
        .filter(|line| !line.is_empty() && !line.starts_with(' '))
        .collect();
    assert_eq!(
        top_level,
        [
            "#cloud-config",
            "package_update: true",
            "packages:",
            "users:",
            "write_files:",
            "runcmd:"
        ]
    );
    assert!(
        rendered.contains(
            "\nusers:\n  - name: waylode\n    shell: /bin/sh\n    sudo: false\n    \
             ssh_authorized_keys:\n      - ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIlaptop dev@workstation\n"
        ),
        "{rendered}"
    );
    let embedded: Vec<&str> = rendered
        .split_once("\n    content: |\n")
        .and_then(|(_, rest)| rest.split_once("\nruncmd:\n"))
        .expect("bootstrap.sh is the content of the written file")
        .0
        .lines()
        .map(|line| line.strip_prefix("      ").unwrap_or(line))
        .collect();
    let source = include_str!("../../scripts/cloud/bootstrap.sh");
    let expected: Vec<&str> = source
        .lines()
        .filter(|line| line.starts_with("#!") || !line.trim_start().starts_with('#'))
        .collect();
    assert_eq!(embedded, expected);
    // EC2 refuses user-data over 16 KiB, and an RSA-4096 key takes 716 bytes of it.
    let rsa = format!("ssh-rsa {} dev@workstation", "A".repeat(716));
    let largest = render_cloud_init_user_data("waylode", &rsa, Some("/workspace")).unwrap();
    assert!(largest.len() <= 16 * 1024, "{} bytes", largest.len());

    assert_eq!(prov.teardown(&out.resource_id), Teardown::Destroyed);
    assert!(!yaml_path.exists());
}

#[cfg(unix)]
#[test]
fn oci_provisioner_runs_podman_exec_locally_and_oci_remote_over_pinned_ssh() {
    common::unmetered_spawns();
    let _serial = common::env::env_serial();
    let (dir, state, id_file) = setup_state_dir();
    let rt_dir = dir.path().join("bin");
    std::fs::create_dir_all(&rt_dir).unwrap();
    let podman_log = write_fake_oci_binary(&rt_dir, "podman", GOOD_KEY);
    let ssh_log = rt_dir.join("ssh.log");
    {
        use std::os::unix::fs::PermissionsExt as _;
        let ssh_bin = rt_dir.join("ssh");
        std::fs::write(
            &ssh_bin,
            format!(
                "#!/bin/sh\nprintf '%s\\n' \"$*\" >> '{}'\nexit 0\n",
                ssh_log.display()
            ),
        )
        .unwrap();
        std::fs::set_permissions(&ssh_bin, std::fs::Permissions::from_mode(0o755)).unwrap();
    }

    let old_path = std::env::var("PATH").unwrap_or_default();
    let _path_guard =
        common::env::bind_env(&_serial).set("PATH", format!("{}:{old_path}", rt_dir.display()));

    // 1. oci_local with podman through RunnerService uses OciExec transport (no ssh_config / known_hosts).
    let local_cfg = CloudConfig {
        version: 1,
        provider: PROVIDER_OCI_LOCAL.into(),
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
        oci_runtime: Some("podman".into()),
    };
    save_config(&config_path(&state), &local_cfg).unwrap();

    let oci_local = Arc::new(OciProvisioner::new(state.clone(), false));
    let service = RunnerService::new(Deps {
        state_path: Some(state.clone()),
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
        provisioner: Some(oci_local.clone()),
        tokens: Arc::new(waylode_lib::runner::mac_signin::NoTokens),
    });

    let req = sample_req("oci-local-1");
    let view = service.provision_vm(req).unwrap();
    let stored = registry::load(Some(&state))
        .unwrap()
        .runners
        .into_iter()
        .find(|r| r.id == view.id)
        .unwrap();
    let pinned_id = format!("abc{}", "0".repeat(61));
    assert_eq!(stored.target, format!("podman://{pinned_id}"));
    assert_eq!(stored.ssh.config_file, None);
    assert_eq!(stored.ssh.known_hosts_file, None);
    assert_eq!(
        stored.transport,
        RunnerTransport::OciExec {
            runtime: "podman".into(),
            container: pinned_id.clone(),
            user: Some("waylode".into()),
            workdir: Some("/home/waylode".into()),
        }
    );

    let plog = std::fs::read_to_string(&podman_log).unwrap();
    assert!(plog.contains("run -d --name waylode-oci-local-1"), "{plog}");
    assert!(plog.contains(":/home/waylode/workspace"), "{plog}");
    assert!(plog.contains("sleep infinity"), "{plog}");

    let resource_id = stored.provisioner.unwrap().resource_id;
    assert_eq!(oci_local.teardown(&resource_id), Teardown::Destroyed);
    assert_eq!(oci_local.teardown(&resource_id), Teardown::AlreadyGone);

    // 2. oci_remote: ssh to the host with its key pinned, then the runtime's
    //    `run` there, nothing published; the container is pinned by the ID the
    //    host printed and removed by that ID over the same pin.
    let hosts = dir.path().join("hosts");
    let fake_ssh = hosts.join("fake-ssh");
    let machine = hosts.join("runners").join("oci-remote-1");
    {
        use std::os::unix::fs::PermissionsExt as _;
        for (path, body) in [
            (&fake_ssh, include_str!("../src/runner/testdata/fake-ssh")),
            (
                &machine.join("bin/docker"),
                include_str!("../src/runner/testdata/fake-oci-runtime"),
            ),
        ] {
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, body).unwrap();
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
    }
    std::fs::create_dir_all(machine.join("home")).unwrap();
    std::fs::write(machine.join("hostkey"), GOOD_KEY).unwrap();
    let mut remote_cfg = local_cfg.clone();
    remote_cfg.provider = PROVIDER_OCI_REMOTE.into();
    remote_cfg.endpoint = Some("oci-host.internal".into());
    remote_cfg.identity_file = Some(id_file);
    remote_cfg.host_public_key = Some(GOOD_KEY.into());
    remote_cfg.oci_runtime = Some("docker".into());
    save_config(&config_path(&state), &remote_cfg).unwrap();

    let oci_remote = OciProvisioner::new(state.clone(), true).with_ssh(fake_ssh);
    let out = oci_remote.provision(&sample_req("oci-remote-1")).unwrap();
    let RunnerTransport::OciRemoteExec {
        runtime, container, ..
    } = &out.registration.transport
    else {
        panic!("oci_remote registered {:?}", out.registration.transport);
    };
    assert_eq!(runtime, "docker");
    assert_eq!(container.len(), 64);
    assert_eq!(
        out.resource_id,
        format!("oci-remote/local/oci-remote-1/docker/{container}")
    );
    let runtime_log = std::fs::read_to_string(machine.join("runtime.log")).unwrap();
    assert!(
        runtime_log.starts_with("docker [run] [-d] [--name] [waylode-oci-remote-1] ["),
        "{runtime_log}"
    );
    assert!(!runtime_log.contains("[-p]") && !runtime_log.contains("--publish"));
    assert_eq!(oci_remote.teardown(&out.resource_id), Teardown::Destroyed);
    assert!(std::fs::read_to_string(machine.join("runtime.log"))
        .unwrap()
        .ends_with(&format!("docker [rm] [-f] [{container}]\n")));
    assert!(
        !ssh_log.exists(),
        "the ssh on PATH was used instead of the provisioner's"
    );
}
