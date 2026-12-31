// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Stress tests of remote control over a real local OpenSSH server.
//!
//! [`Farm`] runs one `sshd` per host on 127.0.0.1, each on a random port with
//! its own host key, home folder and stub agent, all in one temporary folder.
//! The runner service then drives the real `ssh`, `tmux` and `waylode-ptyd`
//! while these tests cut, freeze and flood the connections.
//!
//! Nothing outside the temporary folder is read or written: `ssh` gets its own
//! config with `-F`, and a forced command gives every remote command the host's
//! temporary home (and hides any real agent on this machine). When a [`Farm`]
//! drops it ends only processes that descend from its `sshd`s or that name its
//! random folder.
//!
//! Build the host program first, then run them one at a time:
//! `cargo build --bin waylode-ptyd`, then
//! `cargo test --lib local_sshd -- --ignored --nocapture --test-threads=1`.
//! They need `/usr/sbin/sshd`, `tmux` and Linux (`/proc`), and fail loudly
//! without them.

use super::*;
use crate::runner::ptyd::{RemotePtydClient, ViewBinding};
use crate::runner::service::TabTransport;
use crate::runner::ssh;
use crate::terminal::{
    OutputSink, Place, SessionEnded, SessionEvents, SpawnRequest, TerminalLossPayload,
};
use crate::test_support::{coverage_relaxed, wait_until};
use std::collections::BTreeSet;
use std::io::Read as _;
use std::sync::atomic::{AtomicU64, AtomicUsize};
use std::sync::mpsc;
use std::time::{Duration, Instant};

/// The stub agent. It records each run, then obeys lines typed into it.
const AGENT: &str = r#"#!/bin/sh
case "$1" in
  --version) echo "2.1.251 (Claude Code)"; exit 0 ;;
  auth|plugin) exit 0 ;;
esac
echo "$$" >> "$HOME/agent.runs"
stty -echo 2>/dev/null
echo AGENT_READY
while IFS= read -r line; do
  case "$line" in
    "flood "*) seq -f '%012.0f' 1 "${line#flood }"; echo FLOOD_DONE ;;
    ticks) (i=0; while :; do i=$((i+1)); echo "tick $i xxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx"; sleep 0.002; done) & ;;
    "say "*) echo "${line#say }" ;;
  esac
done
exec sleep 600
"#;

fn say(what: &str) {
    println!("[stress] {what}");
}

fn ms(d: Duration) -> f64 {
    d.as_secs_f64() * 1000.0
}

fn spread(name: &str, times: &mut [Duration]) {
    times.sort_unstable();
    say(&format!(
        "{name}: n={} median {:.1} ms, p95 {:.1} ms, max {:.1} ms",
        times.len(),
        ms(times[times.len() / 2]),
        ms(times[(times.len() * 95 / 100).min(times.len() - 1)]),
        ms(times[times.len() - 1]),
    ));
}

// ---------------------------------------------------------------- processes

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
        // `pid (name) state ppid ...`; the name may hold anything.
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

fn signal(pid: i32, sig: i32) {
    assert!(pid > 1);
    // SAFETY: a plain signal to a process these tests started.
    unsafe { libc::kill(pid, sig) };
}

fn descendants(all: &[Proc], root: i32) -> Vec<i32> {
    let mut found = vec![root];
    let mut at = 0;
    while at < found.len() {
        let parent = found[at];
        found.extend(all.iter().filter(|p| p.parent == parent).map(|p| p.pid));
        at += 1;
    }
    found.remove(0);
    found
}

/// The ssh clients this process started that still run.
fn own_ssh() -> Vec<Proc> {
    let me = std::process::id() as i32;
    processes()
        .into_iter()
        .filter(|p| p.parent == me && p.args.starts_with("/usr/bin/ssh "))
        .collect()
}

/// The ssh clients carrying a terminal host stream to `alias`.
fn stream_ssh(alias: &str) -> Vec<i32> {
    let wanted = format!(" -- {alias} ");
    own_ssh()
        .into_iter()
        .filter(|p| p.args.contains(&wanted) && p.args.contains("connect --dir"))
        .map(|p| p.pid)
        .collect()
}

#[derive(Debug, Clone, Copy)]
struct Held {
    fds: usize,
    threads: usize,
    ssh: usize,
}

fn held() -> Held {
    let count = |dir: &str| std::fs::read_dir(dir).unwrap().count();
    Held {
        fds: count("/proc/self/fd"),
        threads: count("/proc/self/task"),
        ssh: own_ssh().len(),
    }
}

fn thread_names() -> Vec<String> {
    std::fs::read_dir("/proc/self/task")
        .unwrap()
        .flatten()
        .filter_map(|t| std::fs::read_to_string(t.path().join("comm")).ok())
        .map(|name| name.trim().to_string())
        .collect()
}

/// Nothing is left over from what ran since `before`.
fn assert_nothing_leaked(before: Held) {
    let settled = wait_until(Duration::from_secs(20), || {
        let now = held();
        now.fds <= before.fds && now.threads <= before.threads && now.ssh == 0
    });
    let now = held();
    say(&format!("held before {before:?}, after {now:?}"));
    assert!(
        settled,
        "leaked: {:?}\nthreads {:?}",
        own_ssh().iter().map(|p| &p.args).collect::<Vec<_>>(),
        thread_names()
    );
}

// ---------------------------------------------------------------- the hosts

struct Host {
    alias: String,
    port: u16,
    home: PathBuf,
    sshd: Option<Child>,
}

struct Farm {
    dir: TempDir,
    hosts: Vec<Host>,
}

fn keygen(path: &Path) {
    let made = Command::new("/usr/bin/ssh-keygen")
        .args(["-q", "-t", "ed25519", "-N", "", "-f"])
        .arg(path)
        .output_locked()
        .unwrap();
    assert!(made.status.success(), "{made:?}");
}

impl Farm {
    /// Hosts named `names`; one whose name holds `tmux` has no `waylode-ptyd`.
    fn new(names: &[&str]) -> Self {
        for program in ["/usr/sbin/sshd", "/usr/bin/tmux", "/usr/bin/ssh-keyscan"] {
            assert!(Path::new(program).is_file(), "{program} is not installed");
        }
        // As root, sshd wants its privilege separation folder.
        // SAFETY: `geteuid` has no preconditions and cannot fail.
        if unsafe { libc::geteuid() } == 0 {
            std::fs::create_dir_all("/run/sshd").unwrap();
        }
        let dir = tempfile::Builder::new().prefix("wlsshd").tempdir().unwrap();
        let mut farm = Self {
            dir,
            hosts: Vec::new(),
        };
        let root = farm.root();
        keygen(&root.join("client"));
        std::fs::copy(root.join("client.pub"), root.join("authorized")).unwrap();
        for name in names {
            let base = root.join(name);
            let home = base.join("home");
            let bin = base.join("bin");
            std::fs::create_dir_all(&home).unwrap();
            write_exec(&bin.join("claude"), AGENT);
            if !name.contains("tmux") {
                std::os::unix::fs::symlink(ptyd_binary(), bin.join("waylode-ptyd")).unwrap();
            }
            let path = format!("{}:/usr/bin:/bin", bin.display());
            // The login shell the probe asks for its PATH.
            write_exec(
                &bin.join("login-shell"),
                &format!("#!/bin/sh\nPATH='{path}'\nexport PATH\nshift\nexec /bin/sh -c \"$1\"\n"),
            );
            write_exec(
                &base.join("enter"),
                &format!(
                    "#!/bin/sh\nunset XDG_RUNTIME_DIR XDG_CONFIG_HOME XDG_STATE_HOME\n\
                     HOME='{home}' SHELL='{bin}/login-shell' TMUX_TMPDIR='{home}' PATH='{path}'\n\
                     export HOME SHELL TMUX_TMPDIR PATH\ncd \"$HOME\" || exit 1\n\
                     exec /bin/sh -c \"$SSH_ORIGINAL_COMMAND\"\n",
                    home = home.display(),
                    bin = bin.display(),
                ),
            );
            keygen(&base.join("hostkey"));
            let port = std::net::TcpListener::bind("127.0.0.1:0")
                .unwrap()
                .local_addr()
                .unwrap()
                .port();
            farm.hosts.push(Host {
                alias: (*name).to_string(),
                port,
                home,
                sshd: None,
            });
            farm.start_sshd(name);
        }
        farm
    }

    fn root(&self) -> PathBuf {
        self.dir.path().canonicalize().unwrap()
    }

    fn host(&self, name: &str) -> &Host {
        self.hosts.iter().find(|h| h.alias == name).unwrap()
    }

    fn start_sshd(&mut self, name: &str) {
        let root = self.root();
        let base = root.join(name);
        let host = self.hosts.iter_mut().find(|h| h.alias == name).unwrap();
        let config = base.join("sshd_config");
        std::fs::write(
            &config,
            format!(
                "Port {port}\nListenAddress 127.0.0.1\nHostKey {base}/hostkey\nPidFile none\n\
                 UsePAM no\nPasswordAuthentication no\nKbdInteractiveAuthentication no\n\
                 PermitRootLogin prohibit-password\nAuthorizedKeysFile {root}/authorized\n\
                 StrictModes no\nPermitUserRC no\nMaxStartups 200\nMaxSessions 100\n\
                 SetEnv HOME={home}\nForceCommand {base}/enter\nLogLevel ERROR\n",
                port = host.port,
                base = base.display(),
                root = root.display(),
                home = host.home.display(),
            ),
        )
        .unwrap();
        let log = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(base.join("sshd.log"))
            .unwrap();
        host.sshd = Some(
            Command::new("/usr/sbin/sshd")
                .args(["-D", "-e", "-f"])
                .arg(&config)
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(log)
                .spawn_locked()
                .unwrap(),
        );
        let port = host.port;
        assert!(
            wait_until(Duration::from_secs(10), || {
                std::net::TcpStream::connect(("127.0.0.1", port)).is_ok()
            }),
            "sshd did not listen: {}",
            std::fs::read_to_string(base.join("sshd.log")).unwrap_or_default()
        );
    }

    /// Ends the host's `sshd` with every connection it serves.
    fn kill_sshd(&mut self, name: &str) {
        let host = self.hosts.iter_mut().find(|h| h.alias == name).unwrap();
        let Some(mut sshd) = host.sshd.take() else {
            return;
        };
        let sessions: Vec<i32> = processes()
            .iter()
            .filter(|p| p.parent == sshd.id() as i32)
            .map(|p| p.pid)
            .collect();
        for pid in sessions {
            signal(pid, libc::SIGKILL);
        }
        let _ = sshd.kill();
        let _ = sshd.wait();
    }

    fn rotate_host_key(&mut self, name: &str) {
        self.kill_sshd(name);
        let key = self.root().join(name).join("hostkey");
        std::fs::remove_file(&key).unwrap();
        std::fs::remove_file(key.with_extension("pub")).unwrap();
        keygen(&key);
        self.start_sshd(name);
    }

    /// The person's ssh config: an alias per host, then `extra`.
    fn env(&self, extra: &str) -> SshEnv {
        let root = self.root();
        let mut text = String::new();
        for host in &self.hosts {
            // `<alias>-b` is the same host as another laptop would name it.
            text.push_str(&format!(
                "Host {a} {a}-b\n  HostName 127.0.0.1\n  Port {}\n",
                host.port,
                a = host.alias
            ));
        }
        text.push_str(extra);
        text.push_str(&format!(
            "Host *\n  User {user}\n  IdentityFile {root}/client\n  IdentitiesOnly yes\n  \
             IdentityAgent none\n  UserKnownHostsFile {root}/personal_known_hosts\n  \
             GlobalKnownHostsFile none\n",
            user = login_name(),
            root = root.display()
        ));
        let config = root.join("ssh_config");
        std::fs::write(&config, text).unwrap();
        SshEnv {
            ssh: PathBuf::from(ssh::SSH_PATH),
            config_file: Some(config),
            known_hosts_file: None,
            control_dir: None,
        }
    }

    /// [`Self::env`] of a second computer, which pinned every host itself.
    fn other_laptop(&self) -> SshEnv {
        let known: String = self
            .hosts
            .iter()
            .map(|h| {
                let key = self.root().join(&h.alias).join("hostkey.pub");
                format!(
                    "[127.0.0.1]:{} {}",
                    h.port,
                    std::fs::read_to_string(key).unwrap()
                )
            })
            .collect();
        let path = self.root().join("other_known_hosts");
        std::fs::write(&path, known).unwrap();
        SshEnv {
            known_hosts_file: Some(path),
            ..self.env("")
        }
    }

    /// The agent runs recorded on the host, one pid each.
    fn runs(&self, name: &str) -> Vec<i32> {
        std::fs::read_to_string(self.host(name).home.join("agent.runs"))
            .unwrap_or_default()
            .lines()
            .filter_map(|l| l.parse().ok())
            .collect()
    }

    /// The `waylode-ptyd connect` processes on the host.
    fn connects(&self, name: &str) -> Vec<i32> {
        let wanted = format!("connect --dir {}", self.host(name).home.display());
        processes()
            .into_iter()
            .filter(|p| p.args.contains(&wanted) && !p.args.contains("/usr/bin/ssh"))
            .filter(|p| p.args.split(' ').next().unwrap().ends_with("waylode-ptyd"))
            .map(|p| p.pid)
            .collect()
    }

    /// The process of the host's sshd that serves `pid`'s connection.
    fn session_of(&self, name: &str, pid: i32) -> i32 {
        let master = self.host(name).sshd.as_ref().unwrap().id() as i32;
        let all = processes();
        let mut at = pid;
        loop {
            let parent = all.iter().find(|p| p.pid == at).unwrap().parent;
            if parent == master {
                return at;
            }
            at = parent;
        }
    }
}

impl Drop for Farm {
    fn drop(&mut self) {
        let root = self.root().display().to_string();
        let names: Vec<String> = self.hosts.iter().map(|h| h.alias.clone()).collect();
        for name in names {
            self.kill_sshd(&name);
        }
        // What the hosts left running names the random folder in its arguments
        // or its environment.
        for _ in 0..50 {
            let ours: Vec<i32> = processes()
                .into_iter()
                .filter(|p| p.pid != std::process::id() as i32)
                .filter(|p| {
                    p.args.contains(&root)
                        || std::fs::read(format!("/proc/{}/environ", p.pid))
                            .is_ok_and(|e| String::from_utf8_lossy(&e).contains(&root))
                })
                .map(|p| p.pid)
                .collect();
            if ours.is_empty() {
                return;
            }
            for pid in ours {
                signal(pid, libc::SIGKILL);
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        eprintln!("[stress] some processes of {root} would not end");
    }
}

fn login_name() -> String {
    let out = Command::new("id").arg("-un").output_locked().unwrap();
    String::from_utf8(out.stdout).unwrap().trim().to_string()
}

/// Cargo puts the package's programs in the profile folder, somewhere above the
/// test binary (how far depends on cargo's layout).
fn ptyd_binary() -> PathBuf {
    std::env::current_exe()
        .unwrap()
        .ancestors()
        .skip(1)
        .map(|dir| dir.join("waylode-ptyd"))
        .find(|path| path.is_file())
        .expect("run `cargo build --bin waylode-ptyd` first")
}

// ---------------------------------------------------------------- the tabs

/// What one tab was sent.
#[derive(Default)]
struct Tab {
    bytes: AtomicU64,
    /// The last few KiB, to find words in.
    tail: Mutex<Vec<u8>>,
    /// Numbered lines of a flood: how many came in order, and breaks in it.
    lines: Mutex<Lines>,
    ends: AtomicUsize,
    exits: Mutex<Vec<SessionEnded>>,
    lost: AtomicUsize,
}

#[derive(Default)]
struct Lines {
    partial: Vec<u8>,
    last: u64,
    breaks: u64,
}

impl Lines {
    fn feed(&mut self, bytes: &[u8]) {
        for &byte in bytes {
            if byte != b'\n' {
                self.partial.push(byte);
                continue;
            }
            let line = std::mem::take(&mut self.partial);
            let number = std::str::from_utf8(&line)
                .ok()
                .map(str::trim_end)
                .filter(|l| l.len() == 12)
                .and_then(|l| l.parse::<u64>().ok());
            if let Some(number) = number {
                self.breaks += u64::from(number != self.last + 1);
                self.last = number;
            }
        }
    }
}

impl SessionEvents for Tab {
    fn loss(&self, _: TerminalLossPayload) {
        self.lost.fetch_add(1, Ordering::SeqCst);
    }
    fn notice(&self, _: crate::alerts::Notice) {}
    fn scan_drops(&self, _: u64) {}
    fn exit(&self, ended: SessionEnded) {
        self.exits.lock().unwrap().push(ended);
    }
}

impl Tab {
    fn wait_for(&self, text: &str, limit: Duration) -> bool {
        wait_until(limit, || {
            String::from_utf8_lossy(&self.tail.lock().unwrap()).contains(text)
        })
    }

    fn bytes(&self) -> u64 {
        self.bytes.load(Ordering::SeqCst)
    }

    /// Output keeps arriving.
    fn is_moving(&self) -> bool {
        let at = self.bytes();
        wait_until(Duration::from_secs(10), || self.bytes() > at)
    }

    /// The one end the tab was given, and that it was exactly one.
    fn wait_ended(&self, limit: Duration) -> String {
        assert!(
            wait_until(limit, || !self.exits.lock().unwrap().is_empty()),
            "the tab was never told that its session's connection ended"
        );
        std::thread::sleep(Duration::from_millis(20));
        let exits = self.exits.lock().unwrap();
        assert_eq!(exits.len(), 1, "one exit per tab");
        assert_eq!(self.ends.load(Ordering::SeqCst), 1, "one end per tab");
        exits[0].payload.error.clone().unwrap_or_default()
    }
}

/// Binds `local_id` to a new [`Tab`]. `ack` acknowledges its output from a
/// thread of its own, as the window does after it painted.
fn bind(
    client: &RemotePtydClient,
    remote_id: &str,
    local_id: &str,
    ack: bool,
) -> (Arc<Tab>, ViewBinding) {
    let tab = Arc::new(Tab::default());
    let (painted, to_ack) = mpsc::channel::<usize>();
    if ack {
        let handle = client.handle_for(remote_id.into(), local_id.into());
        std::thread::spawn(move || {
            while let Ok(first) = to_ack.recv() {
                let sum = first + to_ack.try_iter().sum::<usize>();
                let _ = handle.ack(sum);
            }
        });
    } else {
        drop(to_ack);
    }
    let (seen, painted) = (Arc::clone(&tab), Mutex::new(painted));
    let sink = OutputSink::from_fn(move |_, chunk| {
        let Some(chunk) = chunk else {
            seen.ends.fetch_add(1, Ordering::SeqCst);
            return Ok(());
        };
        seen.bytes.fetch_add(chunk.len() as u64, Ordering::SeqCst);
        seen.lines.lock().unwrap().feed(chunk);
        let mut tail = seen.tail.lock().unwrap();
        tail.extend_from_slice(chunk);
        let over = tail.len().saturating_sub(4096);
        tail.drain(..over);
        drop(tail);
        let _ = painted.lock().unwrap().send(chunk.len());
        Ok(())
    });
    let events: Arc<dyn SessionEvents> = tab.clone();
    (
        tab,
        ViewBinding {
            local_id: local_id.into(),
            sink,
            events: Some(events),
            on_exit: None,
        },
    )
}

/// What a tab was opened with, its local id, and its view when it has one.
type OpenedTab = (TabSpec, String, Option<Arc<Tab>>);

/// Opens tabs the way the app does: a stream binding for `waylode-ptyd`, a
/// recorded command line for tmux ([`open_pty`] runs it).
#[derive(Default)]
struct Window {
    tabs: Mutex<Vec<OpenedTab>>,
}

impl Window {
    fn last(&self) -> (TabSpec, String, Option<Arc<Tab>>) {
        self.tabs.lock().unwrap().last().cloned().unwrap()
    }

    fn tab(&self) -> Arc<Tab> {
        self.last().2.expect("a stream tab")
    }

    fn client(&self) -> Arc<RemotePtydClient> {
        match self.last().0.transport {
            TabTransport::RemotePtyd { client, .. } => client,
            other => panic!("not a stream tab: {other:?}"),
        }
    }
}

impl TabSpawner for Window {
    fn spawn(&self, spec: &TabSpec) -> Result<TerminalSpawned, CommandError> {
        let local_id = format!("tab-{}", self.tabs.lock().unwrap().len() + 1);
        let TabTransport::RemotePtyd {
            client,
            remote_session_id,
            remote_worktree,
            remote_start_script,
            create,
        } = &spec.transport
        else {
            self.tabs
                .lock()
                .unwrap()
                .push((spec.clone(), local_id.clone(), None));
            return Ok(TerminalSpawned {
                id: local_id,
                shell: spec.program.clone(),
                cwd: spec.repo_path.clone(),
                isolation: None,
            });
        };
        let (tab, binding) = bind(client, remote_session_id, &local_id, true);
        let opened = if *create {
            client.spawn(
                SpawnRequest {
                    session_id: remote_session_id.clone(),
                    place: Place::Repo {
                        repo_path: remote_worktree.clone().unwrap(),
                        start_dir: None,
                    },
                    rows: 24,
                    cols: 80,
                    program: Some("/bin/sh".into()),
                    args: Some(vec![remote_start_script.clone().unwrap()]),
                    env: None,
                    run_id: None,
                    parent_session_id: None,
                    child_launcher: Some(spec.launcher.clone()),
                    child_title: None,
                    token_hash_hex: None,
                    isolation: None,
                },
                binding,
            )
        } else {
            client.attach(remote_session_id, 24, 80, binding)
        };
        let opened = opened.map_err(|e| CommandError::plain(e.message))?;
        self.tabs
            .lock()
            .unwrap()
            .push((spec.clone(), local_id, Some(tab)));
        Ok(opened)
    }
}

/// A tmux tab: its command line in a real terminal.
struct PtyTab {
    child: Box<dyn portable_pty::Child + Send + Sync>,
    tail: Arc<Mutex<Vec<u8>>>,
    seen: Arc<AtomicU64>,
    master: Option<Box<dyn portable_pty::MasterPty + Send>>,
}

fn open_pty(spec: &TabSpec) -> PtyTab {
    let size = portable_pty::PtySize {
        rows: 24,
        cols: 80,
        pixel_width: 0,
        pixel_height: 0,
    };
    let (master, child) = crate::procguard::with_inheritance_lock(|| {
        let pair = portable_pty::native_pty_system().openpty(size).unwrap();
        let mut cmd = portable_pty::CommandBuilder::new(&spec.program);
        cmd.args(&spec.args);
        for name in &spec.env_remove {
            cmd.env_remove(name);
        }
        cmd.env("TERM", "xterm-256color");
        let child = pair.slave.spawn_command(cmd).unwrap();
        (pair.master, child)
    });
    let (tail, seen) = (
        Arc::new(Mutex::new(Vec::new())),
        Arc::new(AtomicU64::new(0)),
    );
    let mut reader = master.try_clone_reader().unwrap();
    let (tail_in, seen_in) = (Arc::clone(&tail), Arc::clone(&seen));
    std::thread::spawn(move || {
        let mut buf = [0u8; 8192];
        while let Ok(n @ 1..) = reader.read(&mut buf) {
            seen_in.fetch_add(n as u64, Ordering::SeqCst);
            let mut tail = tail_in.lock().unwrap();
            tail.extend_from_slice(&buf[..n]);
            let over = tail.len().saturating_sub(8192);
            tail.drain(..over);
        }
    });
    PtyTab {
        child,
        tail,
        seen,
        master: Some(master),
    }
}

impl PtyTab {
    fn text(&self) -> String {
        String::from_utf8_lossy(&self.tail.lock().unwrap()).into_owned()
    }

    fn is_moving(&self) -> bool {
        let at = self.seen.load(Ordering::SeqCst);
        wait_until(Duration::from_secs(15), || {
            self.seen.load(Ordering::SeqCst) > at + 200
        })
    }

    /// Cuts the link as a lost network would: ssh gets no chance to say goodbye.
    fn cut(mut self) {
        signal(self.child.process_id().unwrap() as i32, libc::SIGKILL);
        self.child.wait().unwrap();
        self.master.take();
    }
}

/// A service on `ssh`, with `names` added as runners.
fn world(ssh: SshEnv, names: &[&str]) -> (World, Vec<RunnerView>) {
    let w = World::with_ssh(ssh);
    let runners = names
        .iter()
        .map(|name| {
            let view = w.service.add(name, None, None).expect("the host is added");
            let probe = view.last_probe.as_ref().unwrap();
            assert!(probe.ready, "{name}: {:?}", probe.checks);
            view
        })
        .collect();
    (w, runners)
}

/// Starts a session. A `waylode-ptyd` host refuses the first one until someone
/// trusted the repository there; this does that person's step in the host's
/// temporary home, and starts again.
fn start(farm: &Farm, w: &World, repo: &TempDir, runner: &RunnerView, window: &Window) -> String {
    let refused = match w.start(repo.path(), runner, window) {
        Ok(sid) => return sid,
        Err(error) => error.message().to_string(),
    };
    assert!(refused.contains("REPOSITORY_TRUST_REQUIRED"), "{refused}");
    let registry = w.registry();
    let stored = registry.runners.iter().find(|r| r.id == runner.id).unwrap();
    let sid = stored.sessions.last().unwrap().id.clone();
    let home = &farm.host(&runner.alias).home;
    let checkout = home.join(".waylode-runner/worktrees").join(&sid);
    let checkout = checkout.to_str().unwrap();
    let preview = crate::repository_trust::inspect(checkout).unwrap();
    crate::repository_trust::grant(checkout, &preview.identity, true).unwrap();
    let store = home.join(".local/state/waylode/repository-trust-v1");
    std::fs::create_dir_all(&store).unwrap();
    for entry in std::fs::read_dir(crate::repository_trust::persistent_root_for_test()).unwrap() {
        let from = entry.unwrap().path();
        if from.is_file() {
            std::fs::copy(&from, store.join(from.file_name().unwrap())).unwrap();
        }
    }
    w.service
        .cleanup(&sid)
        .expect("the refused session is removed");
    w.start(repo.path(), runner, window)
        .unwrap_or_else(|e| panic!("the session starts: {}", e.message()))
}

fn liveness(w: &World, sid: &str) -> String {
    let listed = w.service.sessions(None).unwrap();
    listed
        .iter()
        .find(|s| s.id == sid)
        .unwrap()
        .liveness
        .to_string()
}

// ---------------------------------------------------------------- the tests

/// Attach, detach, list and connect over and over, then cut the connection at
/// every place it can break while the agent prints. The agent runs once.
#[test]
#[ignore = "starts real sshd, ssh and waylode-ptyd; see the module's doc"]
fn local_sshd_stream_survives_cuts_and_reattaches() {
    let farm = Farm::new(&["cuts"]);
    let (w, runners) = world(farm.env(""), &["cuts"]);
    let repo = laptop();
    let window = Window::default();
    let sid = start(&farm, &w, &repo, &runners[0], &window);
    let remote_id = format!("wl-{sid}");
    let first = window.tab();
    assert!(
        first.wait_for("AGENT_READY", Duration::from_secs(20)),
        "{:?}",
        String::from_utf8_lossy(&first.tail.lock().unwrap())
    );
    let agent = farm.runs("cuts");
    assert_eq!(agent.len(), 1);

    // One stream carries everything.
    let before = held();
    let (mut lists, mut attaches) = (Vec::new(), Vec::new());
    for round in 0..100 {
        let at = Instant::now();
        assert_eq!(liveness(&w, &sid), "live", "round {round}");
        lists.push(at.elapsed());
        let old = window.tab();
        let at = Instant::now();
        w.service.reconnect(&sid, &window).expect("reattached");
        attaches.push(at.elapsed());
        // A tab closed in the last round (below) let go of the session itself.
        if round % 3 == 1 {
            assert!(old.exits.lock().unwrap().is_empty());
        } else {
            let why = old.wait_ended(Duration::from_secs(5));
            assert!(why.contains("another tab"), "{why}");
        }
        if round % 3 == 0 {
            let (_, local, _) = window.last();
            assert!(window.client().detach(&remote_id, &local).unwrap());
        }
    }
    spread("list on an open stream", &mut lists);
    spread(
        "reattach on an open stream (list and attach)",
        &mut attaches,
    );
    assert_eq!(own_ssh().len(), 1, "one stream carried all of it");
    let after = held();
    say(&format!("100 reattaches: held {before:?} -> {after:?}"));
    assert!(after.fds <= before.fds && after.threads <= before.threads + 1);

    // A stream closed and opened again.
    let mut connects = Vec::new();
    for _ in 0..25 {
        window.client().close();
        let at = Instant::now();
        w.service.reconnect(&sid, &window).expect("reconnected");
        connects.push(at.elapsed());
    }
    spread("a new stream (ssh, hello, list, attach)", &mut connects);

    // The agent prints without end, and the link is cut in turn at this end, at
    // the host's sshd, and at the bridge.
    window.client().write(&remote_id, b"ticks\n").unwrap();
    let (mut told, mut back) = (Vec::new(), Vec::new());
    for round in 0..45 {
        let tab = window.tab();
        assert!(tab.is_moving(), "round {round}: no output");
        std::thread::sleep(Duration::from_millis(round % 7 * 9));
        let (local, bridge) = (stream_ssh("cuts"), farm.connects("cuts"));
        assert_eq!((local.len(), bridge.len()), (1, 1), "round {round}");
        let victim = match round % 3 {
            0 => local[0],
            1 => farm.session_of("cuts", bridge[0]),
            _ => bridge[0],
        };
        let at = Instant::now();
        signal(victim, libc::SIGKILL);
        let why = tab.wait_ended(Duration::from_secs(10));
        told.push(at.elapsed());
        assert!(why.contains("may still be running"), "round {round}: {why}");
        let at = Instant::now();
        w.service
            .reconnect(&sid, &window)
            .unwrap_or_else(|e| panic!("round {round}: {}", e.message()));
        assert!(window.tab().is_moving(), "round {round}: no output again");
        back.push(at.elapsed());
        assert_eq!(
            farm.runs("cuts"),
            agent,
            "round {round}: the agent ran again"
        );
    }
    spread("cut link: until the tab was told", &mut told);
    spread("cut link: until output moved in a new tab", &mut back);
    // SAFETY: signal 0 only asks whether the process is there.
    assert_eq!(unsafe { libc::kill(agent[0], 0) }, 0, "the same agent runs");

    assert_eq!(w.service.stop(&sid).unwrap().result, "stopped");
    window.tab().wait_ended(Duration::from_secs(5));
    window.client().close();
    assert_nothing_leaked(Held { ssh: 0, ..before });
    assert!(
        wait_until(Duration::from_secs(5), || farm.connects("cuts").is_empty()),
        "a bridge was left on the host"
    );
}

/// The terminal host itself dies. Its bridge must end too, or this end waits on
/// a connection that looks alive and never answers.
#[test]
#[ignore = "starts real sshd, ssh and waylode-ptyd; see the module's doc"]
fn local_sshd_a_dead_terminal_host_ends_its_tabs() {
    let farm = Farm::new(&["hostdies"]);
    let (w, runners) = world(farm.env(""), &["hostdies"]);
    let repo = laptop();
    let window = Window::default();
    let sid = start(&farm, &w, &repo, &runners[0], &window);
    let tab = window.tab();
    assert!(tab.wait_for("AGENT_READY", Duration::from_secs(20)));
    let home = farm.host("hostdies").home.display().to_string();
    let daemon: Vec<i32> = processes()
        .iter()
        .filter(|p| p.args.contains(&format!("waylode-ptyd --dir {home}")))
        .map(|p| p.pid)
        .collect();
    assert_eq!(daemon.len(), 1);
    let at = Instant::now();
    signal(daemon[0], libc::SIGKILL);
    let why = tab.wait_ended(Duration::from_secs(5));
    say(&format!(
        "dead terminal host: told after {:.1} ms: {why}",
        ms(at.elapsed())
    ));
    // A new host answers, and does not have the session.
    let at = Instant::now();
    assert_eq!(liveness(&w, &sid), "unknown");
    say(&format!(
        "listed by a new host after {:.1} ms",
        ms(at.elapsed())
    ));
}

/// A connection that went silent: the host's sshd stops answering but keeps the
/// socket, as after a sleep. Another computer must get the runner at once, and
/// this one must notice by itself.
#[test]
#[ignore = "starts real sshd, ssh and waylode-ptyd, and waits out a keepalive (75 s)"]
fn local_sshd_a_half_open_link_is_taken_over_and_noticed() {
    let farm = Farm::new(&["frozen"]);
    let (w, runners) = world(farm.env(""), &["frozen"]);
    let repo = laptop();
    let window = Window::default();
    let sid = start(&farm, &w, &repo, &runners[0], &window);
    let remote_id = format!("wl-{sid}");
    assert!(window
        .tab()
        .wait_for("AGENT_READY", Duration::from_secs(20)));
    let agent = farm.runs("frozen");
    window.client().write(&remote_id, b"ticks\n").unwrap();
    let bin = farm.root().join("frozen/bin/waylode-ptyd");
    let bin = bin.to_str().unwrap();

    // Another computer, five times over: it takes the runner from a frozen link,
    // then the link thaws and its tab is told who has it.
    let other = farm.other_laptop();
    let mut taken = Vec::new();
    for round in 0..5 {
        let tab = window.tab();
        assert!(tab.is_moving());
        let frozen = farm.session_of("frozen", farm.connects("frozen")[0]);
        signal(frozen, libc::SIGSTOP);
        let at = Instant::now();
        let client = RemotePtydClient::connect(&other, "frozen-b", bin, true)
            .unwrap_or_else(|e| panic!("round {round}: not taken over: {}", e.message));
        let (theirs, binding) = bind(&client, &remote_id, "theirs", true);
        client.attach(&remote_id, 24, 80, binding).unwrap();
        assert!(theirs.is_moving());
        taken.push(at.elapsed());
        assert_eq!(tab.exits.lock().unwrap().len(), 0, "still frozen");
        signal(frozen, libc::SIGCONT);
        let why = tab.wait_ended(Duration::from_secs(10));
        assert!(why.contains("Another Waylode took over"), "{why}");

        // A refresh here leaves the runner to the other computer; asking for the
        // session takes it back, and the other computer is told.
        assert_eq!(liveness(&w, &sid), "unknown");
        assert!(theirs.is_moving(), "a refresh took the runner back");
        // Nor when this app was never told who has it (just started, or its link
        // died in its sleep).
        crate::runner::ptyd::forget_taken_over("frozen", bin);
        assert_eq!(liveness(&w, &sid), "unknown");
        assert!(theirs.is_moving(), "an untold refresh took the runner");
        w.service
            .reconnect(&sid, &window)
            .expect("the person's own reconnect takes the runner back");
        let why = theirs.wait_ended(Duration::from_secs(10));
        assert!(why.contains("Another Waylode took over"), "{why}");
        crate::runner::ptyd::forget_taken_over("frozen-b", bin);
    }
    spread(
        "take-over of a half-open link, until output moved",
        &mut taken,
    );

    // Nobody takes it over: this computer finds out by itself.
    // The person does not wait for that: their own reconnect gives up on the
    // silent stream and opens another.
    let frozen = farm.session_of("frozen", farm.connects("frozen")[0]);
    signal(frozen, libc::SIGSTOP);
    let at = Instant::now();
    w.service
        .reconnect(&sid, &window)
        .expect("a reconnect gets past a frozen link");
    assert!(window.tab().is_moving());
    assert!(
        at.elapsed() < coverage_relaxed(Duration::from_secs(12)),
        "{:?}",
        at.elapsed()
    );
    say(&format!(
        "the person's reconnect past a frozen link took {:.1} s",
        at.elapsed().as_secs_f64()
    ));
    signal(frozen, libc::SIGKILL);

    let tab = window.tab();
    assert!(tab.is_moving());
    let frozen = farm.session_of("frozen", farm.connects("frozen")[0]);
    signal(frozen, libc::SIGSTOP);
    let at = Instant::now();
    assert_eq!(liveness(&w, &sid), "unknown", "no answer is not an end");
    say(&format!(
        "a list over a frozen link gave up after {:.1} s",
        at.elapsed().as_secs_f64()
    ));
    tab.wait_ended(Duration::from_secs(100));
    say(&format!(
        "a frozen link was noticed after {:.1} s",
        at.elapsed().as_secs_f64()
    ));
    let at = Instant::now();
    w.service
        .reconnect(&sid, &window)
        .expect("back on a new link");
    assert!(window.tab().is_moving());
    say(&format!("and replaced in {:.1} ms", ms(at.elapsed())));
    signal(frozen, libc::SIGKILL);
    assert_eq!(farm.runs("frozen"), agent, "the agent ran once");
}

/// Much output: complete and in order while it is acknowledged, held back
/// without blocking anything else while it is not.
#[test]
#[ignore = "starts real sshd, ssh and waylode-ptyd; see the module's doc"]
fn local_sshd_floods_arrive_whole_and_in_order() {
    const LINES: u64 = 6_000_000;
    let farm = Farm::new(&["flood"]);
    let (w, runners) = world(farm.env(""), &["flood"]);
    let repo = laptop();
    let window = Window::default();
    let sid = start(&farm, &w, &repo, &runners[0], &window);
    let remote_id = format!("wl-{sid}");
    let (client, tab) = (window.client(), window.tab());
    assert!(tab.wait_for("AGENT_READY", Duration::from_secs(20)));

    let at = Instant::now();
    client
        .write(&remote_id, format!("flood {LINES}\n").as_bytes())
        .unwrap();
    let mut lists = Vec::new();
    while !tab.wait_for("FLOOD_DONE", Duration::from_millis(50)) {
        let asked = Instant::now();
        assert_eq!(client.list().unwrap().len(), 1);
        lists.push(asked.elapsed());
        assert!(
            at.elapsed() < coverage_relaxed(Duration::from_secs(300)),
            "the flood is stuck"
        );
    }
    let took = at.elapsed();
    {
        let lines = tab.lines.lock().unwrap();
        assert_eq!((lines.last, lines.breaks), (LINES, 0), "whole and in order");
    }
    assert_eq!(tab.lost.load(Ordering::SeqCst), 0);
    say(&format!(
        "flood: {:.1} MB in {:.2} s = {:.1} MB/s, {LINES} lines, none lost or out of order",
        tab.bytes() as f64 / 1e6,
        took.as_secs_f64(),
        tab.bytes() as f64 / 1e6 / took.as_secs_f64()
    ));
    spread("list during the flood", &mut lists);

    // A tab that acknowledges nothing is sent one window, and no more.
    let (silent, binding) = bind(&client, &remote_id, "silent", false);
    client.attach(&remote_id, 24, 80, binding).unwrap();
    client.write(&remote_id, b"flood 200000\n").unwrap();
    let still = |tab: &Tab| {
        let at = tab.bytes();
        std::thread::sleep(Duration::from_millis(700));
        tab.bytes() == at && at > 0
    };
    assert!(wait_until(Duration::from_secs(10), || still(&silent)));
    say(&format!("unacknowledged: held at {} bytes", silent.bytes()));
    assert!(silent.bytes() <= 2 * 512 * 1024, "{}", silent.bytes());
    let at = Instant::now();
    assert_eq!(client.list().unwrap().len(), 1, "other calls still answer");
    assert!(at.elapsed() < coverage_relaxed(Duration::from_secs(2)));
    // Acknowledging lets it go on to the end.
    let handle = client.handle_for(remote_id.clone(), "silent".into());
    let mut repaid = 0;
    assert!(wait_until(Duration::from_secs(20), || {
        let owed = silent.bytes() as usize - repaid;
        if owed > 0 {
            handle.ack(owed).unwrap();
            repaid += owed;
        }
        silent.wait_for("FLOOD_DONE", Duration::ZERO)
    }));
    assert_eq!(farm.runs("flood").len(), 1);
    assert_eq!(w.service.stop(&sid).unwrap().result, "stopped");
}

/// The same cuts for a runner that only has tmux, in a real terminal.
#[test]
#[ignore = "starts real sshd, ssh and tmux; see the module's doc"]
fn local_sshd_tmux_tabs_survive_cuts() {
    let farm = Farm::new(&["tmuxcuts"]);
    let (w, runners) = world(farm.env(""), &["tmuxcuts"]);
    let repo = laptop();
    let window = Window::default();
    let sid = start(&farm, &w, &repo, &runners[0], &window);
    let mut tab = open_pty(&window.last().0);
    assert!(
        wait_until(Duration::from_secs(20), || tab
            .text()
            .contains("AGENT_READY")),
        "{}",
        tab.text()
    );
    let agent = farm.runs("tmuxcuts");
    assert_eq!(agent.len(), 1);
    let mut keys = tab.master.as_ref().unwrap().take_writer().unwrap();
    std::io::Write::write_all(&mut keys, b"ticks\r").unwrap();
    drop(keys);
    let mut back = Vec::new();
    for round in 0..20 {
        assert!(tab.is_moving(), "round {round}: {}", tab.text());
        tab.cut();
        let at = Instant::now();
        w.service.reconnect(&sid, &window).expect("reconnected");
        tab = open_pty(&window.last().0);
        assert!(tab.is_moving(), "round {round}: {}", tab.text());
        back.push(at.elapsed());
        assert_eq!(farm.runs("tmuxcuts"), agent, "round {round}");
    }
    spread("tmux: cut link until output moved in a new tab", &mut back);
    let attached = || {
        let listed = w.service.sessions(None).unwrap();
        listed.iter().find(|s| s.id == sid).unwrap().attached
    };
    assert!(
        wait_until(Duration::from_secs(10), || attached() == Some(1)),
        "cut tabs still count as attached: {:?}",
        attached()
    );
    assert_eq!(w.service.stop(&sid).unwrap().result, "stopped");
    assert!(wait_until(Duration::from_secs(10), || {
        tab.child.try_wait().unwrap().is_some()
    }));
}

/// An unknown key, a changed key, and a key kept under a `HostKeyAlias`.
#[test]
#[ignore = "starts real sshd, ssh and waylode-ptyd; see the module's doc"]
fn local_sshd_host_keys_are_strict() {
    let mut farm = Farm::new(&["keys", "aliased"]);
    let env = farm.env("Host aliased\n  HostKeyAlias my-box\n");
    let raw = ssh::run(
        &env,
        &ssh::batch_argv(&env, "keys", "true").unwrap(),
        None,
        Duration::from_secs(20),
        4096,
    )
    .unwrap()
    .check("true")
    .unwrap_err();
    assert_eq!(raw.code, Code::HostKeyUnknown, "{}", raw.message);

    let w = World::with_ssh(env);
    w.yes.store(false, Ordering::SeqCst);
    assert_eq!(code_of(w.service.add("keys", None, None)), Code::Declined);
    assert!(pinned_files(&w).is_empty(), "a declined key pins nothing");
    w.yes.store(true, Ordering::SeqCst);
    let keys = w.service.add("keys", None, None).expect("pinned");
    let aliased = w.service.add("aliased", None, None).expect("pinned");
    let pins: BTreeSet<String> = pinned_files(&w)
        .iter()
        .map(|f| {
            let line = std::fs::read_to_string(f).unwrap();
            line.split(' ').next().unwrap().to_string()
        })
        .collect();
    assert_eq!(
        pins,
        BTreeSet::from([
            "my-box".to_string(),
            format!("[127.0.0.1]:{}", farm.host("keys").port)
        ])
    );
    assert!(w.service.probe(&aliased.id).unwrap().ready);

    let repo = laptop();
    let window = Window::default();
    let sids = [
        start(&farm, &w, &repo, &keys, &window),
        start(&farm, &w, &repo, &aliased, &window),
    ];
    farm.rotate_host_key("keys");
    farm.rotate_host_key("aliased");
    for (runner, sid) in [&keys, &aliased].into_iter().zip(&sids) {
        assert_eq!(code_of(w.service.probe(&runner.id)), Code::HostKeyChanged);
        assert_eq!(liveness(&w, sid), "unknown", "never ended, never trusted");
        let refused = w.service.reconnect(sid, &window).unwrap_err();
        assert!(
            refused.message().contains("host key"),
            "{}",
            refused.message()
        );
        assert_eq!(w.service.stop(sid).unwrap().result, "unreachable");
        assert_eq!(w.session_state(sid), Some(SessionState::StopPending));
    }
    assert_eq!(pinned_files(&w).len(), 2, "the old pins stand");
    assert!(own_ssh().is_empty());
}

/// A personal config that shares connections, runs its own command, forwards
/// everything and trusts anybody changes nothing about a runner's calls.
#[test]
#[ignore = "starts real sshd, ssh and waylode-ptyd; see the module's doc"]
fn local_sshd_a_personal_config_changes_nothing() {
    let mut farm = Farm::new(&["personal", "personal-tmux"]);
    let root = farm.root();
    for dir in ["mine", "ours"] {
        std::fs::create_dir(root.join(dir)).unwrap();
    }
    let mut env = farm.env(&format!(
        "Host *\n  ControlMaster auto\n  ControlPath {r}/mine/%C\n  ControlPersist 60\n  \
         RemoteCommand touch {r}/remote-command-ran\n  RequestTTY yes\n  ForwardAgent yes\n  \
         LocalForward {r}/forwarded 127.0.0.1:1\n  PermitLocalCommand yes\n  \
         LocalCommand touch {r}/local-command-ran\n  StrictHostKeyChecking {off}\n",
        r = root.display(),
        // Not spelled out: a test keeps the option's loose forms out of this folder.
        off = "no"
    ));
    env.control_dir = Some(root.join("ours"));
    let before = held();
    let (w, runners) = world(env.clone(), &["personal", "personal-tmux"]);
    let repo = laptop();
    let window = Window::default();
    let sid = start(&farm, &w, &repo, &runners[0], &window);
    assert!(window
        .tab()
        .wait_for("AGENT_READY", Duration::from_secs(20)));
    for _ in 0..10 {
        w.service.reconnect(&sid, &window).unwrap();
    }
    let tmux_sid = start(&farm, &w, &repo, &runners[1], &window);
    let tab = open_pty(&window.last().0);
    assert!(wait_until(Duration::from_secs(20), || {
        tab.text().contains("AGENT_READY")
    }));
    assert_eq!(liveness(&w, &tmux_sid), "live");
    let sockets = |dir: &str| std::fs::read_dir(root.join(dir)).unwrap().count();
    assert_eq!(sockets("mine"), 0, "a call shared the person's connection");
    for marker in ["remote-command-ran", "local-command-ran", "forwarded"] {
        assert!(!root.join(marker).exists(), "{marker}");
    }

    // The person's own open connection is not a way round a changed key.
    let master = Command::new(ssh::SSH_PATH)
        .arg("-F")
        .arg(env.config_file.as_ref().unwrap())
        .args(["-o", "RemoteCommand=none", "-o", "ClearAllForwardings=yes"])
        .args(["-o", "PermitLocalCommand=no", "-N", "-f", "personal"])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status_locked()
        .unwrap();
    assert!(master.success());
    assert_eq!(sockets("mine"), 1);
    // The old connections live on while the port gets a new key: only the
    // listener is replaced.
    {
        let host = farm.hosts.iter_mut().find(|h| h.alias == "personal");
        let mut listener = host.unwrap().sshd.take().unwrap();
        let sessions = descendants(&processes(), listener.id() as i32);
        assert!(!sessions.is_empty());
        listener.kill().unwrap();
        listener.wait().unwrap();
    }
    std::fs::remove_file(root.join("personal/hostkey")).unwrap();
    std::fs::remove_file(root.join("personal/hostkey.pub")).unwrap();
    keygen(&root.join("personal/hostkey"));
    farm.start_sshd("personal");
    window.tabs.lock().unwrap().iter().for_each(|(spec, ..)| {
        if let TabTransport::RemotePtyd { client, .. } = &spec.transport {
            client.close();
        }
    });
    // Our own shared connection was verified against the pin, so it may answer
    // until it lapses; what must never answer is the person's.
    assert!(wait_until(Duration::from_secs(30), || sockets("ours") == 0));
    let refused = w.service.probe(&runners[0].id);
    assert_eq!(code_of(refused), Code::HostKeyChanged);
    assert_eq!(sockets("mine"), 1, "the person's connection was left alone");

    assert_eq!(w.service.stop(&tmux_sid).unwrap().result, "stopped");
    drop(tab);
    assert_eq!(w.service.stop(&sid).unwrap().result, "unreachable");
    assert!(wait_until(Duration::from_secs(30), || sockets("ours") == 0));
    assert_nothing_leaked(before);
}

/// Stops on six hosts at once while a seventh accepts connections and never
/// answers: it holds up only its own.
#[test]
#[ignore = "starts real sshd, ssh, tmux and waylode-ptyd; see the module's doc"]
fn local_sshd_a_dead_host_delays_only_its_own_stops() {
    let names = ["s1", "s2", "s3", "s4-tmux", "s5-tmux", "s6-tmux", "dead"];
    let mut farm = Farm::new(&names);
    let before = held();
    let (w, runners) = world(farm.env(""), &names);
    let repo = laptop();
    let window = Window::default();
    let mut ptys = Vec::new();
    let mut sids: Vec<(String, String)> = Vec::new();
    for runner in &runners {
        for _ in 0..2 {
            let sid = start(&farm, &w, &repo, runner, &window);
            if window.last().2.is_none() {
                ptys.push(open_pty(&window.last().0));
            }
            sids.push((runner.alias.clone(), sid));
        }
    }
    for (name, sid) in &sids {
        assert!(
            wait_until(Duration::from_secs(20), || liveness(&w, sid) == "live"),
            "{name}"
        );
    }
    farm.kill_sshd("dead");
    let port = farm.host("dead").port;
    let black_hole = std::net::TcpListener::bind(("127.0.0.1", port)).unwrap();

    let stop_all = |label: &str| {
        let at = Instant::now();
        let took: Vec<(String, String, Duration)> = std::thread::scope(|scope| {
            let running: Vec<_> = sids
                .iter()
                .map(|(name, sid)| {
                    scope.spawn(|| {
                        let outcome = w.service.stop(sid).unwrap();
                        (name.clone(), outcome.result, at.elapsed())
                    })
                })
                .collect();
            running.into_iter().map(|t| t.join().unwrap()).collect()
        });
        let live = took.iter().filter(|(n, ..)| n != "dead").map(|t| t.2).max();
        let dead = took.iter().filter(|(n, ..)| n == "dead").map(|t| t.2).max();
        say(&format!(
            "{label}: live hosts done after {:.0} ms, the dead one after {:.0} ms",
            ms(live.unwrap()),
            ms(dead.unwrap())
        ));
        (took, live.unwrap())
    };
    let (took, live) = stop_all("14 stops at once");
    for (name, result, _) in &took {
        assert_eq!(
            result,
            if name == "dead" {
                "unreachable"
            } else {
                "stopped"
            }
        );
    }
    assert!(
        live < Duration::from_secs(8),
        "a live host waited: {live:?}"
    );
    for (name, sid) in &sids {
        let state = w.session_state(sid).unwrap();
        let wanted = if name == "dead" {
            SessionState::StopPending
        } else {
            SessionState::Ended
        };
        assert_eq!(state, wanted, "{name}");
    }

    // The kill switch keeps the dead host's stops, and carries them out when it
    // answers again.
    let at = Instant::now();
    let report = w.service.tick_once();
    say(&format!(
        "tick with a dead host: {:.1} s, {report:?}",
        at.elapsed().as_secs_f64()
    ));
    assert_eq!((report.stopped, report.pending), (0, 2));
    drop(black_hole);
    farm.start_sshd("dead");
    let report = w.service.tick_once();
    assert_eq!((report.stopped, report.pending), (2, 0), "{report:?}");
    for (name, _) in &sids {
        let home = farm.host(name).home.display().to_string();
        assert!(
            wait_until(Duration::from_secs(10), || {
                !processes().iter().any(|p| {
                    p.args.contains("start.sh") && p.args.contains(&home)
                        || farm.runs(name).contains(&p.pid)
                })
            }),
            "{name}: an agent outlived its stop"
        );
    }
    drop(ptys);
    // Forgetting a runner closes the stream the service holds to it.
    for runner in &runners {
        w.service.remove(&runner.id).unwrap();
    }
    assert_nothing_leaked(before);
}

/// The connection of a sign-in tab stays when the tab is gone, and the calls
/// after it use that one: this host's sshd would refuse a login of their own.
#[test]
#[ignore = "starts real sshd, ssh and waylode-ptyd; see the module's doc"]
fn local_sshd_a_sign_in_outlives_its_tab() {
    let farm = Farm::new(&["mini"]);
    let sockets = farm.root().join("s");
    std::fs::create_dir(&sockets).unwrap();
    let env = SshEnv {
        control_dir: Some(sockets.clone()),
        ..farm.env("")
    };
    let (w, runners) = world(env.clone(), &["mini"]);
    let repo = laptop();
    let window = Window::default();
    w.service
        .interactive_signin(&runners[0].id, repo.path().to_str().unwrap(), &window)
        .unwrap();
    let mut tab = open_pty(&window.last().0);
    assert!(
        wait_until(Duration::from_secs(20), || matches!(
            tab.child.try_wait(),
            Ok(Some(_))
        )),
        "the sign-in did not end: {}",
        tab.text()
    );
    assert!(tab.child.wait().unwrap().success(), "{}", tab.text());
    // The tab is closed.
    drop(tab.master.take());
    assert!(ssh::is_shared(&env, "mini"), "the connection is still open");
    // With the key gone, only that connection gets through.
    std::fs::write(farm.root().join("authorized"), "").unwrap();
    assert!(w.service.probe(&runners[0].id).unwrap().ready);
    // Ended, nothing gets through any more.
    assert!(w.service.end_signin(&runners[0].id).unwrap());
    assert!(
        wait_until(Duration::from_secs(10), || !ssh::is_shared(&env, "mini")),
        "the connection is still open"
    );
    assert!(w.service.probe(&runners[0].id).is_err());
    assert!(!w.service.end_signin(&runners[0].id).unwrap());
    // Farm's drop ends a master that is left: its arguments name the folder.
}
