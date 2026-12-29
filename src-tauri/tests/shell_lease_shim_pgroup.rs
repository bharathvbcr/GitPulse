// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! End-to-end headless integration tests for the unified `waylode-lease-env`
//! shell lease shim, 10-toolchain link setup, and local OS process-group
//! registry (`<config>/relief/pgroups/`).

#![cfg(unix)]

use std::ffi::OsStr;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use waylode_lib::hooks::{lease_env, lease_shim, lease_wrapper};
use waylode_lib::procguard::pgroup_registry::{self, PgroupRecord, RECORD_VERSION};
use waylode_lib::procguard::LockedSpawn;
use waylode_lib::sysload::{
    lease, Clock, PublishedVerdict, Reading, Snapshot, SnapshotWriter, Tier, WriterIdentity,
    SNAPSHOT_FILE_NAME,
};

const HOOK: &str = env!("CARGO_BIN_EXE_waylode-hook");

fn write_clear_snapshot(state: &Path) {
    fs::create_dir_all(state).unwrap();
    let mut snapshot = Snapshot::empty(Clock::now(), WriterIdentity::default(), true);
    snapshot.verdict = Reading::Value(PublishedVerdict {
        tier: Tier::Clear,
        binding: None,
        admit: true,
        shed_background: false,
        shed_reactive: false,
    });
    let mut writer = SnapshotWriter::elect(state)
        .unwrap()
        .expect("election free in fresh state dir");
    writer.publish(&snapshot).expect("publish snapshot");
    assert!(state.join(SNAPSHOT_FILE_NAME).exists());
}

#[test]
fn headless_link_setup_populates_all_ten_toolchains() {
    assert_eq!(
        lease::LINKED_PROGRAMS,
        lease_wrapper::PROGRAMS,
        "LINKED_PROGRAMS must cover all 10 classified toolchains"
    );
    assert_eq!(lease::LINKED_PROGRAMS.len(), 10);

    let temp = tempfile::tempdir().unwrap();
    let config = temp.path().join("state");
    let bin_root = temp.path().join("bin");
    fs::create_dir_all(&bin_root).unwrap();

    // Symlink the real waylode-hook binary beside a synthetic headless binary
    // (`wayloded`), exercising the shared non-GUI startup helper.
    let hook_link = bin_root.join("waylode-hook");
    std::os::unix::fs::symlink(HOOK, &hook_link).unwrap();
    let fake_wayloded = bin_root.join("wayloded");
    fs::write(&fake_wayloded, b"").unwrap();

    lease::install_links_beside_exe(&config, &fake_wayloded).unwrap();

    let lease_bin = lease::bin_dir(&config);
    for prog in lease::LINKED_PROGRAMS {
        let link = lease_bin.join(prog);
        assert_eq!(
            fs::read_link(&link).unwrap(),
            hook_link,
            "headless install must create {prog} symlink"
        );
    }
    assert_eq!(lease::links_problem(&lease_bin, Some(&hook_link)), None);

    // Removing any of the 8 newly linked toolchains is caught by links_problem.
    fs::remove_file(lease_bin.join("pytest")).unwrap();
    let err = lease::links_problem(&lease_bin, Some(&hook_link)).unwrap();
    assert!(err.contains("pytest"), "{err}");
}

#[test]
fn shell_shim_bootstrap_survives_synthetic_zshenv_and_bash_env_prepend() {
    let temp = tempfile::tempdir().unwrap();
    let config = temp.path().join("state");
    let fake_home = temp.path().join("home");
    let custom_bin = temp.path().join("custom-cargo-bin");
    let lease_bin = lease::bin_dir(&config);
    fs::create_dir_all(&fake_home).unwrap();
    fs::create_dir_all(&custom_bin).unwrap();
    fs::create_dir_all(&lease_bin).unwrap();

    let user_zshenv = fake_home.join(".zshenv");
    let zshenv_body = format!(
        "export PATH=\"{}:$PATH\"\nexport WL_USER_ZSHENV=1\n",
        custom_bin.display()
    );
    fs::write(&user_zshenv, &zshenv_body).unwrap();

    let user_bash_env = fake_home.join("user_bash_env.sh");
    let bash_env_body = format!(
        "export PATH=\"{}:$PATH\"\nexport WL_USER_BASH_ENV=1\n",
        custom_bin.display()
    );
    fs::write(&user_bash_env, &bash_env_body).unwrap();

    let paths = lease_shim::ensure_bootstrap_files(&config).unwrap();

    // User dotfiles are never modified.
    assert_eq!(fs::read_to_string(&user_zshenv).unwrap(), zshenv_body);
    assert_eq!(fs::read_to_string(&user_bash_env).unwrap(), bash_env_body);

    // ZDOTDIR/.zshenv delegates to ~/.zshenv then re-prepends lease-bin.
    let out = Command::new("/bin/sh")
        .args([
            "-c",
            &format!(
                ". '{}' && printf '%s|%s' \"$PATH\" \"$WL_USER_ZSHENV\"",
                paths.zdotdir.join(".zshenv").display()
            ),
        ])
        .env("HOME", &fake_home)
        .env(lease_env::BIN_ENV, &lease_bin)
        .env("PATH", "/usr/bin:/bin")
        .env_remove(lease_env::ORIG_ZDOTDIR_ENV)
        .output_locked()
        .unwrap();
    assert!(
        out.status.success(),
        "{:?}",
        String::from_utf8_lossy(&out.stderr)
    );
    let stdout = String::from_utf8_lossy(&out.stdout);
    let (path_val, ran) = stdout.split_once('|').unwrap();
    assert_eq!(ran, "1");
    assert!(
        path_val.starts_with(&format!("{}:", lease_bin.display())),
        "lease-bin must stay first on PATH; got {path_val}"
    );
    assert!(path_val.contains(&custom_bin.display().to_string()));

    // BASH_ENV delegates to WAYLODE_ORIG_BASH_ENV then re-prepends lease-bin.
    if Path::new("/bin/bash").exists() {
        let out = Command::new("/bin/bash")
            .args(["-c", "printf '%s|%s' \"$PATH\" \"$WL_USER_BASH_ENV\""])
            .env("HOME", &fake_home)
            .env(lease_env::BIN_ENV, &lease_bin)
            .env("BASH_ENV", &paths.bash_env)
            .env(lease_env::ORIG_BASH_ENV, &user_bash_env)
            .env("PATH", "/usr/bin:/bin")
            .env_remove("SSH_CLIENT")
            .env_remove("SSH_CONNECTION")
            .output_locked()
            .unwrap();
        assert!(
            out.status.success(),
            "{:?}",
            String::from_utf8_lossy(&out.stderr)
        );
        let stdout = String::from_utf8_lossy(&out.stdout);
        let (path_val, ran) = stdout.split_once('|').unwrap();
        assert_eq!(ran, "1");
        assert!(
            path_val.starts_with(&format!("{}:", lease_bin.display())),
            "lease-bin must stay first on PATH under BASH_ENV; got {path_val}"
        );
    }
}

#[test]
fn real_waylode_lease_env_isolates_pgroup_and_tracks_reparented_worker() {
    let temp = tempfile::tempdir().unwrap();
    let state = temp.path().join("state");
    let lease_bin = lease::bin_dir(&state);
    fs::create_dir_all(&lease_bin).unwrap();
    let worker_pid_file = temp.path().join("worker.pid");
    let session_id = "sess-codex-reparent-e2e";

    // Run a non-interactive command through `waylode-hook waylode-lease-env`
    // that spawns a background worker (`sleep 30`) and immediately exits so
    // the worker reparents to PID 1 while remaining in the registered pgid.
    let script = format!(
        "sleep 30 </dev/null >/dev/null 2>&1 & echo $! > '{}' && printf '%s|%s|%s' \"$$\" \"$WAYLODE_LEASE_SHIM\" \"$PATH\"",
        worker_pid_file.display()
    );
    let out = Command::new(HOOK)
        .args(["waylode-lease-env", "--", "/bin/sh", "-c", &script])
        .env("WAYLODE_STATE_DIR", &state)
        .env("WAYLODE_CONFIG_DIR", &state)
        .env("WAYLODE_SESSION_ID", session_id)
        .env("PATH", "/usr/bin:/bin")
        .stdin(Stdio::null())
        .output_locked()
        .unwrap();
    assert!(
        out.status.success(),
        "{:?}",
        String::from_utf8_lossy(&out.stderr)
    );

    let stdout = String::from_utf8_lossy(&out.stdout);
    let mut parts = stdout.splitn(3, '|');
    let leader_pid: i32 = parts.next().unwrap().parse().unwrap();
    let shim_flag = parts.next().unwrap();
    let effective_path = parts.next().unwrap();
    assert_eq!(shim_flag, "1");
    assert!(effective_path.starts_with(&format!("{}:", lease_bin.display())));

    let worker_pid: i32 = fs::read_to_string(&worker_pid_file)
        .unwrap()
        .trim()
        .parse()
        .unwrap();

    // Verify the process-group record was written before exec and carries the
    // dedicated pgid + session_id.
    let records = pgroup_registry::list_for_session(&state, session_id);
    assert_eq!(records.len(), 1, "expected 1 pgroup record: {records:?}");
    let rec = &records[0];
    assert_eq!(rec.pid, leader_pid);
    assert_eq!(rec.pgid, leader_pid);
    assert_eq!(rec.session_id, session_id);
    assert!(pgroup_registry::os_pgid_alive(rec.pgid));

    // Even though the leader shell has exited and the worker reparented,
    // prune_stale must retain the record while the reparented worker is alive.
    let start_of = |pid: i32| {
        u32::try_from(pid)
            .ok()
            .and_then(waylode_lib::sysload::process_start_us)
    };
    let pruned_while_alive =
        pgroup_registry::prune_stale(&state, &start_of, &pgroup_registry::os_pgid_alive);
    assert_eq!(pruned_while_alive, 0);
    assert_eq!(
        pgroup_registry::list_for_session(&state, session_id).len(),
        1
    );

    // Freeze (SIGSTOP) and thaw (SIGCONT) the registered process group, then
    // terminate it cleanly and verify prune_stale removes the stale record.
    // SAFETY: rec.pgid > 1 is our own freshly spawned test process group.
    unsafe {
        assert_eq!(libc::killpg(rec.pgid, libc::SIGSTOP), 0);
        assert_eq!(libc::killpg(rec.pgid, libc::SIGCONT), 0);
        assert_eq!(libc::killpg(rec.pgid, libc::SIGKILL), 0);
    }

    // Wait briefly for the reparented worker to be reaped by init.
    let deadline = Instant::now() + Duration::from_secs(3);
    while pgroup_registry::os_pgid_alive(rec.pgid) && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(
        !pgroup_registry::os_pgid_alive(rec.pgid),
        "worker pid {worker_pid} in pgid {} should be dead",
        rec.pgid
    );

    let pruned_after_exit =
        pgroup_registry::prune_stale(&state, &start_of, &pgroup_registry::os_pgid_alive);
    assert_eq!(pruned_after_exit, 1);
    assert!(pgroup_registry::list_for_session(&state, session_id).is_empty());
}

#[test]
fn shimmed_non_claude_sessions_are_gated_without_claude_env_file() {
    let temp = tempfile::tempdir().unwrap();
    let state = temp.path().join("state");
    let hook_path = PathBuf::from(HOOK);
    lease::ensure_links(&state, &hook_path).unwrap();
    write_clear_snapshot(&state);
    let lease_bin = lease::bin_dir(&state);

    for agent_sess in [
        "sess-codex-gate",
        "sess-cursor-gate",
        "sess-antigravity-gate",
        "sess-gemini-gate",
    ] {
        // 1. route_session_with_shim verifies gating without CLAUDE_ENV_FILE.
        let route =
            lease_wrapper::route_session_with_shim(agent_sess, None, Some(&state), true, true);
        assert_eq!(route, lease_wrapper::Route::Shim);
        assert!(lease_wrapper::session_has_path(&state, agent_sess));

        // 2. Real `waylode-hook command-gate` reports gated (no "did NOT
        //    lease-gate" warning) when WAYLODE_LEASE_SHIM=1 is set and
        //    CLAUDE_ENV_FILE is absent.
        let payload = serde_json::json!({
            "session_id": format!("{agent_sess}-live"),
            "cwd": temp.path().to_string_lossy(),
            "tool_name": "Bash",
            "tool_input": { "command": "pytest -q" }
        })
        .to_string();

        let mut child = Command::new(HOOK)
            .arg("command-gate")
            .env("WAYLODE_STATE_DIR", &state)
            .env("WAYLODE_CONFIG_DIR", &state)
            .env(lease_env::BIN_ENV, &lease_bin)
            .env(lease_env::SHIM_ACTIVE_ENV, "1")
            .env_remove("CLAUDE_ENV_FILE")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn_locked()
            .unwrap();
        child
            .stdin
            .take()
            .unwrap()
            .write_all(payload.as_bytes())
            .unwrap();
        let out = child.wait_with_output().unwrap();
        assert!(
            out.status.success(),
            "{:?}",
            String::from_utf8_lossy(&out.stderr)
        );
        let stdout = String::from_utf8_lossy(&out.stdout);
        assert!(
            !stdout.contains("did NOT lease-gate"),
            "{agent_sess}: shimmed session must be reported gated; got: {stdout}"
        );
    }
}

#[test]
fn rollout_flag_gates_launch_env_shim_injection() {
    let temp = tempfile::tempdir().unwrap();
    let config = temp.path().join("state");
    lease::ensure_links(&config, Path::new(HOOK)).unwrap();

    let off = lease::launch_env_with_shim(
        Some(&config),
        Some(OsStr::new("/usr/bin")),
        true,
        false,
        Some(OsStr::new("/orig/zdot")),
        Some(OsStr::new("/orig/bash_env")),
        Some(OsStr::new("/orig/sh_env")),
    );
    assert!(off
        .iter()
        .any(|(k, v)| *k == lease_env::SHIM_ACTIVE_ENV && v.is_none()));
    assert!(!off.iter().any(|(k, _)| *k == "ZDOTDIR"));

    let on = lease::launch_env_with_shim(
        Some(&config),
        Some(OsStr::new("/usr/bin")),
        true,
        true,
        Some(OsStr::new("/orig/zdot")),
        Some(OsStr::new("/orig/bash_env")),
        Some(OsStr::new("/orig/sh_env")),
    );
    let get = |key: &str| {
        on.iter()
            .find(|(k, _)| *k == key)
            .and_then(|(_, v)| v.clone())
    };
    assert_eq!(
        get(lease_env::SHIM_ACTIVE_ENV).as_deref(),
        Some(OsStr::new("1"))
    );
    assert_eq!(
        get(lease_env::ORIG_ZDOTDIR_ENV).as_deref(),
        Some(OsStr::new("/orig/zdot"))
    );
    assert_eq!(
        get(lease_env::ORIG_BASH_ENV).as_deref(),
        Some(OsStr::new("/orig/bash_env"))
    );
    assert_eq!(
        get(lease_env::ORIG_ENV).as_deref(),
        Some(OsStr::new("/orig/sh_env"))
    );
    assert!(get("ZDOTDIR").is_some());
    assert!(get("BASH_ENV").is_some());
    assert!(get("ENV").is_some());
}

#[test]
#[ignore = "benchmark for docs/LOAD_GOVERNOR.md; run with -- --ignored --nocapture"]
fn benchmark_shim_and_pgroup_scale_10_50_100_branches() {
    let temp = tempfile::tempdir().unwrap();
    let state = temp.path().join("state");
    let lease_bin = lease::bin_dir(&state);
    fs::create_dir_all(&lease_bin).unwrap();

    // 1. Noise floor: bare `/bin/true` vs `waylode-hook waylode-lease-env -- /bin/true`
    let samples = 30usize;
    let mut bare_us = Vec::with_capacity(samples);
    let mut shim_us = Vec::with_capacity(samples);
    for _ in 0..5 {
        let _ = Command::new("/bin/true").status();
        let _ = Command::new(HOOK)
            .args(["waylode-lease-env", "--", "/bin/true"])
            .env("WAYLODE_STATE_DIR", &state)
            .env("WAYLODE_CONFIG_DIR", &state)
            .env("WAYLODE_SESSION_ID", "bench-warmup")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .status();
    }
    for i in 0..samples {
        let t0 = Instant::now();
        assert!(Command::new("/bin/true").status().unwrap().success());
        bare_us.push(t0.elapsed().as_micros() as u64);

        let t1 = Instant::now();
        assert!(Command::new(HOOK)
            .args(["waylode-lease-env", "--", "/bin/true"])
            .env("WAYLODE_STATE_DIR", &state)
            .env("WAYLODE_CONFIG_DIR", &state)
            .env("WAYLODE_SESSION_ID", format!("bench-sess-{i}"))
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .status()
            .unwrap()
            .success());
        shim_us.push(t1.elapsed().as_micros() as u64);
    }
    bare_us.sort_unstable();
    shim_us.sort_unstable();
    let pct = |v: &[u64], p: usize| v[(v.len() * p / 100).min(v.len() - 1)];
    println!(
        "NOISE_FLOOR_US min={} p50={} p95={} max={}",
        bare_us[0],
        pct(&bare_us, 50),
        pct(&bare_us, 95),
        bare_us[bare_us.len() - 1]
    );
    println!(
        "SHIM_TOTAL_US  min={} p50={} p95={} max={}",
        shim_us[0],
        pct(&shim_us, 50),
        pct(&shim_us, 95),
        shim_us[shim_us.len() - 1]
    );
    println!(
        "SHIM_DELTA_US  min={} p50={} p95={}",
        shim_us[0].saturating_sub(bare_us[0]),
        pct(&shim_us, 50).saturating_sub(pct(&bare_us, 50)),
        pct(&shim_us, 95).saturating_sub(pct(&bare_us, 95)),
    );

    // 2. Concurrent branch scale: 10, 50, 100 branches registering + querying + pruning
    for branches in [10usize, 50, 100] {
        let bdir = temp.path().join(format!("scale-{branches}"));
        let t_reg = Instant::now();
        for b in 0..branches {
            let pid = 10_000 + b as i32;
            let rec = PgroupRecord {
                version: RECORD_VERSION,
                pid,
                pgid: pid,
                start_us: 1_000_000 + b as u64,
                session_id: format!("branch-sess-{b}"),
                command: "pytest".into(),
                cgroup_path: None,
                created_unix_ms: pgroup_registry::now_unix_ms(),
            };
            pgroup_registry::register(&bdir, &rec).unwrap();
        }
        let reg_us = t_reg.elapsed().as_micros();

        let mut list_samples = Vec::with_capacity(20);
        let mut prune_samples = Vec::with_capacity(20);
        let all_alive = |pid: i32| Some(1_000_000 + (pid - 10_000) as u64);
        let pg_alive = |_: i32| true;
        for _ in 0..20 {
            let t_l = Instant::now();
            let got = pgroup_registry::list_for_session(&bdir, "branch-sess-0");
            assert_eq!(got.len(), 1);
            list_samples.push(t_l.elapsed().as_micros() as u64);

            let t_p = Instant::now();
            let removed = pgroup_registry::prune_stale(&bdir, &all_alive, &pg_alive);
            assert_eq!(removed, 0);
            prune_samples.push(t_p.elapsed().as_micros() as u64);
        }
        list_samples.sort_unstable();
        prune_samples.sort_unstable();

        // Measure full stale cleanup when all branches exit.
        let t_clean = Instant::now();
        let cleaned = pgroup_registry::prune_stale(&bdir, &|_| None, &|_| false);
        assert_eq!(cleaned, branches);
        let clean_us = t_clean.elapsed().as_micros();

        println!(
            "SCALE branches={branches} register_total_us={reg_us} list_p50_us={} list_p95_us={} prune_live_p50_us={} prune_live_p95_us={} cleanup_all_us={clean_us}",
            pct(&list_samples, 50),
            pct(&list_samples, 95),
            pct(&prune_samples, 50),
            pct(&prune_samples, 95),
        );
    }
}
