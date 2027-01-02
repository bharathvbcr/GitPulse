// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! The runner service against a fake runner: a `fake-ssh` that runs the remote
//! command as a folder-per-alias "machine", a fake tmux and a fake agent, with
//! real git on both sides. No network, no real ssh and no real tmux (one test
//! with the real one is `#[ignore]`).
//!
//! The fakes are in `testdata/`; each test builds its own world in a temporary
//! folder and hands the service the fake ssh through [`Deps`], never through the
//! environment (git's scrubbed environment would drop it anyway).

// Windows: the `#[cfg(unix)]` tests in this file drive the service through
// `testdata/fake-ssh`, `fake-tmux` and friends, which are POSIX shell scripts
// that Windows cannot execute (os error 193), and through folders whose paths
// `ssh::is_recorded_path` refuses by design (no backslash). Remote runners are
// declared unsupported on Windows: `service::platform_supported` is false there,
// `RunnerService::status` reports it, the Runners panel says "SSH transport
// unsupported on this OS", and every entry point that would reach a runner is
// refused with `platform_unsupported`. What still runs on Windows is the tests
// that need no fake machine, including the ones that pin that refusal
// ("unsupported platforms" below). Without the gated tests the helpers and
// imports below are unused there.
#![cfg_attr(not(unix), allow(dead_code, unused_imports))]

use super::approval::Tier;
use super::error::Code;
use super::provision::{ProvisionOutcome, ProvisionRequest, Provisioner, Teardown};
use super::registry::{self, Origin, Runner, RunnersFile, Session, SessionState, SshRef};
use super::service::{AddPins, Deps, RunnerService, StartRequest, TabSpawner, TabSpec};
use super::ssh::SshEnv;
use super::types::{CheckStatus, RunnerView};
use crate::engine::git_cli::validate_repo;
use crate::ipc_error::CommandError;
use crate::procguard::LockedSpawn as _;
use crate::terminal::TerminalSpawned;
use crate::test_support::{git_in, git_repo, write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};
use std::sync::{Arc, Mutex};
use tempfile::TempDir;

/// Split so no source line is a token the ledger would redact.
const TOKEN: &str = concat!("ghp_", "0123456789abcdefghijklmnopqrstuvwxyzA");
const NOW_MS: i64 = 1_800_000_000_000;

#[derive(Clone, Copy)]
#[allow(dead_code)]
struct GateConfig {
    signed_in: bool,
    remote_runners: bool,
    snapshot_import: bool,
}

const ALL_ON: GateConfig = GateConfig {
    signed_in: true,
    remote_runners: true,
    snapshot_import: true,
};

const FAKE_SSH: &str = include_str!("testdata/fake-ssh");
const FAKE_KEYSCAN: &str = include_str!("testdata/fake-ssh-keyscan");
const FAKE_TMUX: &str = include_str!("testdata/fake-tmux");
const FAKE_CLAUDE: &str = include_str!("testdata/fake-claude");
const FAKE_DF: &str = include_str!("testdata/fake-df");
const FAKE_LOGIN_SHELL: &str = include_str!("testdata/fake-login-shell");
/// A runner whose disk is nearly full: 1 GiB free.
const FAKE_DF_LOW: &str = "#!/bin/sh\nprintf 'Filesystem 1024-blocks Used Available Capacity Mounted on\\n'\nprintf 'fake 100000000 1000 1048576 99%% /\\n'\n";

fn write_exec(path: &Path, text: &str) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, text).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
}

/// Git in a folder that is not one of the laptop's trusted repositories (the
/// runner's mirror and checkout), pinned the way the suite's fixtures are.
fn rgit(dir: &Path, args: &[&str]) -> String {
    let mut command = Command::new("git");
    command.args(args).current_dir(dir);
    crate::test_support::pin_git(&mut command);
    let out = command.output_locked().unwrap();
    assert!(
        out.status.success(),
        "git {args:?} in {}: {}",
        dir.display(),
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

fn lgit(repo: &Path, args: &[&str]) -> String {
    rgit(repo, args)
}

struct Recorder {
    tabs: Mutex<Vec<TabSpec>>,
    fail: AtomicBool,
}

impl Recorder {
    fn new() -> Self {
        Self {
            tabs: Mutex::new(Vec::new()),
            fail: AtomicBool::new(false),
        }
    }

    fn last(&self) -> TabSpec {
        self.tabs
            .lock()
            .unwrap()
            .last()
            .cloned()
            .expect("a tab was opened")
    }

    fn count(&self) -> usize {
        self.tabs.lock().unwrap().len()
    }
}

impl TabSpawner for Recorder {
    fn spawn(&self, tab: &TabSpec) -> Result<TerminalSpawned, CommandError> {
        if self.fail.load(Ordering::SeqCst) {
            return Err(CommandError::plain("no terminal slot"));
        }
        self.tabs.lock().unwrap().push(tab.clone());
        Ok(TerminalSpawned {
            id: "term-1-0".into(),
            shell: tab.program.clone(),
            cwd: tab.repo_path.clone(),
            isolation: None,
        })
    }
}

/// Something a test runs the next time the service reads its clock, which a
/// `start` does first, before it builds or sends anything. It runs with the
/// hook's lock released, so it may itself call into the service.
type ClockHook = Arc<Mutex<Option<Box<dyn Fn() + Send>>>>;

/// A Keychain stand-in that holds the unnamed token or none, and named
/// accounts' tokens, and counts how often (and for which account) it was asked
/// for a token itself.
struct FakeTokens {
    token: Mutex<Option<String>>,
    named: Mutex<std::collections::BTreeMap<String, String>>,
    loads: std::sync::atomic::AtomicUsize,
    loaded: Mutex<Vec<Option<String>>>,
}

impl FakeTokens {
    fn held(&self, account: Option<&str>) -> Option<String> {
        match account {
            None => self.token.lock().unwrap().clone(),
            Some(name) => self.named.lock().unwrap().get(name).cloned(),
        }
    }
}

impl super::mac_signin::TokenSource for FakeTokens {
    fn load(
        &self,
        account: Option<&str>,
    ) -> Result<Option<super::mac_signin::Token>, CommandError> {
        self.loads.fetch_add(1, Ordering::SeqCst);
        self.loaded
            .lock()
            .unwrap()
            .push(account.map(str::to_string));
        match self.held(account) {
            Some(raw) => super::mac_signin::Token::new(&raw).map(Some),
            None => Ok(None),
        }
    }

    fn present(&self, account: Option<&str>) -> Result<bool, CommandError> {
        Ok(self.held(account).is_some())
    }

    fn accounts(&self) -> Result<Vec<String>, CommandError> {
        Ok(self.named.lock().unwrap().keys().cloned().collect())
    }
}

struct World {
    tmp: TempDir,
    _env: crate::test_support::env::EnvBinding<'static>,
    service: RunnerService,
    asked: Arc<Mutex<Vec<(String, String)>>>,
    yes: Arc<AtomicBool>,
    sleepers: Vec<Child>,
    #[allow(dead_code)]
    on_clock: ClockHook,
    /// The service's clock, Unix milliseconds; [`World::advance`] moves it.
    now: Arc<AtomicI64>,
    /// What the service's Keychain holds.
    tokens: Arc<FakeTokens>,
}

impl World {
    fn new() -> Self {
        Self::build(ALL_ON, true)
    }

    fn build(gate: GateConfig, ssh_exists: bool) -> Self {
        Self::build_limited(gate, ssh_exists, super::service::MAX_BUNDLE_BYTES)
    }

    /// A world whose service refuses a bundle over `max_bundle_bytes`.
    fn build_limited(gate: GateConfig, ssh_exists: bool, max_bundle_bytes: u64) -> Self {
        Self::build_with(gate, ssh_exists, max_bundle_bytes, None)
    }

    /// A world whose service runs the real ssh, handed in whole.
    fn with_ssh(ssh: SshEnv) -> Self {
        Self::build_with(ALL_ON, false, super::service::MAX_BUNDLE_BYTES, Some(ssh))
    }

    fn build_with(
        _gate: GateConfig,
        ssh_exists: bool,
        max_bundle_bytes: u64,
        real_ssh: Option<SshEnv>,
    ) -> Self {
        let tmp = TempDir::new().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        let ssh = root.join("ssh");
        if ssh_exists {
            write_exec(&ssh, FAKE_SSH);
            write_exec(&root.join("ssh-keyscan"), FAKE_KEYSCAN);
        }
        std::fs::create_dir_all(root.join("runners")).unwrap();
        let tools_path = root.join("tools.json");
        let serial = crate::test_support::env::env_serial();
        let env = crate::test_support::env::bind_env_owned(serial)
            .set(crate::tool_config::TOOL_CONFIG_ENV, &tools_path)
            .invalidating(crate::tool_config::invalidate_cache);
        let asked: Arc<Mutex<Vec<(String, String)>>> = Arc::new(Mutex::new(Vec::new()));
        let yes = Arc::new(AtomicBool::new(true));
        let (asked_in, yes_in) = (Arc::clone(&asked), Arc::clone(&yes));
        let on_clock: ClockHook = Arc::new(Mutex::new(None));
        let clock_hook = Arc::clone(&on_clock);
        let now = Arc::new(AtomicI64::new(NOW_MS));
        let clock_now = Arc::clone(&now);
        let tokens = Arc::new(FakeTokens {
            token: Mutex::new(None),
            named: Mutex::new(std::collections::BTreeMap::new()),
            loads: std::sync::atomic::AtomicUsize::new(0),
            loaded: Mutex::new(Vec::new()),
        });
        let tokens_in: Arc<dyn super::mac_signin::TokenSource> = tokens.clone();
        let service = RunnerService::new(Deps {
            state_path: Some(root.join(registry::FILE_NAME)),
            ssh: real_ssh.unwrap_or(SshEnv {
                ssh,
                config_file: None,
                known_hosts_file: None,
                control_dir: None,
            }),
            multiplexing_note: Some("not used by the tests".into()),
            confirm: Arc::new(move |title, message| {
                asked_in
                    .lock()
                    .unwrap()
                    .push((title.to_string(), message.to_string()));
                yes_in.load(Ordering::SeqCst)
            }),
            clock: Arc::new(move || {
                let hook = clock_hook.lock().unwrap().take();
                if let Some(hook) = hook {
                    hook();
                }
                clock_now.load(Ordering::SeqCst)
            }),
            max_bundle_bytes,
            provisioner: None,
            tokens: tokens_in,
        });
        let world = Self {
            tmp,
            _env: env,
            service,
            asked,
            yes,
            sleepers: Vec::new(),
            on_clock,
            now,
            tokens,
        };
        world.machine("mini", FAKE_DF);
        world
    }

    fn root(&self) -> PathBuf {
        self.tmp.path().canonicalize().unwrap()
    }

    /// A machine named `alias`: its login-shell PATH folder holds the fakes.
    fn machine(&self, alias: &str, df: &str) {
        let base = self.root().join("runners").join(alias);
        write_exec(&base.join("bin/tmux"), FAKE_TMUX);
        write_exec(&base.join("bin/claude"), FAKE_CLAUDE);
        write_exec(&base.join("bin/df"), df);
        write_exec(&base.join("bin/login-shell"), FAKE_LOGIN_SHELL);
        std::fs::create_dir_all(base.join("home")).unwrap();
    }

    /// Makes `alias` a strict host: its key is `<type> <base64>`, ssh refuses it
    /// until that key is in the known_hosts it is given, and a key scan offers it.
    fn host_key(&self, alias: &str, line: &str) {
        std::fs::write(
            self.root().join("runners").join(alias).join("hostkey"),
            line,
        )
        .unwrap();
    }

    fn keyscans(&self) -> Vec<String> {
        std::fs::read_to_string(self.root().join("runners/keyscan.log"))
            .unwrap_or_default()
            .lines()
            .map(str::to_string)
            .collect()
    }

    fn home(&self, alias: &str) -> PathBuf {
        self.root().join("runners").join(alias).join("home")
    }

    fn runner_dir(&self, alias: &str) -> PathBuf {
        self.home(alias).join(".waylode-runner")
    }

    fn fail(&self, alias: &str, stderr: &str) {
        std::fs::write(self.root().join("runners").join(alias).join("fail"), stderr).unwrap();
    }

    fn heal(&self, alias: &str) {
        let _ = std::fs::remove_file(self.root().join("runners").join(alias).join("fail"));
    }

    /// Moves the service's clock on by `ms`.
    fn advance(&self, ms: i64) {
        self.now.fetch_add(ms, Ordering::SeqCst);
    }

    /// Makes every later ssh call to `alias` wait, after saying it arrived,
    /// until [`World::release`].
    fn hold(&self, alias: &str) {
        std::fs::write(self.root().join("runners").join(alias).join("hold"), "").unwrap();
    }

    /// [`World::hold`] for the calls whose remote command contains `text` only.
    fn hold_at(&self, alias: &str, text: &str) {
        std::fs::write(self.root().join("runners").join(alias).join("hold"), text).unwrap();
    }

    /// Returns once an ssh call to `alias` is waiting on [`World::hold`].
    fn wait_held(&self, alias: &str) {
        let held = self.root().join("runners").join(alias).join("held");
        assert!(
            crate::test_support::wait_until(std::time::Duration::from_secs(60), || held.exists()),
            "no ssh call reached {alias} within a minute"
        );
    }

    fn release(&self, alias: &str) {
        let _ = std::fs::remove_file(self.root().join("runners").join(alias).join("hold"));
    }

    /// `(alias, remote command)` of every ssh call so far.
    fn log(&self) -> Vec<(String, String)> {
        std::fs::read_to_string(self.root().join("runners/ssh.log"))
            .unwrap_or_default()
            .lines()
            .filter_map(|l| l.split_once('\t'))
            .map(|(a, c)| (a.to_string(), c.to_string()))
            .collect()
    }

    /// The ssh calls that ran something on a host.  (read the local
    /// configuration) has an empty command and opens no connection.
    fn connections(&self) -> usize {
        self.log().iter().filter(|(_, c)| !c.is_empty()).count()
    }

    fn registry(&self) -> RunnersFile {
        registry::load(Some(&self.root().join(registry::FILE_NAME))).unwrap()
    }

    fn add(&self) -> RunnerView {
        self.yes.store(true, Ordering::SeqCst);
        self.service
            .add("mini", Some("Mac mini"), None)
            .expect("the runner is added")
    }

    fn start(
        &self,
        repo: &Path,
        runner: &RunnerView,
        spawner: &dyn TabSpawner,
    ) -> Result<String, super::RunnerError> {
        self.start_as(repo, runner, spawner, "claude", None)
    }

    /// A start with a launcher and a sign-in account picked for it.
    fn start_as(
        &self,
        repo: &Path,
        runner: &RunnerView,
        spawner: &dyn TabSpawner,
        launcher: &str,
        signin_account: Option<&str>,
    ) -> Result<String, super::RunnerError> {
        self.service
            .start(
                StartRequest {
                    signin_account,
                    repo_path: repo.to_str().unwrap(),
                    runner_id: &runner.id,
                    launcher,
                    permission_mode: Some("edit"),
                    acknowledged: false,
                    prompt: Some("Please add tests"),
                    attempt: None,
                },
                spawner,
            )
            .map(|started| started.session.id)
    }

    /// Records a session the way `start` would, for tests of what comes after.
    fn inject_session(&self, runner_id: &str, sid: &str, repo: &Path, state: SessionState) {
        let path = self.root().join(registry::FILE_NAME);
        let mut file = registry::load(Some(&path)).unwrap();
        let runner = file.runners.iter_mut().find(|r| r.id == runner_id).unwrap();
        // Through serde, as `runners.json` is read: fields a record leaves out
        // take their defaults.
        let session: Session = serde_json::from_value(serde_json::json!({
            "id": sid,
            "repo_path": validate_repo(repo.to_str().unwrap())
                .unwrap()
                .to_string_lossy(),
            "repo_key": "a".repeat(40),
            "head": "b".repeat(40),
            "launcher": "claude",
            "mode": "edit",
            "created_at": NOW_MS,
            "state": state,
        }))
        .unwrap();
        runner.sessions.push(session);
        registry::save(Some(&path), &file).unwrap();
    }

    /// Makes `wl-<sid>` live on the runner by writing the pid of a process this
    /// test started and will stop.
    fn make_live(&mut self, alias: &str, sid: &str) {
        let child = Command::new("sleep")
            .arg("120")
            .stdout(Stdio::null())
            .spawn_locked()
            .unwrap();
        let state = self.home(alias).join(".fake-tmux");
        std::fs::create_dir_all(&state).unwrap();
        std::fs::write(state.join(format!("wl-{sid}.pid")), child.id().to_string()).unwrap();
        self.sleepers.push(child);
    }

    fn is_live(&self, alias: &str, sid: &str) -> bool {
        self.home(alias)
            .join(".fake-tmux")
            .join(format!("wl-{sid}.pid"))
            .exists()
    }

    fn session_state(&self, sid: &str) -> Option<SessionState> {
        self.registry()
            .runners
            .iter()
            .flat_map(|r| r.sessions.iter())
            .find(|s| s.id == sid)
            .map(|s| s.state)
    }

    fn asked(&self) -> Vec<(String, String)> {
        self.asked.lock().unwrap().clone()
    }
}

impl Drop for World {
    fn drop(&mut self) {
        // Only the processes this world started.
        for child in &mut self.sleepers {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

/// A laptop repository: a published base, one unpublished commit, an
/// uncommitted change and an untracked file.
fn laptop() -> TempDir {
    let repo = git_repo();
    let r = repo.path();
    write(r, "seed.txt", "seed\n");
    git_in(r, &["add", "-A"]);
    git_in(r, &["commit", "-m", "base"]);
    git_in(r, &["update-ref", "refs/remotes/origin/main", "HEAD"]);
    write(r, "local.txt", "committed locally, never pushed\n");
    git_in(r, &["add", "-A"]);
    git_in(r, &["commit", "-m", "unpushed"]);
    write(r, "seed.txt", "seed changed\n");
    write(r, "untracked/new.txt", "brand new\n");
    repo
}

fn repo_text(repo: &TempDir) -> &str {
    repo.path().to_str().unwrap()
}

/// What an entry point that reaches a runner answers here: `code` where remote
/// runners run, and the platform refusal, which comes before anything else,
/// where they do not (see "unsupported platforms" below). The Unix expectation
/// is the one the test always had.
fn where_runners_run(code: Code) -> Code {
    if cfg!(unix) {
        code
    } else {
        Code::PlatformUnsupported
    }
}

fn code_of(result: Result<impl std::fmt::Debug, super::RunnerError>) -> Code {
    result
        .expect_err("expected a refusal")
        .code()
        .expect("a coded refusal")
}

/// The porcelain status without the activity ledger an import writes.
fn status_without_ledger(repo: &Path) -> String {
    lgit(repo, &["status", "--porcelain", "-uall"])
        .lines()
        .filter(|l| !l.contains(".devcouncil/"))
        .collect::<Vec<_>>()
        .join("\n")
}

// ---------------------------------------------------------------- the whole path

#[cfg(unix)]
#[test]
fn move_work_start_bring_back_lands_in_quarantine() {
    let w = World::new();
    let repo = laptop();
    let r = repo.path();
    let runner = w.add();
    let branch_refs = |r: &Path| {
        lgit(
            r,
            &[
                "for-each-ref",
                "--format=%(refname) %(objectname)",
                "refs/heads",
                "refs/remotes",
            ],
        )
    };
    let before = (status_without_ledger(r), branch_refs(r));
    let spawner = Recorder::new();
    let sid = w.start(r, &runner, &spawner).unwrap();

    // The tab is `env -u <laptop session vars> <ssh> … -t -- <alias> <tmux …>`.
    let tab = spawner.last();
    assert_eq!(tab.program, "/usr/bin/env");
    assert_eq!(tab.runner, "mini");
    assert_eq!(tab.launcher, "claude");
    // Every name the terminal sets on a session is named (the first version
    // named three of the six), each as a `-u <name>` pair ahead of the ssh.
    let removed: Vec<&str> = tab
        .args
        .chunks(2)
        .take_while(|pair| pair[0] == "-u")
        .map(|pair| pair[1].as_str())
        .collect();
    for name in [
        "GITPULSE_SESSION_TOKEN",
        "GITPULSE_TERMINAL_SESSION",
        "GITPULSE_RUN_ID",
        "GITPULSE_SESSION_ID",
        "GITPULSE_NOTIFY_SOCKET",
        "GITPULSE_AGENT_KIND",
    ] {
        assert!(removed.contains(&name), "{name} not removed: {removed:?}");
    }
    assert!(
        tab.args[removed.len() * 2].ends_with("/ssh"),
        "the ssh program follows the -u pairs: {:?}",
        tab.args
    );
    assert!(tab.args.contains(&"-t".to_string()) && !tab.args.iter().any(|a| a == "BatchMode=yes"));
    assert!(tab.args.iter().any(|a| a == "StrictHostKeyChecking=yes"));

    // Run exactly what the terminal would run, with a session token in its env.
    let out = Command::new(&tab.program)
        .args(&tab.args)
        .env("GITPULSE_SESSION_TOKEN", "laptop-capability-token")
        .output_locked()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let tokens = std::fs::read_to_string(w.root().join("runners/ssh.env")).unwrap();
    assert!(
        tokens.lines().all(|l| l.ends_with("\tunset")),
        "the capability token reached ssh: {tokens}"
    );

    // The agent ran in the session's checkout with the policy flags before the
    // separator and the prompt after it, from a file, not a command line.
    let argv = std::fs::read_to_string(w.home("mini").join("claude.argv")).unwrap();
    let words: Vec<&str> = argv.lines().collect();
    assert_eq!(
        words,
        ["--permission-mode", "acceptEdits", "--", "Please add tests"]
    );
    let cwd = std::fs::read_to_string(w.home("mini").join("claude.cwd")).unwrap();
    assert!(cwd.trim().ends_with(&format!("worktrees/{sid}")), "{cwd}");
    for (_, command) in w.log() {
        assert!(
            !command.contains("Please add tests"),
            "the prompt is on a command line: {command}"
        );
    }

    // Bring the work back: it lands in quarantine and nowhere else.
    let review = w.service.bring_back(&sid).expect("the work comes back");
    let mut paths: Vec<&str> = review.files.iter().map(|f| f.path.as_str()).collect();
    paths.sort_unstable();
    assert_eq!(
        paths,
        [
            "agent-committed.txt",
            "agent-uncommitted.txt",
            "seed.txt",
            "untracked/new.txt"
        ],
        "the laptop's own uncommitted work and the agent's, against the commit it started from"
    );
    assert_eq!(review.lane, format!("runners/mini/{sid}"));
    assert_eq!(review.manifest.base_oid, lgit(r, &["rev-parse", "HEAD"]));
    assert!(!review.diverged);
    assert!(!review.diff_truncated && review.diff.contains("+++ b/agent-committed.txt"));
    assert_eq!(
        quarantine_refs(r),
        [
            format!("refs/gitpulse/quarantine-runner-meta/{}", review.id),
            format!(
                "refs/gitpulse/quarantine-runner/{}/runners/mini/{sid}",
                review.id
            ),
        ]
    );
    assert_eq!(
        branch_refs(r),
        before.1,
        "no branch or remote ref moved, none was added"
    );
    assert_eq!(
        status_without_ledger(r),
        before.0,
        "the laptop's tree is unchanged"
    );
    assert!(w.registry().runners[0].sessions[0]
        .brought_back_tree
        .is_some());
}

/// Every quarantine ref, under the old prefix and the new ones.
fn quarantine_refs(repo: &Path) -> Vec<String> {
    lgit(
        repo,
        &["for-each-ref", "--format=%(refname)", "refs/gitpulse"],
    )
    .lines()
    .filter(|name| name.starts_with("refs/gitpulse/quarantine"))
    .map(str::to_string)
    .collect()
}

/// Accepts with a gate that allows, and answers with the lines it was shown.
fn accept(
    w: &World,
    repo: &TempDir,
    id: &str,
    branch: &str,
) -> Result<(Vec<String>, super::bundle::RunnerQuarantineAccepted), super::RunnerError> {
    let mut lines = Vec::new();
    let (verdict, accepted) =
        w.service
            .quarantine_accept(repo_text(repo), id, branch, &mut |argv| {
                lines.push(argv.join(" "));
                Ok(())
            })?;
    assert_eq!(verdict.is_some(), lines.len() == 1);
    Ok((lines, accepted))
}

#[cfg(unix)]
#[test]
fn bring_back_recovers_an_amended_start_and_names_the_secrets_in_it() {
    let w = World::new();
    let repo = laptop();
    let r = repo.path();
    let parent = lgit(r, &["rev-parse", "HEAD~1"]);
    let runner = w.add();
    let sid = w.start(r, &runner, &Recorder::new()).unwrap();

    let checkout = w.runner_dir("mini").join("worktrees").join(&sid);
    write(
        &checkout,
        "amended.txt",
        &format!("amended work\ntoken={TOKEN}\n"),
    );
    write(&checkout, "app/.env.local", "MODE=dev\n");
    rgit(&checkout, &["add", "-f", "amended.txt", "app/.env.local"]);
    rgit(
        &checkout,
        &[
            "-c",
            "user.name=Agent",
            "-c",
            "user.email=agent@example.com",
            "commit",
            "--amend",
            "-m",
            "amended there",
        ],
    );

    let review = w
        .service
        .bring_back(&sid)
        .expect("a rewritten start is brought back");
    assert!(review.diverged);
    assert_eq!(review.merge_base, parent);
    assert_eq!(review.manifest.base_oid, parent);
    // What was found is named, and nothing of the text it was found in is told.
    let found: Vec<(&str, Option<u32>)> = review
        .secrets
        .iter()
        .map(|f| (f.path.as_str(), f.line))
        .collect();
    assert!(found.contains(&("app/.env.local", None)));
    assert!(found.contains(&("amended.txt", Some(2))));
    assert!(review.secrets.iter().all(|f| !f.reason.contains(TOKEN)));
    assert!(review.secrets_scan_incomplete.is_none());

    // The entry is still there after the panel, or the app, is closed.
    let listed = w.service.quarantine_list(repo_text(&repo)).unwrap();
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].id, review.id);
    assert_eq!(listed[0].tip_oid, review.manifest.tip_oid);
    let again = w
        .service
        .quarantine_review(repo_text(&repo), &review.id)
        .unwrap();
    assert!(again.diverged);
    assert_eq!(again.manifest, review.manifest);
    assert_eq!(again.files_total, review.files_total);
    assert!(again.secrets == review.secrets && again.diff == review.diff);
}

#[cfg(unix)]
#[test]
fn bring_back_refuses_a_runner_that_only_went_back() {
    let w = World::new();
    let repo = laptop();
    let r = repo.path();
    git_in(r, &["add", "-A"]);
    git_in(r, &["commit", "-m", "all in"]);
    let runner = w.add();
    let sid = w.start(r, &runner, &Recorder::new()).unwrap();
    let checkout = w.runner_dir("mini").join("worktrees").join(&sid);
    rgit(&checkout, &["reset", "-q", "--hard", "HEAD~1"]);
    let error = w.service.bring_back(&sid).unwrap_err();
    assert_eq!(error.code(), Some(Code::SnapshotRefused));
    assert!(
        error.message().contains("added nothing"),
        "{}",
        error.message()
    );
    assert_eq!(quarantine_refs(r), Vec::<String>::new());
}

#[cfg(unix)]
#[test]
fn accepting_quarantined_work_only_writes_a_branch_that_is_safe_to_write() {
    let w = World::new();
    let repo = laptop();
    let r = repo.path();
    git_in(r, &["add", "-A"]);
    git_in(r, &["commit", "-m", "clean start"]);
    let head = lgit(r, &["rev-parse", "HEAD"]);
    let runner = w.add();
    let sid = w.start(r, &runner, &Recorder::new()).unwrap();
    let checkout = w.runner_dir("mini").join("worktrees").join(&sid);
    write(&checkout, "feature.txt", "from the runner\n");
    let review = w.service.bring_back(&sid).unwrap();
    let (id, tip) = (review.id.as_str(), review.manifest.tip_oid.as_str());

    git_in(r, &["branch", "elsewhere", "HEAD~1"]);
    git_in(r, &["branch", "at-start", "HEAD"]);
    git_in(r, &["symbolic-ref", "refs/heads/alias", "refs/heads/main"]);
    let state = || {
        (
            status_without_ledger(r),
            lgit(
                r,
                &[
                    "for-each-ref",
                    "--format=%(refname) %(objectname)",
                    "refs/heads",
                ],
            ),
            quarantine_refs(r),
        )
    };
    let before = state();
    for (branch, why) in [
        ("main", "checked out"),
        ("elsewhere", "not at the commit this review compares with"),
        ("alias", "another name for"),
        ("-x", "Invalid ref name"),
        ("refs/heads/x", "Invalid ref name"),
    ] {
        let error = accept(&w, &repo, id, branch).unwrap_err();
        assert!(
            error.message().contains(why),
            "{branch}: {}",
            error.message()
        );
        assert_eq!(state(), before, "{branch}");
    }

    // No is asked about before anything is judged, and a gate's no writes nothing.
    w.yes.store(false, Ordering::SeqCst);
    assert_eq!(code_of(accept(&w, &repo, id, "taken")), Code::Declined);
    w.yes.store(true, Ordering::SeqCst);
    let denied = w
        .service
        .quarantine_accept(repo_text(&repo), id, "taken", &mut |_| {
            Err::<(), _>(CommandError::plain("the gate said no"))
        })
        .unwrap_err();
    assert!(denied.message().contains("the gate said no"));
    assert_eq!(state(), before);

    // A branch at the reviewed base moves; the one line that did it was judged.
    let (lines, accepted) = accept(&w, &repo, id, "at-start").unwrap();
    assert_eq!(lines.len(), 1);
    assert!(
        lines[0].starts_with("git update-ref --no-deref -m ")
            && lines[0].ends_with(&format!(" refs/heads/at-start {tip} {head}")),
        "{lines:?}"
    );
    assert!(!accepted.created);
    assert_eq!(accepted.after_oid, tip);
    assert_eq!(lgit(r, &["rev-parse", "refs/heads/at-start"]), tip);
    assert_eq!(lgit(r, &["rev-parse", "HEAD"]), head);
    assert_eq!(status_without_ledger(r), before.0);
    assert_eq!(quarantine_refs(r), Vec::<String>::new());
    let gone = accept(&w, &repo, id, "taken").unwrap_err();
    assert!(gone.message().contains("not in quarantine any more"));

    // Brought back again, it is an entry of its own and makes a new branch.
    let second = w.service.bring_back(&sid).unwrap();
    assert_ne!(second.id, review.id);
    let (_, accepted) = accept(&w, &repo, &second.id, "runner/new").unwrap();
    assert!(accepted.created);
    assert_eq!(
        lgit(r, &["rev-parse", "refs/heads/runner/new"]),
        second.manifest.tip_oid
    );

    // A branch that has the work already is not written, so nothing is judged.
    let third = w.service.bring_back(&sid).unwrap();
    git_in(
        r,
        &["update-ref", "refs/heads/has-it", &third.manifest.tip_oid],
    );
    let (lines, accepted) = accept(&w, &repo, &third.id, "has-it").unwrap();
    assert_eq!(lines, Vec::<String>::new());
    assert!(!accepted.created);
    assert_eq!(quarantine_refs(r), Vec::<String>::new());
}

#[cfg(unix)]
#[test]
fn a_branch_a_rebase_is_working_on_is_not_moved_by_an_accept() {
    let w = World::new();
    let repo = laptop();
    let r = repo.path();
    git_in(r, &["add", "-A"]);
    git_in(r, &["commit", "-m", "clean start"]);
    let runner = w.add();
    let sid = w.start(r, &runner, &Recorder::new()).unwrap();
    let checkout = w.runner_dir("mini").join("worktrees").join(&sid);
    write(&checkout, "feature.txt", "from the runner\n");
    let review = w.service.bring_back(&sid).unwrap();
    git_in(r, &["branch", "mid-rebase", "HEAD"]);
    write(r, ".git/rebase-merge/head-name", "refs/heads/mid-rebase\n");
    let error = accept(&w, &repo, &review.id, "mid-rebase").unwrap_err();
    assert!(error.message().contains("rebase"), "{}", error.message());
    assert_eq!(
        lgit(r, &["rev-parse", "refs/heads/mid-rebase"]),
        lgit(r, &["rev-parse", "HEAD"])
    );
    // A name that leads to a branch not made yet never makes that branch: the
    // gate was not asked about it.
    git_in(
        r,
        &["symbolic-ref", "refs/heads/leads-on", "refs/heads/unborn"],
    );
    let _ = accept(&w, &repo, &review.id, "leads-on");
    assert_eq!(lgit(r, &["for-each-ref", "refs/heads/unborn"]), "");
}

#[cfg(unix)]
#[test]
fn discarding_quarantined_work_asks_first_and_moves_no_branch() {
    let w = World::new();
    let repo = laptop();
    let r = repo.path();
    let runner = w.add();
    let sid = w.start(r, &runner, &Recorder::new()).unwrap();
    // Only the laptop's own uncommitted work is there, which is work all the same.
    let first = w.service.bring_back(&sid).unwrap();
    let second = w.service.bring_back(&sid).unwrap();
    let branches = || lgit(r, &["for-each-ref", "refs/heads", "refs/remotes"]);
    let before = branches();
    let text = repo_text(&repo);

    w.yes.store(false, Ordering::SeqCst);
    assert_eq!(
        code_of(w.service.quarantine_reject(text, &first.id)),
        Code::Declined
    );
    assert_eq!(w.service.quarantine_list(text).unwrap().len(), 2);
    w.yes.store(true, Ordering::SeqCst);
    w.service.quarantine_reject(text, &first.id).unwrap();

    let left = w.service.quarantine_list(text).unwrap();
    assert_eq!(left.len(), 1);
    assert_eq!(left[0].id, second.id);
    assert_eq!(quarantine_refs(r).len(), 2, "the other entry keeps its two");
    assert_eq!(branches(), before);
    // An id is looked up, never put into a ref name.
    for id in ["../../heads/main", "", "refs/heads/main"] {
        assert_eq!(
            code_of(w.service.quarantine_reject(text, id)),
            Code::SnapshotRefused
        );
    }
    assert_eq!(branches(), before);
}

#[cfg(unix)]
#[test]
fn work_quarantined_before_entries_had_ids_can_be_reviewed_and_settled() {
    let w = World::new();
    let repo = laptop();
    let r = repo.path();
    let head = lgit(r, &["rev-parse", "HEAD"]);
    git_in(r, &["add", "-A"]);
    let tree = lgit(r, &["write-tree"]);
    git_in(r, &["reset", "-q"]);
    let tip = lgit(r, &["commit-tree", &tree, "-p", &head, "-m", "old work"]);
    for sid in ["s1", "s2"] {
        let name = format!("refs/gitpulse/quarantine/runners/mini/{sid}");
        git_in(r, &["update-ref", &name, &tip]);
    }
    // Not a runner's: left alone, and not listed.
    git_in(r, &["update-ref", "refs/gitpulse/quarantine/other", &tip]);

    let text = repo_text(&repo);
    let ids: Vec<String> = w
        .service
        .quarantine_list(text)
        .unwrap()
        .into_iter()
        .map(|entry| entry.id)
        .collect();
    assert_eq!(ids, ["runners/mini/s2", "runners/mini/s1"]);
    let review = w.service.quarantine_review(text, &ids[0]).unwrap();
    assert_eq!(review.merge_base, head);
    assert!(review.diff.contains("+++ b/untracked/new.txt"));

    // Its base is worked out and not recorded, so it never moves a branch.
    git_in(r, &["branch", "at-head", "HEAD"]);
    let error = accept(&w, &repo, &ids[0], "at-head").unwrap_err();
    assert_eq!(error.code(), Some(Code::SnapshotRefused));
    assert!(accept(&w, &repo, &ids[0], "runner/old").unwrap().1.created);
    assert_eq!(lgit(r, &["rev-parse", "refs/heads/runner/old"]), tip);
    w.service.quarantine_reject(text, &ids[1]).unwrap();
    assert_eq!(quarantine_refs(r), ["refs/gitpulse/quarantine/other"]);
}

#[cfg(unix)]
#[test]
fn unpushed_commits_and_untracked_files_arrive_uncommitted_on_the_runner() {
    let w = World::new();
    let repo = laptop();
    let r = repo.path();
    let runner = w.add();
    let spawner = Recorder::new();
    let sid = w.start(r, &runner, &spawner).unwrap();

    let checkout = w.runner_dir("mini").join("worktrees").join(&sid);
    // HEAD is the laptop's HEAD, including the commit it never pushed.
    assert_eq!(
        rgit(&checkout, &["rev-parse", "HEAD"]),
        lgit(r, &["rev-parse", "HEAD"])
    );
    assert_eq!(
        rgit(&checkout, &["rev-parse", "--abbrev-ref", "HEAD"]),
        format!("waylode/{sid}")
    );
    let subjects = rgit(&checkout, &["log", "--format=%s"]);
    assert_eq!(subjects.lines().collect::<Vec<_>>(), ["unpushed", "base"]);
    // The uncommitted change and the untracked file are present and uncommitted.
    let status = rgit(&checkout, &["status", "--porcelain", "-uall"]);
    // `rgit` trims the output, which drops the leading space of the first line:
    // " M" (modified, unstaged) reads "M" here. A staged change would read "M "
    // in the second column, so the unstaged modification is still pinned by the
    // absence of an index column through the `diff --cached` check below.
    assert_eq!(
        status.lines().collect::<Vec<_>>(),
        ["M seed.txt", "?? untracked/new.txt"]
    );
    assert_eq!(
        rgit(&checkout, &["diff", "--cached", "--name-only"]),
        "",
        "nothing is staged"
    );
    assert_eq!(
        std::fs::read_to_string(checkout.join("seed.txt")).unwrap(),
        "seed changed\n"
    );
    // The published history is in the mirror as remote refs; no branch was made
    // there for it.
    let mirror = w
        .runner_dir("mini")
        .join("mirrors")
        .join(lgit(r, &["rev-list", "--max-parents=0", "HEAD"]) + ".git");
    let refs = rgit(&mirror, &["for-each-ref", "--format=%(refname)"]);
    assert!(
        refs.lines().any(|l| l == "refs/remotes/origin/main"),
        "{refs}"
    );
    assert!(!refs.lines().any(|l| l == "refs/heads/main"), "{refs}");
    assert_eq!(rgit(&mirror, &["config", "core.hooksPath"]), "/dev/null");
    assert_eq!(rgit(&mirror, &["config", "receive.fsckObjects"]), "true");
    // The files for the session: private, the script holds no prompt.
    let session = w.runner_dir("mini").join("sessions").join(&sid);
    let script = std::fs::read_to_string(session.join("start.sh")).unwrap();
    assert!(!script.contains("Please add tests"), "{script}");
    assert_eq!(
        std::fs::read_to_string(session.join("prompt.txt")).unwrap(),
        "Please add tests"
    );
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        for name in ["start.sh", "prompt.txt", "lane.bundle"] {
            let mode = std::fs::metadata(session.join(name))
                .unwrap()
                .permissions()
                .mode()
                & 0o777;
            assert_eq!(mode, 0o600, "{name}");
        }
    }
    // The snapshot's hidden ref does not outlive the start.
    assert_eq!(lgit(r, &["for-each-ref", "refs/gitpulse/runner"]), "");
}

#[cfg(unix)]
#[test]
fn a_secret_in_the_working_tree_refuses_and_sends_nothing() {
    let w = World::new();
    let repo = laptop();
    let r = repo.path();
    let runner = w.add();
    let connections_before = w.log().len();
    write(r, "config/keys.txt", &format!("token = {TOKEN}\n"));
    let spawner = Recorder::new();
    let error = w
        .start(r, &runner, &spawner)
        .expect_err("a credential must refuse the send");
    assert_eq!(error.code(), Some(Code::SecretsFound));
    assert!(
        !error.message().contains(TOKEN),
        "the value is never echoed"
    );
    assert_eq!(
        w.log().len(),
        connections_before,
        "the secret check runs before any connection: no push, no upload, no probe"
    );
    assert!(!w.runner_dir("mini").join("mirrors").exists());
    assert_eq!(spawner.count(), 0);
    assert_eq!(
        lgit(r, &["for-each-ref", "refs/gitpulse/runner"]),
        "",
        "no ref left behind"
    );
    assert!(w.registry().runners[0].sessions.is_empty());
}

/// What the snapshot of `repo` would do, with the hidden ref a start uses.
fn try_snapshot(
    repo: &Path,
) -> Result<Option<super::bundle::Built>, super::bundle::LocalBundleError> {
    super::bundle::build_snapshot_into(repo, "refs/gitpulse/runner/test/env-names", 1, false)
}

/// The paths a built snapshot commit holds.
fn snapshot_paths(repo: &Path, commit: &str) -> Vec<String> {
    lgit(repo, &["ls-tree", "-r", "--name-only", commit])
        .lines()
        .map(str::to_string)
        .collect()
}

/// T-37: an environment file never goes to a runner, by name, at any depth,
/// whatever `.gitignore` says. Fixtures only: every value here is a placeholder.
#[test]
fn snapshot_refuses_env_files_by_name() {
    // Each of these is refused, and the refusal names the path.
    for (path, listed) in [
        (".env", ".env"),
        ("app/config/.env", "app/config/.env"),
        (".env.local", ".env.local"),
        (".env.production", ".env.production"),
        ("deep/er/.env.staging", "deep/er/.env.staging"),
        (".ENV", ".ENV"),
        (".env.example.bak", ".env.example.bak"),
        (".env.", ".env."),
        // A folder with that name holds the same kind of file.
        (".env.d/settings.txt", ".env.d/settings.txt"),
    ] {
        let repo = laptop();
        let r = repo.path();
        write(r, path, "MODE=placeholder\n");
        let error = try_snapshot(r)
            .err()
            .unwrap_or_else(|| panic!("{path} must refuse"));
        assert!(
            error.message().contains(listed),
            "the refusal names {listed}: {}",
            error.message()
        );
        assert_eq!(
            lgit(r, &["for-each-ref", "refs/gitpulse/runner"]),
            "",
            "{path}: no snapshot ref is left, so nothing was built"
        );
    }

    // Conventionally committed templates pass, and are in the snapshot.
    let repo = laptop();
    let r = repo.path();
    for name in [
        ".env.example",
        ".env.sample",
        ".env.template",
        "svc/.env.local.example",
        ".envrc",
        "my.env",
    ] {
        write(r, name, "MODE=placeholder\n");
    }
    let built = try_snapshot(r)
        .expect("templates are allowed")
        .expect("changes to send");
    let paths = snapshot_paths(r, &built.commit);
    for name in [
        ".env.example",
        ".env.sample",
        ".env.template",
        "svc/.env.local.example",
        ".envrc",
        "my.env",
    ] {
        assert!(paths.iter().any(|p| p == name), "{name} ships: {paths:?}");
    }

    // A `.env` the repository ignores stays on the laptop: it is not in the
    // snapshot, and an ignored file is not a refusal.
    let repo = laptop();
    let r = repo.path();
    write(r, ".gitignore", ".env\n.env.*\n");
    write(r, ".env", "MODE=placeholder\n");
    write(r, "sub/.env.local", "MODE=placeholder\n");
    let built = try_snapshot(r)
        .expect("an ignored .env is simply not sent")
        .expect("changes");
    let paths = snapshot_paths(r, &built.commit);
    assert!(paths.iter().all(|p| !p.contains(".env")), "{paths:?}");

    // `.gitignore` is not a way out: force-added or tracked, the name refuses.
    let repo = laptop();
    let r = repo.path();
    write(r, ".gitignore", ".env\n");
    write(r, ".env", "MODE=placeholder\n");
    git_in(r, &["add", "-f", ".env"]);
    git_in(r, &["commit", "-m", "tracked despite the ignore"]);
    let error = try_snapshot(r).err().expect("a tracked .env refuses");
    assert!(error.message().contains(".env"), "{}", error.message());

    // Nor is `.worktreeinclude`: listing an ignored `.env` does not bring it in,
    // and listing a tracked one does not exempt it.
    let repo = laptop();
    let r = repo.path();
    write(r, ".gitignore", ".env\n");
    write(r, ".env", "MODE=placeholder\n");
    write(r, ".worktreeinclude", ".env\n");
    let built = try_snapshot(r)
        .expect("nothing to refuse")
        .expect("changes");
    assert!(
        snapshot_paths(r, &built.commit).iter().all(|p| p != ".env"),
        "a .worktreeinclude entry cannot bring an ignored .env into the snapshot"
    );
    let repo = laptop();
    let r = repo.path();
    write(r, ".gitignore", ".env\n");
    write(r, ".env", "MODE=placeholder\n");
    git_in(r, &["add", "-f", ".env"]);
    git_in(r, &["commit", "-m", "tracked despite the ignore"]);
    write(r, ".worktreeinclude", ".env\n");
    assert!(try_snapshot(r).is_err(), "listing it does not exempt it");
}

/// The bundle carries every unpublished commit, not only the final tree: an
/// environment file added in one unpushed commit and removed in the next is
/// still in the history that would be sent.
#[test]
fn an_env_file_in_an_unpushed_commit_refuses_even_after_it_was_deleted() {
    let repo = laptop();
    let r = repo.path();
    write(r, "svc/.env.production", "MODE=placeholder\n");
    git_in(r, &["add", "-A"]);
    git_in(r, &["commit", "-m", "oops"]);
    git_in(r, &["rm", "-q", "svc/.env.production"]);
    git_in(r, &["commit", "-m", "remove it again"]);
    assert!(
        snapshot_paths(r, "HEAD")
            .iter()
            .all(|p| !p.contains(".env")),
        "the final tree is clean"
    );
    let error = try_snapshot(r).err().expect("the history would carry it");
    assert!(
        error.message().contains("svc/.env.production"),
        "{}",
        error.message()
    );
    assert_eq!(lgit(r, &["for-each-ref", "refs/gitpulse/runner"]), "");

    // Once that commit is published the bundle no longer carries it.
    lgit(r, &["update-ref", "refs/remotes/origin/main", "HEAD"]);
    write(r, "after.txt", "later work\n");
    assert!(try_snapshot(r).is_ok(), "published history is not re-sent");
}

/// A start with a `.env` refuses before any connection, naming the file.
#[cfg(unix)]
#[test]
fn a_start_with_an_env_file_refuses_before_any_connection() {
    let w = World::new();
    let repo = laptop();
    let r = repo.path();
    let runner = w.add();
    let before = w.log().len();
    write(r, "config/.env.local", "MODE=placeholder\n");
    let spawner = Recorder::new();
    let error = w
        .start(r, &runner, &spawner)
        .expect_err("an env file refuses");
    assert_eq!(error.code(), Some(Code::SnapshotRefused));
    assert!(
        error.message().contains("config/.env.local"),
        "{}",
        error.message()
    );
    assert_eq!(w.log().len(), before, "no push, no upload, no probe");
    assert_eq!(spawner.count(), 0);
    assert!(w.registry().runners[0].sessions.is_empty());
}

#[cfg(unix)]
#[test]
fn a_detached_unreferenced_head_refuses_start() {
    let w = World::new();
    let repo = laptop();
    let r = repo.path();
    let runner = w.add();
    git_in(r, &["checkout", "-q", "--detach"]);
    write(r, "orphan.txt", "on no branch\n");
    git_in(r, &["add", "-A"]);
    git_in(r, &["commit", "-m", "orphan"]);
    let before = w.log().len();
    let error = w.start(r, &runner, &Recorder::new()).unwrap_err();
    assert_eq!(error.code(), Some(Code::SnapshotRefused));
    assert!(
        error.message().contains("git branch"),
        "{}",
        error.message()
    );
    assert_eq!(w.log().len(), before, "refused before any connection");
}

#[cfg(unix)]
#[test]
fn no_runner_ref_lands_in_refs_remotes_and_no_remote_entry_is_written() {
    let w = World::new();
    let repo = laptop();
    let r = repo.path();
    let runner = w.add();
    let remotes_before = lgit(
        r,
        &[
            "for-each-ref",
            "--format=%(refname) %(objectname)",
            "refs/remotes",
        ],
    );
    let config_before = std::fs::read_to_string(r.join(".git/config")).unwrap();
    let sid = w.start(r, &runner, &Recorder::new()).unwrap();
    w.service.bring_back(&sid).ok();
    assert_eq!(
        lgit(
            r,
            &[
                "for-each-ref",
                "--format=%(refname) %(objectname)",
                "refs/remotes"
            ]
        ),
        remotes_before
    );
    let config_after = std::fs::read_to_string(r.join(".git/config")).unwrap();
    assert_eq!(
        config_after, config_before,
        "no [remote] entry, no setting written"
    );
    assert!(!config_after.contains("[remote"), "{config_after}");
    assert!(!config_after.contains("mini"), "{config_after}");
    assert_eq!(lgit(r, &["remote"]), "");
    let all = lgit(r, &["for-each-ref", "--format=%(refname)"]);
    for line in all.lines() {
        let allowed = matches!(line, "refs/heads/main" | "refs/remotes/origin/main")
            || line.starts_with("refs/gitpulse/quarantine");
        assert!(allowed, "unexpected ref {line} in\n{all}");
    }
    assert!(
        all.contains("refs/gitpulse/quarantine"),
        "the brought-back work is in quarantine: {all}"
    );
}

// ---------------------------------------------------------------- gates

#[cfg(unix)]
#[test]
fn bypass_preapproved_and_auto_review_are_refused_on_a_runner() {
    let w = World::new();
    let repo = laptop();
    let runner = w.add();
    let before = w.log().len();
    for mode in ["bypass", "preapproved", "auto_review"] {
        for acknowledged in [false, true] {
            let result = w.service.start(
                StartRequest {
                    signin_account: None,
                    repo_path: repo_text(&repo),
                    runner_id: &runner.id,
                    launcher: "claude",
                    permission_mode: Some(mode),
                    acknowledged,
                    prompt: None,
                    attempt: None,
                },
                &Recorder::new(),
            );
            assert_eq!(
                code_of(result),
                Code::ModeNotAllowedRemotely,
                "{mode} {acknowledged}"
            );
        }
    }
    assert_eq!(w.log().len(), before, "refused before any connection");
    // Plan and ordinary modes work.
    for mode in ["inspect", "ask", "edit"] {
        let result = w.service.start(
            StartRequest {
                signin_account: None,
                repo_path: repo_text(&repo),
                runner_id: &runner.id,
                launcher: "claude",
                permission_mode: Some(mode),
                acknowledged: false,
                prompt: None,
                attempt: None,
            },
            &Recorder::new(),
        );
        assert!(
            result.is_ok(),
            "{mode}: {:?}",
            result.err().map(|e| e.message().to_string())
        );
    }
}

#[test]
fn primary_runner_works_signed_out_and_an_unusable_registry_is_not_an_empty_one() {
    // 1. Primary remote_runners works offline without sign-in.
    let signed_out = World::new();
    assert!(signed_out.service.status().primary);
    assert_eq!(signed_out.service.list().unwrap(), vec![]);
    assert!(signed_out.service.sessions(None).unwrap().is_empty());
    assert!(
        signed_out.log().is_empty(),
        "empty local reads open no ssh connection"
    );
    drop(signed_out);

    // 2. A registry that exists but cannot be read is an error, never "no runners".
    let w = World::new();
    std::fs::write(w.root().join(registry::FILE_NAME), "{ not json").unwrap();
    assert_eq!(code_of(w.service.list()), Code::StateUnusable);
    assert_eq!(
        code_of(w.service.add("mini", None, None)),
        where_runners_run(Code::StateUnusable)
    );
    let status = w.service.status();
    assert!(status.primary);
    assert!(status.problem.unwrap().contains("runners.json"));
}

#[test]
fn ssh_missing_is_ssh_unavailable_and_status_never_errors() {
    let w = World::build(ALL_ON, false);
    assert_eq!(
        code_of(w.service.add("mini", None, None)),
        where_runners_run(Code::SshUnavailable)
    );
    let status = w.service.status();
    assert_eq!(status.build, "present");
    assert!(status.primary);
    assert!(!status.multiplexing);
    assert_eq!(
        status.multiplexing_note.as_deref(),
        Some("not used by the tests")
    );
}

// ------------------------------------------------------------ unsupported platforms
//
// Off Unix every entry point that would reach a runner or create one is refused
// by name. The 110 `#[cfg(unix)]` runner and sandbox tests (PR #70) do not run
// there, so these are what a green Windows run says about remote runners: that
// they refuse, never that they work. The forced variants run the same checks on
// the platforms that do run runners, so the refusal is exercised everywhere.

/// What the entry points are called with: a runner, a live session, a session
/// waiting to be stopped and an approval. In a world with a runner they name
/// real records, so an entry point that reached the runner before refusing
/// would show in the ssh log; in an empty world they name nothing.
struct Targets<'a> {
    runner: &'a str,
    live: &'a str,
    pending: &'a str,
    approval: &'a str,
}

/// Placeholder ids, for a world with no runner (off Unix, where none can be
/// added).
#[cfg(not(unix))]
const NO_TARGETS: Targets<'static> = Targets {
    runner: "r-000000000000",
    live: "0123456789abcdef",
    pending: "fedcba9876543210",
    approval: "00000000000000000000000000000000",
};

/// Each entry point that reaches a runner, on a service whose platform does not
/// run them: a `platform_unsupported` refusal naming the OS, with no ssh or
/// tmux call made by that entry point, no question asked and nothing
/// registered or ended. The local reads still answer, so the Runners panel can
/// say why.
fn assert_entry_points_refused_off_platform(w: &World, t: &Targets<'_>) {
    let mut went_ahead = Vec::new();
    let runners_before = w.registry().runners.len();
    let asked_before = w.asked().len();
    let mut seen = w.log().len();
    let mut check = |what: &str, result: Result<String, super::RunnerError>| {
        match result {
            Err(error)
                if error.code() == Some(Code::PlatformUnsupported)
                    && error.message().contains(super::service::os_label()) => {}
            Err(error) => went_ahead.push(format!(
                "{what}: answered {:?} {:?}",
                error.code(),
                error.message()
            )),
            Ok(value) => went_ahead.push(format!("{what}: succeeded with {value}")),
        }
        let log = w.log();
        if log.len() > seen {
            went_ahead.push(format!("{what}: ran ssh first: {:?}", &log[seen..]));
        }
        seen = log.len();
    };
    fn shown<T: std::fmt::Debug>(
        result: Result<T, super::RunnerError>,
    ) -> Result<String, super::RunnerError> {
        result.map(|value| format!("{value:?}"))
    }
    let repo = laptop();
    check("add", shown(w.service.add("mini", Some("Mac mini"), None)));
    check(
        "add_with_pins",
        shown(w.service.add_with_pins(
            "mini",
            None,
            AddPins {
                host_public_key: Some("ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIexample"),
                host_ca_line: None,
            },
        )),
    );
    check("probe", shown(w.service.probe(t.runner)));
    check(
        "check_target",
        shown(w.service.check_target(t.runner, "claude", "ask")),
    );
    check(
        "start",
        shown(w.service.start(
            StartRequest {
                signin_account: None,
                repo_path: repo_text(&repo),
                runner_id: t.runner,
                launcher: "claude",
                permission_mode: None,
                acknowledged: true,
                prompt: None,
                attempt: None,
            },
            &Recorder::new(),
        )),
    );
    check(
        "reconnect",
        shown(w.service.reconnect(t.live, &Recorder::new())),
    );
    check("end_signin", shown(w.service.end_signin(t.runner)));
    check("stop", shown(w.service.stop(t.live)));
    check("stop (pending)", shown(w.service.stop(t.pending)));
    check("bring_back", shown(w.service.bring_back(t.live)));
    check("cleanup", shown(w.service.cleanup(t.live)));
    check(
        "approval_grant",
        shown(w.service.approval_grant(t.runner, Tier::Host, None)),
    );
    check(
        "approval_set_mac_signin",
        shown(w.service.approval_set_mac_signin(t.approval, false, None)),
    );
    assert!(
        went_ahead.is_empty(),
        "entry points not refused for the platform before reaching a runner:\n{}",
        went_ahead.join("\n")
    );
    // Exempt, like teardown: the approvals list is a local read. Off platform
    // no host is asked who it is now, so every approval is unverified and none
    // is ended for a change nobody looked at.
    let listed = w
        .service
        .approval_list(None)
        .map_err(|e| e.message().to_string());
    let log = w.log();
    assert_eq!(
        log.len(),
        seen,
        "the approvals list ran ssh: {:?}",
        &log[seen.min(log.len())..]
    );
    let listed = listed.expect("the approvals list answers off platform");
    assert!(
        listed.approvals.iter().all(|a| a.status == "unverified") && listed.ended.is_empty(),
        "{listed:?}"
    );
    assert_eq!(
        w.asked().len(),
        asked_before,
        "a question was asked: {:?}",
        w.asked()
    );
    assert_eq!(w.registry().runners.len(), runners_before);
    let status = w.service.status();
    assert!(!status.platform_supported);
    assert!(status.primary);
    assert_eq!(w.service.list().unwrap().len(), runners_before);
    w.service.sessions(None).unwrap();
}

/// Counts every call the service makes into the cloud, and creates nothing.
struct CountingProvisioner {
    calls: std::sync::atomic::AtomicUsize,
}

impl Provisioner for CountingProvisioner {
    fn kind(&self) -> &'static str {
        "counting"
    }

    fn provision(&self, _req: &ProvisionRequest) -> Result<ProvisionOutcome, String> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        Err("the counting provisioner creates nothing".to_string())
    }

    fn teardown(&self, _resource_id: &str) -> Teardown {
        self.calls.fetch_add(1, Ordering::SeqCst);
        Teardown::Destroyed
    }
}

/// A service with a budget set and [`CountingProvisioner`] as its cloud.
fn cloud_service(dir: &Path) -> (RunnerService, Arc<CountingProvisioner>) {
    let provisioner = Arc::new(CountingProvisioner {
        calls: std::sync::atomic::AtomicUsize::new(0),
    });
    let service = RunnerService::new(Deps {
        state_path: Some(dir.join(registry::FILE_NAME)),
        ssh: SshEnv {
            ssh: dir.join("ssh"),
            config_file: None,
            known_hosts_file: None,
            control_dir: None,
        },
        multiplexing_note: None,
        confirm: Arc::new(|_: &str, _: &str| true),
        clock: Arc::new(|| NOW_MS),
        max_bundle_bytes: super::service::MAX_BUNDLE_BYTES,
        provisioner: Some(Arc::clone(&provisioner) as Arc<dyn Provisioner>),
        tokens: Arc::new(super::mac_signin::NoTokens),
    });
    service
        .set_provision_budget(10_000)
        .expect("a budget is local state");
    (service, provisioner)
}

/// A provision off platform is refused by name before the cloud is asked for
/// anything: no VM is created (and billed) only to fail to register.
fn assert_provision_refused_off_platform(service: &RunnerService, cloud: &CountingProvisioner) {
    let refused = service
        .provision_vm(ProvisionRequest {
            alias: "gp-cloud-1".into(),
            label: "Cloud Box".into(),
            kind: "ephemeral_cloud".into(),
            size: "small".into(),
            region: "us-east".into(),
            idle_destroy_after_s: 3600,
            estimated_hourly_cents: 12,
            max_lifetime_s: None,
        })
        .map(|view| view.id);
    let calls = cloud.calls.load(Ordering::SeqCst);
    assert_eq!(
        calls, 0,
        "the provisioner was called {calls} time(s) off platform: {refused:?}"
    );
    let error = refused.expect_err("a provision off platform is refused");
    assert_eq!(
        error.code(),
        Some(Code::PlatformUnsupported),
        "{}",
        error.message()
    );
    assert!(
        error.message().contains(super::service::os_label()),
        "{}",
        error.message()
    );
    assert!(service.provision_budget_status().unwrap().vms.is_empty());
}

// A runner with its Mac sign-in switch on, a live session and one waiting to
// be stopped: every entry point names real records, so one that asked the
// runner anything before refusing shows in the ssh log. Only the POSIX fakes
// can make that runner; off Unix the unforced test below runs the same checks.
#[cfg(unix)]
#[test]
fn a_platform_without_remote_runners_refuses_every_runner_entry_point_by_name() {
    let (mut w, runner, approval) = signed_in_world();
    w.service
        .approval_set_mac_signin(&approval, true, None)
        .unwrap();
    let (repo, other) = (laptop(), laptop());
    let (pending, live) = ("5555555555555555", "6666666666666666");
    w.inject_session(&runner.id, pending, repo.path(), SessionState::StopPending);
    w.inject_session(&runner.id, live, other.path(), SessionState::Active);
    w.make_live("mini", pending);
    w.make_live("mini", live);
    w.service.force_platform_unsupported();
    assert_entry_points_refused_off_platform(
        &w,
        &Targets {
            runner: &runner.id,
            live,
            pending,
            approval: &approval,
        },
    );
    assert_eq!(w.session_state(live), Some(SessionState::Active));
    assert_eq!(w.session_state(pending), Some(SessionState::StopPending));
    assert!(w.is_live("mini", live) && w.is_live("mini", pending));
    let listed = w.service.approval_list(None).unwrap();
    assert_eq!(listed.approvals.len(), 1, "{listed:?}");

    // Exempt, like teardown: revoking only narrows access, and needs no host.
    let seen = w.log().len();
    w.service
        .approval_revoke(&approval)
        .expect("revoking an approval answers off platform");
    assert!(w.service.approval_list(None).unwrap().approvals.is_empty());
    assert_eq!(w.log().len(), seen, "revoking ran ssh");
}

#[test]
fn a_platform_without_remote_runners_never_asks_the_cloud_for_a_vm() {
    let dir = TempDir::new().unwrap();
    let (service, cloud) = cloud_service(dir.path());
    service.force_platform_unsupported();
    assert_provision_refused_off_platform(&service, &cloud);
}

// Needs a runner and its sessions to exist, which only the POSIX fakes can
// make; off Unix no runner can be added (the refusals above), so this is the
// forced form only.
#[cfg(unix)]
#[test]
fn a_platform_without_remote_runners_keeps_the_local_reads_off_ssh() {
    // A runner whose Mac sign-in switch is on, with a live session and one
    // waiting to be stopped: where runners run, the list, the sessions, the
    // tick and remove each ask ssh about it.
    let (mut w, runner, approval) = signed_in_world();
    w.service
        .approval_set_mac_signin(&approval, true, None)
        .unwrap();
    let (repo, other) = (laptop(), laptop());
    let (pending, live) = ("5555555555555555", "6666666666666666");
    w.inject_session(&runner.id, pending, repo.path(), SessionState::StopPending);
    w.inject_session(&runner.id, live, other.path(), SessionState::Active);
    w.make_live("mini", pending);
    w.make_live("mini", live);
    w.service.force_platform_unsupported();
    let mut ran_ssh = Vec::new();
    let mut seen = w.log().len();
    let mut step = |what: &str, w: &World| {
        let log = w.log();
        if log.len() > seen {
            ran_ssh.push(format!("{what}: {:?}", &log[seen..]));
        }
        seen = log.len();
    };

    assert_eq!(w.service.list().unwrap().len(), 1);
    step("list", &w);
    assert_eq!(w.service.sessions(None).unwrap().len(), 2);
    step("sessions", &w);
    let report = w.service.tick_once();
    step("tick_once", &w);
    w.yes.store(true, Ordering::SeqCst);
    let removed = w
        .service
        .remove(&runner.id)
        .map_err(|e| e.message().to_string());
    step("remove", &w);

    assert!(
        ran_ssh.is_empty(),
        "ssh was run off platform:\n{}",
        ran_ssh.join("\n")
    );
    // The stop waits for a platform that can make it; nothing was read wrong.
    assert_eq!((report.stopped, report.unusable), (0, None));
    // Unasked, the runner cannot say its sessions are live: remove goes by the
    // record and the person's answer, as it does when ssh is missing.
    assert_eq!(removed, Ok(()));
    assert!(w.registry().runners.is_empty());
}

// The real platform, nothing forced: only non-Unix/non-Windows OSes are unsupported.
#[cfg(not(any(unix, windows)))]
#[test]
fn off_unix_every_runner_entry_point_is_refused_naming_the_platform() {
    assert!(!super::service::platform_supported());
    let w = World::new();
    assert_entry_points_refused_off_platform(&w, &NO_TARGETS);
    let dir = TempDir::new().unwrap();
    let (service, cloud) = cloud_service(dir.path());
    assert_provision_refused_off_platform(&service, &cloud);
}

#[cfg(any(unix, windows))]
#[test]
fn platform_supported_is_enabled_on_unix_and_windows_and_windows_tabs_use_env_remove() {
    assert!(super::service::platform_supported());
    let win_env = super::ssh::SshEnv {
        ssh: PathBuf::from(super::transport::WINDOWS_OPENSSH_PATH),
        config_file: None,
        known_hosts_file: None,
        control_dir: None,
    };
    let ssh_args = super::ssh::tab_argv(&win_env, "mini", "tmux").unwrap();
    let (program, args, env_remove) =
        super::service::build_ssh_tab_command(&win_env, ssh_args.clone(), true);
    assert_eq!(program, super::transport::WINDOWS_OPENSSH_PATH);
    assert!(!program.contains("/usr/bin/env"));
    assert_eq!(args, ssh_args);
    assert!(args.windows(2).any(|w| w == ["-o", "ControlPath=none"]));
    for name in [
        "GITPULSE_SESSION_TOKEN",
        "GITPULSE_TERMINAL_SESSION",
        "GITPULSE_RUN_ID",
        "GITPULSE_SESSION_ID",
        "GITPULSE_NOTIFY_SOCKET",
        "GITPULSE_AGENT_KIND",
    ] {
        assert!(
            env_remove.iter().any(|n| n == name),
            "{name} missing from env_remove: {env_remove:?}"
        );
    }
}

// ---------------------------------------------------------------- adding, probing

#[cfg(unix)]
#[test]
fn adding_a_runner_asks_natively_with_the_target_and_the_ungated_warning() {
    let w = World::new();
    let view = w.add();
    assert_eq!(view.alias, "mini");
    assert_eq!(view.label, "Mac mini");
    assert_eq!(view.target, "fake@mini.test:22");
    assert_eq!(view.origin, Origin::User);
    assert_eq!(serde_json::to_value(&view).unwrap()["origin"], "user");
    let probe = view.last_probe.as_ref().unwrap();
    assert!(probe.ready, "{:?}", probe.checks);
    let signin = probe.checks.iter().find(|c| c.id == "signin").unwrap();
    assert_eq!(signin.status, CheckStatus::NotRun);
    assert!(probe.free_bytes.unwrap() >= 10 << 30);
    let asked = w.asked();
    assert_eq!(asked.len(), 1);
    let message = &asked[0].1;
    for needle in [
        "Mac mini",
        "mini",
        "fake@mini.test:22",
        "UNGATED",
        "command gate",
        "passed every required check",
    ] {
        assert!(message.contains(needle), "{needle} missing in {message}");
    }
    // The tools were recorded from the probe.
    let stored = &w.registry().runners[0];
    let tools = stored.tools.as_ref().unwrap();
    assert!(tools
        .claude
        .as_deref()
        .unwrap()
        .ends_with("runners/mini/bin/claude"));
    assert!(tools.tmux.ends_with("runners/mini/bin/tmux"));
    assert_eq!(stored.origin, Origin::User);
    assert_eq!(stored.ssh, SshRef::user());
    // Adding the same alias again is refused.
    assert_eq!(
        code_of(w.service.add("mini", None, None)),
        Code::AlreadyAdded
    );
}

#[cfg(unix)]
#[test]
fn declining_the_add_dialog_stores_nothing() {
    let w = World::new();
    w.yes.store(false, Ordering::SeqCst);
    assert_eq!(code_of(w.service.add("mini", None, None)), Code::Declined);
    assert!(w.registry().runners.is_empty());
    assert_eq!(w.asked().len(), 1);
}

#[test]
fn a_bad_alias_never_reaches_ssh() {
    let w = World::new();
    for alias in ["-oProxyCommand=evil", "a b", "x;y", ""] {
        assert!(w.service.add(alias, None, None).is_err(), "{alias:?}");
    }
    assert!(w.log().is_empty());
    assert!(w.asked().is_empty());
}

#[cfg(unix)]
#[test]
fn a_runner_that_is_not_ready_can_be_added_but_nothing_starts_on_it() {
    let w = World::new();
    w.machine("mini", FAKE_DF_LOW);
    let view = w.add();
    let probe = view.last_probe.as_ref().unwrap();
    assert!(!probe.ready);
    assert_eq!(
        probe.checks.iter().find(|c| c.id == "disk").unwrap().status,
        CheckStatus::Fail
    );
    assert!(w.asked()[0].1.contains("NOT ready"), "{}", w.asked()[0].1);
    assert!(
        w.registry().runners[0].tools.is_none(),
        "a runner that is not ready records no tools"
    );
    let repo = laptop();
    let before = w.log().len();
    assert_eq!(
        code_of(w.start(repo.path(), &view, &Recorder::new())),
        Code::RunnerNotReady
    );
    assert_eq!(w.log().len(), before);
    // Fixing the machine and probing again makes it ready.
    w.machine("mini", FAKE_DF);
    let probe = w.service.probe(&view.id).unwrap();
    assert!(probe.ready);
    assert!(w.registry().runners[0].tools.is_some());
}

#[cfg(unix)]
#[test]
fn host_key_unknown_changed_auth_and_unreachable_map_to_codes() {
    let w = World::new();
    let runner = w.add();
    let cases = [
        (
            "No ED25519 host key is known for mini.test and you have requested strict checking.\nHost key verification failed.\n",
            Code::HostKeyUnknown,
        ),
        (
            "@@@@@@@@@@\n@    WARNING: REMOTE HOST IDENTIFICATION HAS CHANGED!     @\n@@@@@@@@@@\nOffending ED25519 key in /home/a/.ssh/known_hosts:7\nHost key verification failed.\n",
            Code::HostKeyChanged,
        ),
        ("fake@mini.test: Permission denied (publickey).\n", Code::SshAuthFailed),
        ("ssh: connect to host mini.test port 22: Operation timed out\n", Code::RunnerUnreachable),
        ("ssh: connect to host mini.test port 22: Connection refused\n", Code::RunnerUnreachable),
    ];
    for (stderr, expected) in cases {
        w.fail("mini", stderr);
        assert_eq!(code_of(w.service.probe(&runner.id)), expected, "{stderr}");
    }
    // The changed-key refusal carries OpenSSH's own warning; the unknown-key one
    // points at pinning/terminal.
    w.fail("mini", cases[1].0);
    let changed_err = w.service.probe(&runner.id).unwrap_err();
    let changed = changed_err.message();
    assert!(
        changed.contains("REMOTE HOST IDENTIFICATION HAS CHANGED"),
        "{changed}"
    );
    w.fail("mini", cases[0].0);
    let unknown_err = w.service.probe(&runner.id).unwrap_err();
    let unknown = unknown_err.message();
    assert!(
        unknown.contains("never accepts an unknown key"),
        "{unknown}"
    );
    // A failed probe leaves the last good result alone.
    assert!(w.registry().runners[0].last_probe.as_ref().unwrap().ready);
    drop(w);

    // The same mapping for a first add, which asks nothing.
    let fresh = World::new();
    fresh.fail("mini", cases[0].0);
    assert_eq!(
        code_of(fresh.service.add("mini", None, None)),
        Code::HostKeyUnknown
    );
    assert!(fresh.asked().is_empty());
    assert!(fresh.registry().runners.is_empty());
}

// ---------------------------------------------------------------- stop, liveness

#[cfg(unix)]
#[test]
fn stop_is_three_valued() {
    let mut w = World::new();
    let repo = laptop();
    let runner = w.add();
    let (live, gone, lost) = ("1111111111111111", "2222222222222222", "3333333333333333");
    for sid in [live, gone, lost] {
        w.inject_session(&runner.id, sid, repo.path(), SessionState::Active);
    }
    w.make_live("mini", live);

    let stopped = w.service.stop(live).unwrap();
    assert_eq!(stopped.result, "stopped");
    assert!(!w.is_live("mini", live));
    assert_eq!(w.session_state(live), Some(SessionState::Ended));

    // Nothing to kill is not yet proof that nothing will run (a first tab may
    // still create it): the stop stays pending, and the tick keeps at it until
    // misses spaced past the startup grace show the session is over.
    let not_running = w.service.stop(gone).unwrap();
    assert_eq!(not_running.result, "not_running");
    assert_eq!(w.session_state(gone), Some(SessionState::StopPending));
    w.advance(5 * 60_000);
    for _ in 0..2 {
        w.advance(60_000);
        w.service.tick_once();
    }
    assert_eq!(w.session_state(gone), Some(SessionState::Ended));

    w.fail(
        "mini",
        "ssh: connect to host mini.test port 22: Connection timed out\n",
    );
    let unreachable = w.service.stop(lost).unwrap();
    assert_eq!(unreachable.result, "unreachable");
    assert!(
        unreachable.detail.contains("may still be running"),
        "{}",
        unreachable.detail
    );
    assert_eq!(
        w.session_state(lost),
        Some(SessionState::StopPending),
        "never recorded as stopped"
    );
    assert_eq!(
        code_of(w.service.stop("9999999999999999")),
        Code::UnknownSession
    );
}

#[cfg(unix)]
#[test]
fn unreachable_stop_stays_pending() {
    let mut w = World::new();
    let repo = laptop();
    let runner = w.add();
    let sid = "4444444444444444";
    w.inject_session(&runner.id, sid, repo.path(), SessionState::Active);
    w.make_live("mini", sid);
    w.fail(
        "mini",
        "ssh: connect to host mini.test port 22: Connection timed out\n",
    );

    assert_eq!(w.service.stop(sid).unwrap().result, "unreachable");
    assert_eq!(w.session_state(sid), Some(SessionState::StopPending));
    // Each tick retries, and a runner that is still unreachable keeps it pending.
    for _ in 0..2 {
        let report = w.service.tick_once();
        assert_eq!((report.stopped, report.pending), (0, 1));
        assert_eq!(w.session_state(sid), Some(SessionState::StopPending));
        assert!(
            w.is_live("mini", sid),
            "nothing was stopped while unreachable"
        );
    }
    // Once it is reachable the pending stop goes through.
    w.heal("mini");
    let report = w.service.tick_once();
    assert_eq!((report.stopped, report.pending), (1, 0));
    assert_eq!(w.session_state(sid), Some(SessionState::Ended));
    assert!(!w.is_live("mini", sid));
    // And an ended session is left alone.
    let before = w.log().len();
    w.service.tick_once();
    assert_eq!(w.log().len(), before);
}

#[cfg(unix)]
#[test]
fn stop_pending_session_is_stopped_on_tick() {
    let mut w = World::new();
    let repo = laptop();
    let other = laptop();
    let runner = w.add();
    let (pending_sid, free_sid) = ("5555555555555555", "6666666666666666");
    w.inject_session(
        &runner.id,
        pending_sid,
        repo.path(),
        SessionState::StopPending,
    );
    w.inject_session(&runner.id, free_sid, other.path(), SessionState::Active);
    w.make_live("mini", pending_sid);
    w.make_live("mini", free_sid);

    let report = w.service.tick_once();
    assert_eq!((report.stopped, report.pending), (1, 0));
    assert!(
        !w.is_live("mini", pending_sid),
        "the stop_pending session was stopped"
    );
    assert!(
        w.is_live("mini", free_sid),
        "an active session was not stopped"
    );
    assert_eq!(w.session_state(pending_sid), Some(SessionState::Ended));
    assert_eq!(w.session_state(free_sid), Some(SessionState::Active));
    let kills: Vec<_> = w
        .log()
        .into_iter()
        .filter(|(_, c)| c.contains("kill-session"))
        .collect();
    assert_eq!(kills.len(), 1, "{kills:?}");
    assert!(
        kills[0].1.contains(&format!("'wl-{pending_sid}'")),
        "{kills:?}"
    );
}

#[cfg(unix)]
#[test]
fn sessions_report_liveness_and_an_unreachable_runner_is_unknown_never_ended() {
    let mut w = World::new();
    let repo = laptop();
    let runner = w.add();
    let (up, down) = ("7777777777777777", "8888888888888888");
    w.inject_session(&runner.id, up, repo.path(), SessionState::Active);
    w.inject_session(&runner.id, down, repo.path(), SessionState::Active);
    w.make_live("mini", up);

    let listed = w.service.sessions(None).unwrap();
    let liveness = |sid: &str| {
        listed
            .iter()
            .find(|s| s.id == sid)
            .unwrap()
            .liveness
            .clone()
    };
    assert_eq!(liveness(up), "live");
    // Not listed once is not over: it is unknown until misses spaced past the
    // startup grace record it ended.
    assert_eq!(liveness(down), "unknown");
    assert_eq!(w.session_state(down), Some(SessionState::Active));
    assert!(
        listed.iter().all(|s| s.ungated),
        "every runner session is labelled ungated"
    );
    w.advance(5 * 60_000);
    for _ in 0..2 {
        w.advance(60_000);
        w.service.sessions(None).unwrap();
    }
    assert_eq!(w.session_state(down), Some(SessionState::Ended));
    let listed = w.service.sessions(None).unwrap();
    assert_eq!(
        listed.iter().find(|s| s.id == down).unwrap().liveness,
        "ended"
    );

    w.fail(
        "mini",
        "ssh: connect to host mini.test port 22: Connection timed out\n",
    );
    let listed = w.service.sessions(None).unwrap();
    assert_eq!(
        listed.iter().find(|s| s.id == up).unwrap().liveness,
        "unknown"
    );
    assert_eq!(
        w.session_state(up),
        Some(SessionState::Active),
        "not asked is not ended"
    );
    // A repository filter keeps only its sessions.
    let other = laptop();
    assert!(w
        .service
        .sessions(Some(repo_text(&other)))
        .unwrap()
        .is_empty());
    assert_eq!(w.service.sessions(Some(repo_text(&repo))).unwrap().len(), 2);
}

#[cfg(unix)]
#[test]
fn reconnect_attaches_a_live_session_and_refuses_an_ended_one() {
    let mut w = World::new();
    let repo = laptop();
    let runner = w.add();
    let spawner = Recorder::new();
    let sid = w.start(repo.path(), &runner, &spawner).unwrap();
    let first = spawner.last();
    w.make_live("mini", &sid);
    w.service.reconnect(&sid, &spawner).unwrap();
    // The first tab creates the tmux session and runs start.sh; a reconnect
    // only attaches, so it cannot run the agent (or send its prompt) again.
    let later = spawner.last();
    let words = |tab: &TabSpec| tab.args.last().cloned().unwrap_or_default();
    assert!(words(&first).contains("new-session -A"), "{first:?}");
    assert!(words(&first).contains("start.sh"), "{first:?}");
    assert!(
        words(&later).contains(&format!("attach-session -t 'wl-{sid}'")),
        "{later:?}"
    );
    assert!(
        !words(&later).contains("new-session") && !words(&later).contains("start.sh"),
        "a reconnect must not be able to create the session: {later:?}"
    );
    assert_eq!(
        (&later.program, &later.runner, &later.repo_path),
        (&first.program, &first.runner, &first.repo_path)
    );
    assert!(first
        .args
        .iter()
        .any(|a| a.contains(&format!("'wl-{sid}'"))));

    // Once its tmux session is gone, attaching would start the agent again.
    w.service.stop(&sid).unwrap();
    assert_eq!(
        code_of(w.service.reconnect(&sid, &spawner)),
        Code::UnknownSession
    );
    assert_eq!(spawner.count(), 2);
}

#[cfg(unix)]
#[test]
fn a_start_whose_tab_cannot_open_keeps_the_prepared_session() {
    let w = World::new();
    let repo = laptop();
    let runner = w.add();
    let spawner = Recorder::new();
    spawner.fail.store(true, Ordering::SeqCst);
    let error = w.start(repo.path(), &runner, &spawner).unwrap_err();
    assert!(
        error.message().contains("terminal tab did not open"),
        "{}",
        error.message()
    );
    let stored = w.registry();
    assert_eq!(
        stored.runners[0].sessions.len(),
        1,
        "the person can reconnect or clean up"
    );
    assert!(w
        .runner_dir("mini")
        .join("worktrees")
        .join(&stored.runners[0].sessions[0].id)
        .exists());
}

// ---------------------------------------------------------------- remove, clean up

#[cfg(unix)]
#[test]
fn removing_a_runner_asks_and_is_refused_while_a_session_runs() {
    let mut w = World::new();
    let repo = laptop();
    let runner = w.add();
    let sid = "aaaaaaaaaaaaaaaa";
    w.inject_session(&runner.id, sid, repo.path(), SessionState::Active);
    w.make_live("mini", sid);
    let before = w.asked().len();
    assert_eq!(code_of(w.service.remove(&runner.id)), Code::SessionRunning);
    assert_eq!(w.asked().len(), before, "refused before asking");
    assert_eq!(w.registry().runners.len(), 1);

    // Its session ends; now the person is asked, and a No keeps it.
    w.service.stop(sid).unwrap();
    w.yes.store(false, Ordering::SeqCst);
    assert_eq!(code_of(w.service.remove(&runner.id)), Code::Declined);
    assert_eq!(w.registry().runners.len(), 1);
    w.yes.store(true, Ordering::SeqCst);
    w.service.remove(&runner.id).unwrap();
    assert!(w.registry().runners.is_empty());
    assert_eq!(code_of(w.service.remove(&runner.id)), Code::UnknownRunner);
}

#[cfg(unix)]
#[test]
fn removing_an_unreachable_runner_with_open_sessions_says_it_could_not_check() {
    let w = World::new();
    let repo = laptop();
    let runner = w.add();
    w.inject_session(
        &runner.id,
        "bbbbbbbbbbbbbbbb",
        repo.path(),
        SessionState::Active,
    );
    w.fail(
        "mini",
        "ssh: connect to host mini.test port 22: Connection timed out\n",
    );
    w.service.remove(&runner.id).unwrap();
    let (_, message) = w.asked().last().cloned().unwrap();
    assert!(message.contains("could not reach the runner"), "{message}");
    assert!(w.registry().runners.is_empty());
}

#[cfg(unix)]
#[test]
fn cleanup_refuses_while_live_asks_for_unreturned_work_and_removes_the_files() {
    let mut w = World::new();
    let repo = laptop();
    let runner = w.add();
    let spawner = Recorder::new();
    let sid = w.start(repo.path(), &runner, &spawner).unwrap();
    let checkout = w.runner_dir("mini").join("worktrees").join(&sid);
    let session_dir = w.runner_dir("mini").join("sessions").join(&sid);
    assert!(checkout.exists() && session_dir.exists());

    w.make_live("mini", &sid);
    assert_eq!(code_of(w.service.cleanup(&sid)), Code::SessionRunning);
    assert!(checkout.exists());
    w.service.stop(&sid).unwrap();

    // The checkout holds the laptop's uncommitted work, never brought back:
    // removing it asks, and a No keeps everything.
    let asked_before = w.asked().len();
    w.yes.store(false, Ordering::SeqCst);
    assert_eq!(code_of(w.service.cleanup(&sid)), Code::Declined);
    assert_eq!(w.asked().len(), asked_before + 1);
    assert!(checkout.exists() && session_dir.exists());
    assert_eq!(w.registry().runners[0].sessions.len(), 1);

    // After a bring-back there is nothing unreturned, so it does not ask.
    w.yes.store(true, Ordering::SeqCst);
    w.service.bring_back(&sid).unwrap();
    let asked_before = w.asked().len();
    w.service.cleanup(&sid).unwrap();
    assert_eq!(
        w.asked().len(),
        asked_before,
        "no work was left behind, so no question"
    );
    assert!(!checkout.exists() && !session_dir.exists());
    assert!(w.registry().runners[0].sessions.is_empty());
    let mirror = w.runner_dir("mini").join("mirrors");
    let key = lgit(repo.path(), &["rev-list", "--max-parents=0", "HEAD"]);
    let left = rgit(
        &mirror.join(format!("{key}.git")),
        &[
            "for-each-ref",
            "--format=%(refname)",
            "refs/gitpulse",
            "refs/heads",
        ],
    );
    assert_eq!(left, "", "the session's refs and branch are gone");
}

#[cfg(unix)]
#[test]
fn bring_back_refuses_when_the_runner_changed_nothing_or_the_base_is_gone() {
    let w = World::new();
    let repo = laptop();
    let r = repo.path();
    // Commit everything so the runner's checkout starts clean.
    git_in(r, &["add", "-A"]);
    git_in(r, &["commit", "-m", "all in"]);
    let runner = w.add();
    let sid = w.start(r, &runner, &Recorder::new()).unwrap();
    let error = w.service.bring_back(&sid).unwrap_err();
    assert_eq!(error.code(), Some(Code::SnapshotRefused));
    assert!(
        error.message().contains("no changes"),
        "{}",
        error.message()
    );

    // The commit the session started from is no longer on any ref here.
    let head = lgit(r, &["rev-parse", "HEAD"]);
    git_in(r, &["checkout", "-q", "--detach"]);
    git_in(r, &["branch", "-D", "main"]);
    let _ = lgit(r, &["update-ref", "-d", "refs/remotes/origin/main"]);
    let error = w.service.bring_back(&sid).unwrap_err();
    assert_eq!(error.code(), Some(Code::SnapshotRefused));
    assert!(
        error
            .message()
            .contains(&format!("git branch <name> {head}")),
        "{}",
        error.message()
    );
}

#[test]
fn an_unknown_runner_or_session_is_named() {
    let w = World::new();
    let repo = laptop();
    assert_eq!(
        code_of(w.service.probe("r-000000000000")),
        where_runners_run(Code::UnknownRunner)
    );
    assert_eq!(
        code_of(w.service.start(
            StartRequest {
                signin_account: None,
                repo_path: repo_text(&repo),
                runner_id: "r-000000000000",
                launcher: "claude",
                permission_mode: None,
                acknowledged: false,
                prompt: None,
                attempt: None,
            },
            &Recorder::new()
        )),
        where_runners_run(Code::UnknownRunner)
    );
    assert_eq!(
        code_of(w.service.bring_back("0123456789abcdef")),
        where_runners_run(Code::UnknownSession)
    );
    assert_eq!(
        code_of(w.service.cleanup("0123456789abcdef")),
        where_runners_run(Code::UnknownSession)
    );
    assert_eq!(
        code_of(w.service.reconnect("0123456789abcdef", &Recorder::new())),
        where_runners_run(Code::UnknownSession)
    );
}

#[cfg(unix)]
#[test]
fn activity_reports_what_the_provisioning_seam_needs() {
    let w = World::new();
    let repo = laptop();
    let runner = w.add();
    assert_eq!(w.service.activity(&runner.id).unwrap().live_sessions, 0);
    w.start(repo.path(), &runner, &Recorder::new()).unwrap();
    let activity = w.service.activity(&runner.id).unwrap();
    assert_eq!(activity.live_sessions, 1);
    assert_eq!(activity.not_brought_back, 1);
    assert_eq!(activity.last_used_at, Some(NOW_MS));
}

#[test]
fn a_registry_entry_is_what_the_view_shows() {
    let runner = Runner {
        id: "r-0123456789ab".into(),
        alias: "mini".into(),
        label: "Mini".into(),
        added_at: NOW_MS,
        origin: Origin::Provisioned,
        transport: super::registry::RunnerTransport::Ssh,
        ssh: SshRef {
            config: None,
            config_file: Some("/a/ssh_config".into()),
            known_hosts_file: Some("/a/known_hosts".into()),
        },
        target: "me@10.0.0.2:22".into(),
        provisioner: None,
        last_probe: None,
        tools: None,
        last_used_at: None,
        sessions: Vec::new(),
        unsupported: Vec::new(),
    };
    let file = RunnersFile {
        version: registry::VERSION,
        runners: vec![runner],
        provision_budget: None,
    };
    let dir = TempDir::new().unwrap();
    let path = dir.path().join(registry::FILE_NAME);
    registry::save(Some(&path), &file).unwrap();
    assert_eq!(
        registry::load(Some(&path)).unwrap(),
        file,
        "a provisioned runner's own ssh config round-trips"
    );
}

// ---------------------------------------------------------------- review fixes

#[cfg(unix)]
#[test]
fn a_runner_that_fails_a_re_probe_keeps_its_sessions_under_the_kill_switch() {
    let mut w = World::new();
    let paused_repo = laptop();
    let other = laptop();
    let runner = w.add();
    let (paused_sid, pending_sid) = ("a1a1a1a1a1a1a1a1", "a2a2a2a2a2a2a2a2");
    w.inject_session(
        &runner.id,
        paused_sid,
        paused_repo.path(),
        SessionState::Active,
    );
    w.inject_session(
        &runner.id,
        pending_sid,
        other.path(),
        SessionState::StopPending,
    );
    w.make_live("mini", paused_sid);
    w.make_live("mini", pending_sid);

    // The disk fills up: the next probe finds the runner not ready.
    w.machine("mini", FAKE_DF_LOW);
    let probe = w.service.probe(&runner.id).unwrap();
    assert!(!probe.ready);
    let stored = w.registry();
    assert_eq!(
        stored.runners[0].last_probe.as_ref().map(|p| p.ready),
        Some(false),
        "readiness is stored on its own"
    );
    assert!(
        stored.runners[0].tools.is_some(),
        "the last tool paths that resolved are kept for stopping and cleaning up"
    );
    // Only a start is gated on readiness.
    assert_eq!(
        code_of(w.start(other.path(), &runner, &Recorder::new())),
        Code::RunnerNotReady
    );

    // A retried stop still reaches a StopPending session even when re-probe fails.
    let report = w.service.tick_once();
    assert_eq!((report.stopped, report.pending), (1, 0), "{report:?}");
    assert!(!w.is_live("mini", pending_sid));
    assert!(w.is_live("mini", paused_sid));
    assert_eq!(w.session_state(pending_sid), Some(SessionState::Ended));
}

#[cfg(unix)]
#[test]
fn stop_cleanup_and_reconnect_work_on_a_runner_that_is_not_ready() {
    let mut w = World::new();
    let repo = laptop();
    let runner = w.add();
    let sid = "a3a3a3a3a3a3a3a3";
    w.inject_session(&runner.id, sid, repo.path(), SessionState::Active);
    w.make_live("mini", sid);
    w.machine("mini", FAKE_DF_LOW);
    assert!(!w.service.probe(&runner.id).unwrap().ready);

    let spawner = Recorder::new();
    w.service
        .reconnect(sid, &spawner)
        .expect("a live session can be reattached while the runner is not ready");
    assert_eq!(w.service.stop(sid).unwrap().result, "stopped");
    // Nothing was ever checked out for this recorded session, so there is
    // nothing to ask about; the point is that cleanup is not refused as "not
    // ready".
    w.service
        .cleanup(sid)
        .expect("cleanup works on a runner that is not ready");
    assert!(w.registry().runners[0].sessions.is_empty());
}

#[cfg(unix)]
#[test]
fn an_unreadable_registry_is_a_tick_that_did_not_run_not_one_with_nothing_to_do() {
    let mut w = World::new();
    let repo = laptop();
    let runner = w.add();
    let sid = "b1b1b1b1b1b1b1b1";
    w.inject_session(&runner.id, sid, repo.path(), SessionState::StopPending);
    w.make_live("mini", sid);
    let path = w.root().join(registry::FILE_NAME);
    let good = std::fs::read(&path).unwrap();
    assert!(w.service.status().kill_switch_problem.is_none());

    std::fs::write(&path, "{ not json").unwrap();
    let before = w.log().len();
    let report = w.service.tick_once();
    assert!(
        report
            .unusable
            .as_deref()
            .is_some_and(|why| why.contains("runners.json")),
        "{report:?}"
    );
    assert_eq!((report.stopped, report.pending), (0, 0));
    assert_eq!(w.log().len(), before, "no connection was made");
    assert!(
        w.is_live("mini", sid),
        "the session still runs: the tick could not reach it"
    );
    let status = w.service.status();
    assert!(
        status
            .kill_switch_problem
            .as_deref()
            .is_some_and(|why| why.contains("runners.json")),
        "{status:?}"
    );
    assert!(
        w.service.tick_once().unusable.is_some(),
        "said again on every tick it happens"
    );

    // Fixed, the tick works again, stops the session and says it is well.
    std::fs::write(&path, good).unwrap();
    let report = w.service.tick_once();
    assert_eq!(report.stopped, 1, "{report:?}");
    assert!(report.unusable.is_none());
    assert!(w.service.status().kill_switch_problem.is_none());
    drop(w);

    // A fresh service whose own registry file is broken reports it the same
    // way, and its status still says this is the Primary edition.
    let reloaded = World::new();
    std::fs::write(reloaded.root().join(registry::FILE_NAME), "{ not json").unwrap();
    assert!(reloaded.service.tick_once().unusable.is_some());
    let status = reloaded.service.status();
    assert!(status.primary);
    assert!(status.kill_switch_problem.is_some());
}

#[cfg(unix)]
#[test]
fn reconnect_refuses_a_session_recorded_as_ended_without_asking_the_runner() {
    let mut w = World::new();
    let repo = laptop();
    let runner = w.add();
    let sid = "c1c1c1c1c1c1c1c1";
    w.inject_session(&runner.id, sid, repo.path(), SessionState::Ended);
    // Even with something running under that name, the record is what counts.
    w.make_live("mini", sid);
    let spawner = Recorder::new();
    let before = w.log().len();
    assert_eq!(
        code_of(w.service.reconnect(sid, &spawner)),
        Code::UnknownSession
    );
    assert_eq!(w.log().len(), before, "no connection was made");
    assert_eq!(spawner.count(), 0);
}

#[cfg(unix)]
#[test]
fn reconnect_refuses_when_the_runner_cannot_say_whether_the_session_lives() {
    let mut w = World::new();
    let repo = laptop();
    let runner = w.add();
    let sid = "c2c2c2c2c2c2c2c2";
    w.inject_session(&runner.id, sid, repo.path(), SessionState::Active);
    w.make_live("mini", sid);
    w.fail(
        "mini",
        "ssh: connect to host mini.test port 22: Connection timed out\n",
    );
    let spawner = Recorder::new();
    assert_eq!(
        code_of(w.service.reconnect(sid, &spawner)),
        Code::RunnerUnreachable
    );
    assert_eq!(spawner.count(), 0, "no tab was opened on a guess");
    assert_eq!(
        w.session_state(sid),
        Some(SessionState::Active),
        "not asked is not ended"
    );
}

#[cfg(unix)]
#[test]
fn reconnect_refuses_a_session_whose_stop_is_pending() {
    let mut w = World::new();
    let repo = laptop();
    let runner = w.add();
    let sid = "c3c3c3c3c3c3c3c3";
    w.inject_session(&runner.id, sid, repo.path(), SessionState::StopPending);
    w.make_live("mini", sid);
    let spawner = Recorder::new();
    let before = w.log().len();
    assert_eq!(
        code_of(w.service.reconnect(sid, &spawner)),
        Code::UnknownSession
    );
    assert_eq!(w.log().len(), before);
    assert_eq!(spawner.count(), 0);
}

#[cfg(unix)]
#[test]
fn the_tab_a_reconnect_opens_cannot_run_the_agent_again() {
    let w = World::new();
    let repo = laptop();
    let runner = w.add();
    let spawner = Recorder::new();
    let sid = w.start(repo.path(), &runner, &spawner).unwrap();
    let tools = w.registry().runners[0].tools.clone().unwrap();
    let ran = w.home("mini").join("claude.argv");
    assert!(
        !ran.exists(),
        "starting prepares the checkout; the agent runs in the first tab"
    );

    let on_runner = |remote: String| {
        let env = SshEnv {
            ssh: w.root().join("ssh"),
            config_file: None,
            known_hosts_file: None,
            control_dir: None,
        };
        let argv = super::ssh::batch_argv(&env, "mini", &remote).unwrap();
        Command::new(&env.ssh).args(argv).output_locked().unwrap()
    };
    // The session is not running (it never was, here): a later tab finds nothing
    // to attach to, and starts nothing.
    let later = on_runner(super::ssh::reattach_command(&tools.tmux, &sid).unwrap());
    assert!(!later.status.success());
    assert!(
        String::from_utf8_lossy(&later.stderr).contains("can't find session"),
        "{}",
        String::from_utf8_lossy(&later.stderr)
    );
    assert!(!ran.exists(), "attaching must not run start.sh");
    // The first tab's command, for contrast, creates the session and runs it.
    let first = on_runner(super::ssh::attach_command(&tools.tmux, &sid).unwrap());
    assert!(
        first.status.success(),
        "{}",
        String::from_utf8_lossy(&first.stderr)
    );
    assert!(ran.exists(), "the first tab's command runs the agent");
}

/// T-39 through the fake ssh and tmux: the first tab's command sends the
/// option commands to the runner's socket, and to no other.
#[cfg(unix)]
#[test]
fn the_first_tab_sets_the_tmux_options_on_the_runner_socket_only() {
    let w = World::new();
    let repo = laptop();
    let runner = w.add();
    let sid = w.start(repo.path(), &runner, &Recorder::new()).unwrap();
    let tools = w.registry().runners[0].tools.clone().unwrap();
    let env = SshEnv {
        ssh: w.root().join("ssh"),
        config_file: None,
        known_hosts_file: None,
        control_dir: None,
    };
    let remote = super::ssh::attach_command(&tools.tmux, &sid).unwrap();
    let argv = super::ssh::batch_argv(&env, "mini", &remote).unwrap();
    let out = Command::new(&env.ssh).args(argv).output_locked().unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let log = std::fs::read_to_string(w.home("mini").join(".fake-tmux/commands.log")).unwrap();
    let lines: Vec<&str> = log.lines().collect();
    assert_eq!(
        lines,
        [
            "waylode\tstart-server",
            "waylode\tset-option -sq extended-keys on",
            "waylode\tset-option -sq focus-events on",
            "waylode\tset-option -sq set-clipboard on",
            "waylode\tset-option -gq allow-passthrough on",
        ]
    );
    // Running it again, as a start does against a server that already runs,
    // sets them again.
    let again = Command::new(&env.ssh)
        .args(super::ssh::batch_argv(&env, "mini", &remote).unwrap())
        .output_locked()
        .unwrap();
    assert!(again.status.success());
    let log = std::fs::read_to_string(w.home("mini").join(".fake-tmux/commands.log")).unwrap();
    assert_eq!(log.lines().count(), 10, "{log}");
}

/// The probe reads Claude's sign-in from an exit code; a runner that is signed
/// out signs in first, in the same pane, once; every other state goes straight
/// to the agent. Nothing in a command line, the tab or the log carries a
/// credential.
#[cfg(unix)]
#[test]
fn a_signed_out_claude_runner_signs_in_first_and_every_other_state_goes_straight_to_the_agent() {
    for (exit, signed_in, login) in [
        ("1", Some(false), true),
        ("0", Some(true), false),
        ("124", None, false),
        ("3", None, false),
    ] {
        let w = World::new();
        std::fs::write(w.home("mini").join(".fake-claude-auth-exit"), exit).unwrap();
        let repo = laptop();
        let runner = w.add();
        assert_eq!(
            w.registry().runners[0]
                .tools
                .as_ref()
                .unwrap()
                .claude_signed_in,
            signed_in,
            "exit {exit}"
        );
        let spawner = Recorder::new();
        let sid = w.start(repo.path(), &runner, &spawner).unwrap();
        let script = std::fs::read_to_string(
            w.runner_dir("mini")
                .join("sessions")
                .join(&sid)
                .join("start.sh"),
        )
        .unwrap();
        assert_eq!(
            script.contains(" auth login"),
            login,
            "exit {exit}:\n{script}"
        );

        // The first tab's command, as the app builds it, run on the runner.
        let tools = w.registry().runners[0].tools.clone().unwrap();
        let env = SshEnv {
            ssh: w.root().join("ssh"),
            config_file: None,
            known_hosts_file: None,
            control_dir: None,
        };
        let argv = super::ssh::batch_argv(
            &env,
            "mini",
            &super::ssh::attach_command(&tools.tmux, &sid).unwrap(),
        )
        .unwrap();
        let out = Command::new(&env.ssh).args(argv).output_locked().unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        let auth_log = std::fs::read_to_string(w.home("mini").join("claude.auth.log")).unwrap();
        let calls: Vec<&str> = auth_log.lines().collect();
        if login {
            assert_eq!(
                calls,
                ["auth status", "auth status", "auth login"],
                "the probe asked once, then the pane asked and signed in"
            );
        } else {
            assert_eq!(calls, ["auth status"], "only the probe asked (exit {exit})");
        }
        assert!(
            w.home("mini").join("claude.argv").exists(),
            "the agent ran after it"
        );

        // No credential or token anywhere a command line or the tab can carry one.
        let mut everything: Vec<String> = w.log().into_iter().map(|(_, c)| c).collect();
        // The tab's `env -u NAME` pairs only name variables to remove.
        everything.extend(
            spawner
                .last()
                .args
                .into_iter()
                .filter(|a| a != "-u" && !a.bytes().all(|b| b.is_ascii_uppercase() || b == b'_')),
        );
        for text in &everything {
            let lower = text.to_ascii_lowercase();
            for forbidden in ["token", "oauth", "credential", "auth login"] {
                assert!(!lower.contains(forbidden), "{forbidden} in {text}");
            }
        }
    }
}

#[cfg(unix)]
#[test]
fn a_bundle_over_the_limit_is_refused_before_any_connection_in_plain_words() {
    // A limit no bundle fits under, in place of building one over 64 MiB.
    let w = World::build_limited(ALL_ON, true, 16);
    let repo = laptop();
    let runner = w.add();
    let before = w.connections();
    let error = w.start(repo.path(), &runner, &Recorder::new()).unwrap_err();
    assert_eq!(error.code(), Some(Code::SnapshotRefused));
    assert!(error.message().contains("MiB"), "{}", error.message());
    assert_eq!(w.connections(), before, "refused before any connection");
    assert!(
        w.runner_dir("mini").join("mirrors").read_dir().is_err(),
        "nothing was prepared on the runner"
    );
}

#[test]
fn the_bundle_limit_is_one_the_transfer_can_honour() {
    // The bounded process runner feeds a child at most this much stdin. A larger
    // limit would pass the early check and fail late, after the mirror push,
    // under the wrong code.
    assert!(
        super::service::MAX_BUNDLE_BYTES <= crate::engine::process::MAX_OUTPUT_BYTES as u64,
        "{} > {}",
        super::service::MAX_BUNDLE_BYTES,
        crate::engine::process::MAX_OUTPUT_BYTES
    );
}

#[cfg(unix)]
#[test]
fn a_pack_program_path_with_a_space_reaches_the_runner_as_one_word() {
    let w = World::new();
    let repo = laptop();
    let r = repo.path();
    // Commit everything so the runner's checkout starts clean and a bring-back
    // gets as far as the fetch.
    git_in(r, &["add", "-A"]);
    git_in(r, &["commit", "-m", "all in"]);
    let runner = w.add();
    let dir = w.root().join("runners/mini/bin sp");
    write_exec(
        &dir.join("git-receive-pack"),
        "#!/bin/sh\nexec git receive-pack \"$@\"\n",
    );
    write_exec(
        &dir.join("git-upload-pack"),
        "#!/bin/sh\nexec git upload-pack \"$@\"\n",
    );
    let path = w.root().join(registry::FILE_NAME);
    let mut file = registry::load(Some(&path)).unwrap();
    {
        let tools = file.runners[0].tools.as_mut().unwrap();
        tools.git_receive_pack = dir.join("git-receive-pack").to_string_lossy().into_owned();
        tools.git_upload_pack = dir.join("git-upload-pack").to_string_lossy().into_owned();
    }
    registry::save(Some(&path), &file).unwrap();

    let sid = w
        .start(r, &runner, &Recorder::new())
        .expect("the push finds a receive-pack whose path has a space");
    let quoted = |name: &str| format!("'{}'", dir.join(name).display());
    assert!(
        w.log()
            .iter()
            .any(|(_, command)| command.contains(&quoted("git-receive-pack"))),
        "{:?}",
        w.log()
    );
    // And the fetch of a bring-back: it gets as far as finding nothing changed.
    let error = w.service.bring_back(&sid).unwrap_err();
    assert_eq!(
        error.code(),
        Some(Code::SnapshotRefused),
        "{}",
        error.message()
    );
    assert!(
        error.message().contains("no changes"),
        "{}",
        error.message()
    );
    assert!(
        w.log()
            .iter()
            .any(|(_, command)| command.contains(&quoted("git-upload-pack"))),
        "{:?}",
        w.log()
    );
}

#[cfg(unix)]
#[test]
fn a_failed_final_save_removes_the_checkout_it_would_have_orphaned() {
    let w = World::new();
    let repo = laptop();
    let runner = w.add();
    // The runner is removed from the registry while the work is on its way to
    // it: the work arrives on a machine that no record names, and the final
    // save finds no runner to put the session on.
    let path = w.root().join(registry::FILE_NAME);
    w.hold("mini");
    let svc = w.service.clone();
    let repo_path = repo.path().to_str().unwrap().to_owned();
    let runner_id = runner.id.clone();
    let error = std::thread::scope(|scope| {
        let started = scope.spawn(move || {
            svc.start(
                StartRequest {
                    signin_account: None,
                    repo_path: &repo_path,
                    runner_id: &runner_id,
                    launcher: "claude",
                    permission_mode: Some("edit"),
                    acknowledged: false,
                    prompt: Some("Please add tests"),
                    attempt: None,
                },
                &Recorder::new(),
            )
            .map(|started| started.session.id)
        });
        w.wait_held("mini");
        registry::save(Some(&path), &RunnersFile::default()).unwrap();
        w.release("mini");
        started.join().unwrap()
    })
    .unwrap_err();
    assert_eq!(
        error.code(),
        Some(Code::UnknownRunner),
        "{}",
        error.message()
    );
    let entries = |name: &str| {
        w.runner_dir("mini")
            .join(name)
            .read_dir()
            .map(|dir| dir.count())
            .unwrap_or(0)
    };
    assert_eq!(entries("sessions"), 0, "the session folder was removed");
    assert_eq!(entries("worktrees"), 0, "the checkout was removed");
}

#[cfg(unix)]
#[test]
fn a_start_sweeps_hidden_snapshot_refs_that_no_running_session_holds() {
    let w = World::new();
    let repo = laptop();
    let r = repo.path();
    let runner = w.add();
    let head = lgit(r, &["rev-parse", "HEAD"]);
    let stale = "refs/gitpulse/runner/r-0123456789ab/0123456789abcdef";
    let kept_sid = "fedcba9876543210";
    let kept = format!("refs/gitpulse/runner/{}/{kept_sid}", runner.id);
    lgit(r, &["update-ref", stale, &head]);
    lgit(r, &["update-ref", &kept, &head]);
    w.inject_session(&runner.id, kept_sid, r, SessionState::Active);

    w.start(r, &runner, &Recorder::new()).unwrap();
    let refs = lgit(
        r,
        &[
            "for-each-ref",
            "--format=%(refname)",
            "refs/gitpulse/runner",
        ],
    );
    assert!(
        !refs.lines().any(|l| l == stale),
        "a ref no session holds was left behind: {refs}"
    );
    assert!(
        refs.lines().any(|l| l == kept),
        "a running session's ref was swept: {refs}"
    );
    assert_eq!(
        refs.lines().count(),
        1,
        "the start's own ref is gone too: {refs}"
    );
}

#[cfg(unix)]
#[test]
fn no_gitpulse_name_reaches_ssh_from_the_tab_or_from_gits_transport() {
    let w = World::new();
    let repo = laptop();
    let runner = w.add();
    let spawner = Recorder::new();
    // The push goes through git's own ssh transport.
    w.start(repo.path(), &runner, &spawner).unwrap();
    // The tab, run with every name the terminal sets on a session.
    let tab = spawner.last();
    let mut command = Command::new(&tab.program);
    command.args(&tab.args);
    for name in [
        "GITPULSE_SESSION_TOKEN",
        "GITPULSE_TERMINAL_SESSION",
        "GITPULSE_RUN_ID",
        "GITPULSE_SESSION_ID",
        "GITPULSE_NOTIFY_SOCKET",
        "GITPULSE_AGENT_KIND",
    ] {
        command.env(name, "laptop-value");
    }
    let out = command.output_locked().unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let names = std::fs::read_to_string(w.root().join("runners/ssh.names")).unwrap_or_default();
    assert!(
        names.trim().is_empty(),
        "GITPULSE_ names reached the fake ssh: {names}"
    );
    // The fake was reached both ways: through git and through the tab.
    assert!(w.log().iter().any(|(_, c)| c.contains("receive-pack")));
    assert!(w.log().iter().any(|(_, c)| c.contains("new-session")));
}

// ---------------------------------------------------------------- the real tmux

/// The one test that needs a real tmux and a real shell: it starts the session
/// under the real tmux through the fake ssh, lists it, and stops it. Run with
/// `cargo test --manifest-path src-tauri/Cargo.toml --lib real_tmux_round_trip -- --ignored`.
/// With no tmux installed it fails loudly; it never passes by returning early.
#[cfg(unix)]
#[test]
#[ignore = "needs a real tmux on PATH"]
fn real_tmux_round_trip() {
    let which = Command::new("sh")
        .args(["-c", "command -v tmux"])
        .output_locked()
        .unwrap();
    let tmux = String::from_utf8_lossy(&which.stdout).trim().to_string();
    assert!(
        !tmux.is_empty(),
        "this test needs tmux installed; it was asked to run and cannot"
    );
    let w = World::new();
    // The runner's tmux is the real one, on a socket directory of its own (the
    // fake ssh exports it as TMUX_TMPDIR), so it never touches the person's own
    // tmux server. Short, because a unix socket path is about 100 bytes.
    let socket_dir = tempfile::Builder::new()
        .prefix("gprt")
        .tempdir_in("/tmp")
        .unwrap();
    std::fs::write(
        w.root().join("runners/mini/tmux-tmpdir"),
        socket_dir.path().to_str().unwrap(),
    )
    .unwrap();
    let bin = w.root().join("runners/mini/bin/tmux");
    std::fs::remove_file(&bin).unwrap();
    std::os::unix::fs::symlink(&tmux, &bin).unwrap();
    // An agent that answers the probe and then stays up, so the session has
    // something running to attach to.
    write_exec(
        &w.root().join("runners/mini/bin/claude"),
        "#!/bin/sh\nif [ \"$1\" = --version ]; then echo '2.1.0 (Claude Code)'; exit 0; fi\nexec sleep 120\n",
    );
    let repo = laptop();
    let runner = w.add();
    let spawner = Recorder::new();
    let sid = w.start(repo.path(), &runner, &spawner).unwrap();
    let tools = w.registry().runners[0].tools.clone().unwrap();

    // Whatever happens next, the tmux server this test started is killed, on
    // the socket directory this test made and no other.
    struct KillServer {
        ssh: PathBuf,
        tmux: String,
    }
    impl Drop for KillServer {
        fn drop(&mut self) {
            let _ = Command::new(&self.ssh)
                .args(["--", "mini"])
                .arg(format!("'{}' -L waylode kill-server", self.tmux))
                .output_locked();
        }
    }
    let _server = KillServer {
        ssh: w.root().join("ssh"),
        tmux: tools.tmux.clone(),
    };
    let on_runner = |remote: &str| {
        Command::new(w.root().join("ssh"))
            .args(["--", "mini"])
            .arg(remote)
            .output_locked()
            .unwrap()
    };

    // The first tab's own remote command, exactly as the app builds it: attach
    // or create the tmux session, running start.sh in it. The one change is
    // `-d`, because a test has no terminal to attach.
    let first = spawner.last().args.last().cloned().unwrap();
    assert!(first.contains("new-session -A"), "{first}");
    let detached = first.replace("new-session -A", "new-session -A -d");
    let started = on_runner(&detached);
    assert!(
        started.status.success(),
        "{}",
        String::from_utf8_lossy(&started.stderr)
    );
    let listed = w.service.sessions(None).unwrap();
    assert_eq!(
        listed.iter().find(|s| s.id == sid).unwrap().liveness,
        "live",
        "start.sh started the agent inside the real tmux session"
    );

    // A reconnect to the live session builds the attach-only command.
    w.service.reconnect(&sid, &spawner).unwrap();
    let later = spawner.last().args.last().cloned().unwrap();
    assert!(
        later.contains(&format!("attach-session -t 'wl-{sid}'")),
        "{later}"
    );

    assert_eq!(w.service.stop(&sid).unwrap().result, "stopped");
    let listed = w.service.sessions(None).unwrap();
    assert_eq!(
        listed.iter().find(|s| s.id == sid).unwrap().liveness,
        "ended"
    );
    assert_eq!(w.service.stop(&sid).unwrap().result, "not_running");
    // Attaching to the ended session is an error in the tab, not a new session.
    let reattach = on_runner(&later);
    assert!(
        !reattach.status.success(),
        "attach-session must not create a session"
    );
}

// ------------------------------------------------------------ the real sshd

/// The runner feature against a real `sshd`, `git` and `tmux` in a podman
/// container, through the real `/usr/bin/ssh` and an `ssh_config` alias: the
/// host-key onboarding, the probe, a session in real tmux, the work brought back
/// over real git, a stop, and a host key that then changes. Run with
/// `cargo test --lib real_ssh -- --ignored --nocapture`. Without podman it fails
/// loudly.
#[test]
#[ignore = "needs podman (a started machine) and network for the first image build"]
fn real_ssh_round_trip() {
    use super::real_ssh_tests::{RealHost, ALIAS};
    let host = RealHost::start();
    let w = World::with_ssh(host.ssh_env());
    let env = host.ssh_env();

    // 1. Strict checking refuses a host nobody pinned.
    let unknown = super::ssh::run(
        &env,
        &super::ssh::batch_argv(&env, ALIAS, "true").unwrap(),
        None,
        std::time::Duration::from_secs(30),
        4096,
    )
    .unwrap()
    .check("the first connection")
    .unwrap_err();
    assert_eq!(unknown.code, Code::HostKeyUnknown, "{}", unknown.message);

    // 2. Declining the offered key writes nothing and registers nothing.
    w.yes.store(false, Ordering::SeqCst);
    let declined = w.service.add(ALIAS, Some("Container"), None);
    assert_eq!(code_of(declined), Code::Declined);
    assert!(pinned_files(&w).is_empty());
    assert!(w.registry().runners.is_empty());
    let asked = w.asked.lock().unwrap().clone();
    let oracle = host.host_fingerprint();
    assert!(
        asked[0].1.contains(&oracle),
        "the dialog must show the server's own fingerprint {oracle}: {}",
        asked[0].1
    );
    w.asked.lock().unwrap().clear();

    // 3. Confirming pins the key, and the probe then connects.
    w.yes.store(true, Ordering::SeqCst);
    let view = w
        .service
        .add(ALIAS, Some("Container"), None)
        .expect("a confirmed key is pinned and the probe connects");
    assert!(
        view.last_probe.as_ref().is_some_and(|p| p.ready),
        "the probe passed over real ssh: {view:?}"
    );
    let pinned = pinned_files(&w);
    assert_eq!(pinned.len(), 1);
    let line = std::fs::read_to_string(&pinned[0]).unwrap();
    assert!(
        line.starts_with(&format!("[127.0.0.1]:{} ssh-ed25519 ", host.port)),
        "{line}"
    );

    // 4. A session in real tmux, started the way the tab's own command does
    // (detached only because a test has no terminal).
    let repo = laptop();
    let spawner = Recorder::new();
    let sid = w
        .start(repo.path(), &view, &spawner)
        .expect("the session starts");
    let tab = spawner.last();
    let mut args = tab.args.clone();
    let remote = args.pop().unwrap();
    assert!(remote.contains("new-session -A"), "{remote}");
    args.push(remote.replace("new-session -A", "new-session -A -d"));
    let started = Command::new(&tab.program)
        .args(&args)
        .output_locked()
        .unwrap();
    assert!(
        started.status.success(),
        "{}",
        String::from_utf8_lossy(&started.stderr)
    );
    let ready = crate::test_support::wait_until(std::time::Duration::from_secs(60), || {
        host.exec("test -f $HOME/claude.cwd && test -f $HOME/.waylode-runner/sessions/*/start.sh")
            .status
            .success()
    });
    assert!(
        ready,
        "the agent stub never started in the real tmux session"
    );
    let listed = w.service.sessions(None).unwrap();
    assert_eq!(
        listed.iter().find(|s| s.id == sid).unwrap().liveness,
        "live"
    );

    // 5. The work comes back over real git, into quarantine.
    let review = w.service.bring_back(&sid).expect("the work comes back");
    let mut paths: Vec<&str> = review.files.iter().map(|f| f.path.as_str()).collect();
    paths.sort_unstable();
    assert_eq!(
        paths,
        [
            "agent-committed.txt",
            "agent-uncommitted.txt",
            "seed.txt",
            "untracked/new.txt"
        ]
    );

    // 6. Stop kills the real tmux session.
    assert_eq!(w.service.stop(&sid).unwrap().result, "stopped");
    let gone = host.exec("tmux -L waylode ls 2>&1 | grep -c wl- || true");
    assert_eq!(String::from_utf8_lossy(&gone.stdout).trim(), "0");

    // 7. A host whose key changed stays refused: no re-pinning, no connection.
    host.rotate_host_keys();
    let changed = w.service.probe(&view.id);
    assert_eq!(code_of(changed), Code::HostKeyChanged);
    assert_eq!(pinned_files(&w).len(), 1, "the old pin was left as it was");
}

// ---------------------------------------------------------------- task attempts

struct MockAttempt {
    run_id: String,
    claimed: Mutex<Option<String>>,
    abandoned: Mutex<Option<String>>,
    fail_claim: AtomicBool,
}

impl super::service::AttemptLink for MockAttempt {
    fn run_id(&self) -> &str {
        &self.run_id
    }

    fn claim(&self, session_id: &str) -> Result<(), super::error::RunnerRefusal> {
        if self.fail_claim.load(Ordering::SeqCst) {
            return Err(super::error::RunnerRefusal::new(
                Code::SnapshotRefused,
                "stale attempt revision",
            ));
        }
        *self.claimed.lock().unwrap() = Some(session_id.to_string());
        Ok(())
    }

    fn abandon(&self, reason: &str) {
        *self.abandoned.lock().unwrap() = Some(reason.to_string());
    }
}

#[cfg(unix)]
#[test]
fn attempt_link_claims_before_send_and_abandons_on_failure() {
    let w = World::new();
    let repo = laptop();
    let runner = w.add();

    let attempt_ok = MockAttempt {
        run_id: "run-ok".into(),
        claimed: Mutex::new(None),
        abandoned: Mutex::new(None),
        fail_claim: AtomicBool::new(false),
    };
    let started = w
        .service
        .start(
            StartRequest {
                signin_account: None,
                repo_path: repo_text(&repo),
                runner_id: &runner.id,
                launcher: "claude",
                permission_mode: Some("edit"),
                acknowledged: false,
                prompt: Some("Run task"),
                attempt: Some(&attempt_ok),
            },
            &Recorder::new(),
        )
        .unwrap();
    assert_eq!(
        attempt_ok.claimed.lock().unwrap().as_deref(),
        Some(started.session.id.as_str())
    );
    assert!(attempt_ok.abandoned.lock().unwrap().is_none());

    let attempt_refused = MockAttempt {
        run_id: "run-refused".into(),
        claimed: Mutex::new(None),
        abandoned: Mutex::new(None),
        fail_claim: AtomicBool::new(true),
    };
    let before = w.connections();
    let err = w
        .service
        .start(
            StartRequest {
                signin_account: None,
                repo_path: repo_text(&repo),
                runner_id: &runner.id,
                launcher: "claude",
                permission_mode: Some("edit"),
                acknowledged: false,
                prompt: Some("Run task"),
                attempt: Some(&attempt_refused),
            },
            &Recorder::new(),
        )
        .unwrap_err();
    assert_eq!(err.code(), Some(Code::SnapshotRefused));
    assert_eq!(w.connections(), before, "claim failure opens no connection");
    assert!(attempt_refused.abandoned.lock().unwrap().is_some());
}

// ---------------------------------------------------------------- liveness and races

/// The first tab creates the tmux session, so a session is on file before the
/// runner lists it; and a runner can answer "no server running" for a server
/// that still runs (its socket directory was cleaned). Neither is proof that
/// the session is over: one look never ends it, only misses repeated after the
/// start's grace period do.
#[cfg(unix)]
#[test]
fn a_session_the_runner_does_not_list_yet_is_not_ended_by_one_look() {
    let w = World::new();
    let repo = laptop();
    let runner = w.add();
    let sid = "abababababababab";
    w.inject_session(&runner.id, sid, repo.path(), SessionState::Active);
    let liveness = |w: &World| {
        w.service
            .sessions(None)
            .unwrap()
            .into_iter()
            .find(|s| s.id == sid)
            .expect("listed")
            .liveness
    };
    for _ in 0..3 {
        assert_eq!(liveness(&w), "unknown", "not listed is not over");
    }
    assert_ne!(w.session_state(sid), Some(SessionState::Ended));
    // Past the grace period, misses a minute apart do end it.
    w.advance(5 * 60_000);
    for _ in 0..3 {
        w.advance(60_000);
        let _ = liveness(&w);
    }
    assert_eq!(w.session_state(sid), Some(SessionState::Ended));
    assert_eq!(liveness(&w), "ended");
}

/// A stop that arrives before the first tab has created the tmux session
/// leaves `StopPending`, and the tick keeps retrying until it stops it.
#[cfg(unix)]
#[test]
fn stop_pending_retries_stopping_a_session_the_runner_has_not_started_yet() {
    let mut w = World::new();
    let repo = laptop();
    let runner = w.add();
    let sid = "cdcdcdcdcdcdcdcd";
    w.inject_session(&runner.id, sid, repo.path(), SessionState::StopPending);
    w.service.tick_once();
    assert_ne!(
        w.session_state(sid),
        Some(SessionState::Ended),
        "a kill that found nothing yet is not an end"
    );
    w.make_live("mini", sid);
    w.service.tick_once();
    assert!(
        !w.is_live("mini", sid),
        "the stop_pending session was stopped once it appeared"
    );
}

/// The same, but its tab did make the session before the start died: the
/// runner lists it, which is the proof the first tab would have given.
#[cfg(unix)]
#[test]
fn a_start_that_died_after_its_tab_opened_is_found_running() {
    let mut w = World::new();
    let repo = laptop();
    let runner = w.add();
    let sid = "fefefefefefefefe";
    w.inject_session(&runner.id, sid, repo.path(), SessionState::Starting);
    w.make_live("mini", sid);
    w.advance(5 * 60_000);
    w.service.tick_once();
    assert_eq!(w.session_state(sid), Some(SessionState::Active));
    assert!(
        w.is_live("mini", sid),
        "nothing was paused, so nothing was stopped"
    );
}

#[cfg(unix)]
#[test]
fn explicit_host_public_key_pins_to_gitpulse_known_hosts_and_refuses_bad_keys() {
    let w = World::new();
    // Invalid or explicitly empty/whitespace host keys are refused before any ssh call.
    for invalid in ["", "   ", "not-a-valid-key"] {
        let bad = w.service.add("mini", Some("Bad"), Some(invalid));
        assert_eq!(code_of(bad), Code::HostKeyUnknown, "{invalid:?}");
    }
    assert!(w.log().is_empty());

    // Valid pinned host key writes a private 0600 GitPulse-owned known_hosts file
    // and passes UserKnownHostsFile="<path>" to ssh.
    let view = w
        .service
        .add(
            "mini",
            Some("Pinned mini"),
            Some("ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIexamplekey12345"),
        )
        .expect("pinned host key succeeds");
    let stored = &w.registry().runners[0];
    let kh_path = stored
        .ssh
        .known_hosts_file
        .as_deref()
        .expect("pinned known_hosts recorded");
    let kh_text = std::fs::read_to_string(kh_path).unwrap();
    assert!(
        kh_text.contains("mini.test ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIexamplekey12345"),
        "{kh_text}"
    );
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(kh_path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
    }

    // Removing the runner deletes its GitPulse-owned known_hosts file too.
    w.service.remove(&view.id).unwrap();
    assert!(!Path::new(kh_path).exists());
}

const HOST_KEY: &str =
    "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIHbDeR2z+y4DUQtPIqFQw7KpScT6ldoCgPKLYqRmpXJt";
const HOST_KEY_FINGERPRINT: &str = "SHA256:1du51XbS2iM93jG0GybHe/gSsXwq0auILyUfZ0dzeSg";
const OTHER_HOST_KEY: &str =
    "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAINO433JTa7WVDnZXmYOdA2EWsfSTN2Wh5VXySDKppUMC";

fn pinned_files(w: &World) -> Vec<PathBuf> {
    std::fs::read_dir(w.root().join("runner-known-hosts"))
        .map(|d| d.map(|e| e.unwrap().path()).collect())
        .unwrap_or_default()
}

#[cfg(unix)]
#[test]
fn a_fresh_host_is_refused_until_its_scanned_key_is_confirmed() {
    let w = World::new();
    w.host_key("mini", HOST_KEY);
    w.yes.store(true, Ordering::SeqCst);
    let view = w
        .service
        .add("mini", Some("Mac mini"), None)
        .expect("the key is confirmed, pinned, and the probe then connects");
    let asked = w.asked.lock().unwrap().clone();
    assert_eq!(asked.len(), 2, "the key, then the runner: {asked:?}");
    assert_eq!(asked[0].0, "Trust this host key?");
    assert!(asked[0].1.contains(HOST_KEY_FINGERPRINT), "{}", asked[0].1);
    assert_eq!(asked[1].0, "Add a remote runner?");
    let stored = &w.registry().runners[0];
    let kh = stored.ssh.known_hosts_file.as_deref().expect("pinned");
    assert_eq!(
        std::fs::read_to_string(kh).unwrap(),
        format!("mini.test {HOST_KEY}\n")
    );
    assert!(
        view.last_probe.as_ref().is_some_and(|p| p.ready),
        "the probe ran over the pinned key"
    );
    assert_eq!(w.keyscans().len(), 1);
}

#[cfg(unix)]
#[test]
fn a_declined_host_key_writes_nothing() {
    let w = World::new();
    w.host_key("mini", HOST_KEY);
    w.yes.store(false, Ordering::SeqCst);
    let err = w.service.add("mini", Some("Mac mini"), None);
    assert_eq!(code_of(err), Code::Declined);
    assert!(pinned_files(&w).is_empty(), "{:?}", pinned_files(&w));
    assert!(w.registry().runners.is_empty());
    assert_eq!(w.asked.lock().unwrap().len(), 1, "only the key was asked");
}

#[cfg(unix)]
#[test]
fn a_scan_that_finds_no_key_pins_nothing_and_asks_nothing() {
    let w = World::new();
    w.host_key("mini", HOST_KEY);
    std::fs::write(w.root().join("runners/mini/keyscan-fail"), "").unwrap();
    let err = w.service.add("mini", Some("Mac mini"), None);
    assert_eq!(code_of(err), Code::HostKeyUnknown);
    assert!(pinned_files(&w).is_empty());
    assert!(w.asked.lock().unwrap().is_empty());
}

#[cfg(unix)]
#[test]
fn a_key_that_differs_from_one_on_record_is_refused_without_asking() {
    let w = World::new();
    w.host_key("mini", HOST_KEY);
    // A runner already pinned to this host under another alias, with the old key.
    w.service
        .add("mini", Some("Old"), Some(OTHER_HOST_KEY))
        .expect_err("the fake host refuses a key that is not its own");
    let kh_dir = w.root().join("runner-known-hosts");
    std::fs::create_dir_all(&kh_dir).unwrap();
    std::fs::write(
        kh_dir.join("r-0123456789ab.known_hosts"),
        format!("mini.test {OTHER_HOST_KEY}\n"),
    )
    .unwrap();
    let mut file = w.registry();
    let runner = Runner {
        id: "r-0123456789ab".into(),
        alias: "other".into(),
        label: "other".into(),
        added_at: 1,
        origin: Origin::User,
        transport: super::registry::RunnerTransport::Ssh,
        ssh: SshRef {
            config: Some("user".into()),
            config_file: None,
            known_hosts_file: kh_dir
                .join("r-0123456789ab.known_hosts")
                .to_str()
                .map(str::to_string),
        },
        target: "fake@mini.test:22".into(),
        provisioner: None,
        last_probe: None,
        tools: None,
        last_used_at: None,
        sessions: Vec::new(),
        unsupported: Vec::new(),
    };
    file.runners.push(runner);
    registry::save(Some(&w.root().join(registry::FILE_NAME)), &file).unwrap();
    w.asked.lock().unwrap().clear();
    let before = pinned_files(&w).len();
    let err = w.service.add("mini", Some("Mac mini"), None);
    assert_eq!(code_of(err), Code::HostKeyChanged);
    assert_eq!(pinned_files(&w).len(), before, "nothing new was written");
    assert!(
        w.asked.lock().unwrap().is_empty(),
        "a changed key is never offered"
    );
}

#[cfg(unix)]
#[test]
fn a_host_whose_key_changed_after_pinning_stays_refused() {
    let w = World::new();
    w.host_key("mini", HOST_KEY);
    let view = w.add();
    w.host_key("mini", OTHER_HOST_KEY);
    let err = w.service.probe(&view.id);
    assert_eq!(code_of(err), Code::HostKeyChanged);
}

#[cfg(unix)]
#[test]
fn explicit_host_public_key_pins_under_application_support_space_path() {
    let tmp = TempDir::new().unwrap();
    let app_support = tmp
        .path()
        .canonicalize()
        .unwrap()
        .join("Application Support/GitPulse");
    std::fs::create_dir_all(&app_support).unwrap();
    let runners_dir = tmp.path().canonicalize().unwrap().join("runners");
    let fake_ssh = tmp.path().canonicalize().unwrap().join("ssh");
    write_exec(&fake_ssh, FAKE_SSH);
    let mini_dir = runners_dir.join("mini");
    write_exec(&mini_dir.join("bin/tmux"), FAKE_TMUX);
    write_exec(&mini_dir.join("bin/claude"), FAKE_CLAUDE);
    write_exec(&mini_dir.join("bin/df"), FAKE_DF);
    write_exec(&mini_dir.join("bin/login-shell"), FAKE_LOGIN_SHELL);
    std::fs::create_dir_all(mini_dir.join("home")).unwrap();

    let service = RunnerService::new(Deps {
        state_path: Some(app_support.join(registry::FILE_NAME)),
        ssh: SshEnv {
            ssh: fake_ssh,
            config_file: None,
            known_hosts_file: None,
            control_dir: None,
        },
        multiplexing_note: None,
        confirm: Arc::new(|_, _| true),
        clock: Arc::new(|| NOW_MS),
        max_bundle_bytes: super::service::MAX_BUNDLE_BYTES,
        provisioner: None,
        tokens: Arc::new(super::mac_signin::NoTokens),
    });
    let tools_path = app_support.join("tools.json");
    let serial = crate::test_support::env::env_serial();
    let _env = crate::test_support::env::bind_env_owned(serial)
        .set(crate::tool_config::TOOL_CONFIG_ENV, &tools_path)
        .invalidating(crate::tool_config::invalidate_cache);

    let view = service
        .add(
            "mini",
            Some("Mac mini"),
            Some("ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIexamplekey12345"),
        )
        .expect("pinning under Application Support path succeeds");
    let file = registry::load(Some(&app_support.join(registry::FILE_NAME))).unwrap();
    let kh_path = file
        .runners
        .iter()
        .find(|r| r.id == view.id)
        .unwrap()
        .ssh
        .known_hosts_file
        .as_deref()
        .unwrap();
    assert!(
        kh_path.contains("Application Support/GitPulse/runner-known-hosts/"),
        "{kh_path}"
    );

    let env = SshEnv {
        ssh: PathBuf::from(super::ssh::SSH_PATH),
        config_file: Some(PathBuf::from("/dev/null")),
        known_hosts_file: Some(PathBuf::from(kh_path)),
        control_dir: None,
    };
    let argv = super::ssh::config_argv(&env, "mini").unwrap();
    assert!(
        argv.contains(&format!("UserKnownHostsFile=\"{kh_path}\"")),
        "{argv:?}"
    );
    let git_cmd = super::ssh::git_ssh_command_scrubbing(&env, &[]).unwrap();
    assert!(
        git_cmd.contains(&format!("'UserKnownHostsFile=\"{kh_path}\"'")),
        "{git_cmd}"
    );

    #[cfg(unix)]
    if Path::new(super::ssh::SSH_PATH).is_file() {
        let out = Command::new(super::ssh::SSH_PATH)
            .args(&argv)
            .output_locked()
            .unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        let stdout = String::from_utf8_lossy(&out.stdout);
        assert!(
            stdout
                .lines()
                .any(|line| line.trim() == format!("userknownhostsfile {kh_path}")),
            "expected unsplit Application Support known_hosts path:\n{stdout}"
        );
    }
}

#[cfg(unix)]
#[test]
fn remove_refuses_provisioned_cloud_vm_without_teardown() {
    let w = World::new();
    let state_path = w.root().join(registry::FILE_NAME);
    let vm_id = "r-deadbeef0001";
    let file = RunnersFile {
        version: registry::VERSION,
        runners: vec![Runner {
            id: vm_id.into(),
            alias: "cloud-vm-1".into(),
            label: "Cloud VM 1".into(),
            added_at: NOW_MS,
            origin: Origin::Provisioned,
            transport: super::registry::RunnerTransport::Ssh,
            ssh: SshRef {
                config: None,
                config_file: Some(
                    w.root()
                        .join("runner-ssh-configs/cloud-vm-1")
                        .to_string_lossy()
                        .into_owned(),
                ),
                known_hosts_file: Some(
                    w.root()
                        .join("runner-known-hosts/cloud-vm-1")
                        .to_string_lossy()
                        .into_owned(),
                ),
            },
            target: "runner@10.0.0.9:22".into(),
            provisioner: Some(registry::ProvisionerRecord {
                kind: "ephemeral_cloud".into(),
                resource_id: "vm-res-1".into(),
                created_at: NOW_MS,
                idle_destroy_after_s: 3600,
                hourly_cost_cents: Some(12),
                reserved_cents: Some(288),
                region: Some("us-east".into()),
                size: Some("small".into()),
            }),
            last_probe: None,
            tools: None,
            last_used_at: None,
            sessions: Vec::new(),
            unsupported: Vec::new(),
        }],
        provision_budget: None,
    };
    registry::save(Some(&state_path), &file).unwrap();

    let err = w
        .service
        .remove(vm_id)
        .expect_err("remove must reject Origin::Provisioned");
    assert_eq!(err.code(), Some(Code::InvalidConfig));
    assert!(
        err.message().contains("teardown_vm"),
        "expected teardown_vm guidance, got: {}",
        err.message()
    );
    assert!(
        w.asked.lock().unwrap().is_empty(),
        "must fail before confirm dialog"
    );
    let after = registry::load(Some(&state_path)).unwrap();
    assert_eq!(
        after.runners.len(),
        1,
        "provisioned runner must remain tracked"
    );
    assert_eq!(after.runners[0].id, vm_id);
}

/// Spec 004 US1: a session written by a newer or different build (a launcher
/// this build does not run, a field or state it does not know, a value that
/// fails the checks on what reaches a command line) is unsupported on its own.
/// The rest of the file stays usable, the unsupported session is kept as it was
/// written, and the file's version stays strict.
#[cfg(unix)]
#[test]
fn registry_tolerates_unknown_launcher_per_session() {
    let mut w = World::new();
    let repo = laptop();
    let runner = w.add();
    let good = "1111111111111111";
    w.inject_session(&runner.id, good, repo.path(), SessionState::Active);
    w.make_live("mini", good);

    let path = w.root().join(registry::FILE_NAME);
    let mut value: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
    let base = value["runners"][0]["sessions"][0].clone();
    let variant = |sid: &str, key: &str, to: serde_json::Value| {
        let mut session = base.clone();
        session["id"] = serde_json::json!(sid);
        session[key] = to;
        session
    };
    let others = [
        variant("2222222222222222", "launcher", serde_json::json!("agy")),
        variant(
            "3333333333333333",
            "future_field",
            serde_json::json!({"a": [1]}),
        ),
        variant("4444444444444444", "state", serde_json::json!("paused")),
        // The value would reach a command line: a session failing the check on
        // it is unsupported, never trusted.
        variant("5555555555555555", "head", serde_json::json!("$(reboot)")),
    ];
    for other in &others {
        value["runners"][0]["sessions"]
            .as_array_mut()
            .unwrap()
            .push(other.clone());
    }
    std::fs::write(&path, value.to_string()).unwrap();

    let file = registry::load(Some(&path))
        .expect("one session this build cannot read must not make the file unusable");
    let sessions = &file.runners[0].sessions;
    assert_eq!(sessions.len(), 1, "only the claude session is supported");
    assert_eq!(sessions[0].id, good);

    // The service reports each one as unsupported and the good one as live.
    let listed = w.service.sessions(None).unwrap();
    assert_eq!(listed.len(), 5);
    for sid in [
        "2222222222222222",
        "3333333333333333",
        "4444444444444444",
        "5555555555555555",
    ] {
        assert_eq!(
            listed.iter().find(|s| s.id == sid).unwrap().liveness,
            "unsupported",
            "{sid}"
        );
    }
    assert_eq!(
        listed.iter().find(|s| s.id == good).unwrap().liveness,
        "live"
    );
    // Nothing acts on an unsupported session.
    assert_eq!(
        code_of(w.service.stop("2222222222222222")),
        Code::UnknownSession
    );
    assert!(
        !w.log().iter().any(|(_, c)| c.contains("kill-session")),
        "an unsupported session is never killed: {:?}",
        w.log()
    );

    // Saving the registry writes every session back as it was read.
    registry::save(Some(&path), &file).unwrap();
    let after: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
    let kept = after["runners"][0]["sessions"].as_array().unwrap();
    assert_eq!(kept.len(), 5);
    for other in &others {
        assert!(
            kept.contains(other),
            "{} is preserved verbatim on save",
            other["id"]
        );
    }

    // The version of the file itself stays strict.
    let mut future = after.clone();
    future["version"] = serde_json::json!(2);
    std::fs::write(&path, future.to_string()).unwrap();
    assert!(registry::load(Some(&path)).is_err());
}

/// Spec 004 US1: only "no server running" means the runner holds no sessions.
/// A tmux that cannot connect for another reason (a socket it may not open) is a
/// check that could not run: no miss is recorded, so the session is never ended
/// by it; and a session an earlier build wrongly ended is revived when tmux
/// lists it again.
#[cfg(unix)]
#[test]
fn tmux_permission_denied_is_not_no_sessions() {
    let mut w = World::new();
    let repo = laptop();
    let runner = w.add();
    let sid = "1111111111111111";
    w.inject_session(&runner.id, sid, repo.path(), SessionState::Active);
    w.make_live("mini", sid);
    let error_file = w.home("mini").join(".fake-tmux-error");
    std::fs::create_dir_all(w.home("mini")).unwrap();
    std::fs::write(
        &error_file,
        "error connecting to /tmp/tmux-501/waylode (Permission denied)\n",
    )
    .unwrap();

    w.advance(5 * 60_000);
    for _ in 0..5 {
        w.advance(60_000);
        let listed = w.service.sessions(None).unwrap();
        assert_eq!(
            listed[0].liveness, "unknown",
            "could not check is not a miss"
        );
    }
    assert_eq!(w.session_state(sid), Some(SessionState::Active));
    assert_eq!(w.registry().runners[0].sessions[0].missed, 0);

    // The same words with "no server running" are a real answer: no sessions.
    std::fs::write(&error_file, "no server running on /tmp/tmux-501/waylode\n").unwrap();
    for _ in 0..4 {
        w.advance(60_000);
        w.service.sessions(None).unwrap();
    }
    assert_eq!(w.session_state(sid), Some(SessionState::Ended));
    assert_eq!(w.registry().runners[0].sessions[0].missed, 3);

    // tmux lists it again: it was running all along, so it is not ended.
    std::fs::remove_file(&error_file).unwrap();
    let listed = w.service.sessions(None).unwrap();
    assert_eq!(listed[0].liveness, "live");
    assert_eq!(w.session_state(sid), Some(SessionState::Active));
    assert_eq!(w.registry().runners[0].sessions[0].missed, 0);
}

/// Spec 004 US1: batch calls notice a dead link and do not leave a shared
/// connection lingering; an interactive tab never becomes (or joins) a master.
#[test]
fn batch_argv_carries_keepalive_and_short_persist() {
    let dir = TempDir::new().unwrap();
    let env = SshEnv {
        ssh: PathBuf::from("/usr/bin/ssh"),
        config_file: None,
        known_hosts_file: None,
        control_dir: Some(dir.path().to_path_buf()),
    };
    let has =
        |argv: &[String], option: &str| argv.windows(2).any(|w| w[0] == "-o" && w[1] == option);
    let batch = super::ssh::batch_argv(&env, "mini", "true").unwrap();
    assert!(has(&batch, "ServerAliveInterval=15"), "{batch:?}");
    assert!(has(&batch, "ServerAliveCountMax=4"), "{batch:?}");
    assert!(has(&batch, "ControlMaster=auto"), "{batch:?}");
    assert!(has(&batch, "ControlPersist=10"), "{batch:?}");
    let git = super::ssh::git_ssh_command(&env).unwrap();
    assert!(git.contains("ControlPersist=10"), "{git}");
    assert!(git.contains("ServerAliveInterval=15"), "{git}");

    let tab = super::ssh::tab_argv(&env, "mini", "true").unwrap();
    assert!(has(&tab, "ServerAliveInterval=15"), "{tab:?}");
    assert!(
        !tab.iter()
            .any(|a| a.contains("ControlMaster") || a.contains("ControlPersist")),
        "an interactive tab must not carry connection sharing: {tab:?}"
    );
    // The one sharing option it carries turns the person's own sharing off.
    let paths: Vec<&String> = tab.iter().filter(|a| a.contains("ControlPath")).collect();
    assert_eq!(paths, ["ControlPath=none"], "{tab:?}");
    // Destinations stay behind `--`.
    assert_eq!(batch[batch.len() - 3], "--");
}

/// Spec 004 US1: a real folder (spaces, quotes, parentheses, `$`, non-ASCII,
/// a leading `~/`) is quoted once, by the transport, so the remote shell reads
/// it back as the same text and nothing in it runs.
#[cfg(unix)]
#[test]
fn remote_dir_quoting_accepts_real_folders() {
    use super::transport::{is_remote_text, quote_remote_dir};
    let home = TempDir::new().unwrap();
    let marker = home.path().join("pwned");
    let marker_text = marker.to_str().unwrap();
    let folders = [
        "/srv/my projects/app (v2)".to_string(),
        "/home/zoë/日本語/it's here".to_string(),
        "/work/$HOME/${PATH}/a;b&c|d>e<f".to_string(),
        "/work/$(touch ".to_string() + marker_text + ")",
        format!("/work/`touch {marker_text}`"),
        "/work/'; touch ".to_string() + marker_text + "; '",
        "/work/\\n\"quoted\" #hash !bang *glob? [x]".to_string(),
        "/plain/path".to_string(),
    ];
    for folder in &folders {
        assert!(is_remote_text(folder), "{folder}");
        let quoted = quote_remote_dir(folder).unwrap();
        let out = Command::new("/bin/sh")
            .arg("-c")
            .arg(format!("printf '%s' {quoted}"))
            .output_locked()
            .unwrap();
        assert_eq!(
            String::from_utf8(out.stdout).unwrap(),
            *folder,
            "read back through sh: {quoted}"
        );
        // The word the runner puts on a command line is the same quoting.
        assert_eq!(
            super::ssh::sh_quote(folder).unwrap(),
            quote_remote_dir(folder).unwrap()
        );
    }
    assert!(!marker.exists(), "something in a folder name ran");

    // A leading `~/` keeps expanding; the rest is quoted.
    let tilde = quote_remote_dir("~/my projects/it's").unwrap();
    assert!(tilde.starts_with("~/'"), "{tilde}");
    let out = Command::new("/bin/sh")
        .env("HOME", home.path())
        .arg("-c")
        .arg(format!("printf '%s' {tilde}"))
        .output_locked()
        .unwrap();
    assert_eq!(
        String::from_utf8(out.stdout).unwrap(),
        format!("{}/my projects/it's", home.path().display())
    );
    assert_eq!(quote_remote_dir("~").unwrap(), "~");

    // Only what cannot be one shell word on one line is refused.
    for bad in ["", "a\0b", "a\nb", "a\rb"] {
        assert!(!is_remote_text(bad), "{bad:?}");
        assert!(quote_remote_dir(bad).is_err(), "{bad:?}");
    }
    assert!(!is_remote_text(&"a".repeat(4097)));
    // A non-ASCII login PATH and tool path are plain data, not a refusal.
    assert!(is_remote_text("/home/zoë/bin:/usr/bin"));
}

/// Spec 004 US1: a stop request is ended only by the stop path, once tmux
/// confirms the session gone. Misses never end a stop-pending session, so a
/// later listing cannot turn it back into an active one and lose the request.
#[cfg(unix)]
#[test]
fn stop_pending_is_never_ended_by_misses_or_revived_active() {
    let mut w = World::new();
    let repo = laptop();
    let runner = w.add();
    let sid = "1111111111111111";
    w.inject_session(&runner.id, sid, repo.path(), SessionState::StopPending);

    // No tmux server: three spaced looks, well past the startup grace.
    w.advance(5 * 60_000);
    for _ in 0..4 {
        w.advance(60_000);
        w.service.sessions(None).unwrap();
    }
    assert_eq!(
        w.session_state(sid),
        Some(SessionState::StopPending),
        "misses must not end a stop-pending session"
    );

    // tmux lists it: it is still stop-pending, never active again.
    w.make_live("mini", sid);
    let listed = w.service.sessions(None).unwrap();
    assert_eq!(listed[0].liveness, "live");
    assert_eq!(w.session_state(sid), Some(SessionState::StopPending));

    // And the kill-switch tick still kills it.
    w.service.tick_once();
    assert!(!w.is_live("mini", sid), "the tick kills the listed session");
}

fn key_b64(line: &str) -> &str {
    line.split_whitespace().nth(1).unwrap()
}

/// T-48(a): a host CA the person supplies is confirmed with its fingerprint
/// before any connection, written as the runner's own pin, and never scanned.
#[cfg(unix)]
#[test]
fn a_host_ca_pin_is_confirmed_written_exactly_and_never_scanned() {
    let w = World::new();
    let line = format!(
        "@cert-authority mini.test ssh-ed25519 {}",
        key_b64(OTHER_HOST_KEY)
    );
    let view = w
        .service
        .add_with_pins(
            "mini",
            Some("CA mini"),
            super::service::AddPins {
                host_public_key: None,
                host_ca_line: Some(&format!("{line} my-ca")),
            },
        )
        .expect("the CA is pinned and the probe connects");
    let asked = w.asked();
    assert_eq!(asked.len(), 2, "the CA, then the runner: {asked:?}");
    assert_eq!(asked[0].0, "Trust this host certificate authority?");
    assert!(asked[0].1.contains("mini.test"), "{}", asked[0].1);
    assert!(asked[0].1.contains("SHA256:"), "{}", asked[0].1);
    assert_eq!(asked[1].0, "Add a remote runner?");
    let stored = w.registry();
    let kh = stored.runners[0].ssh.known_hosts_file.as_deref().unwrap();
    assert_eq!(
        std::fs::read_to_string(kh).unwrap(),
        format!("{line}\n"),
        "rebuilt from the parts, the comment dropped"
    );
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(
            std::fs::metadata(kh).unwrap().permissions().mode() & 0o777,
            0o600
        );
    }
    assert!(w.keyscans().is_empty(), "a CA is never fetched or scanned");
    w.service.remove(&view.id).unwrap();
    assert!(!Path::new(kh).exists());
}

/// A host that offers a plain key the CA did not certify is refused as an unknown
/// key, the key scan is never offered in its place, and nothing is left behind.
#[cfg(unix)]
#[test]
fn a_plain_key_is_refused_under_a_ca_pin_and_never_offered_for_pinning() {
    let w = World::new();
    w.host_key("mini", HOST_KEY);
    let line = format!(
        "@cert-authority mini.test ssh-ed25519 {}",
        key_b64(OTHER_HOST_KEY)
    );
    let error = w
        .service
        .add_with_pins(
            "mini",
            None,
            super::service::AddPins {
                host_public_key: None,
                host_ca_line: Some(&line),
            },
        )
        .expect_err("the host's key is not certified");
    assert_eq!(error.code(), Some(Code::HostKeyUnknown));
    assert!(w.keyscans().is_empty(), "no scan was run");
    assert_eq!(w.asked().len(), 1, "only the CA was asked: {:?}", w.asked());
    assert!(pinned_files(&w).is_empty(), "the pin was removed");
    assert!(w.registry().runners.is_empty());
}

#[cfg(unix)]
#[test]
fn a_ca_pin_is_refused_when_declined_malformed_too_broad_or_mixed_with_a_key() {
    let w = World::new();
    let good = format!(
        "@cert-authority mini.test ssh-ed25519 {}",
        key_b64(OTHER_HOST_KEY)
    );
    let pins = |key: Option<&'static str>, ca: Option<&str>| {
        let ca = ca.map(str::to_string);
        move |w: &World| {
            w.service.add_with_pins(
                "mini",
                None,
                super::service::AddPins {
                    host_public_key: key,
                    host_ca_line: ca.as_deref(),
                },
            )
        }
    };
    // Malformed, or broader than the runner's own name: refused before any pin.
    for bad in [
        "".to_string(),
        "@cert-authority * ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAINO433JTa7WVDnZXmYOdA2EWsfSTN2Wh5VXySDKppUMC".to_string(),
        format!("@cert-authority *.test ssh-ed25519 {}", key_b64(OTHER_HOST_KEY)),
        format!("@cert-authority elsewhere.test ssh-ed25519 {}", key_b64(OTHER_HOST_KEY)),
        format!("{good}\n{good}"),
    ] {
        let result = pins(None, Some(&bad))(&w);
        assert_eq!(code_of(result), Code::InvalidConfig, "{bad:?}");
    }
    assert!(pinned_files(&w).is_empty());
    assert!(w.asked().is_empty(), "refused before asking");
    // A key and a CA together are not a request.
    assert_eq!(
        code_of(pins(Some(HOST_KEY), Some(&good))(&w)),
        Code::InvalidConfig
    );
    // Declined: nothing written.
    w.yes.store(false, Ordering::SeqCst);
    assert_eq!(code_of(pins(None, Some(&good))(&w)), Code::Declined);
    assert!(pinned_files(&w).is_empty());
    assert!(w.registry().runners.is_empty());
}

/// A provisioner's registration pins one key; it has no way to carry a CA.
#[test]
fn a_registration_cannot_carry_a_host_ca() {
    let registration = |key: &str| super::provision::Registration {
        alias: "box".into(),
        user: "u".into(),
        host: "10.0.0.1".into(),
        port: None,
        identity_file: "/Users/a/.ssh/id_ed25519".into(),
        host_public_key: key.into(),
        transport: super::provision::RunnerTransport::Ssh,
    };
    assert!(registration(HOST_KEY).validate().is_ok());
    let ca = format!("@cert-authority 10.0.0.1 ssh-ed25519 {}", key_b64(HOST_KEY));
    assert!(registration(&ca).validate().is_err());
}

/// T-48(b): a host behind a jump host or proxy cannot be scanned. The scan is
/// refused with the way out, and a key the person pastes is confirmed with its
/// fingerprint before any connection, pinned, and never scanned.
#[cfg(unix)]
#[test]
fn a_pasted_host_key_onboards_a_host_a_scan_cannot_reach() {
    let w = World::new();
    w.host_key("mini", HOST_KEY);
    std::fs::write(w.root().join("runners/mini/proxy"), "bastion").unwrap();
    // No pasted key: the scan is refused, and says what to do.
    let error = w.service.add("mini", None, None).unwrap_err();
    assert_eq!(error.code(), Some(Code::HostKeyUnknown));
    assert!(
        error.message().contains("Paste its public key"),
        "{}",
        error.message()
    );
    assert!(
        w.keyscans().is_empty(),
        "nothing was scanned through the proxy"
    );
    assert!(w.asked().is_empty());

    // Pasted: confirmed with its fingerprint first, then added.
    w.service
        .add("mini", Some("Behind SSM"), Some(HOST_KEY))
        .expect("a pasted key onboards the host");
    let asked = w.asked();
    assert_eq!(asked[0].0, "Trust this host key?");
    assert!(asked[0].1.contains(HOST_KEY_FINGERPRINT), "{}", asked[0].1);
    assert_eq!(asked[1].0, "Add a remote runner?");
    assert!(w.keyscans().is_empty());
}

/// Both readings of "a pasted key with the wrong fingerprint": the person says
/// the fingerprint is not the one their console shows (a decline), or the host
/// then offers a different key than the one pasted (a changed key).
#[cfg(unix)]
#[test]
fn a_pasted_key_that_is_not_the_hosts_or_not_confirmed_pins_nothing() {
    let w = World::new();
    w.host_key("mini", HOST_KEY);
    w.yes.store(false, Ordering::SeqCst);
    assert_eq!(
        code_of(w.service.add("mini", None, Some(HOST_KEY))),
        Code::Declined
    );
    assert!(pinned_files(&w).is_empty());
    assert_eq!(
        w.asked().len(),
        1,
        "declined at the fingerprint, before any connection"
    );

    w.yes.store(true, Ordering::SeqCst);
    assert_eq!(
        code_of(w.service.add("mini", None, Some(OTHER_HOST_KEY))),
        Code::HostKeyChanged,
        "the host offers a different key than the pasted one"
    );
    assert!(pinned_files(&w).is_empty(), "the wrong pin was removed");
    assert!(w.registry().runners.is_empty());
    assert!(w.keyscans().is_empty());
}

// ---------------------------------------------------------------- spec 004 T-14: placement

#[cfg(unix)]
#[test]
fn a_runner_tab_carries_the_host_it_runs_on_as_its_placement() {
    use crate::terminal::session_identity::{Placement, Workspace};
    let w = World::new();
    w.host_key("mini", HOST_KEY);
    let repo = laptop();
    let runner = w.add();
    let spawner = Recorder::new();
    let sid = w.start(repo.path(), &runner, &spawner).unwrap();

    let tab = spawner.last();
    assert_eq!(tab.launcher, "claude");
    let Placement::Ssh {
        runner_id,
        host_alias,
        resolved_target_hash,
        host_key_set,
        remote_dir,
        workspace,
        tmux_session,
        runner_session_id,
    } = tab.placement
    else {
        panic!("a runner tab is not local: {:?}", tab.placement)
    };
    assert_eq!(runner_id, runner.id);
    assert_eq!(host_alias, "mini");
    assert_eq!(
        resolved_target_hash,
        super::ssh::resolved_target_hash(b"user fake\nhostname mini.test\nport 22\n").unwrap(),
        "the digest of where ssh says the alias goes"
    );
    assert_eq!(host_key_set, [HOST_KEY_FINGERPRINT]);
    assert_eq!(remote_dir, format!(".waylode-runner/worktrees/{sid}"));
    assert_eq!(workspace, Workspace::Snapshot);
    assert_eq!(tmux_session, format!("wl-{sid}"));
    assert_eq!(runner_session_id.as_deref(), Some(sid.as_str()));
}

/// A start reads the host's identity once, before anything is sent: a host
/// whose pinned keys cannot be read refuses the start and leaves nothing
/// behind. A reconnect only reattaches to work already running, so it opens its
/// tab anyway, with a placement that says the host was not checked.
#[cfg(unix)]
#[test]
fn an_unreadable_host_identity_refuses_a_start_but_not_a_reconnect() {
    use crate::terminal::session_identity::Placement;
    let (mut w, runner) = pinned_world();
    let repo = laptop();
    let spawner = Recorder::new();
    let sid = w.start(repo.path(), &runner, &spawner).unwrap();
    w.make_live("mini", &sid);
    // A line that is not `host type key`: ssh skips it, the digest cannot be read.
    let mut pinned = std::fs::read_to_string(pinned_file(&w)).unwrap();
    pinned.push_str("garbage\n");
    std::fs::write(pinned_file(&w), pinned).unwrap();

    let sent_before = w.connections();
    let refused = w.start(repo.path(), &runner, &spawner);
    assert!(
        refused.is_err(),
        "a start with an unreadable identity must refuse"
    );
    assert_eq!(
        w.connections(),
        sent_before,
        "nothing reached the host before the refusal"
    );

    w.service.reconnect(&sid, &spawner).unwrap();
    let Placement::Ssh {
        resolved_target_hash,
        host_key_set,
        ..
    } = spawner.last().placement
    else {
        panic!("a runner tab is not local")
    };
    assert!(resolved_target_hash.is_empty() && host_key_set.is_empty());
}

// ---------------------------------------------------------------- spec 004 T-17: approvals

/// A runner on a host whose key is pinned, so it can be approved.
fn pinned_world() -> (World, RunnerView) {
    let w = World::new();
    w.host_key("mini", HOST_KEY);
    let runner = w.add();
    w.asked.lock().unwrap().clear();
    (w, runner)
}

fn pinned_file(w: &World) -> PathBuf {
    PathBuf::from(
        w.registry().runners[0]
            .ssh
            .known_hosts_file
            .clone()
            .expect("pinned"),
    )
}

#[cfg(unix)]
#[test]
fn an_approval_is_granted_only_after_the_person_confirms_it() {
    use super::approval::Tier;
    let (w, runner) = pinned_world();
    let home = w.home("mini");

    w.yes.store(false, Ordering::SeqCst);
    let declined = w
        .service
        .approval_grant(&runner.id, Tier::Folder, home.to_str());
    assert_eq!(code_of(declined), Code::Declined);
    assert!(w.service.approval_list(None).unwrap().approvals.is_empty());

    w.yes.store(true, Ordering::SeqCst);
    let view = w
        .service
        .approval_grant(&runner.id, Tier::Folder, home.to_str())
        .expect("granted");
    let asked = w.asked();
    assert_eq!(asked.last().unwrap().0, "Approve this folder on the host?");
    assert!(asked.last().unwrap().1.contains(HOST_KEY_FINGERPRINT));
    assert_eq!(view.tier, Tier::Folder);
    assert_eq!(view.status, "valid");
    assert!(!view.use_mac_signin && view.mac_signin_label.is_none());
    assert_eq!(
        std::fs::canonicalize(&view.remote_path).unwrap(),
        std::fs::canonicalize(&home).unwrap(),
        "the folder is recorded as the host reports it"
    );
    let listed = w.service.approval_list(Some(&runner.id)).unwrap();
    assert_eq!(listed.approvals, vec![view]);
    assert!(listed.ended.is_empty() && listed.refused == 0 && !listed.truncated);

    // A folder is an absolute path.
    assert_eq!(
        code_of(
            w.service
                .approval_grant(&runner.id, Tier::Folder, Some("work"))
        ),
        Code::InvalidConfig
    );
    assert_eq!(
        code_of(w.service.approval_grant("r-aaaaaaaaaaaa", Tier::Host, None)),
        Code::UnknownRunner
    );
}

#[cfg(unix)]
#[test]
fn an_approval_ends_with_a_new_host_key_a_new_target_a_revoke_or_ninety_idle_days() {
    use super::approval::{Tier, APPROVAL_TTL_MS};
    let (w, runner) = pinned_world();
    let grant = |w: &World| {
        w.service
            .approval_grant(&runner.id, Tier::Host, None)
            .expect("granted")
    };

    // The host key is not the pinned one any more.
    let first = grant(&w);
    let pins = pinned_file(&w);
    let original = std::fs::read_to_string(&pins).unwrap();
    std::fs::write(&pins, format!("mini.test {OTHER_HOST_KEY}\n")).unwrap();
    let after = w.service.approval_list(None).unwrap();
    assert!(after.approvals.is_empty());
    assert_eq!(after.ended.len(), 1);
    assert_eq!(after.ended[0].id, first.id);
    assert_eq!(after.ended[0].reason, "host_key_changed");
    // And a key that changes back does not bring it back.
    std::fs::write(&pins, original).unwrap();
    assert!(w.service.approval_list(None).unwrap().approvals.is_empty());

    // The alias goes somewhere else (here: through a jump host).
    grant(&w);
    std::fs::write(w.root().join("runners/mini/proxy"), "jump.test").unwrap();
    let after = w.service.approval_list(None).unwrap();
    assert!(after.approvals.is_empty());
    assert_eq!(after.ended[0].reason, "target_changed");
    std::fs::remove_file(w.root().join("runners/mini/proxy")).unwrap();

    // Revoked.
    let third = grant(&w);
    w.service.approval_revoke(&third.id).unwrap();
    assert!(w.service.approval_list(None).unwrap().approvals.is_empty());

    // Ninety days unused, by the service's own clock.
    grant(&w);
    w.advance(APPROVAL_TTL_MS);
    assert_eq!(w.service.approval_list(None).unwrap().approvals.len(), 1);
    w.advance(1);
    let after = w.service.approval_list(None).unwrap();
    assert!(after.approvals.is_empty());
    assert_eq!(after.ended[0].reason, "expired");
}

#[cfg(unix)]
#[test]
fn approvals_whose_host_cannot_be_read_say_unverified_and_are_not_deleted() {
    use super::approval::Tier;
    let (w, runner) = pinned_world();
    w.service
        .approval_grant(&runner.id, Tier::Host, None)
        .unwrap();
    // `ssh -G` cannot say where the alias goes: the machine's folder is gone.
    std::fs::rename(
        w.root().join("runners/mini"),
        w.root().join("runners/mini.away"),
    )
    .unwrap();
    let listed = w.service.approval_list(None).unwrap();
    assert_eq!(listed.approvals.len(), 1, "an unread host does not end it");
    assert_eq!(listed.approvals[0].status, "unverified");
    assert!(listed.approvals[0].mac_signin_label.is_none());
    std::fs::rename(
        w.root().join("runners/mini.away"),
        w.root().join("runners/mini"),
    )
    .unwrap();
    assert_eq!(
        w.service.approval_list(None).unwrap().approvals[0].status,
        "valid"
    );
}

#[cfg(unix)]
#[test]
fn removing_a_runner_takes_its_approvals_with_it() {
    use super::approval::Tier;
    let (w, runner) = pinned_world();
    w.service
        .approval_grant(&runner.id, Tier::Host, None)
        .unwrap();
    w.service.remove(&runner.id).unwrap();
    assert!(w.service.approval_list(None).unwrap().approvals.is_empty());
    let store = super::approval::Store::at(w.root().join(super::approval::STORE_DIR));
    assert!(
        store.list().unwrap().items.is_empty(),
        "the record itself is gone"
    );
}

// ---------------------------------------------------------------- spec 004 T-54: the Mac's sign-in

/// Not a real token.
const FAKE_TOKEN: &str = "test-token-not-real-0123456789abcdef";

/// Opens a tab the way the terminal would: it runs the tab's command, in the
/// background, so that the agent's pane is waiting while the Mac hands over
/// its sign-in.
struct RunningTabs {
    children: Mutex<Vec<Child>>,
    tabs: Mutex<Vec<TabSpec>>,
}

impl RunningTabs {
    fn new() -> Self {
        Self {
            children: Mutex::new(Vec::new()),
            tabs: Mutex::new(Vec::new()),
        }
    }

    /// Waits for every tab's command to finish, with a bound, and returns whether all succeeded.
    fn finish(&self) -> bool {
        let mut all = true;
        for child in self.children.lock().unwrap().iter_mut() {
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
            loop {
                match child.try_wait().unwrap() {
                    Some(status) => {
                        all &= status.success();
                        break;
                    }
                    None if std::time::Instant::now() > deadline => {
                        let _ = child.kill();
                        let _ = child.wait();
                        all = false;
                        break;
                    }
                    None => std::thread::sleep(std::time::Duration::from_millis(50)),
                }
            }
        }
        all
    }
}

impl TabSpawner for RunningTabs {
    fn spawn(&self, tab: &TabSpec) -> Result<TerminalSpawned, CommandError> {
        let child = Command::new(&tab.program)
            .args(&tab.args)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn_locked()
            .map_err(|e| CommandError::plain(e.to_string()))?;
        self.children.lock().unwrap().push(child);
        self.tabs.lock().unwrap().push(tab.clone());
        Ok(TerminalSpawned {
            id: "term-1-0".into(),
            shell: tab.program.clone(),
            cwd: tab.repo_path.clone(),
            isolation: None,
        })
    }
}

impl Drop for RunningTabs {
    fn drop(&mut self) {
        for child in self.children.lock().unwrap().iter_mut() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

/// Every regular file under the test's folder that holds `needle`, and every
/// non-regular entry (a pipe) that is left. Nothing here may hold the token.
fn files_holding(root: &Path, needle: &str) -> (Vec<PathBuf>, Vec<PathBuf>) {
    let mut holding = Vec::new();
    let mut special = Vec::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        for entry in std::fs::read_dir(&dir).unwrap().flatten() {
            let path = entry.path();
            let kind = entry.file_type().unwrap();
            if kind.is_dir() {
                stack.push(path);
            } else if kind.is_file() {
                if std::fs::read(&path)
                    .map(|bytes| bytes.windows(needle.len()).any(|w| w == needle.as_bytes()))
                    .unwrap_or(false)
                {
                    holding.push(path);
                }
            } else if !kind.is_symlink() {
                special.push(path);
            }
        }
    }
    (holding, special)
}

fn cksum_of(text: &str) -> String {
    let out = Command::new("sh")
        .args(["-c", "printf %s \"$T\" | cksum | cut -d' ' -f1"])
        .env("T", text)
        .output_locked()
        .unwrap();
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

/// A pinned runner, approved at the host tier, with a token saved.
fn signed_in_world() -> (World, RunnerView, String) {
    use super::approval::Tier;
    let (w, runner) = pinned_world();
    *w.tokens.token.lock().unwrap() = Some(FAKE_TOKEN.to_string());
    let approval = w
        .service
        .approval_grant(&runner.id, Tier::Host, None)
        .expect("approved");
    (w, runner, approval.id)
}

fn token_check(w: &World) -> String {
    std::fs::read_to_string(w.home("mini").join("claude.token_check"))
        .unwrap_or_else(|_| "never ran".into())
        .trim()
        .to_string()
}

#[cfg(unix)]
#[test]
fn the_mac_sign_in_is_off_by_default_and_a_started_agent_gets_nothing() {
    let (w, runner, _approval) = signed_in_world();
    let repo = laptop();
    let tabs = RunningTabs::new();
    let sid = w.start(repo.path(), &runner, &tabs).unwrap();
    assert!(tabs.finish());
    assert_eq!(token_check(&w), "unset", "the agent got no token ({sid})");
    assert_eq!(
        w.tokens.loads.load(Ordering::SeqCst),
        0,
        "the Keychain was not asked"
    );
    assert!(
        !w.log()
            .iter()
            .any(|(_, command)| command.contains("token.pipe")),
        "no pipe was made or written: {:?}",
        w.log()
    );
    assert!(files_holding(&w.root(), FAKE_TOKEN).0.is_empty());
}

#[cfg(unix)]
#[test]
fn the_mac_sign_in_reaches_the_agent_and_nothing_else() {
    let (w, runner, approval) = signed_in_world();
    let view = w
        .service
        .approval_set_mac_signin(&approval, true, None)
        .expect("turned on");
    assert!(view.use_mac_signin);
    assert_eq!(
        view.mac_signin_label.as_deref(),
        Some("uses your Mac's sign-in")
    );
    assert_eq!(
        w.asked().last().unwrap().0,
        "Use your Mac's Claude sign-in on this host?",
        "turning it on is confirmed"
    );

    let repo = laptop();
    let tabs = RunningTabs::new();
    w.advance(5 * 24 * 60 * 60 * 1000);
    let sid = w.start(repo.path(), &runner, &tabs).unwrap();
    assert!(tabs.finish(), "the tab's command ran to the end");

    // It reached the agent's environment, and the agent proved it without saying it.
    assert_eq!(
        token_check(&w),
        format!("len={} sum={}", FAKE_TOKEN.len(), cksum_of(FAKE_TOKEN))
    );
    assert_eq!(w.tokens.loads.load(Ordering::SeqCst), 1);

    // It was not a sign-in step: nothing on the host ran `claude auth login`.
    let auth = std::fs::read_to_string(w.home("mini").join("claude.auth.log")).unwrap_or_default();
    assert!(!auth.contains("login"), "{auth}");

    // It is in no recorded command line, on the ssh command line of the tab, in
    // tmux's settings, in the environment names, or in any regular file anywhere.
    // The only thing made on the host for it was a named pipe, and that is gone.
    let (holding, pipes) = files_holding(&w.root(), FAKE_TOKEN);
    assert!(holding.is_empty(), "files holding the token: {holding:?}");
    assert!(pipes.is_empty(), "a pipe is left on the host: {pipes:?}");
    for tab in tabs.tabs.lock().unwrap().iter() {
        assert!(
            !tab.args.iter().any(|a| a.contains(FAKE_TOKEN)),
            "{:?}",
            tab.args
        );
    }
    let log = w.log();
    assert!(
        log.iter().all(|(_, command)| !command.contains(FAKE_TOKEN)),
        "{log:?}"
    );
    let writes: Vec<_> = log
        .iter()
        .filter(|(_, command)| command.contains("[ -p "))
        .collect();
    assert_eq!(writes.len(), 1, "one write, to the pipe only: {log:?}");
    assert!(
        writes[0]
            .1
            .contains(&format!(".waylode-runner/sessions/{sid}/token.pipe")),
        "{}",
        writes[0].1
    );
    let tmux =
        std::fs::read_to_string(w.home("mini").join(".fake-tmux/commands.log")).unwrap_or_default();
    assert!(
        !tmux.contains("environment") && !tmux.contains("OAUTH"),
        "{tmux}"
    );

    // Using the approval counts as use: its 90 days run from here.
    let store = super::approval::Store::at(w.root().join(super::approval::STORE_DIR));
    assert_eq!(
        store.list().unwrap().items[0].last_used_at,
        NOW_MS + 5 * 24 * 60 * 60 * 1000
    );
}

/// A chat thread gets the Mac's sign-in under the same approval, identity and
/// Claude Code version as a runner session, and only for the host it names.
#[cfg(unix)]
#[test]
fn a_chat_thread_gets_the_mac_sign_in_only_as_a_runner_session_does() {
    let (w, runner, approval) = signed_in_world();
    let ask = |id: Option<&str>, host: &str, account: Option<&str>| {
        w.service.mavi_mac_signin_token(id, host, account)
    };
    let id = Some(runner.id.as_str());
    let loads = || w.tokens.loads.load(Ordering::SeqCst);
    assert!(ask(id, "mini", None).unwrap().is_none(), "off by default");
    assert!(ask(id, "mini", Some("work")).is_err(), "picked, but off");
    assert_eq!(loads(), 0, "the Keychain was not asked");

    w.service
        .approval_set_mac_signin(&approval, true, None)
        .expect("turned on");
    let token = ask(id, "mini", None).unwrap().expect("approved");
    assert_eq!(token.expose(), FAKE_TOKEN);
    assert!(ask(None, "mini", None).unwrap().is_some(), "by its alias");
    let before = loads();
    // Another machine than the approved one, and one that is not saved.
    assert!(ask(id, "elsewhere", None).is_err());
    assert!(ask(None, "elsewhere", None).unwrap().is_none());
    assert!(ask(None, "elsewhere", Some("work")).is_err());
    assert_eq!(loads(), before);

    // A Claude Code that cannot keep the token from what the agent runs.
    let path = w.root().join(registry::FILE_NAME);
    let mut file = w.registry();
    file.runners[0].tools.as_mut().unwrap().claude_version = Some("2.0.0".into());
    registry::save(Some(&path), &file).unwrap();
    let refused = ask(id, "mini", None).unwrap_err();
    assert!(
        refused.message().contains("it reports 2.0.0"),
        "{}",
        refused.message()
    );

    // The host's key is not the approved one any more.
    let before = loads();
    std::fs::write(
        pinned_file(&w),
        "mini ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIAnotherKeyThanTheApprovedOneXXXXXXXXXXXXXX\n",
    )
    .unwrap();
    assert!(!matches!(ask(id, "mini", None), Ok(Some(_))));
    assert_eq!(loads(), before, "the Keychain was not asked");
}

/// A thread on a saved runner's host uses its pinned host key, whether the runner
/// was named or found by its alias, on connections of the runner's kind.
#[cfg(unix)]
#[test]
fn runner_service_pins_host_key_and_resolves_ssh_env_for_mavi() {
    let (w, runner) = pinned_world();
    let id = Some(runner.id.clone());
    let (mut by_id, found) = w
        .service
        .ssh_env_for_mavi(id.as_deref(), "mini")
        .expect("by its id");
    assert_eq!(found, id);
    assert_eq!(by_id.ssh, w.root().join("ssh"));
    assert_eq!(by_id.known_hosts_file, Some(pinned_file(&w)));
    let (by_alias, found) = w
        .service
        .ssh_env_for_mavi(None, "mini")
        .expect("by its alias");
    assert_eq!(found, id);
    assert_eq!(by_alias.known_hosts_file, by_id.known_hosts_file);
    assert_eq!(by_alias.control_dir, by_id.control_dir);

    by_id.control_dir = Some("/tmp/ctl".into());
    for (argv, sharing) in [
        (
            super::ssh::batch_argv(&by_id, "mini", "true"),
            "ControlMaster=auto",
        ),
        (
            super::ssh::agent_stream_argv(&by_id, "mini", "true"),
            "ControlPath=none",
        ),
    ] {
        let argv = argv.unwrap();
        for option in [sharing, "StrictHostKeyChecking=yes"] {
            assert!(argv.iter().any(|a| a == option), "{option}: {argv:?}");
        }
        assert!(
            argv.iter().any(|a| a.starts_with("UserKnownHostsFile=")),
            "{argv:?}"
        );
    }
}

/// A thread runs through plain ssh, so a container runner, or another host than
/// the runner's, is refused rather than reached around.
#[cfg(unix)]
#[test]
fn a_chat_thread_never_reaches_the_machine_around_a_container() {
    use super::provision::RunnerTransport;
    let w = World::new();
    let runner = w.add();
    let id = Some(runner.id.as_str());
    assert!(w.service.ssh_env_for_mavi(id, "mini").is_ok());
    assert!(w.service.ssh_env_for_mavi(id, "elsewhere").is_err());
    let (_, other) = w.service.ssh_env_for_mavi(None, "elsewhere").unwrap();
    assert_eq!(other, None);

    let path = w.root().join(registry::FILE_NAME);
    let mut file = w.registry();
    file.runners[0].transport = RunnerTransport::OciRemoteExec {
        runtime: "podman".into(),
        container: "c".repeat(64),
        user: Some("waylode".into()),
        workdir: Some("/home/waylode".into()),
    };
    let pin = |name: &str| Some(w.root().join(name).to_str().unwrap().to_owned());
    file.runners[0].ssh = SshRef {
        config: None,
        config_file: pin("r.ssh_config"),
        known_hosts_file: pin("r.known_hosts"),
    };
    registry::save(Some(&path), &file).unwrap();
    for id in [id, None] {
        let refused = w.service.ssh_env_for_mavi(id, "mini").unwrap_err();
        assert!(refused.message.contains("container"), "{}", refused.message);
    }
    assert!(w.service.list().unwrap()[0].container);

    // A list that cannot be read is not a list without this host.
    std::fs::write(&path, "{").unwrap();
    assert!(w.service.ssh_env_for_mavi(None, "mini").is_err());
}

/// A thread keeps the id of the runner it started with. Once that runner is
/// removed, or removed and added again under a new id, the thread goes on by its
/// host's alias, and the refusals of a runner found by its alias still hold.
#[cfg(unix)]
#[test]
fn a_chat_thread_outlives_the_saved_runner_it_started_with() {
    use super::provision::RunnerTransport;
    let w = World::new();
    let gone = Some("r-000000000000");
    let runner = w.add();
    assert_ne!(gone, Some(runner.id.as_str()));
    let (_, found) = w.service.ssh_env_for_mavi(gone, "mini").expect("re-added");
    assert_eq!(found.as_deref(), Some(runner.id.as_str()), "the new id");
    let (_, found) = w.service.ssh_env_for_mavi(gone, "devbox").expect("removed");
    assert_eq!(found, None, "a plain ssh host");
    // Nor does it get a sign-in that only a saved runner has.
    let ask = |account| w.service.mavi_mac_signin_token(gone, "devbox", account);
    assert!(ask(None).unwrap().is_none());
    assert!(ask(Some("work")).is_err());

    // An id that is known still belongs to its own host only.
    assert!(w
        .service
        .ssh_env_for_mavi(Some(&runner.id), "devbox")
        .is_err());
    let mut file = w.registry();
    file.runners[0].transport = RunnerTransport::OciRemoteExec {
        runtime: "podman".into(),
        container: "c".repeat(64),
        user: Some("waylode".into()),
        workdir: Some("/home/waylode".into()),
    };
    let pin = |name: &str| Some(w.root().join(name).to_str().unwrap().to_owned());
    file.runners[0].ssh = SshRef {
        config: None,
        config_file: pin("r.ssh_config"),
        known_hosts_file: pin("r.known_hosts"),
    };
    registry::save(Some(&w.root().join(registry::FILE_NAME)), &file).unwrap();
    let refused = w.service.ssh_env_for_mavi(gone, "mini").unwrap_err();
    assert!(refused.message.contains("container"), "{}", refused.message);
}

#[cfg(unix)]
#[test]
fn turning_the_mac_sign_in_off_or_revoking_the_approval_sends_nothing() {
    let (w, runner, approval) = signed_in_world();
    let repo = laptop();
    w.service
        .approval_set_mac_signin(&approval, true, None)
        .unwrap();
    // Off again: asks nothing, and the label goes.
    let off = w
        .service
        .approval_set_mac_signin(&approval, false, None)
        .unwrap();
    assert!(!off.use_mac_signin && off.mac_signin_label.is_none());
    let tabs = RunningTabs::new();
    w.start(repo.path(), &runner, &tabs).unwrap();
    assert!(tabs.finish());
    assert_eq!(token_check(&w), "unset");
    assert_eq!(w.tokens.loads.load(Ordering::SeqCst), 0);

    // On, and then the approval is revoked: the switch went with it.
    w.service
        .approval_set_mac_signin(&approval, true, None)
        .unwrap();
    w.service.approval_revoke(&approval).unwrap();
    std::fs::remove_file(w.home("mini").join("claude.token_check")).unwrap();
    let tabs = RunningTabs::new();
    w.start(repo.path(), &runner, &tabs).unwrap();
    assert!(tabs.finish());
    assert_eq!(
        token_check(&w),
        "unset",
        "a revoked approval hands over nothing"
    );
    assert_eq!(w.tokens.loads.load(Ordering::SeqCst), 0);
    assert!(files_holding(&w.root(), FAKE_TOKEN).0.is_empty());
}

#[cfg(unix)]
#[test]
fn a_host_that_is_no_longer_the_approved_one_gets_no_sign_in() {
    let (w, runner, approval) = signed_in_world();
    w.service
        .approval_set_mac_signin(&approval, true, None)
        .unwrap();
    assert!(w.service.list().unwrap()[0]
        .last_probe
        .as_ref()
        .unwrap()
        .checks
        .iter()
        .any(|c| c.id == "claude_signin" && c.detail.contains("uses your Mac's sign-in")));

    // Its pinned key changes: the approval, and the switch with it, end.
    std::fs::write(pinned_file(&w), format!("mini.test {OTHER_HOST_KEY}\n")).unwrap();
    let after = w.service.approval_list(None).unwrap();
    assert!(after.approvals.is_empty());
    assert_eq!(after.ended[0].reason, "host_key_changed");
    assert!(
        !w.service.list().unwrap()[0]
            .last_probe
            .as_ref()
            .unwrap()
            .checks
            .iter()
            .any(|c| c.detail.contains("uses your Mac's sign-in")),
        "the label follows the switch"
    );
    assert_eq!(runner.alias, "mini");
}

#[cfg(unix)]
#[test]
fn no_token_in_the_keychain_is_a_refusal_not_an_empty_token() {
    let (w, runner, approval) = signed_in_world();
    // The switch cannot be turned on with nothing to hand over.
    *w.tokens.token.lock().unwrap() = None;
    assert_eq!(
        code_of(w.service.approval_set_mac_signin(&approval, true, None)),
        Code::RunnerNotReady
    );
    assert!(!w.service.approval_list(None).unwrap().approvals[0].use_mac_signin);

    // And a switch that is on when the token goes is refused at the start,
    // before anything is connected to or left on the host.
    *w.tokens.token.lock().unwrap() = Some(FAKE_TOKEN.to_string());
    w.service
        .approval_set_mac_signin(&approval, true, None)
        .unwrap();
    *w.tokens.token.lock().unwrap() = None;
    let repo = laptop();
    let before = w.log().len();
    let refused = w.start(repo.path(), &runner, &RunningTabs::new());
    let error = refused.expect_err("refused");
    assert_eq!(error.code(), Some(Code::RunnerNotReady));
    assert!(
        error.message().contains("no Claude sign-in token"),
        "{}",
        error.message()
    );
    // Reading where the alias goes (`ssh -G`, which connects to nothing and
    // logs no command) is all that was asked of ssh.
    let calls = w.log();
    assert!(
        calls[before..]
            .iter()
            .all(|(_, command)| command.is_empty()),
        "nothing was sent to the host: {:?}",
        &calls[before..]
    );
    assert!(w.registry().runners[0].sessions.is_empty());
}

#[cfg(unix)]
#[test]
fn turning_the_mac_sign_in_on_needs_the_person_to_confirm() {
    let (w, _runner, approval) = signed_in_world();
    w.yes.store(false, Ordering::SeqCst);
    assert_eq!(
        code_of(w.service.approval_set_mac_signin(&approval, true, None)),
        Code::Declined
    );
    assert!(!w.service.approval_list(None).unwrap().approvals[0].use_mac_signin);
    // Off asks nothing, so it works with the dialog saying no.
    assert!(w
        .service
        .approval_set_mac_signin(&approval, false, None)
        .is_ok());
}

#[cfg(unix)]
#[test]
fn a_pipe_that_is_missing_is_a_failure_and_never_a_file_holding_the_token() {
    let (w, _runner, _approval) = signed_in_world();
    // The command the Mac sends, run where there is no pipe: it must refuse.
    let command = RunnerService::token_pipe_command("0123456789abcdef", "cat").unwrap();
    let home = w.home("mini");
    let dir = home.join(".waylode-runner/sessions/0123456789abcdef");
    std::fs::create_dir_all(&dir).unwrap();
    let mut child = Command::new("sh")
        .args(["-c", &command])
        .current_dir(&home)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn_locked()
        .unwrap();
    use std::io::Write as _;
    let _ = child.stdin.take().unwrap().write_all(FAKE_TOKEN.as_bytes());
    assert!(!child.wait().unwrap().success());
    assert!(
        std::fs::read_dir(&dir).unwrap().next().is_none(),
        "nothing was created"
    );
    assert!(files_holding(&w.root(), FAKE_TOKEN).0.is_empty());
}

/// How many `ssh -G` calls (an empty command: they connect to nothing) the log holds.
fn config_reads(w: &World) -> usize {
    w.log()
        .iter()
        .filter(|(_, command)| command.is_empty())
        .count()
}

fn signin_line(w: &World) -> super::types::ProbeCheck {
    w.service.list().unwrap()[0]
        .last_probe
        .as_ref()
        .unwrap()
        .checks
        .iter()
        .find(|c| c.id == "claude_signin")
        .cloned()
        .expect("a sign-in line")
}

/// The list reads the approvals once for every runner, and asks ssh only about
/// a runner whose switch is on.
#[cfg(unix)]
#[test]
fn the_runners_list_scans_the_approvals_once_and_asks_ssh_only_when_the_switch_is_on() {
    let (w, _runner, approval) = signed_in_world();
    let reads = config_reads(&w);
    super::approval::SCANS.with(|scans| scans.set(0));
    w.service.list().unwrap();
    assert_eq!(
        super::approval::SCANS.with(|scans| scans.get()),
        1,
        "one scan, switch off"
    );
    assert_eq!(
        config_reads(&w),
        reads,
        "ssh was not asked about a host with the switch off"
    );

    w.service
        .approval_set_mac_signin(&approval, true, None)
        .unwrap();
    let reads = config_reads(&w);
    super::approval::SCANS.with(|scans| scans.set(0));
    let line = signin_line(&w);
    assert_eq!(
        super::approval::SCANS.with(|scans| scans.get()),
        1,
        "one scan, switch on"
    );
    assert_eq!(
        config_reads(&w),
        reads + 1,
        "one ssh -G for the one switched-on host"
    );
    assert!(line.detail.contains("uses your Mac's sign-in"), "{line:?}");
}

/// A host whose address could not be read just now is shown as not verified:
/// not as holding, and not as the host's own login either.
#[cfg(unix)]
#[test]
fn a_switched_on_host_that_cannot_be_read_is_not_verified_and_never_a_pass() {
    let (w, _runner, approval) = signed_in_world();
    w.service
        .approval_set_mac_signin(&approval, true, None)
        .unwrap();
    w.fail(
        "mini",
        "ssh: connect to host mini port 22: Connection refused",
    );
    let line = signin_line(&w);
    assert!(line.detail.contains("not verified just now"), "{line:?}");
    assert_ne!(line.status, super::types::CheckStatus::Pass, "{line:?}");
    assert!(!line.detail.contains("uses your Mac's sign-in"), "{line:?}");
}

/// A switched-on host whose alias now goes somewhere else was approved for the
/// old target: the list never says it uses the Mac's sign-in (that would be a
/// pass for the wrong machine), and it was read, so it is not "not verified".
#[cfg(unix)]
#[test]
fn a_switched_on_host_whose_target_changed_is_not_said_to_use_the_mac_sign_in() {
    let (w, _runner, approval) = signed_in_world();
    w.service
        .approval_set_mac_signin(&approval, true, None)
        .unwrap();
    assert!(signin_line(&w).detail.contains("uses your Mac's sign-in"));
    std::fs::write(w.root().join("runners/mini/proxy"), "jump.test").unwrap();
    let line = signin_line(&w);
    assert!(!line.detail.contains("uses your Mac's sign-in"), "{line:?}");
    assert!(
        !line.detail.contains("not verified just now"),
        "it was read, not unread: {line:?}"
    );
}

/// The approvals list is drawn when the panel opens, so a slow ssh
/// configuration holds it for the list's own short bound, not for the 20 s a
/// grant may wait. The host stays listed, as unverified.
#[cfg(unix)]
#[test]
fn the_approvals_list_is_bounded_by_the_listing_timeout_when_ssh_is_slow() {
    use super::approval::Tier;
    let (w, runner) = pinned_world();
    w.service
        .approval_grant(&runner.id, Tier::Host, None)
        .unwrap();
    w.hold("mini");
    let started = std::time::Instant::now();
    let listed = w.service.approval_list(None).unwrap();
    let took = started.elapsed();
    w.release("mini");
    assert!(
        took < std::time::Duration::from_secs(12),
        "the list waited {took:?}"
    );
    assert_eq!(
        listed.approvals.len(),
        1,
        "a slow host does not end its approval"
    );
    assert_eq!(listed.approvals[0].status, "unverified");
}

const WORK_TOKEN: &str = "test-token-work-account-0123456789";
const ALT_TOKEN: &str = "test-token-alt-account-0123456789";

fn token_proof(token: &str) -> String {
    format!("len={} sum={}", token.len(), cksum_of(token))
}

/// A host set to a named account hands that account's token, a start may pick
/// another saved account, and the list names the accounts without their tokens.
#[cfg(unix)]
#[test]
fn a_named_signin_account_reaches_the_agent_and_a_start_can_pick_another() {
    let (w, runner, approval) = signed_in_world();
    w.tokens.named.lock().unwrap().extend([
        ("work".to_string(), WORK_TOKEN.to_string()),
        ("alt".to_string(), ALT_TOKEN.to_string()),
    ]);
    let view = w
        .service
        .approval_set_mac_signin(&approval, true, Some("work"))
        .expect("turned on");
    assert_eq!(view.mac_signin_account.as_deref(), Some("work"));
    assert_eq!(
        view.mac_signin_label.as_deref(),
        Some("uses your Mac's sign-in (work)")
    );
    assert!(w.asked().last().unwrap().1.contains("the 'work' account"));
    let asked_before_starts = w.asked().len();

    let listed = w.service.approval_list(None).unwrap();
    let accounts = listed.signin_accounts.expect("listed");
    assert_eq!(
        accounts
            .iter()
            .map(|a| (a.name.as_str(), a.saved))
            .collect::<Vec<_>>(),
        vec![("alt", Some(true)), ("work", Some(true))]
    );
    assert_eq!(listed.mac_signin_token_saved, Some(true));

    let repo = laptop();
    let tabs = RunningTabs::new();
    w.start(repo.path(), &runner, &tabs).unwrap();
    assert!(tabs.finish());
    assert_eq!(
        token_check(&w),
        token_proof(WORK_TOKEN),
        "the host's account"
    );

    assert_eq!(
        w.asked().len(),
        asked_before_starts,
        "the host's own account asks nothing at a start"
    );

    std::fs::remove_file(w.home("mini").join("claude.token_check")).unwrap();
    let tabs = RunningTabs::new();
    w.start_as(repo.path(), &runner, &tabs, "claude", Some("work"))
        .unwrap();
    assert!(tabs.finish());
    assert_eq!(
        w.asked().len(),
        asked_before_starts,
        "picking the account the host was confirmed for asks nothing"
    );

    std::fs::remove_file(w.home("mini").join("claude.token_check")).unwrap();
    let tabs = RunningTabs::new();
    w.start_as(repo.path(), &runner, &tabs, "claude", Some("alt"))
        .unwrap();
    assert!(tabs.finish());
    assert_eq!(
        token_check(&w),
        token_proof(ALT_TOKEN),
        "the account picked for this start"
    );
    let asked = w.asked();
    assert_eq!(
        asked.len(),
        asked_before_starts + 1,
        "another account is a new grant, confirmed natively"
    );
    let (title, message) = asked.last().unwrap();
    assert_eq!(title, "Use another Claude account on this host?");
    assert!(message.contains("the 'alt' account's"), "{message}");
    assert!(
        message.contains("confirmed for the 'work' account"),
        "{message}"
    );
    assert!(!message.contains(ALT_TOKEN), "{message}");

    // Confirmed once is not confirmed for good: the next start asks again.
    std::fs::remove_file(w.home("mini").join("claude.token_check")).unwrap();
    let tabs = RunningTabs::new();
    w.start_as(repo.path(), &runner, &tabs, "claude", Some("alt"))
        .unwrap();
    assert!(tabs.finish());
    assert_eq!(w.asked().len(), asked_before_starts + 2);
    assert_eq!(
        *w.tokens.loaded.lock().unwrap(),
        vec![
            Some("work".to_string()),
            Some("work".to_string()),
            Some("alt".to_string()),
            Some("alt".to_string())
        ]
    );
    for token in [WORK_TOKEN, ALT_TOKEN, FAKE_TOKEN] {
        assert!(files_holding(&w.root(), token).0.is_empty());
        assert!(w.log().iter().all(|(_, command)| !command.contains(token)));
    }
}

/// A start that picks an account the host was not confirmed for, declined in
/// the native dialog, is refused before the Keychain is asked or anything is
/// prepared on the host. A page cannot answer that dialog, so a webview (a
/// popout included) cannot send another account's token on its own.
#[cfg(unix)]
#[test]
fn a_declined_account_for_a_start_sends_nothing() {
    let (w, runner, approval) = signed_in_world();
    w.tokens.named.lock().unwrap().extend([
        ("work".to_string(), WORK_TOKEN.to_string()),
        ("alt".to_string(), ALT_TOKEN.to_string()),
    ]);
    w.service
        .approval_set_mac_signin(&approval, true, Some("work"))
        .expect("turned on");
    w.yes.store(false, Ordering::SeqCst);
    let repo = laptop();
    let before = w.log().len();
    let error = w
        .start_as(
            repo.path(),
            &runner,
            &RunningTabs::new(),
            "claude",
            Some("alt"),
        )
        .expect_err("declined");
    assert_eq!(error.code(), Some(Code::Declined));
    assert!(
        error.message().contains("the 'alt' account"),
        "{}",
        error.message()
    );
    assert_eq!(
        w.tokens.loads.load(Ordering::SeqCst),
        0,
        "the Keychain was not asked"
    );
    assert!(
        w.log()[before..]
            .iter()
            .all(|(_, command)| !command.contains("token.pipe")),
        "nothing was prepared for a token"
    );
}

/// A host approved at host level and for a folder, each switched on with its
/// own account, does not guess between them: a start with no account picked
/// is refused naming both, and either confirmed account can be picked without
/// a new question.
#[cfg(unix)]
#[test]
fn approvals_that_disagree_on_the_account_are_not_guessed_between() {
    use super::approval::Tier;
    let (w, runner, host) = signed_in_world();
    w.tokens.named.lock().unwrap().extend([
        ("work".to_string(), WORK_TOKEN.to_string()),
        ("alt".to_string(), ALT_TOKEN.to_string()),
    ]);
    let home = w.home("mini");
    let folder = w
        .service
        .approval_grant(&runner.id, Tier::Folder, home.to_str())
        .expect("folder approved")
        .id;
    w.service
        .approval_set_mac_signin(&host, true, Some("work"))
        .expect("host on");
    w.service
        .approval_set_mac_signin(&folder, true, Some("alt"))
        .expect("folder on");
    let asked = w.asked().len();
    let repo = laptop();
    let error = w
        .start(repo.path(), &runner, &RunningTabs::new())
        .expect_err("ambiguous");
    assert_eq!(error.code(), Some(Code::RunnerNotReady));
    assert!(
        error
            .message()
            .contains("the 'alt' account and the 'work' account"),
        "{}",
        error.message()
    );
    assert_eq!(w.tokens.loads.load(Ordering::SeqCst), 0);
    for (pick, token) in [("alt", ALT_TOKEN), ("work", WORK_TOKEN)] {
        let tabs = RunningTabs::new();
        w.start_as(repo.path(), &runner, &tabs, "claude", Some(pick))
            .unwrap();
        assert!(tabs.finish());
        assert_eq!(token_check(&w), token_proof(token), "{pick}");
        std::fs::remove_file(w.home("mini").join("claude.token_check")).unwrap();
    }
    assert_eq!(w.asked().len(), asked, "both were confirmed for this host");
}

/// An account picked for a start on a host whose approval no longer holds
/// (expired here), or whose approvals cannot be read, is refused before the
/// Keychain is asked, never started on the host's own login.
#[cfg(unix)]
#[test]
fn an_account_picked_where_the_approval_does_not_hold_is_refused() {
    use super::approval::APPROVAL_TTL_MS;
    let (w, runner, approval) = signed_in_world();
    w.tokens
        .named
        .lock()
        .unwrap()
        .insert("work".to_string(), WORK_TOKEN.to_string());
    w.service
        .approval_set_mac_signin(&approval, true, Some("work"))
        .expect("turned on");
    let repo = laptop();
    w.advance(APPROVAL_TTL_MS + 1);
    let error = w
        .start_as(
            repo.path(),
            &runner,
            &RunningTabs::new(),
            "claude",
            Some("work"),
        )
        .expect_err("expired");
    assert_eq!(error.code(), Some(Code::RunnerNotReady));
    assert!(
        error.message().contains("the 'work' account"),
        "{}",
        error.message()
    );

    let (w, runner, approval) = signed_in_world();
    w.tokens
        .named
        .lock()
        .unwrap()
        .insert("work".to_string(), WORK_TOKEN.to_string());
    w.service
        .approval_set_mac_signin(&approval, true, Some("work"))
        .expect("turned on");
    let store = w.root().join(super::approval::STORE_DIR);
    std::fs::rename(&store, w.root().join("approvals-moved")).unwrap();
    std::fs::write(&store, "not a folder").unwrap();
    let error = w
        .start_as(
            repo.path(),
            &runner,
            &RunningTabs::new(),
            "claude",
            Some("work"),
        )
        .expect_err("unreadable");
    assert_eq!(error.code(), Some(Code::RunnerNotReady));
    assert_eq!(w.tokens.loads.load(Ordering::SeqCst), 0);
}

/// Picking an account never opts a host in: with the switch off, a start that
/// names an account is refused before anything is sent or read from the
/// Keychain, and so is an account picked for an agent that is not Claude.
#[cfg(unix)]
#[test]
fn picking_an_account_on_a_host_that_is_not_opted_in_is_refused() {
    let (w, runner, _approval) = signed_in_world();
    w.tokens
        .named
        .lock()
        .unwrap()
        .insert("work".to_string(), WORK_TOKEN.to_string());
    let repo = laptop();
    let before = w.log().len();
    let error = w
        .start_as(
            repo.path(),
            &runner,
            &RunningTabs::new(),
            "claude",
            Some("work"),
        )
        .expect_err("refused");
    assert_eq!(error.code(), Some(Code::RunnerNotReady));
    assert!(
        error.message().contains("the 'work' account"),
        "{}",
        error.message()
    );
    assert_eq!(
        w.tokens.loads.load(Ordering::SeqCst),
        0,
        "the Keychain was not asked"
    );
    assert!(
        w.log()[before..]
            .iter()
            .all(|(_, command)| !command.contains("token.pipe")),
        "nothing was prepared for a token"
    );

    let error = w
        .start_as(
            repo.path(),
            &runner,
            &RunningTabs::new(),
            "codex",
            Some("work"),
        )
        .expect_err("refused");
    assert_eq!(error.code(), Some(Code::InvalidConfig));

    let error = w
        .start_as(
            repo.path(),
            &runner,
            &RunningTabs::new(),
            "claude",
            Some("Not A Name"),
        )
        .expect_err("refused");
    assert_eq!(error.code(), Some(Code::InvalidConfig));
    assert_eq!(w.tokens.loads.load(Ordering::SeqCst), 0);
}

/// A named account whose token is gone is a refusal that names it, at the
/// switch and at the start, never a start with another account's token.
#[cfg(unix)]
#[test]
fn a_named_account_without_a_token_is_refused_by_name() {
    let (w, runner, approval) = signed_in_world();
    assert_eq!(
        code_of(
            w.service
                .approval_set_mac_signin(&approval, true, Some("work"))
        ),
        Code::RunnerNotReady,
        "nothing saved under 'work'"
    );
    w.tokens
        .named
        .lock()
        .unwrap()
        .insert("work".to_string(), WORK_TOKEN.to_string());
    w.service
        .approval_set_mac_signin(&approval, true, Some("work"))
        .unwrap();
    w.tokens.named.lock().unwrap().clear();
    let listed = w.service.approval_list(None).unwrap();
    assert_eq!(listed.signin_accounts.as_deref(), Some(&[][..]));

    let repo = laptop();
    let error = w
        .start(repo.path(), &runner, &RunningTabs::new())
        .expect_err("refused");
    assert_eq!(error.code(), Some(Code::RunnerNotReady));
    assert!(
        error.message().contains("the 'work' account"),
        "{}",
        error.message()
    );
    assert_eq!(token_check(&w), "never ran");

    let error = w
        .start_as(
            repo.path(),
            &runner,
            &RunningTabs::new(),
            "claude",
            Some("alt"),
        )
        .expect_err("refused");
    assert!(
        error.message().contains("the 'alt' account"),
        "{}",
        error.message()
    );
    assert!(files_holding(&w.root(), FAKE_TOKEN).0.is_empty());
}

/// Turning the switch off forgets the account: turned on again without one,
/// the host uses the unnamed token.
#[cfg(unix)]
#[test]
fn turning_the_switch_off_forgets_the_account() {
    let (w, runner, approval) = signed_in_world();
    w.tokens
        .named
        .lock()
        .unwrap()
        .insert("work".to_string(), WORK_TOKEN.to_string());
    w.service
        .approval_set_mac_signin(&approval, true, Some("work"))
        .unwrap();
    let off = w
        .service
        .approval_set_mac_signin(&approval, false, None)
        .unwrap();
    assert!(off.mac_signin_account.is_none() && off.mac_signin_label.is_none());
    let on = w
        .service
        .approval_set_mac_signin(&approval, true, None)
        .unwrap();
    assert!(on.mac_signin_account.is_none());
    assert_eq!(
        on.mac_signin_label.as_deref(),
        Some("uses your Mac's sign-in")
    );
    let repo = laptop();
    let tabs = RunningTabs::new();
    w.start(repo.path(), &runner, &tabs).unwrap();
    assert!(tabs.finish());
    assert_eq!(token_check(&w), token_proof(FAKE_TOKEN));
}

// ---------------------------------------------------------------- waylode-ptyd transport

#[test]
fn waylode_ptyd_transport_selector_and_path_validation() {
    use super::ptyd::{select_transport, SessionTransport};
    use super::registry::Tools;

    let base = Tools {
        git: "/usr/bin/git".into(),
        git_receive_pack: "/usr/lib/git-core/git-receive-pack".into(),
        git_upload_pack: "/usr/lib/git-core/git-upload-pack".into(),
        tmux: String::new(),
        waylode_ptyd: Some("/usr/local/bin/waylode-ptyd".into()),
        claude: Some("/usr/local/bin/claude".into()),
        codex: None,
        login_path: "/usr/local/bin:/usr/bin:/bin".into(),
        claude_version: None,
        claude_signed_in: None,
    };

    assert_eq!(
        select_transport(&base).unwrap(),
        SessionTransport::WaylodePtyd("/usr/local/bin/waylode-ptyd")
    );

    // When both are recorded, waylode-ptyd is preferred.
    let mut both = base.clone();
    both.tmux = "/usr/bin/tmux".into();
    assert_eq!(
        select_transport(&both).unwrap(),
        SessionTransport::WaylodePtyd("/usr/local/bin/waylode-ptyd")
    );

    // tmux-only runners stay on tmux.
    let mut tmux_only = base.clone();
    tmux_only.waylode_ptyd = None;
    tmux_only.tmux = "/usr/bin/tmux".into();
    assert_eq!(
        select_transport(&tmux_only).unwrap(),
        SessionTransport::Tmux("/usr/bin/tmux")
    );

    // Neither recorded fails closed with RunnerNotReady.
    let mut neither = base.clone();
    neither.waylode_ptyd = None;
    neither.tmux = String::new();
    assert_eq!(
        select_transport(&neither).unwrap_err().code,
        Code::RunnerNotReady
    );

    // Empty, relative, or multiline waylode_ptyd paths fail closed with RunnerNotReady
    // even when tmux is present.
    for bad in [
        "",
        "waylode-ptyd",
        "bin/waylode-ptyd",
        "/usr/local/bin/waylode-ptyd\nid",
        "/usr/local/bin/waylode-ptyd\r",
    ] {
        let mut t = both.clone();
        t.waylode_ptyd = Some(bad.into());
        assert_eq!(
            select_transport(&t).unwrap_err().code,
            Code::RunnerNotReady,
            "expected RunnerNotReady for {bad:?}"
        );
        assert_eq!(
            super::ssh::ptyd_connect_command(bad, true)
                .unwrap_err()
                .code,
            Code::RunnerNotReady,
            "ptyd_connect_command must reject {bad:?}"
        );
    }

    let cmd = super::ssh::ptyd_connect_command("/usr/local/bin/waylode-ptyd", true).unwrap();
    assert!(!cmd.contains("NO_TAKEOVER"), "{cmd}");
    #[cfg(unix)]
    assert!(super::ssh::ptyd_connect_command("/w", false)
        .unwrap()
        .contains(crate::terminal::host::takeover::RESPECT_ENV));
    let refresh = super::ssh::ptyd_connect_command("/usr/local/bin/waylode-ptyd", false).unwrap();
    assert!(
        refresh.contains(
            "exec env WAYLODE_CONNECT_NO_TAKEOVER=1 '/usr/local/bin/waylode-ptyd' connect "
        ),
        "{refresh}"
    );
    assert!(cmd.contains("umask 077"), "{cmd}");
    assert!(cmd.contains("$HOME/.waylode-runner/ptyd"), "{cmd}");
    assert!(
        cmd.contains(
            "exec '/usr/local/bin/waylode-ptyd' connect --dir \"$HOME/.waylode-runner/ptyd\""
        ),
        "{cmd}"
    );
}

#[cfg(unix)]
#[test]
fn invalid_waylode_ptyd_path_in_registry_fails_closed_before_spawning_ssh() {
    let w = World::new();
    let runner = w.add();
    let repo = laptop();
    let sid = "d1d1d1d1d1d1d1d1";
    w.inject_session(&runner.id, sid, repo.path(), SessionState::Active);

    let path = w.root().join(registry::FILE_NAME);
    for bad in ["", "relative/waylode-ptyd", "/usr/bin/waylode-ptyd\nwhoami"] {
        let mut raw: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        raw["runners"][0]["tools"]["waylode_ptyd"] = serde_json::Value::String(bad.into());
        std::fs::write(&path, serde_json::to_string(&raw).unwrap()).unwrap();

        let before = w.log().len();
        assert_eq!(
            code_of(w.start(repo.path(), &runner, &Recorder::new())),
            Code::StateUnusable,
            "start must reject tampered {bad:?}"
        );
        assert_eq!(
            code_of(w.service.stop(sid)),
            Code::StateUnusable,
            "stop must reject tampered {bad:?}"
        );
        assert_eq!(
            code_of(w.service.reconnect(sid, &Recorder::new())),
            Code::StateUnusable,
            "reconnect must reject tampered {bad:?}"
        );
        assert_eq!(
            w.log().len(),
            before,
            "invalid waylode_ptyd path {bad:?} must not spawn SSH"
        );
    }
}

#[cfg(unix)]
#[test]
fn remote_ptyd_client_multiplexes_rpcs_and_output_over_single_stream() {
    use super::ptyd::{RemotePtydClient, ViewBinding};
    use crate::terminal::host::bridge::bridge_streams;
    use crate::terminal::host::server::{serve_default_for_unit_test, ServeConfig};
    use crate::terminal::{OutputSink, Place, SpawnRequest};
    use std::os::unix::net::UnixStream;
    use std::time::Duration;

    let repo = laptop();
    let repo_canon = validate_repo(repo.path().to_str().unwrap())
        .unwrap()
        .to_string_lossy()
        .into_owned();

    // Real in-process waylode-ptyd daemon + stdio bridge connected to RemotePtydClient.
    let sock_dir = tempfile::Builder::new()
        .prefix("ptydt")
        .tempdir_in(std::env::temp_dir().canonicalize().unwrap())
        .unwrap();
    let dir_path = sock_dir.path().to_path_buf();
    let server_dir = dir_path.clone();
    let _server_thread = std::thread::spawn(move || {
        let _ = serve_default_for_unit_test(ServeConfig {
            dir: server_dir,
            idle_exit: Duration::from_secs(60),
            wakeups: None,
        });
    });

    let sock_path = dir_path.join(crate::terminal::host::socket_name(
        crate::terminal::host::PROTOCOL,
    ));
    let mut daemon_stream = None;
    assert!(
        crate::test_support::wait_until(Duration::from_secs(10), || {
            if let Ok(s) = UnixStream::connect(&sock_path) {
                daemon_stream = Some(s);
                true
            } else {
                false
            }
        }),
        "ptyd unit test server did not bind {}",
        sock_path.display()
    );
    let daemon_stream = daemon_stream.unwrap();

    let (client_end, bridge_end) = UnixStream::pair().unwrap();
    let bridge_read = bridge_end.try_clone().unwrap();
    let _bridge_thread = std::thread::spawn(move || {
        let _ = bridge_streams(bridge_read, bridge_end, daemon_stream);
    });

    let client_read = client_end.try_clone().unwrap();
    let client = RemotePtydClient::from_streams(
        "mini",
        "/usr/local/bin/waylode-ptyd",
        client_read,
        client_end,
    )
    .expect("Hello handshake succeeds");
    assert!(client.is_alive());
    assert!(client.list().unwrap().is_empty());

    let output = Arc::new(Mutex::new(Vec::<u8>::new()));
    let output_in = Arc::clone(&output);
    let sink = OutputSink::from_fn(move |_id, chunk| {
        if let Some(bytes) = chunk {
            output_in.lock().unwrap().extend_from_slice(bytes);
        }
        Ok(())
    });

    let remote_id = "wl-0123456789abcdef".to_string();
    let spawned = client
        .spawn(
            SpawnRequest {
                session_id: remote_id.clone(),
                place: Place::Repo {
                    repo_path: repo_canon,
                    start_dir: None,
                },
                rows: 24,
                cols: 80,
                program: Some("/bin/sh".into()),
                args: Some(vec!["-c".into(), "echo PTYD_READY; exec cat".into()]),
                env: None,
                run_id: None,
                parent_session_id: None,
                child_launcher: Some("claude".into()),
                child_title: None,
                token_hash_hex: None,
                isolation: None,
            },
            ViewBinding {
                local_id: "local-tab-1".into(),
                sink,
                events: None,
                on_exit: None,
            },
        )
        .expect("spawn over multiplexed stream succeeds");
    assert_eq!(spawned.id, "local-tab-1");

    assert!(
        crate::test_support::wait_until(Duration::from_secs(10), || {
            String::from_utf8_lossy(&output.lock().unwrap()).contains("PTYD_READY")
        }),
        "expected PTYD_READY in output, got: {:?}",
        String::from_utf8_lossy(&output.lock().unwrap())
    );

    // Concurrent RPC (`list`) on the SAME persistent client while the tab is live.
    let listed = client.list().expect("list while streaming succeeds");
    assert!(
        listed
            .iter()
            .any(|item| item.id == remote_id && !item.ending),
        "expected {remote_id} in {listed:?}"
    );

    // Write + resize + ack over the same stream.
    client.resize(&remote_id, 30, 100).expect("resize succeeds");
    client
        .write(&remote_id, b"PING_OVER_PTYD\n")
        .expect("write succeeds");
    assert!(
        crate::test_support::wait_until(Duration::from_secs(10), || {
            String::from_utf8_lossy(&output.lock().unwrap()).contains("PING_OVER_PTYD")
        }),
        "expected echoed input in output, got: {:?}",
        String::from_utf8_lossy(&output.lock().unwrap())
    );

    // Detach keeps the remote session alive; reattach does not spawn a second process.
    client
        .detach(&remote_id, "local-tab-1")
        .expect("detach succeeds");
    assert!(
        client
            .list()
            .unwrap()
            .iter()
            .any(|item| item.id == remote_id),
        "session stays alive after detach"
    );

    let output2 = Arc::new(Mutex::new(Vec::<u8>::new()));
    let output2_in = Arc::clone(&output2);
    let sink2 = OutputSink::from_fn(move |_id, chunk| {
        if let Some(bytes) = chunk {
            output2_in.lock().unwrap().extend_from_slice(bytes);
        }
        Ok(())
    });
    let attached = client
        .attach(
            &remote_id,
            24,
            80,
            ViewBinding {
                local_id: "local-tab-2".into(),
                sink: sink2,
                events: None,
                on_exit: None,
            },
        )
        .expect("attach succeeds");
    assert_eq!(attached.id, "local-tab-2");
    client
        .write(&remote_id, b"AFTER_REATTACH\n")
        .expect("write after reattach succeeds");
    assert!(
        crate::test_support::wait_until(Duration::from_secs(10), || {
            String::from_utf8_lossy(&output2.lock().unwrap()).contains("AFTER_REATTACH")
        }),
        "expected AFTER_REATTACH after reattach, got: {:?}",
        String::from_utf8_lossy(&output2.lock().unwrap())
    );

    // Opening it in a third tab while the second still shows it: the real host
    // refuses a held session, so the second has to give it up first.
    let output3 = Arc::new(Mutex::new(Vec::<u8>::new()));
    let output3_in = Arc::clone(&output3);
    let third_ended = Arc::new(Mutex::new(0usize));
    let third_ended_in = Arc::clone(&third_ended);
    let second = client.handle_for(remote_id.clone(), "local-tab-2".into());
    client
        .attach(
            &remote_id,
            24,
            80,
            ViewBinding {
                local_id: "local-tab-3".into(),
                sink: OutputSink::from_fn(move |_id, chunk| {
                    if let Some(bytes) = chunk {
                        output3_in.lock().unwrap().extend_from_slice(bytes);
                    }
                    Ok(())
                }),
                events: None,
                on_exit: Some(Arc::new(move |_| *third_ended_in.lock().unwrap() += 1)),
            },
        )
        .expect("a session a tab shows can be opened in another");
    // Closing the tab that lost it leaves the one that has it alone.
    assert_eq!(second.detach(), Ok(false));
    assert!(second.write(b"FROM_THE_OLD_TAB\n").is_err());
    client
        .write(&remote_id, b"AFTER_TAKEOVER\n")
        .expect("write after the take-over succeeds");
    assert!(
        crate::test_support::wait_until(Duration::from_secs(10), || {
            String::from_utf8_lossy(&output3.lock().unwrap()).contains("AFTER_TAKEOVER")
        }),
        "the new tab gets no output: {:?}",
        String::from_utf8_lossy(&output3.lock().unwrap())
    );
    assert_eq!(*third_ended.lock().unwrap(), 0);

    // Kill removes the session, and the host's exit ends the tab showing it.
    client.kill(&remote_id).expect("kill succeeds");
    assert_eq!(*third_ended.lock().unwrap(), 1, "the tab was not ended");
    assert!(
        crate::test_support::wait_until(Duration::from_secs(10), || {
            client
                .list()
                .map(|items| items.iter().all(|item| item.id != remote_id || item.ending))
                .unwrap_or(false)
        }),
        "session was not removed after kill"
    );
    client.close();
}

/// A minimal PROTOCOL = 6 `waylode-ptyd` test double for `fake-ssh` tests.
/// Speaks binary framed PROTOCOL = 6 on stdio, persists live session PIDs under
/// `--dir`, and runs the real `/bin/sh start.sh` subprocesses so agent startup
/// and Mac token pipe delivery execute end-to-end without `tmux`.
#[cfg(unix)]
const FAKE_WAYLODE_PTYD: &str = r#"#!/usr/bin/env python3
import json, os, signal, struct, subprocess, sys, threading

args = sys.argv[1:]
if "--version" in args:
    print("waylode-ptyd 0.1.0")
    sys.exit(0)
if "--help" in args or "-h" in args:
    print("waylode-ptyd connect --dir <DIR>")
    sys.exit(0)

if not args or args[0] != "connect":
    sys.stderr.write(f"unexpected args: {args}\n")
    sys.exit(2)

state_dir = os.path.join(os.environ.get("HOME", "/tmp"), ".waylode-runner", "ptyd")
for i, a in enumerate(args):
    if a == "--dir" and i + 1 < len(args):
        state_dir = args[i + 1]
os.makedirs(state_dir, exist_ok=True)
state_file = os.path.join(state_dir, "sessions.json")

lock = threading.Lock()
procs = {}

def pid_alive(pid):
    try:
        os.kill(pid, 0)
        return True
    except OSError:
        return False

def load_state():
    try:
        with open(state_file, "r") as f:
            data = json.load(f)
    except Exception:
        data = {}
    live = {}
    for sid, info in data.items():
        if pid_alive(info["pid"]):
            live[sid] = info
    return live

def save_state(data):
    tmp = state_file + ".tmp"
    with open(tmp, "w") as f:
        json.dump(data, f)
    os.replace(tmp, state_file)

write_lock = threading.Lock()
out = sys.stdout.buffer
inp = sys.stdin.buffer

def write_frame(header_obj, payload=b""):
    hdr = json.dumps(header_obj).encode("utf-8")
    buf = struct.pack(">I", len(hdr)) + hdr + struct.pack(">I", len(payload)) + payload
    with write_lock:
        out.write(buf)
        out.flush()

def read_exact(n):
    chunks = []
    rem = n
    while rem > 0:
        c = inp.read(rem)
        if not c:
            return None
        chunks.append(c)
        rem -= len(c)
    return b"".join(chunks)

def read_frame():
    raw_hlen = read_exact(4)
    if raw_hlen is None:
        return None
    (hlen,) = struct.unpack(">I", raw_hlen)
    hdr = read_exact(hlen)
    if hdr is None:
        return None
    raw_plen = read_exact(4)
    if raw_plen is None:
        return None
    (plen,) = struct.unpack(">I", raw_plen)
    payload = read_exact(plen) if plen > 0 else b""
    if payload is None:
        return None
    return json.loads(hdr.decode("utf-8")), payload

def pump_output(sid, proc):
    try:
        while True:
            chunk = proc.stdout.read(4096)
            if not chunk:
                break
            write_frame({"kind": "output", "session": sid}, chunk)
    except Exception:
        pass

while True:
    frame = read_frame()
    if frame is None:
        break
    env_req, payload = frame
    req_id = env_req["id"]
    op = env_req["op"]
    if op == "hello":
        with lock:
            st = load_state()
        write_frame({
            "kind": "reply",
            "id": req_id,
            "ok": {
                "protocol": 6,
                "build": "fake-waylode-ptyd",
                "pid": os.getpid(),
                "sessions": len(st),
            },
        })
    elif op == "list":
        with lock:
            st = load_state()
            save_state(st)
            items = [
                {
                    "id": sid,
                    "shell": info["shell"],
                    "cwd": info["cwd"],
                    "repo": info["repo"],
                    "launcher": info.get("launcher"),
                    "run_id": None,
                    "detached": info.get("detached", False),
                    "ending": False,
                }
                for sid, info in st.items()
            ]
        write_frame({"kind": "reply", "id": req_id, "ok": items})
    elif op == "spawn":
        req = env_req["request"]
        sid = req["session_id"]
        place = req["place"]
        cwd = place.get("repo_path") or place.get("cwd")
        prog = req.get("program") or "/bin/sh"
        argv = [prog] + (req.get("args") or [])
        child_env = os.environ.copy()
        for k, v in (req.get("env") or {}).items():
            child_env[k] = v
        proc = subprocess.Popen(
            argv,
            cwd=cwd,
            stdin=subprocess.PIPE,
            stdout=subprocess.PIPE,
            stderr=subprocess.STDOUT,
            env=child_env,
            start_new_session=True,
        )
        with lock:
            procs[sid] = proc
            st = load_state()
            st[sid] = {
                "pid": proc.pid,
                "shell": prog,
                "cwd": cwd,
                "repo": cwd,
                "launcher": req.get("child_launcher"),
                "detached": False,
            }
            save_state(st)
        threading.Thread(target=pump_output, args=(sid, proc), daemon=True).start()
        write_frame({
            "kind": "reply",
            "id": req_id,
            "ok": {
                "spawned": {
                    "id": sid,
                    "shell": prog,
                    "cwd": cwd,
                    "isolation": None,
                },
                "process": [proc.pid, prog],
                "process_error": None,
            },
        })
    elif op == "attach":
        sid = env_req["session"]
        with lock:
            st = load_state()
            info = st.get(sid)
            if info:
                info["detached"] = False
                save_state(st)
        if not info:
            write_frame({"kind": "reply", "id": req_id, "error": f"session {sid} not found"})
        else:
            write_frame({
                "kind": "reply",
                "id": req_id,
                "ok": {
                    "id": sid,
                    "shell": info["shell"],
                    "cwd": info["cwd"],
                    "isolation": None,
                },
            })
    elif op == "kill":
        sid = env_req["session"]
        with lock:
            st = load_state()
            info = st.pop(sid, None)
            save_state(st)
            proc = procs.pop(sid, None)
        if info:
            try:
                os.killpg(info["pid"], signal.SIGTERM)
            except OSError:
                try:
                    os.kill(info["pid"], signal.SIGTERM)
                except OSError:
                    pass
        if proc:
            try:
                proc.wait(timeout=2)
            except Exception:
                pass
        write_frame({"kind": "reply", "id": req_id, "ok": True})
    elif op == "detach":
        sid = env_req["session"]
        with lock:
            st = load_state()
            if sid in st:
                st[sid]["detached"] = True
                save_state(st)
        write_frame({"kind": "reply", "id": req_id, "ok": True})
    elif op in ("write", "resize", "ack"):
        write_frame({"kind": "reply", "id": req_id, "ok": True})
    else:
        write_frame({"kind": "reply", "id": req_id, "error": f"unsupported op {op}"})
"#;

/// A `TabSpawner` that drives `TabTransport::RemotePtyd` directly over
/// `RemotePtydClient::spawn` / `RemotePtydClient::attach`, mirroring `TauriSpawner`.
#[cfg(unix)]
struct PtydTabSpawner {
    tabs: Mutex<Vec<TabSpec>>,
    seq: std::sync::atomic::AtomicUsize,
}

#[cfg(unix)]
impl PtydTabSpawner {
    fn new() -> Self {
        Self {
            tabs: Mutex::new(Vec::new()),
            seq: std::sync::atomic::AtomicUsize::new(1),
        }
    }

    fn last(&self) -> TabSpec {
        self.tabs.lock().unwrap().last().cloned().unwrap()
    }
}

#[cfg(unix)]
impl TabSpawner for PtydTabSpawner {
    fn spawn(&self, tab: &TabSpec) -> Result<TerminalSpawned, CommandError> {
        use super::ptyd::ViewBinding;
        use super::service::TabTransport;
        use crate::terminal::{OutputSink, Place, SpawnRequest};

        self.tabs.lock().unwrap().push(tab.clone());
        let local_id = format!("ptyd-tab-{}", self.seq.fetch_add(1, Ordering::SeqCst));
        match &tab.transport {
            TabTransport::RemotePtyd {
                client,
                remote_session_id,
                remote_worktree,
                remote_start_script,
                create,
            } => {
                let binding = ViewBinding {
                    local_id: local_id.clone(),
                    sink: OutputSink::from_fn(|_, _| Ok(())),
                    events: None,
                    on_exit: None,
                };
                if *create {
                    let worktree = remote_worktree
                        .as_deref()
                        .ok_or_else(|| CommandError::plain("missing remote_worktree"))?;
                    let script = remote_start_script
                        .as_deref()
                        .ok_or_else(|| CommandError::plain("missing remote_start_script"))?;
                    client
                        .spawn(
                            SpawnRequest {
                                session_id: remote_session_id.clone(),
                                place: Place::Repo {
                                    repo_path: worktree.to_string(),
                                    start_dir: None,
                                },
                                rows: 24,
                                cols: 80,
                                program: Some("/bin/sh".into()),
                                args: Some(vec![script.to_string()]),
                                env: None,
                                run_id: None,
                                parent_session_id: None,
                                child_launcher: Some(tab.launcher.clone()),
                                child_title: None,
                                token_hash_hex: None,
                                isolation: None,
                            },
                            binding,
                        )
                        .map_err(|e| CommandError::plain(e.message))
                } else {
                    client
                        .attach(remote_session_id, 24, 80, binding)
                        .map_err(|e| CommandError::plain(e.message))
                }
            }
            TabTransport::SshPty => Ok(TerminalSpawned {
                id: local_id,
                shell: tab.program.clone(),
                cwd: tab.repo_path.clone(),
                isolation: None,
            }),
        }
    }
}

/// A `fake-claude` that records how many times it ran and stays alive until killed.
#[cfg(unix)]
const FAKE_CLAUDE_STAY_UP: &str = r#"#!/bin/sh
if [ "$1" = "--version" ]; then
  echo "2.1.251 (Claude Code)"
  exit 0
fi
if [ "$1" = "auth" ] || [ "$1" = "plugin" ]; then
  exit 0
fi
echo run >> "$HOME/claude.runs"
if [ -n "${CLAUDE_CODE_OAUTH_TOKEN+x}" ]; then
  sum=$(printf %s "$CLAUDE_CODE_OAUTH_TOKEN" | cksum | cut -d' ' -f1)
  printf 'len=%s sum=%s\n' "${#CLAUDE_CODE_OAUTH_TOKEN}" "$sum" > "$HOME/claude.token_check"
else
  printf 'unset\n' > "$HOME/claude.token_check"
fi
exec sleep 120
"#;

#[cfg(unix)]
fn setup_tmuxless_ptyd_machine(w: &World, alias: &str) {
    let base = w.root().join("runners").join(alias);
    write_exec(&base.join("bin/waylode-ptyd"), FAKE_WAYLODE_PTYD);
    write_exec(&base.join("bin/claude"), FAKE_CLAUDE_STAY_UP);
    write_exec(&base.join("bin/df"), FAKE_DF);
    // Build a clean sysbin containing POSIX tools + git + python3, explicitly
    // omitting `tmux` even when `/usr/bin/tmux` is installed on the host.
    let sysbin = base.join("sysbin");
    std::fs::create_dir_all(&sysbin).unwrap();
    for tool in [
        "sh",
        "env",
        "git",
        "git-receive-pack",
        "git-upload-pack",
        "awk",
        "sed",
        "grep",
        "cat",
        "mkdir",
        "chmod",
        "rm",
        "mkfifo",
        "head",
        "tail",
        "wc",
        "tr",
        "cksum",
        "sleep",
        "uname",
        "id",
        "pwd",
        "dirname",
        "basename",
        "ln",
        "cp",
        "mv",
        "touch",
        "cut",
        "printf",
        "python3",
    ] {
        for dir in ["/usr/bin", "/bin", "/usr/local/bin", "/opt/pyenv/shims"] {
            let candidate = Path::new(dir).join(tool);
            if candidate.exists() {
                let link = sysbin.join(tool);
                if !link.exists() {
                    let _ = std::os::unix::fs::symlink(&candidate, &link);
                }
                break;
            }
        }
    }
    let clean_path = format!("{}:{}", base.join("bin").display(), sysbin.display());
    let login_shell = format!(
        "#!/bin/sh\nPATH='{clean_path}'\nexport PATH\nif [ \"$1\" = \"-l\" ]; then shift; fi\nif [ \"$1\" = \"-c\" ]; then shift; exec /bin/sh -c \"$1\"; fi\nexec /bin/sh \"$@\"\n"
    );
    write_exec(&base.join("bin/login-shell"), &login_shell);
    let _ = std::fs::remove_file(base.join("bin/tmux"));
    std::fs::create_dir_all(base.join("home")).unwrap();
}

#[cfg(unix)]
#[test]
fn tmuxless_waylode_ptyd_runner_full_lifecycle() {
    use super::service::TabTransport;
    use std::time::Duration;

    let w = World::new();
    setup_tmuxless_ptyd_machine(&w, "headless");
    w.yes.store(true, Ordering::SeqCst);
    let runner = w
        .service
        .add("headless", Some("Headless Pod"), None)
        .expect("tmux-less waylode-ptyd runner is added");
    let probe = runner.last_probe.as_ref().unwrap();
    assert!(probe.ready, "{:?}", probe.checks);
    assert_eq!(
        probe
            .checks
            .iter()
            .find(|c| c.id == "waylode_ptyd")
            .unwrap()
            .status,
        CheckStatus::Pass
    );
    let stored_tools = w.registry().runners[0].tools.clone().unwrap();
    assert!(
        stored_tools
            .waylode_ptyd
            .as_deref()
            .is_some_and(|p| p.ends_with("runners/headless/bin/waylode-ptyd")),
        "{stored_tools:?}"
    );
    // Simulate a truly tmux-less host even when `/usr/bin/tmux` is installed on
    // the local test machine (`probe.v1.sh` appends inherited `$PATH`).
    {
        let reg_path = w.root().join(registry::FILE_NAME);
        let mut file = registry::load(Some(&reg_path)).unwrap();
        file.runners[0].tools.as_mut().unwrap().tmux = String::new();
        registry::save(Some(&reg_path), &file).unwrap();
    }
    assert_eq!(w.registry().runners[0].tools.as_ref().unwrap().tmux, "");

    let repo = laptop();
    let spawner = PtydTabSpawner::new();
    let sid = w
        .start(repo.path(), &runner, &spawner)
        .expect("start succeeds on tmux-less waylode-ptyd runner");

    let first_tab = spawner.last();
    match &first_tab.transport {
        TabTransport::RemotePtyd {
            remote_session_id,
            remote_worktree,
            remote_start_script,
            create,
            ..
        } => {
            assert_eq!(remote_session_id, &format!("wl-{sid}"));
            assert!(*create);
            assert!(remote_worktree.as_deref().unwrap().ends_with(&sid));
            assert!(remote_start_script
                .as_deref()
                .unwrap()
                .ends_with("start.sh"));
        }
        other => panic!("expected TabTransport::RemotePtyd, got {other:?}"),
    }

    // Wait for fake-claude to start inside the remote session.
    let runs_file = w.home("headless").join("claude.runs");
    assert!(
        crate::test_support::wait_until(Duration::from_secs(10), || runs_file.exists()),
        "agent did not start under waylode-ptyd"
    );

    // No tmux command was ever issued and no GITPULSE_* env var leaked into SSH.
    assert!(
        w.log().iter().all(|(_, cmd)| !cmd.contains("tmux")),
        "tmux must never be invoked on a waylode-ptyd runner: {:?}",
        w.log()
    );
    let leaked_names =
        std::fs::read_to_string(w.root().join("runners/ssh.names")).unwrap_or_default();
    assert!(
        leaked_names.trim().is_empty(),
        "GITPULSE_* env leaked to SSH: {leaked_names:?}"
    );

    // Liveness check reports live via Request::List on the same persistent stream.
    let listed = w.service.sessions(None).unwrap();
    let view = listed.iter().find(|s| s.id == sid).unwrap();
    assert_eq!(view.liveness, "live");

    // Reconnect reattaches via Request::Attach without running start.sh or claude again.
    w.service
        .reconnect(&sid, &spawner)
        .expect("reconnect succeeds");
    let second_tab = spawner.last();
    match &second_tab.transport {
        TabTransport::RemotePtyd {
            remote_session_id,
            remote_worktree,
            remote_start_script,
            create,
            ..
        } => {
            assert_eq!(remote_session_id, &format!("wl-{sid}"));
            assert!(!create);
            assert!(remote_worktree.is_none());
            assert!(remote_start_script.is_none());
        }
        other => panic!("expected TabTransport::RemotePtyd on reconnect, got {other:?}"),
    }
    let run_count = std::fs::read_to_string(&runs_file).unwrap().lines().count();
    assert_eq!(run_count, 1, "reconnect must not re-run the agent");

    // Single-client invariant: only ONE `waylode-ptyd connect` SSH stream was opened.
    let connect_calls = w
        .log()
        .into_iter()
        .filter(|(_, cmd)| cmd.contains("connect --dir"))
        .count();
    assert_eq!(
        connect_calls, 1,
        "expected a single persistent waylode-ptyd connect stream, saw {connect_calls}"
    );

    // Cleanup is refused while live.
    assert_eq!(code_of(w.service.cleanup(&sid)), Code::SessionRunning);

    // Stop kills the session via Request::List + Request::Kill and transitions to Ended.
    let stopped = w.service.stop(&sid).unwrap();
    assert_eq!(stopped.result, "stopped");
    assert_eq!(w.session_state(&sid), Some(SessionState::Ended));

    // Reconnect refuses an ended session.
    assert_eq!(
        code_of(w.service.reconnect(&sid, &spawner)),
        Code::UnknownSession
    );

    // Stopping a missing session maps to not_running.
    let missing_sid = "e1e1e1e1e1e1e1e1";
    w.inject_session(&runner.id, missing_sid, repo.path(), SessionState::Active);
    let missing = w.service.stop(missing_sid).unwrap();
    assert_eq!(missing.result, "not_running");
    assert_eq!(
        w.session_state(missing_sid),
        Some(SessionState::StopPending)
    );

    // Unreachable stop stays StopPending and tick_once finishes it once reachable.
    let sid2 = w.start(repo.path(), &runner, &spawner).unwrap();
    if let TabTransport::RemotePtyd { client, .. } = &spawner.last().transport {
        client.close();
    }
    w.fail(
        "headless",
        "ssh: connect to host headless.test port 22: Connection timed out\n",
    );
    let unreach = w.service.stop(&sid2).unwrap();
    assert_eq!(unreach.result, "unreachable");
    assert_eq!(w.session_state(&sid2), Some(SessionState::StopPending));

    w.heal("headless");
    let report = w.service.tick_once();
    assert_eq!(report.stopped, 1, "{report:?}");
    assert_eq!(w.session_state(&sid2), Some(SessionState::Ended));

    // Cleanup removes the remote checkout and session files after stop.
    w.yes.store(true, Ordering::SeqCst);
    w.service.cleanup(&sid).unwrap();
    assert!(!w
        .runner_dir("headless")
        .join("worktrees")
        .join(&sid)
        .exists());
    assert!(!w
        .runner_dir("headless")
        .join("sessions")
        .join(&sid)
        .exists());
    w.service.cleanup(&sid2).unwrap();
    w.advance(10 * 60_000);
    for _ in 0..2 {
        w.advance(60_000);
        w.service.tick_once();
    }
    assert_eq!(w.session_state(missing_sid), Some(SessionState::Ended));
}

#[cfg(unix)]
#[test]
fn tmuxless_waylode_ptyd_runner_delivers_mac_token_via_pipe() {
    use super::approval::Tier;
    use std::time::Duration;

    let w = World::new();
    setup_tmuxless_ptyd_machine(&w, "headless");
    const HEADLESS_KEY: &str =
        "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAINO433JTa7WVDnZXmYOdA2EWsfSTN2Wh5VXySDKppUMC";
    w.host_key("headless", HEADLESS_KEY);
    w.yes.store(true, Ordering::SeqCst);
    let runner = w
        .service
        .add_with_pins(
            "headless",
            Some("Headless Pod"),
            AddPins {
                host_public_key: Some(HEADLESS_KEY),
                host_ca_line: None,
            },
        )
        .expect("pinned tmux-less runner added");
    *w.tokens.token.lock().unwrap() = Some(FAKE_TOKEN.to_string());
    let approval = w
        .service
        .approval_grant(&runner.id, Tier::Host, None)
        .expect("approved");
    w.service
        .approval_set_mac_signin(&approval.id, true, None)
        .expect("mac signin enabled");

    let repo = laptop();
    let spawner = PtydTabSpawner::new();
    let sid = w
        .start(repo.path(), &runner, &spawner)
        .expect("start with Mac token pipe succeeds on waylode-ptyd runner");

    // The shell makes the file before it writes the line, so the line is waited for.
    let check_path = w.home("headless").join("claude.token_check");
    let mut got = String::new();
    assert!(
        crate::test_support::wait_until(Duration::from_secs(10), || {
            got = std::fs::read_to_string(&check_path).unwrap_or_default();
            got.ends_with('\n')
        }),
        "fake-claude did not receive token via pipe: {got:?}"
    );
    assert_eq!(got.trim(), token_proof(FAKE_TOKEN));

    // Token never landed on disk or in ssh.log.
    assert!(
        files_holding(&w.root(), FAKE_TOKEN).0.is_empty(),
        "token leaked into a file"
    );
    assert!(
        !w.runner_dir("headless")
            .join("sessions")
            .join(&sid)
            .join("token.pipe")
            .exists(),
        "token.pipe must be removed once read"
    );

    w.service.stop(&sid).unwrap();
}

// ------------------------------------------------- container runners and tmux

/// A container's `exec -i` allocates no terminal, so a tmux tab attached
/// through it has no TTY. A container runner whose probe recorded tmux and no
/// `waylode-ptyd` is refused at start, by name, before anything is sent to it;
/// the same tools on an SSH runner still start.
#[cfg(unix)]
#[test]
fn a_container_runner_with_only_tmux_is_refused_before_anything_is_sent() {
    use super::provision::RunnerTransport;
    let w = World::new();
    let repo = laptop();
    let runner = w.add();
    let tools = w.registry().runners[0].tools.clone().expect("probed tools");
    assert!(tools.waylode_ptyd.is_none(), "the fake runner has no ptyd");
    let container = "c".repeat(64);
    let owned = w.root().join("pins");
    std::fs::create_dir_all(&owned).unwrap();
    let (config, known_hosts) = (owned.join("r.ssh_config"), owned.join("r.known_hosts"));
    std::fs::write(&config, "Host mini\n").unwrap();
    std::fs::write(&known_hosts, "mini ssh-ed25519 AAAA\n").unwrap();
    for transport in [
        RunnerTransport::OciExec {
            runtime: "podman".into(),
            container: container.clone(),
            user: Some("waylode".into()),
            workdir: Some("/home/waylode".into()),
        },
        RunnerTransport::OciRemoteExec {
            runtime: "docker".into(),
            container: container.clone(),
            user: Some("waylode".into()),
            workdir: Some("/home/waylode".into()),
        },
    ] {
        let path = w.root().join(registry::FILE_NAME);
        let mut file = registry::load(Some(&path)).unwrap();
        let record = &mut file.runners[0];
        record.transport = transport.clone();
        record.ssh = SshRef {
            config: None,
            config_file: Some(config.to_str().unwrap().into()),
            known_hosts_file: Some(known_hosts.to_str().unwrap().into()),
        };
        registry::save(Some(&path), &file).unwrap();

        let before = w.connections();
        let spawner = Recorder::new();
        let refused = w.start(repo.path(), &runner, &spawner);
        let error = refused.expect_err("a tmux-only container runner must not start");
        assert_eq!(error.code(), Some(Code::RunnerNotReady), "{transport:?}");
        assert!(
            error.message().contains("tmux") && error.message().contains("waylode-ptyd"),
            "{}",
            error.message()
        );
        assert_eq!(w.connections(), before, "{transport:?} reached the runner");
        assert_eq!(spawner.count(), 0, "a tab was opened for {transport:?}");
        assert!(w.registry().runners[0].sessions.is_empty());
    }
}

/// An oci_remote runner with `waylode-ptyd` in its image: start, reconnect and
/// stop go over the runner's pinned ssh and then the host runtime's `exec -i`
/// into the pinned container, through one `waylode-ptyd connect` stream. Every
/// command the host's shell receives is that `exec`, so nothing of the session
/// runs or lands on the host outside the container, and a changed host key
/// stops the next start before anything reaches the runtime.
#[cfg(unix)]
#[test]
fn oci_remote_ptyd_session_runs_inside_the_container_over_pinned_ssh() {
    use super::provision::RunnerTransport;
    use super::service::TabTransport;
    use std::time::Duration;

    let w = World::new();
    setup_tmuxless_ptyd_machine(&w, "headless");
    w.yes.store(true, Ordering::SeqCst);
    let runner = w
        .service
        .add("headless", Some("Headless Pod"), None)
        .expect("the probe passes");

    // The host: the fake runtime as `podman`, one container pinned by its ID,
    // and a strict host key that the runner's own known_hosts pins.
    let machine = w.root().join("runners/headless");
    write_exec(
        &machine.join("bin/podman"),
        include_str!("testdata/fake-oci-runtime"),
    );
    let id = "c0de".repeat(16);
    let container_home = machine.join("containers").join(&id).join("home");
    std::fs::create_dir_all(&container_home).unwrap();
    std::fs::write(machine.join("hostkey"), HOST_KEY).unwrap();
    let pins = w.root().join("pins");
    std::fs::create_dir_all(&pins).unwrap();
    let (config, known_hosts) = (pins.join("r.ssh_config"), pins.join("r.known_hosts"));
    std::fs::write(&config, "Host headless\n  HostName headless.test\n").unwrap();
    std::fs::write(&known_hosts, format!("headless {HOST_KEY}\n")).unwrap();
    {
        let path = w.root().join(registry::FILE_NAME);
        let mut file = registry::load(Some(&path)).unwrap();
        let record = &mut file.runners[0];
        record.transport = RunnerTransport::OciRemoteExec {
            runtime: "podman".into(),
            container: id.clone(),
            user: Some("waylode".into()),
            workdir: Some("/home/waylode".into()),
        };
        record.ssh = SshRef {
            config: None,
            config_file: Some(config.to_str().unwrap().into()),
            known_hosts_file: Some(known_hosts.to_str().unwrap().into()),
        };
        record.tools.as_mut().unwrap().tmux = String::new();
        registry::save(Some(&path), &file).unwrap();
    }
    let before = w.log().len();

    let repo = laptop();
    let spawner = PtydTabSpawner::new();
    let sid = w
        .start(repo.path(), &runner, &spawner)
        .expect("a session starts in the container");
    assert!(
        matches!(
            &spawner.last().transport,
            TabTransport::RemotePtyd { create: true, .. }
        ),
        "{:?}",
        spawner.last().transport
    );
    assert!(
        crate::test_support::wait_until(Duration::from_secs(10), || container_home
            .join("claude.runs")
            .exists()),
        "the agent did not start in the container"
    );
    assert!(container_home
        .join(".waylode-runner/worktrees")
        .join(&sid)
        .is_dir());
    assert!(!w.home("headless").join("claude.runs").exists());
    assert!(!w
        .runner_dir("headless")
        .join("worktrees")
        .join(&sid)
        .exists());

    w.service.reconnect(&sid, &spawner).expect("reconnect");
    assert!(matches!(
        &spawner.last().transport,
        TabTransport::RemotePtyd { create: false, .. }
    ));
    assert_eq!(w.service.stop(&sid).unwrap().result, "stopped");
    assert_eq!(w.session_state(&sid), Some(SessionState::Ended));

    // Commands Waylode sends start with `exec`; git's pack programs are the
    // same words, which git puts in front of the repository path itself.
    let prefix = format!("'podman' 'exec' '-i' '-u' 'waylode' '-w' '/home/waylode' '{id}' ");
    let sent: Vec<String> = w.log()[before..]
        .iter()
        .map(|(_, command)| command.clone())
        .filter(|command| !command.is_empty())
        .collect();
    assert!(!sent.is_empty());
    for command in &sent {
        assert!(
            command
                .strip_prefix("exec ")
                .unwrap_or(command)
                .starts_with(&prefix),
            "a command ran on the host outside the container: {command}"
        );
    }
    assert!(
        sent.iter().any(|c| c.contains("git-receive-pack")),
        "the push went through the container: {sent:?}"
    );
    assert_eq!(
        sent.iter().filter(|c| c.contains("connect")).count(),
        1,
        "one persistent waylode-ptyd connect stream: {sent:?}"
    );

    // The host answers with another key: the next start is refused and the
    // runtime is never run.
    std::fs::write(machine.join("hostkey"), OTHER_HOST_KEY).unwrap();
    let runtime_calls = std::fs::read_to_string(machine.join("runtime.log"))
        .unwrap()
        .lines()
        .count();
    let refused = w.start(repo.path(), &runner, &PtydTabSpawner::new());
    assert!(refused.is_err(), "a changed host key must stop the start");
    assert_eq!(
        std::fs::read_to_string(machine.join("runtime.log"))
            .unwrap()
            .lines()
            .count(),
        runtime_calls,
        "the runtime ran behind a changed host key"
    );
}

// ---------------------------------------------------------------- kill switch, retries

impl World {
    /// Writes `runners/<alias>/<name>`, one of the files the fakes read.
    fn machine_file(&self, alias: &str, name: &str, text: &str) {
        std::fs::write(self.root().join("runners").join(alias).join(name), text).unwrap();
    }

    /// Sets a recorded session's state behind the service's back, as a stop from
    /// another window would.
    fn set_state(&self, sid: &str, state: SessionState) {
        let path = self.root().join(registry::FILE_NAME);
        let mut file = self.registry();
        for session in file.runners.iter_mut().flat_map(|r| &mut r.sessions) {
            if session.id == sid {
                session.state = state;
            }
        }
        registry::save(Some(&path), &file).unwrap();
    }

    /// A real `ssh-keygen` beside the fake ssh, for lookups in `known_hosts`.
    fn with_keygen(self) -> Self {
        write_exec(
            &self.root().join("ssh-keygen"),
            "#!/bin/sh\nexec /usr/bin/ssh-keygen \"$@\"\n",
        );
        self
    }
}

/// The panel says "Waylode will retry while it runs": only this thread does.
#[test]
fn the_app_starts_the_kill_switch_tick_and_no_headless_binary_does() {
    let code = |text: &str| {
        text.lines()
            .map(|line| line.split("//").next().unwrap_or(""))
            .collect::<Vec<_>>()
            .join("\n")
    };
    let app = code(include_str!("../lib.rs"));
    let setup = app
        .find("startup::spawn_post_webview_tasks(")
        .expect("the desktop setup");
    assert_eq!(app.matches("runner::start_tick()").count(), 1);
    assert!(app[setup..].contains("runner::start_tick()"));
    let bins = Path::new(env!("CARGO_MANIFEST_DIR")).join("src/bin");
    for entry in std::fs::read_dir(bins).unwrap() {
        let path = entry.unwrap().path();
        if path.extension().is_some_and(|ext| ext == "rs") {
            let text = std::fs::read_to_string(&path).unwrap();
            assert!(!code(&text).contains("start_tick("), "{}", path.display());
        }
    }
}

/// A record another build wrote may be a session that still runs, so the tick
/// does not call its runner idle; and it never acts on it.
#[cfg(unix)]
#[test]
fn unsupported_records_keep_the_tick_busy_and_are_never_acted_on() {
    let w = World::new();
    let repo = laptop();
    let runner = w.add();
    let sid = "1212121212121212";
    assert!(!super::service::tick_is_busy(&w.registry()));
    w.inject_session(&runner.id, sid, repo.path(), SessionState::Ended);
    assert!(!super::service::tick_is_busy(&w.registry()));
    let path = w.root().join(registry::FILE_NAME);
    let mut value: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
    value["runners"][0]["sessions"][0]["launcher"] = serde_json::json!("agy");
    value["runners"][0]["sessions"][0]["state"] = serde_json::json!("stop_pending");
    std::fs::write(&path, value.to_string()).unwrap();
    let file = w.registry();
    assert!(file.runners[0].sessions.is_empty());
    assert!(super::service::tick_is_busy(&file));

    let before = w.log().len();
    let report = w.service.tick_once();
    assert_eq!((report.stopped, report.pending), (0, 0));
    assert_eq!(w.log().len(), before, "no call was made for it");
    let after: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
    assert_eq!(after, value, "and its record is as it was");
}

#[cfg(unix)]
#[test]
fn a_refused_login_backs_the_tick_off_until_the_person_asks_again() {
    let mut w = World::new();
    let repo = laptop();
    let runner = w.add();
    let (one, two) = ("1313131313131313", "1414141414141414");
    for sid in [one, two] {
        w.inject_session(&runner.id, sid, repo.path(), SessionState::StopPending);
        w.make_live("mini", sid);
    }
    let tick = |w: &World| {
        let before = w.connections();
        let report = w.service.tick_once();
        assert_eq!((report.stopped, report.pending), (0, 2), "{report:?}");
        w.connections() - before
    };
    w.fail("mini", "fake@mini.test: Permission denied (publickey).\n");
    assert_eq!(tick(&w), 1, "one failed login says it for both sessions");
    // 2 minutes, then 5, then 10.
    for minutes in [2, 5, 10, 10] {
        w.advance(minutes * 60_000 - 1);
        assert_eq!(tick(&w), 0, "nothing before {minutes} minutes");
        w.advance(1);
        assert_eq!(tick(&w), 1, "one try after {minutes} minutes");
    }
    // The person's own stop is never held back, and starts the ladder again.
    let before = w.connections();
    assert_eq!(w.service.stop(one).unwrap().result, "unreachable");
    assert_eq!(w.connections() - before, 1);
    w.advance(2 * 60_000);
    assert_eq!(tick(&w), 1);
    // A changed host key is held off the same way.
    w.fail(
        "mini",
        "WARNING: REMOTE HOST IDENTIFICATION HAS CHANGED!\nHost key verification failed.\n",
    );
    w.advance(10 * 60_000);
    assert_eq!(tick(&w), 1);
    assert_eq!(tick(&w), 0);

    // A probe that gets through clears the wait, and the stops go through.
    w.heal("mini");
    w.service.probe(&runner.id).unwrap();
    let report = w.service.tick_once();
    assert_eq!((report.stopped, report.pending), (2, 0));
}

#[cfg(unix)]
#[test]
fn a_network_failure_is_retried_on_every_tick_once_per_runner() {
    let w = World::new();
    let repo = laptop();
    let runner = w.add();
    for sid in ["1515151515151515", "1616161616161616"] {
        w.inject_session(&runner.id, sid, repo.path(), SessionState::StopPending);
    }
    w.fail(
        "mini",
        "ssh: connect to host mini.test port 22: Connection timed out\n",
    );
    for _ in 0..3 {
        let before = w.connections();
        let report = w.service.tick_once();
        assert_eq!((report.stopped, report.pending), (0, 2));
        assert_eq!(w.connections() - before, 1, "asked once, never held off");
    }
}

#[cfg(unix)]
#[test]
fn an_orphaned_start_is_asked_about_behind_the_same_wait() {
    let w = World::new();
    let repo = laptop();
    let runner = w.add();
    w.inject_session(
        &runner.id,
        "1717171717171717",
        repo.path(),
        SessionState::Starting,
    );
    w.fail("mini", "fake@mini.test: Permission denied (publickey).\n");
    w.advance(5 * 60_000);
    let before = w.connections();
    w.service.tick_once();
    w.service.tick_once();
    assert_eq!(w.connections() - before, 1);
}

/// A runner that does not answer holds up neither the stops nor the listing of
/// the others.
#[cfg(unix)]
#[test]
fn a_slow_runner_does_not_hold_up_the_others() {
    let mut w = World::new();
    let repo = laptop();
    let slow = w.add();
    w.machine("other", FAKE_DF);
    let other = w.service.add("other", None, None).unwrap();
    let (stuck, reachable) = ("1818181818181818", "1919191919191919");
    w.inject_session(&slow.id, stuck, repo.path(), SessionState::StopPending);
    w.inject_session(&other.id, reachable, repo.path(), SessionState::StopPending);
    w.make_live("mini", stuck);
    w.make_live("other", reachable);

    let minute = std::time::Duration::from_secs(60);
    w.hold("mini");
    let service = w.service.clone();
    let tick = std::thread::spawn(move || service.tick_once());
    let stopped = crate::test_support::wait_until(minute, || {
        w.session_state(reachable) == Some(SessionState::Ended)
    });
    let still_held = w.session_state(stuck) == Some(SessionState::StopPending);
    w.release("mini");
    let report = tick.join().unwrap();
    assert!(stopped && still_held, "the reachable stop did not wait");
    assert_eq!((report.stopped, report.pending), (2, 0));

    // The list asks both at once, and answers in registry order.
    for sid in [stuck, reachable] {
        w.set_state(sid, SessionState::Active);
    }
    let _ = std::fs::remove_file(w.root().join("runners/mini/held"));
    w.hold("mini");
    w.hold("other");
    let service = w.service.clone();
    let list = std::thread::spawn(move || service.sessions(None).unwrap());
    let both = crate::test_support::wait_until(minute, || {
        ["mini", "other"]
            .iter()
            .all(|alias| w.root().join("runners").join(alias).join("held").exists())
    });
    w.release("mini");
    w.release("other");
    let listed: Vec<String> = list.join().unwrap().into_iter().map(|s| s.id).collect();
    assert!(both, "both runners were asked at once");
    assert_eq!(listed, [stuck, reachable]);
}

/// A stop while the work is on its way: the tab never opens, so the agent never
/// runs, and what was sent is removed.
#[cfg(unix)]
#[test]
fn a_session_stopped_while_it_is_sent_never_starts_its_agent() {
    let w = World::new();
    let repo = laptop();
    let runner = w.add();
    let spawner = Arc::new(Recorder::new());
    // The session is on record by the time its start script is sent.
    w.hold_at("mini", "start.sh");
    let result = std::thread::scope(|scope| {
        let (world, tabs) = (&w.service, Arc::clone(&spawner));
        let (repo_path, runner_id) = (repo_text(&repo).to_string(), runner.id.clone());
        let started = scope.spawn(move || {
            world
                .start(
                    StartRequest {
                        signin_account: None,
                        repo_path: &repo_path,
                        runner_id: &runner_id,
                        launcher: "claude",
                        permission_mode: Some("edit"),
                        acknowledged: false,
                        prompt: None,
                        attempt: None,
                    },
                    &*tabs,
                )
                .map(|started| started.session.id)
        });
        w.wait_held("mini");
        let sid = w.registry().runners[0].sessions[0].id.clone();
        w.set_state(&sid, SessionState::StopPending);
        w.release("mini");
        started.join().unwrap()
    });
    let error = result.unwrap_err();
    assert_eq!(error.code(), Some(Code::UnknownSession));
    assert!(error.message().contains("stopped"), "{}", error.message());
    assert_eq!(spawner.count(), 0, "no tab was opened");
    assert!(w.registry().runners[0].sessions.is_empty());
    let left = w.runner_dir("mini").join("worktrees");
    assert_eq!(left.read_dir().map_or(0, |dir| dir.count()), 0);
}

/// Opens the tab as a stop lands: the session is live and already `StopPending`.
#[cfg(unix)]
struct StoppedAsItOpens<'a> {
    world: &'a World,
    child: Mutex<Option<Child>>,
}

#[cfg(unix)]
impl TabSpawner for StoppedAsItOpens<'_> {
    fn spawn(&self, tab: &TabSpec) -> Result<TerminalSpawned, CommandError> {
        let sid = self.world.registry().runners[0].sessions[0].id.clone();
        let child = Command::new("sleep").arg("120").spawn_locked().unwrap();
        let state = self.world.home("mini").join(".fake-tmux");
        std::fs::create_dir_all(&state).unwrap();
        std::fs::write(state.join(format!("wl-{sid}.pid")), child.id().to_string()).unwrap();
        *self.child.lock().unwrap() = Some(child);
        self.world.set_state(&sid, SessionState::StopPending);
        Recorder::new().spawn(tab)
    }
}

#[cfg(unix)]
#[test]
fn a_stop_that_lands_as_the_tab_opens_is_carried_out_at_once() {
    let w = World::new();
    let repo = laptop();
    let runner = w.add();
    let spawner = StoppedAsItOpens {
        world: &w,
        child: Mutex::new(None),
    };
    let error = w.start(repo.path(), &runner, &spawner).unwrap_err();
    let sid = w.registry().runners[0].sessions[0].id.clone();
    let live = w.is_live("mini", &sid);
    if let Some(mut child) = spawner.child.lock().unwrap().take() {
        let _ = child.kill();
        let _ = child.wait();
    }
    assert_eq!(error.code(), Some(Code::UnknownSession));
    assert!(error.message().contains("stopped"), "{}", error.message());
    assert!(!live, "stopped now, not on the next tick");
    assert_eq!(w.session_state(&sid), Some(SessionState::Ended));
}

// ---------------------------------------------------------------- pins, names, agent

/// A shared connection that is already open checks no host key, so adding a
/// runner must never ride one: the pin would be recorded unproved.
#[cfg(unix)]
#[test]
fn adding_a_runner_never_shares_a_connection() {
    let bin = TempDir::new().unwrap();
    let ssh = bin.path().join("ssh");
    let w = World::build_with(
        ALL_ON,
        true,
        super::service::MAX_BUNDLE_BYTES,
        Some(SshEnv {
            ssh: ssh.clone(),
            config_file: None,
            known_hosts_file: None,
            control_dir: Some(bin.path().to_path_buf()),
        }),
    );
    let argv = bin.path().join("argv");
    write_exec(
        &ssh,
        &format!(
            "#!/bin/sh\nprintf '%s\\n' \"$*\" >> '{}'\nFAKE_RUNNERS='{root}/runners' exec '{root}/ssh' \"$@\"\n",
            argv.display(),
            root = w.root().display(),
        ),
    );
    w.host_key("mini", HOST_KEY);
    w.service
        .add("mini", None, Some(HOST_KEY))
        .expect("the runner is added");
    let calls = std::fs::read_to_string(&argv).unwrap();
    assert!(calls.contains("sh -s"), "the probe ran: {calls}");
    assert!(!calls.contains("ControlMaster=auto"), "{calls}");
    // Later calls still share.
    let id = w.registry().runners[0].id.clone();
    w.service.probe(&id).unwrap();
    let calls = std::fs::read_to_string(&argv).unwrap();
    assert!(calls.contains("ControlMaster=auto"), "{calls}");
}

#[cfg(unix)]
#[test]
fn a_host_key_is_pinned_under_the_host_key_alias_ssh_looks_up() {
    for pasted in [Some(HOST_KEY), None] {
        let w = World::new();
        w.host_key("mini", HOST_KEY);
        w.machine_file("mini", "hostkeyalias", "rack7");
        w.service
            .add("mini", None, pasted)
            .expect("ssh finds the pin under the alias");
        assert_eq!(
            std::fs::read_to_string(pinned_file(&w)).unwrap(),
            format!("rack7 {HOST_KEY}\n")
        );
        let asked = &w.asked()[0].1;
        assert!(
            asked.contains("mini.test:22 (HostKeyAlias 'rack7')"),
            "{asked}"
        );
    }
    // An alias that would mean something else in known_hosts pins nothing.
    let w = World::new();
    w.host_key("mini", HOST_KEY);
    w.machine_file("mini", "hostkeyalias", "rack*");
    assert_eq!(
        code_of(w.service.add("mini", None, Some(HOST_KEY))),
        Code::InvalidConfig
    );
    assert!(w.asked().is_empty() && pinned_files(&w).is_empty());
}

/// A host the person already uses: the key ssh verified it with is pinned for
/// the runner, so it can be approved like any other.
#[cfg(unix)]
#[test]
fn a_host_in_known_hosts_is_added_with_the_key_ssh_verified_pinned() {
    let w = World::new().with_keygen();
    w.host_key("mini", HOST_KEY);
    w.machine_file(
        "mini",
        "userknownhosts",
        &format!("elsewhere {OTHER_HOST_KEY}\nmini.test {HOST_KEY} a comment\n"),
    );
    let runner = w.add();
    assert_eq!(
        std::fs::read_to_string(pinned_file(&w)).unwrap(),
        format!("mini.test {HOST_KEY}\n")
    );
    assert!(w.keyscans().is_empty(), "nothing was fetched");
    let asked = w.asked();
    assert_eq!(asked.len(), 1, "{asked:?}");
    assert!(asked[0].1.contains(HOST_KEY_FINGERPRINT), "{}", asked[0].1);
    w.service
        .approval_grant(&runner.id, Tier::Host, None)
        .expect("it can be approved");

    // Declining leaves no pin behind.
    w.service.remove(&runner.id).unwrap();
    w.yes.store(false, Ordering::SeqCst);
    assert_eq!(code_of(w.service.add("mini", None, None)), Code::Declined);
    assert!(pinned_files(&w).is_empty());
}

#[cfg(unix)]
#[test]
fn a_known_host_with_no_single_key_is_added_unpinned_and_says_so() {
    let w = World::new().with_keygen();
    w.host_key("mini", HOST_KEY);
    w.machine_file(
        "mini",
        "userknownhosts",
        &format!("mini.test {OTHER_HOST_KEY}\nmini.test {HOST_KEY}\n"),
    );
    w.add();
    assert!(w.registry().runners[0].ssh.known_hosts_file.is_none());
    assert!(pinned_files(&w).is_empty());
    let asked = w.asked();
    assert!(asked[0].1.contains("needs a pinned key"), "{}", asked[0].1);
}

#[cfg(unix)]
#[test]
fn a_refused_login_says_which_agent_ssh_asked() {
    let w = World::new();
    w.machine_file("mini", "identityagent", "none");
    w.machine_file(
        "mini",
        "authfail",
        "fake@mini.test: Permission denied (publickey).\n",
    );
    // Asked whether to add it unchecked, and answered no: the refusal stands.
    w.yes.store(false, Ordering::SeqCst);
    let error = w.service.add("mini", None, None).unwrap_err();
    assert_eq!(error.code(), Some(Code::SshAuthFailed));
    assert!(
        error.message().contains("IdentityAgent none"),
        "{}",
        error.message()
    );
    let _ = std::fs::remove_file(w.root().join("runners/mini/authfail"));
    let runner = w.add();
    w.machine_file("mini", "authfail", "Permission denied (publickey).\n");
    let error = w.service.probe(&runner.id).unwrap_err();
    assert_eq!(error.code(), Some(Code::SshAuthFailed));
    assert!(error.message().contains("IdentityAgent none"));
}

// ---------------------------------------------------------------- sign-in

/// A host that turns every login down until a person signed in to it.
#[cfg(unix)]
const LOGIN_REFUSED: &str = "fake@mini.test: Permission denied (keyboard-interactive).\n";

/// A world whose calls share connections in `sockets`, through a `ssh` there
/// that writes every argv to `argv` before it is the fake one.
#[cfg(unix)]
fn sharing_world(sockets: &TempDir) -> World {
    let ssh = sockets.path().join("ssh");
    let w = World::build_with(
        ALL_ON,
        true,
        super::service::MAX_BUNDLE_BYTES,
        Some(SshEnv {
            ssh: ssh.clone(),
            config_file: None,
            known_hosts_file: None,
            control_dir: Some(sockets.path().to_path_buf()),
        }),
    );
    write_exec(
        &ssh,
        &format!(
            "#!/bin/sh\nprintf '%s\\n' \"$*\" >> '{argv}'\nFAKE_RUNNERS='{root}/runners' exec '{root}/ssh' \"$@\"\n",
            argv = sockets.path().join("argv").display(),
            root = w.root().display(),
        ),
    );
    w
}

/// The `ssh -O check` and terminal host stream calls [`sharing_world`] saw, in
/// order, as `check`, `own` and `shared`.
#[cfg(unix)]
fn stream_calls(sockets: &TempDir) -> Vec<&'static str> {
    std::fs::read_to_string(sockets.path().join("argv"))
        .unwrap()
        .lines()
        .filter_map(|line| match line {
            l if l.contains("-O check -- ") => Some("check"),
            l if !l.contains("connect --dir") => None,
            l if l.contains("ControlPath=none") => Some("own"),
            l => {
                assert!(l.starts_with("-o ControlMaster=no "), "{l}");
                Some("shared")
            }
        })
        .collect()
}

#[cfg(unix)]
#[test]
fn a_sign_in_tab_runs_ssh_with_prompts_and_keeps_its_connection() {
    use super::service::TabTransport;
    let sockets = TempDir::new().unwrap();
    let w = sharing_world(&sockets);
    w.host_key("mini", HOST_KEY);
    let runner = w
        .service
        .add("mini", Some("Mac mini"), Some(HOST_KEY))
        .unwrap();
    let repo = laptop();
    let (spawner, before) = (Recorder::new(), w.connections());
    w.service
        .interactive_signin(&runner.id, repo.path().to_str().unwrap(), &spawner)
        .unwrap();
    assert_eq!(w.connections(), before, "only the tab connects");
    assert_eq!(spawner.count(), 1);
    let tab = spawner.last();
    assert_eq!(
        (tab.program.as_str(), tab.launcher.as_str()),
        ("/usr/bin/env", "shell")
    );
    assert!(matches!(tab.transport, TabTransport::SshPty));
    let ssh = sockets.path().join("ssh");
    let at = tab
        .args
        .iter()
        .position(|a| Path::new(a) == ssh)
        .expect("the tab runs the service's ssh");
    let argv = &tab.args[at + 1..];
    let has = |option: &str| argv.windows(2).any(|w| w[0] == "-o" && w[1] == option);
    assert!(has("StrictHostKeyChecking=yes") && has("ForwardAgent=no"));
    assert!(has("ControlMaster=auto") && has("ControlPersist=600"));
    let pin = pinned_file(&w);
    assert!(
        argv.iter()
            .any(|a| a.starts_with("UserKnownHostsFile=") && a.contains(pin.to_str().unwrap())),
        "{argv:?}"
    );
    assert!(!argv.iter().any(|a| a.starts_with("BatchMode")), "{argv:?}");
    assert!(argv.ends_with(&["-t".into(), "--".into(), "mini".into(), "true".into()]));
    let crate::terminal::session_identity::Placement::Ssh {
        runner_id,
        runner_session_id,
        ..
    } = &tab.placement
    else {
        panic!("not on the host: {:?}", tab.placement);
    };
    assert_eq!(runner_id, &runner.id);
    assert!(runner_session_id.is_none(), "it is no runner session");
    assert!(w.registry().runners[0].sessions.is_empty());
}

#[cfg(unix)]
#[test]
fn a_sign_in_is_refused_where_it_would_help_nothing() {
    use super::provision::RunnerTransport;
    let w = World::new();
    let runner = w.add();
    let repo = laptop();
    let repo = repo.path().to_str().unwrap();
    let spawner = Recorder::new();
    // No shared connection: the sign-in would be lost with the tab.
    let error = w
        .service
        .interactive_signin(&runner.id, repo, &spawner)
        .unwrap_err();
    assert_eq!(error.code(), Some(Code::RunnerNotReady));
    assert!(
        error.message().contains("not used by the tests"),
        "it says why sharing is off: {}",
        error.message()
    );

    let sockets = TempDir::new().unwrap();
    drop(w);
    let w = sharing_world(&sockets);
    let runner = w.add();
    let path = w.root().join(registry::FILE_NAME);
    let mut file = registry::load(Some(&path)).unwrap();
    file.runners[0].transport = RunnerTransport::OciExec {
        runtime: "podman".into(),
        container: "c".repeat(64),
        user: None,
        workdir: None,
    };
    registry::save(Some(&path), &file).unwrap();
    let error = w
        .service
        .interactive_signin(&runner.id, repo, &spawner)
        .unwrap_err();
    assert!(error.message().contains("container"), "{}", error.message());
    assert_eq!(
        code_of(
            w.service
                .interactive_signin("r-000000000000", repo, &spawner)
        ),
        Code::UnknownRunner
    );
    assert_eq!(spawner.count(), 0);
}

#[cfg(unix)]
#[test]
fn ending_a_sign_in_closes_its_connection_and_says_when_none_was_open() {
    let sockets = TempDir::new().unwrap();
    let w = sharing_world(&sockets);
    let runner = w.add();
    let master = w.root().join("runners/mini/master");
    let before = w.connections();
    assert!(!w.service.end_signin(&runner.id).unwrap(), "none is open");

    w.machine_file("mini", "master", "");
    assert!(w.service.end_signin(&runner.id).unwrap());
    assert!(!master.exists(), "ssh was asked to close it");
    assert!(!w.service.end_signin(&runner.id).unwrap());

    // One that stays open is never reported as ended.
    w.machine_file("mini", "master", "");
    w.machine_file("mini", "stuck", "");
    let error = w.service.end_signin(&runner.id).unwrap_err();
    assert!(
        error.message().contains("still open"),
        "{}",
        error.message()
    );
    assert!(master.exists());

    assert_eq!(w.connections(), before, "nothing ran on the host");
    assert_eq!(
        code_of(w.service.end_signin("r-000000000000")),
        Code::UnknownRunner
    );
    drop(w);

    // Where nothing is shared there is nothing to end, and ssh is not asked.
    let w = World::new();
    let runner = w.add();
    let calls = w.log().len();
    assert!(!w.service.end_signin(&runner.id).unwrap());
    assert_eq!(w.log().len(), calls);
}

#[cfg(unix)]
#[test]
fn a_host_that_turns_the_login_down_is_added_unchecked_only_on_a_yes() {
    let w = World::new();
    w.host_key("mini", HOST_KEY);
    w.machine_file("mini", "authfail", LOGIN_REFUSED);
    let runner = w
        .service
        .add("mini", Some("Mac mini"), Some(HOST_KEY))
        .unwrap();
    assert!(runner.last_probe.is_none());
    let (title, message) = w.asked().last().cloned().unwrap();
    assert_eq!(title, "Add it without a check?");
    for needle in [
        "Mac mini",
        "(mini)",
        "mini.test",
        "couldn't check this host",
        "Permission denied",
        "UNGATED",
    ] {
        assert!(message.contains(needle), "{needle} missing in {message}");
    }
    assert!(!message.contains("passed"), "{message}");
    let stored = &w.registry().runners[0];
    assert!(stored.last_probe.is_none() && stored.tools.is_none());
    assert_eq!(
        std::fs::read_to_string(pinned_file(&w)).unwrap(),
        format!("mini.test {HOST_KEY}\n"),
        "the pin stays"
    );
    // Nothing starts on it until a check passes.
    let repo = laptop();
    let spawner = Recorder::new();
    assert_eq!(
        code_of(w.start(repo.path(), &runner, &spawner)),
        Code::RunnerNotReady
    );
    let _ = std::fs::remove_file(w.root().join("runners/mini/authfail"));
    assert!(w.service.probe(&runner.id).unwrap().ready);
    drop(w);

    // A no is today's refusal, and leaves nothing behind.
    let w = World::new();
    w.machine_file("mini", "authfail", LOGIN_REFUSED);
    w.yes.store(false, Ordering::SeqCst);
    assert_eq!(
        code_of(w.service.add("mini", None, None)),
        Code::SshAuthFailed
    );
    assert_eq!(w.asked().len(), 1);
    assert!(w.registry().runners.is_empty() && pinned_files(&w).is_empty());
    drop(w);

    // Any other refusal ends the add with nothing asked.
    let w = World::new();
    w.machine_file(
        "mini",
        "authfail",
        "ssh: connect to host mini.test port 22: Connection refused\n",
    );
    assert_eq!(
        code_of(w.service.add("mini", None, None)),
        Code::RunnerUnreachable
    );
    assert!(w.asked().is_empty());
}

/// The terminal host stream logs in by itself. When the host turns that down, it
/// takes the connection a sign-in left open, once; with none open it does not try
/// again.
#[cfg(unix)]
#[test]
fn the_terminal_host_stream_joins_a_sign_in_only_after_its_own_login_failed() {
    let sockets = TempDir::new().unwrap();
    let w = sharing_world(&sockets);
    setup_tmuxless_ptyd_machine(&w, "headless");
    let runner = w.service.add("headless", None, None).unwrap();
    let repo = laptop();
    let spawner = PtydTabSpawner::new();
    // The short calls share a connection; the stream's own login is refused.
    w.machine_file("headless", "ownfail", LOGIN_REFUSED);
    assert_eq!(
        code_of(w.start(repo.path(), &runner, &spawner)),
        Code::SshAuthFailed
    );
    let refused = stream_calls(&sockets);
    assert_eq!(refused[..2], ["own", "check"]);
    assert!(!refused.contains(&"shared"), "{refused:?}");

    w.machine_file("headless", "master", "");
    let sid = w.start(repo.path(), &runner, &spawner).unwrap();
    assert_eq!(
        stream_calls(&sockets)[refused.len()..],
        ["own", "check", "shared"]
    );
    assert_eq!(w.service.stop(&sid).unwrap().result, "stopped");
    drop(w);

    // A login that works asks about no other connection.
    let sockets = TempDir::new().unwrap();
    let w = sharing_world(&sockets);
    setup_tmuxless_ptyd_machine(&w, "headless");
    let runner = w.service.add("headless", None, None).unwrap();
    w.machine_file("headless", "master", "");
    let sid = w.start(repo.path(), &runner, &spawner).unwrap();
    assert_eq!(stream_calls(&sockets), ["own"]);
    assert_eq!(w.service.stop(&sid).unwrap().result, "stopped");
}

#[test]
fn the_agent_sentence_names_the_source_and_only_a_count() {
    use super::service::{agent_sentence, AgentAnswer};
    let dir = TempDir::new().unwrap();
    let home = dir.path().to_str().unwrap().to_string();
    std::fs::write(dir.path().join("up.sock"), "").unwrap();
    let with_sock = |name: &str| match name {
        "SSH_AUTH_SOCK" => Some("/tmp/agent".to_string()),
        "HOME" => Some(home.clone()),
        _ => None,
    };
    let never = || -> AgentAnswer { panic!("only SSH_AUTH_SOCK is asked") };
    let say = |setting: &str| agent_sentence(Some(setting), &with_sock, &never);
    assert!(say("none").contains("asked no agent"));
    assert!(say("~/up.sock").contains("check that it is unlocked"));
    assert!(say("~/down.sock").contains("no socket at that path"));
    assert!(say("$MY_AGENT").contains("not set"));
    let unset = agent_sentence(None, &|_| None, &never);
    assert!(unset.contains("SSH_AUTH_SOCK is not set"), "{unset}");
    for (setting, answer, needle) in [
        (None, AgentAnswer::Keys(1), "holds 1 key."),
        (Some("SSH_AUTH_SOCK"), AgentAnswer::Keys(3), "holds 3 keys."),
        (None, AgentAnswer::NoKeys, "holds no keys"),
        (None, AgentAnswer::NoAgent, "No agent answers"),
        (None, AgentAnswer::NotAsked, "could not be asked"),
    ] {
        let text = agent_sentence(setting, &with_sock, &|| answer);
        assert!(text.contains(needle), "{text}");
        assert!(text.contains("IdentityAgent"), "{text}");
    }
}

/// `ssh-add` beside ssh is asked, and no key's name or fingerprint is repeated.
#[cfg(unix)]
#[test]
fn the_agent_is_counted_and_its_keys_are_not_named() {
    let dir = TempDir::new().unwrap();
    write_exec(
        &dir.path().join("ssh-add"),
        "#!/bin/sh\n[ \"$1\" = -l ] || exit 9\necho '256 SHA256:secretprint me@laptop (ED25519)'\necho '256 SHA256:otherprint work (ED25519)'\n",
    );
    let serial = crate::test_support::env::env_serial();
    let _env = crate::test_support::env::bind_env_owned(serial).set("SSH_AUTH_SOCK", "/tmp/agent");
    let env = SshEnv {
        ssh: dir.path().join("ssh"),
        config_file: None,
        known_hosts_file: None,
        control_dir: None,
    };
    let refused = |code| {
        RunnerService::with_agent_note(
            &env,
            b"hostname h\n",
            super::error::RunnerRefusal::new(code, "Refused."),
        )
        .message
    };
    let text = refused(Code::SshAuthFailed);
    assert!(text.contains("holds 2 keys"), "{text}");
    assert!(
        !text.contains("print") && !text.contains("laptop"),
        "{text}"
    );
    assert_eq!(refused(Code::RunnerUnreachable), "Refused.");
}

// ---------------------------------------------------------------- rename, attached

#[cfg(unix)]
#[test]
fn renaming_a_runner_changes_its_label_and_nothing_else() {
    let (w, runner) = pinned_world();
    let repo = laptop();
    w.service
        .approval_grant(&runner.id, Tier::Host, None)
        .unwrap();
    w.inject_session(
        &runner.id,
        "2020202020202020",
        repo.path(),
        SessionState::Active,
    );
    w.asked.lock().unwrap().clear();
    let before = w.registry();
    let connections = w.connections();
    let view = w.service.rename(&runner.id, "  Lab box ").unwrap();
    assert_eq!(
        (view.id.as_str(), view.label.as_str()),
        (runner.id.as_str(), "Lab box")
    );
    let mut expected = before.clone();
    expected.runners[0].label = "Lab box".into();
    assert_eq!(w.registry(), expected);
    assert_eq!(w.connections(), connections, "a local write");
    assert!(w.asked().is_empty());
    let approvals = w.service.approval_list(None).unwrap();
    assert_eq!(approvals.approvals.len(), 1);
    assert_eq!(approvals.approvals[0].runner_label, "Lab box");

    // The label rules are the ones adding a runner has.
    for bad in ["x".repeat(81), "two\nlines".to_string()] {
        assert_eq!(
            code_of(w.service.rename(&runner.id, &bad)),
            Code::RunnerNotReady
        );
    }
    assert_eq!(w.registry(), expected, "a refused name changes nothing");
    assert_eq!(w.service.rename(&runner.id, " ").unwrap().label, "mini");
    assert_eq!(
        code_of(w.service.rename("r-000000000000", "x")),
        Code::UnknownRunner
    );
}

#[cfg(unix)]
#[test]
fn the_session_list_says_how_many_terminals_are_attached() {
    let mut w = World::new();
    let repo = laptop();
    let runner = w.add();
    let (shared, idle, gone) = ("2121212121212121", "2222222222222222", "2323232323232323");
    for sid in [shared, idle, gone] {
        w.inject_session(&runner.id, sid, repo.path(), SessionState::Active);
    }
    w.make_live("mini", shared);
    w.make_live("mini", idle);
    std::fs::write(
        w.home("mini")
            .join(format!(".fake-tmux/wl-{shared}.attached")),
        "2",
    )
    .unwrap();
    let attached: Vec<_> = w
        .service
        .sessions(None)
        .unwrap()
        .into_iter()
        .map(|s| s.attached)
        .collect();
    assert_eq!(attached, [Some(2), Some(0), None]);
    // Not known is null, never a number.
    let listed = w.service.sessions(None).unwrap();
    let json = serde_json::to_value(&listed).unwrap();
    assert_eq!(json[0]["attached"], 2);
    assert!(json[2]["attached"].is_null());
}

/// The real thing: `sshd`, `ssh`, tmux and `waylode-ptyd` on this machine.
#[cfg(target_os = "linux")]
#[path = "local_sshd_tests.rs"]
mod local_sshd_tests;
