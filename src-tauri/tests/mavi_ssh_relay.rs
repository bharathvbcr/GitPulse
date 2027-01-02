// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

#![cfg(target_os = "linux")]

//! End-to-end tests of Mavi's durable remote session relay and wake recovery
//! over a real local OpenSSH server (`sshd`).

use serde_json::Value;
use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use waylode_lib::mavi::history::History;
use waylode_lib::mavi::session::{
    Emit, MaviPhase, MaviTarget, ReconnectPolicy, Session, ThreadTies,
};
use waylode_lib::mavi::ssh;
use waylode_lib::mavi::ssh_launch::SshLaunch;
use waylode_lib::procguard::LockedSpawn as _;
use waylode_lib::runner::ssh::SshEnv;

fn wait_until(limit: Duration, mut pred: impl FnMut() -> bool) -> bool {
    let deadline = Instant::now() + limit;
    while Instant::now() < deadline {
        if pred() {
            return true;
        }
        std::thread::sleep(Duration::from_millis(25));
    }
    pred()
}

const STUB_CLAUDE: &str = r#"#!/bin/sh
conv=""
while [ "$#" -gt 0 ]; do
  case "$1" in
    --session-id|--resume) conv="$2"; shift 2 ;;
    *) shift ;;
  esac
done
[ -n "$conv" ] || conv="00000000-0000-4000-8000-000000000001"
echo "$$" >> "$HOME/agent.runs"
printf '{"type":"system","subtype":"init","session_id":"%s","model":"claude-sonnet-4-6"}\n' "$conv"
turn=0
while IFS= read -r line; do
  case "$line" in
    *'"type":"user"'*)
      turn=$((turn + 1))
      printf '{"type":"assistant","message":{"id":"msg-%s-a","content":[{"type":"text","text":"Running tool %s"},{"type":"tool_use","id":"tool-%s","name":"Bash","input":{"command":"work"}}]}}\n' "$turn" "$turn" "$turn"
      # Multi-second tool execution; duration controlled by MAVI_TEST_WORK_SECS (default 3s).
      steps="${MAVI_TEST_WORK_SECS:-3}"
      i=1
      while [ "$i" -le "$steps" ]; do
        sleep 1
        printf '{"type":"assistant","message":{"id":"msg-%s-p-%s","content":[{"type":"text","text":"step-%s"}]}}\n' "$turn" "$i" "$i"
        i=$((i + 1))
      done
      printf '{"type":"user","message":{"role":"user","content":[{"type":"tool_result","tool_use_id":"tool-%s","content":"COMPLETE_OUTPUT_TURN_%s"}]}}\n' "$turn" "$turn"
      printf '{"type":"assistant","message":{"id":"msg-%s-b","content":[{"type":"text","text":"Finished turn %s"}]}}\n' "$turn" "$turn"
      printf '{"type":"result","subtype":"success","is_error":false,"total_cost_usd":0.01}\n'
      ;;
  esac
done
"#;

struct Proc {
    pid: i32,
    parent: i32,
    args: String,
}

fn processes() -> Vec<Proc> {
    let mut found = Vec::new();
    for entry in std::fs::read_dir("/proc").unwrap().flatten() {
        let Some(pid) = entry.file_name().to_str().and_then(|n| n.parse().ok()) else {
            continue;
        };
        let Ok(stat) = std::fs::read_to_string(entry.path().join("stat")) else {
            continue;
        };
        let Some((_, rest)) = stat.rsplit_once(") ") else {
            continue;
        };
        let mut fields = rest.split(' ');
        if fields.next() == Some("Z") {
            continue;
        }
        let parent = fields.next().and_then(|p| p.parse().ok()).unwrap_or(0);
        let args = std::fs::read(entry.path().join("cmdline")).unwrap_or_default();
        found.push(Proc {
            pid,
            parent,
            args: String::from_utf8_lossy(&args).replace('\0', " "),
        });
    }
    found
}

fn pid_alive(pid: i32) -> bool {
    processes().iter().any(|p| p.pid == pid)
}

fn kill_pid(pid: i32, sig: i32) {
    assert!(pid > 1);
    // SAFETY: sending a signal to a process started by this test.
    unsafe { libc::kill(pid, sig) };
}

fn login_name() -> String {
    std::env::var("USER")
        .or_else(|_| std::env::var("LOGNAME"))
        .unwrap_or_else(|_| "jules".to_string())
}

fn write_exec(path: &Path, body: &str) {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).unwrap();
    }
    waylode_lib::procguard::with_inheritance_lock(|| {
        std::fs::write(path, body)?;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755))
    })
    .unwrap();
}

fn keygen(path: &Path) {
    let out = Command::new("/usr/bin/ssh-keygen")
        .args(["-q", "-t", "ed25519", "-N", "", "-f"])
        .arg(path)
        .output_locked()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
}

struct LocalHost {
    dir: tempfile::TempDir,
    root: PathBuf,
    home: PathBuf,
    alias: String,
    port: u16,
    sshd: Option<Child>,
    env: SshEnv,
}

impl LocalHost {
    fn new(alias: &str, work_secs: u64) -> Self {
        assert!(
            Path::new("/usr/sbin/sshd").is_file(),
            "/usr/sbin/sshd missing"
        );
        let dir = tempfile::Builder::new().prefix("wlmavi").tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let home = root.join("home");
        let bin = root.join("bin");
        let repo = home.join("repo");
        std::fs::create_dir_all(&repo).unwrap();
        write_exec(&bin.join("claude"), STUB_CLAUDE);

        keygen(&root.join("client"));
        std::fs::copy(root.join("client.pub"), root.join("authorized")).unwrap();
        keygen(&root.join("hostkey"));

        let path = format!("{}:/usr/bin:/bin", bin.display());
        write_exec(
            &root.join("enter"),
            &format!(
                "#!/bin/sh\nunset XDG_RUNTIME_DIR XDG_CONFIG_HOME XDG_STATE_HOME\n\
                 HOME='{home}' PATH='{path}' MAVI_TEST_WORK_SECS='{work_secs}'\n\
                 export HOME PATH MAVI_TEST_WORK_SECS\ncd \"$HOME\" || exit 1\n\
                 exec /bin/sh -c \"$SSH_ORIGINAL_COMMAND\"\n",
                home = home.display(),
            ),
        );

        let port = std::net::TcpListener::bind("127.0.0.1:0")
            .unwrap()
            .local_addr()
            .unwrap()
            .port();

        let known = format!(
            "[127.0.0.1]:{port} {}",
            std::fs::read_to_string(root.join("hostkey.pub")).unwrap()
        );
        let known_hosts = root.join("known_hosts");
        std::fs::write(&known_hosts, known).unwrap();

        let ssh_config = root.join("ssh_config");
        std::fs::write(
            &ssh_config,
            format!(
                "Host {alias}\n  HostName 127.0.0.1\n  Port {port}\n\
                 Host *\n  User {user}\n  IdentityFile {root}/client\n  IdentitiesOnly yes\n\
                 IdentityAgent none\n  UserKnownHostsFile {known}\n  GlobalKnownHostsFile none\n",
                user = login_name(),
                root = root.display(),
                known = known_hosts.display(),
            ),
        )
        .unwrap();

        let env = SshEnv {
            ssh: PathBuf::from("/usr/bin/ssh"),
            config_file: Some(ssh_config),
            known_hosts_file: Some(known_hosts),
            control_dir: None,
        };

        let mut host = Self {
            dir,
            root,
            home,
            alias: alias.to_string(),
            port,
            sshd: None,
            env,
        };
        host.start_sshd();
        host
    }

    fn start_sshd(&mut self) {
        let config = self.root.join("sshd_config");
        std::fs::write(
            &config,
            format!(
                "Port {port}\nListenAddress 127.0.0.1\nHostKey {root}/hostkey\nPidFile none\n\
                 UsePAM no\nPasswordAuthentication no\nKbdInteractiveAuthentication no\n\
                 PermitRootLogin prohibit-password\nAuthorizedKeysFile {root}/authorized\n\
                 StrictModes no\nPermitUserRC no\nMaxStartups 200\nMaxSessions 100\n\
                 ForceCommand {root}/enter\nLogLevel ERROR\n",
                port = self.port,
                root = self.root.display(),
            ),
        )
        .unwrap();
        let log = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(self.root.join("sshd.log"))
            .unwrap();
        self.sshd = Some(
            Command::new("/usr/sbin/sshd")
                .args(["-D", "-e", "-f"])
                .arg(&config)
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(log)
                .spawn_locked()
                .unwrap(),
        );
        let port = self.port;
        assert!(
            wait_until(Duration::from_secs(10), || {
                std::net::TcpStream::connect(("127.0.0.1", port)).is_ok()
            }),
            "sshd did not listen: {}",
            std::fs::read_to_string(self.root.join("sshd.log")).unwrap_or_default()
        );
    }

    fn stop_sshd(&mut self) {
        let Some(mut sshd) = self.sshd.take() else {
            return;
        };
        let all = processes();
        let mut queue = vec![sshd.id() as i32];
        let mut sshd_pids = Vec::new();
        while let Some(parent) = queue.pop() {
            for p in &all {
                if p.parent == parent && p.args.contains("sshd") {
                    sshd_pids.push(p.pid);
                    queue.push(p.pid);
                }
            }
        }
        for pid in sshd_pids {
            kill_pid(pid, libc::SIGKILL);
        }
        let _ = sshd.kill();
        let _ = sshd.wait();
    }

    fn agent_runs(&self) -> Vec<i32> {
        std::fs::read_to_string(self.home.join("agent.runs"))
            .unwrap_or_default()
            .lines()
            .filter_map(|l| l.trim().parse().ok())
            .collect()
    }
}

impl Drop for LocalHost {
    fn drop(&mut self) {
        self.stop_sshd();
        let needle = self.root.to_string_lossy().into_owned();
        for p in processes() {
            if p.args.contains(&needle) {
                kill_pid(p.pid, libc::SIGKILL);
            }
        }
        let _ = &self.dir;
    }
}

fn collector() -> (Emit, Arc<Mutex<Vec<Value>>>) {
    let lines = Arc::new(Mutex::new(Vec::new()));
    let sink = Arc::clone(&lines);
    let emit: Emit = Arc::new(move |event, payload| {
        if event != "mavi-event" {
            return;
        }
        if let Some(entries) = payload.get("entries").and_then(Value::as_array) {
            let mut guard = sink.lock().unwrap();
            for entry in entries {
                if let Some(raw) = entry.get("line").and_then(Value::as_str) {
                    if let Ok(v) = serde_json::from_str::<Value>(raw) {
                        guard.push(v);
                    }
                }
            }
        }
    });
    (emit, lines)
}

fn spawn_relay_session(
    host: &LocalHost,
    conversation: &str,
    grace_secs: u64,
    delays: Vec<Duration>,
    relay_backed: bool,
) -> (Arc<Session>, Arc<Mutex<Vec<Value>>>, Arc<SshLaunch>) {
    let launch = SshLaunch::new(host.env.clone(), &host.alias, Box::new(|| Ok(None))).unwrap();
    if relay_backed {
        assert!(
            launch.probe_and_enable_relay(),
            "relay probe should succeed"
        );
        launch.enable_relay(grace_secs, ssh::DEFAULT_RELAY_MAX_LOG_BYTES);
    }
    let args = vec!["--session-id".to_string(), conversation.to_string()];
    let (command, _) = launch.start_claude("~/repo", &args, conversation).unwrap();
    let conv_owned = conversation.to_string();
    let launch_ref = Arc::clone(&launch);
    let policy = ReconnectPolicy {
        delays,
        stable_after: Duration::from_secs(30),
        factory: Arc::new(move |observed, _, _, _| {
            let id = observed.unwrap_or(&conv_owned);
            let reconnect_args = vec!["--resume".to_string(), id.to_string()];
            launch_ref.restart_claude("~/repo", &reconnect_args, id)
        }),
    };
    let (emit, seen) = collector();
    let session = Session::spawn_with_reconnect_options(
        format!("test-{}", &conversation[..8]),
        MaviTarget::Ssh {
            host: host.alias.clone(),
            dir: "~/repo".to_string(),
            runner_id: None,
        },
        "ask".to_string(),
        None,
        None,
        command,
        emit,
        History::default(),
        Some(policy),
        ThreadTies::default(),
        relay_backed,
        true,
        Some(launch.last_relay_seq()),
    )
    .unwrap();
    session.set_remote_end(launch.end());
    launch.attach(&session);
    (session, seen, launch)
}

#[test]
fn mavi_ssh_relay_survives_mid_turn_ssh_drop_and_completes_without_duplicates() {
    let mut host = LocalHost::new("mavi-drop", 3);
    let conv = ssh::new_uuid().unwrap();
    let (session, seen, _launch) = spawn_relay_session(
        &host,
        &conv,
        60,
        vec![Duration::from_millis(200), Duration::from_millis(500)],
        true,
    );

    assert!(
        wait_until(Duration::from_secs(10), || {
            session.summary().conversation_id.as_deref() == Some(conv.as_str())
        }),
        "agent init never arrived: {:?}\nseen={:?}\nsshd.log={}",
        session.summary(),
        seen.lock().unwrap(),
        std::fs::read_to_string(host.root.join("sshd.log")).unwrap_or_default()
    );
    let runs_before = host.agent_runs();
    assert_eq!(runs_before.len(), 1);
    let agent_pid = runs_before[0];
    assert!(pid_alive(agent_pid));

    // Verify 0700 directory permissions on the relay session directory.
    let sdir = host.home.join(".waylode-mavi/sessions").join(&conv);
    let dir_mode = std::fs::metadata(&sdir).unwrap().permissions().mode() & 0o777;
    assert_eq!(dir_mode, 0o700, "session dir must be 0700");

    // Start a multi-second tool turn.
    session.send("run multi-second tool").unwrap();
    assert!(
        wait_until(Duration::from_secs(10), || {
            seen.lock()
                .unwrap()
                .iter()
                .any(|v| v["type"] == "assistant" && v.to_string().contains("tool-1"))
        }),
        "tool_use never arrived"
    );

    // Cut sshd mid-turn (real SSH transport drop -> ssh exits 255).
    host.stop_sshd();

    // Remote agent PID must survive the SSH drop!
    std::thread::sleep(Duration::from_millis(500));
    assert!(
        pid_alive(agent_pid),
        "remote agent PID {agent_pid} died on SSH drop"
    );
    host.start_sshd();

    // Wait for automatic reattach and full turn completion.
    assert!(
        wait_until(Duration::from_secs(15), || {
            let s = session.summary();
            s.phase == MaviPhase::Idle && s.turns == 1
        }),
        "turn did not complete after reattach: {:?}, seen={:?}",
        session.summary(),
        seen.lock().unwrap()
    );

    let events = seen.lock().unwrap().clone();
    assert!(
        events
            .iter()
            .any(|v| v["type"] == "mavi_reconnecting" && v["relay"] == true),
        "missing relay mavi_reconnecting"
    );
    assert!(
        events
            .iter()
            .any(|v| v["type"] == "mavi_reconnected" && v["relay"] == true),
        "missing relay mavi_reconnected"
    );
    // Exact same remote agent process ran the entire turn.
    assert_eq!(host.agent_runs(), vec![agent_pid]);
    // Complete tool output arrived with zero duplicates.
    let tool_results: Vec<_> = events
        .iter()
        .filter(|v| v.to_string().contains("COMPLETE_OUTPUT_TURN_1"))
        .collect();
    assert_eq!(tool_results.len(), 1, "expected exactly 1 tool_result");
    let results: Vec<_> = events.iter().filter(|v| v["type"] == "result").collect();
    assert_eq!(results.len(), 1, "expected exactly 1 result");

    session.stop();
    assert!(wait_until(Duration::from_secs(10), || {
        session.summary().phase == MaviPhase::Ended
    }));
}

#[test]
fn mavi_ssh_relay_cleanup_on_stop_and_grace_timeout() {
    // Part A: Explicit stop tears down remote relay + claude immediately.
    {
        let host = LocalHost::new("mavi-stop", 3);
        let conv = ssh::new_uuid().unwrap();
        let (session, _seen, _launch) =
            spawn_relay_session(&host, &conv, 300, vec![Duration::from_millis(200)], true);
        assert!(wait_until(Duration::from_secs(10), || {
            session.summary().conversation_id.as_deref() == Some(conv.as_str())
        }));
        let agent_pid = host.agent_runs()[0];
        assert!(pid_alive(agent_pid));
        let sdir = host.home.join(".waylode-mavi/sessions").join(&conv);
        assert!(sdir.is_dir());

        session.stop();
        assert!(
            wait_until(Duration::from_secs(10), || {
                session.summary().phase == MaviPhase::Ended && !pid_alive(agent_pid)
            }),
            "remote agent {agent_pid} was not terminated on stop"
        );
        assert!(
            wait_until(Duration::from_secs(5), || !sdir.exists()),
            "session dir was not cleaned up on stop"
        );
    }

    // Part B: Unattached relay exits cleanly when grace timeout expires.
    {
        let host = LocalHost::new("mavi-grace", 3);
        let conv = ssh::new_uuid().unwrap();
        let launch = SshLaunch::new(host.env.clone(), &host.alias, Box::new(|| Ok(None))).unwrap();
        launch.enable_relay(2, ssh::DEFAULT_RELAY_MAX_LOG_BYTES);
        let args = vec!["--session-id".to_string(), conv.clone()];
        let (mut cmd, _) = launch.start_claude("~/repo", &args, &conv).unwrap();
        let mut child = cmd
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn_locked()
            .unwrap();
        let sdir = host.home.join(".waylode-mavi/sessions").join(&conv);
        assert!(wait_until(Duration::from_secs(10), || {
            !host.agent_runs().is_empty() && sdir.join("bridge.pid").exists()
        }));
        let agent_pid = host.agent_runs()[0];
        assert!(pid_alive(agent_pid));

        // Kill client bridge without reattaching; grace timeout (2s) must clean up.
        let _ = child.kill();
        let _ = child.wait();
        let meta = std::fs::read_to_string(sdir.join("meta")).unwrap_or_default();
        let rpid: i32 = meta
            .split_whitespace()
            .nth(2)
            .and_then(|s| s.parse().ok())
            .unwrap_or(0);
        assert!(
            wait_until(Duration::from_secs(10), || !pid_alive(agent_pid)
                && !sdir.exists()),
            "orphaned relay did not clean up after grace timeout: agent_alive={} rpid={} rpid_alive={} wchan={:?} kids={:?} sdir_exists={} bridge={:?} meta={:?}",
            pid_alive(agent_pid),
            rpid,
            pid_alive(rpid),
            std::fs::read_to_string(format!("/proc/{rpid}/wchan")),
            processes().into_iter().filter(|p| p.parent == rpid).map(|p| (p.pid, p.args)).collect::<Vec<_>>(),
            sdir.exists(),
            std::fs::read_to_string(sdir.join("bridge.pid")),
            std::fs::read_to_string(sdir.join("meta"))
        );
    }
}

#[test]
fn mavi_ssh_fallback_to_raw_stdio_with_wake_reconnect() {
    let mut host = LocalHost::new("mavi-fallback", 1);
    let conv = ssh::new_uuid().unwrap();
    let (session, seen, _launch) = spawn_relay_session(
        &host,
        &conv,
        60,
        vec![Duration::from_millis(100), Duration::from_millis(100)],
        false, // Raw SSH stdio fallback (no relay) + wake_reconnect = true
    );
    assert!(wait_until(Duration::from_secs(10), || {
        session.summary().conversation_id.as_deref() == Some(conv.as_str())
    }));

    // Stop sshd so fast retries exhaust -> must park in MaviPhase::Disconnected.
    host.stop_sshd();
    assert!(
        wait_until(Duration::from_secs(10), || {
            session.summary().phase == MaviPhase::Disconnected
        }),
        "expected Disconnected phase on exhaustion: {:?}",
        session.summary()
    );

    // Bring sshd back and trigger wake reconnect.
    host.start_sshd();
    session.reconnect().unwrap();
    assert!(
        wait_until(Duration::from_secs(10), || {
            let s = session.summary();
            s.phase == MaviPhase::Idle || s.phase == MaviPhase::Ready
        }),
        "failed to recover from Disconnected: {:?}, seen={:?}",
        session.summary(),
        seen.lock().unwrap()
    );

    session.stop();
    assert!(wait_until(Duration::from_secs(10), || {
        session.summary().phase == MaviPhase::Ended
    }));
}

/// Repeated-run benchmark: 5 mid-turn 5-second SSH drop cycles and 5 post-sleep
/// 25-second outage cycles against local `sshd`.
///
/// Run with:
/// `cargo test --lib mavi::local_sshd_tests::mavi_ssh_relay_benchmark -- --ignored --nocapture --test-threads=1`
#[test]
#[ignore]
fn mavi_ssh_relay_benchmark_5x_drop_and_5x_sleep_recovery() {
    let mut drop_survived = 0usize;
    let mut drop_latencies_ms = Vec::new();

    for run in 1..=5 {
        let mut host = LocalHost::new(&format!("mavi-bench-drop-{run}"), 7);
        let conv = ssh::new_uuid().unwrap();
        let (session, seen, _launch) = spawn_relay_session(
            &host,
            &conv,
            120,
            vec![
                Duration::from_millis(500),
                Duration::from_secs(2),
                Duration::from_secs(5),
                Duration::from_secs(10),
            ],
            true,
        );
        assert!(wait_until(Duration::from_secs(10), || {
            session.summary().conversation_id.as_deref() == Some(conv.as_str())
        }));
        let agent_pid = host.agent_runs()[0];

        session.send("benchmark drop turn").unwrap();
        assert!(wait_until(Duration::from_secs(10), || {
            seen.lock()
                .unwrap()
                .iter()
                .any(|v| v["type"] == "assistant" && v.to_string().contains("tool-1"))
        }));

        // Cut sshd for 5 seconds mid-turn.
        host.stop_sshd();
        std::thread::sleep(Duration::from_secs(5));
        assert!(
            pid_alive(agent_pid),
            "run {run}: remote agent died during 5s drop"
        );
        let t0 = Instant::now();
        host.start_sshd();
        // Wait for reattach + completion.
        let ok = wait_until(Duration::from_secs(20), || {
            seen.lock()
                .unwrap()
                .iter()
                .any(|v| v["type"] == "mavi_reconnected" && v["relay"] == true)
        });
        let reattach_ms = t0.elapsed().as_secs_f64() * 1000.0;
        let finished = wait_until(Duration::from_secs(15), || {
            let s = session.summary();
            s.phase == MaviPhase::Idle && s.turns == 1
        });
        if ok && finished && host.agent_runs() == vec![agent_pid] {
            drop_survived += 1;
            drop_latencies_ms.push(reattach_ms);
        }
        println!(
            "[bench] 5s drop run {run}/5: ok={ok} finished={finished} reattach={reattach_ms:.1}ms"
        );
        session.stop();
        let _ = wait_until(Duration::from_secs(10), || {
            session.summary().phase == MaviPhase::Ended
        });
    }

    let mut sleep_recovered = 0usize;
    let mut sleep_latencies_ms = Vec::new();

    for run in 1..=5 {
        let mut host = LocalHost::new(&format!("mavi-bench-sleep-{run}"), 2);
        let conv = ssh::new_uuid().unwrap();
        let (session, seen, _launch) = spawn_relay_session(
            &host,
            &conv,
            120,
            vec![
                Duration::from_millis(500),
                Duration::from_secs(2),
                Duration::from_secs(5),
                Duration::from_secs(10),
            ],
            true,
        );
        assert!(wait_until(Duration::from_secs(10), || {
            session.summary().conversation_id.as_deref() == Some(conv.as_str())
        }));
        let agent_pid = host.agent_runs()[0];

        // Start a turn, then cut sshd for 25 seconds (> 17.5s fast retry window).
        session.send("benchmark sleep turn").unwrap();
        assert!(wait_until(Duration::from_secs(10), || {
            seen.lock()
                .unwrap()
                .iter()
                .any(|v| v["type"] == "assistant" && v.to_string().contains("tool-1"))
        }));
        let outage_start = Instant::now();
        host.stop_sshd();
        assert!(
            wait_until(Duration::from_secs(24), || {
                session.summary().phase == MaviPhase::Disconnected
            }),
            "run {run}: did not enter Disconnected"
        );
        let remaining = Duration::from_secs(25).saturating_sub(outage_start.elapsed());
        if !remaining.is_zero() {
            std::thread::sleep(remaining);
        }
        assert!(
            pid_alive(agent_pid),
            "run {run}: remote agent died during 25s sleep"
        );

        // Simulate OS wake / online recovery.
        host.start_sshd();
        let t0 = Instant::now();
        session.reconnect().unwrap();
        let recovered = wait_until(Duration::from_secs(10), || {
            let s = session.summary();
            s.phase == MaviPhase::Idle && s.turns == 1
        });
        let reattach_ms = t0.elapsed().as_secs_f64() * 1000.0;
        if recovered && host.agent_runs() == vec![agent_pid] {
            sleep_recovered += 1;
            sleep_latencies_ms.push(reattach_ms);
        }
        println!(
            "[bench] 25s sleep run {run}/5: recovered={recovered} reattach={reattach_ms:.1}ms"
        );
        session.stop();
        let _ = wait_until(Duration::from_secs(10), || {
            session.summary().phase == MaviPhase::Ended
        });
    }

    drop_latencies_ms.sort_by(|a, b| a.total_cmp(b));
    sleep_latencies_ms.sort_by(|a, b| a.total_cmp(b));
    println!(
        "[bench] SUMMARY 5s-drop: {drop_survived}/5 survived, median={:.1}ms, min-max={:.1}..{:.1}ms",
        drop_latencies_ms[drop_latencies_ms.len() / 2],
        drop_latencies_ms[0],
        drop_latencies_ms[drop_latencies_ms.len() - 1],
    );
    println!(
        "[bench] SUMMARY 25s-sleep: {sleep_recovered}/5 recovered, median={:.1}ms, min-max={:.1}..{:.1}ms",
        sleep_latencies_ms[sleep_latencies_ms.len() / 2],
        sleep_latencies_ms[0],
        sleep_latencies_ms[sleep_latencies_ms.len() - 1],
    );
    assert_eq!(drop_survived, 5, "all 5 mid-turn 5s drops must survive");
    assert_eq!(
        sleep_recovered, 5,
        "all 5 post-sleep 25s outages must recover"
    );
}
