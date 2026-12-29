// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Threads on an ssh host, against a fake one: a script in ssh's place that runs
//! the remote command here, with a home of its own, and writes down what it was
//! given.

use super::backend_tests::{acp_script, codex_script};
use super::session::{Emit, MaviPhase};
use super::ssh_launch::{SignIn, SshLaunch};
use super::*;
use crate::procguard::LockedSpawn as _;
use crate::runner::mac_signin::Token;
use crate::runner::service::{GlobalOverride, RunnerService};
use crate::runner::ssh::SshEnv;
use crate::test_support::{env, wait_until};
use serde_json::{json, Value};
use std::os::unix::fs::PermissionsExt as _;
use std::process::Stdio;
use std::sync::atomic::AtomicUsize;

/// Shaped like a setup token, and none.
const TOKEN: &str = "sk-ant-oat01-not-a-real-token-0123456789";
const LEAK: &str = "do-not-send-this";
const LIMIT: Duration = Duration::from_secs(20);

/// Prints its messages, then says what it was started with.
const CLAUDE: &str = r#"#!/bin/sh
printf '%s %s\n' "${CLAUDE_CODE_OAUTH_TOKEN:-none}" "${CLAUDE_CODE_SUBPROCESS_ENV_SCRUB:-0}" >> "$HOME/claude-saw"
echo started
"#;

struct Host {
    root: PathBuf,
    env: SshEnv,
    _service: GlobalOverride,
    _vars: env::EnvBinding<'static>,
    _tmp: tempfile::TempDir,
}

impl Host {
    fn new() -> Self {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        let vars = env::bind_env_owned(env::env_serial())
            .set("WAYLODE_CONFIG_DIR", root.join("config"))
            .set(crate::tool_config::TOOL_CONFIG_ENV, root.join("tools.json"))
            // Something a `SendEnv` in the person's ssh config could send.
            .set("SOME_SERVICE_API_KEY", LEAK)
            .invalidating(crate::tool_config::invalidate_cache);
        std::fs::create_dir_all(root.join("home/.local/bin")).unwrap();
        std::fs::create_dir_all(root.join("home/repo")).unwrap();
        let ssh = root.join("ssh");
        script(
            &ssh,
            &format!(
                r#"#!/bin/sh
root='{root}'
# Asks a local socket whether a connection is open; nothing goes to the host.
case " $* " in *" -O "*) exit 1 ;; esac
env >> "$root/ssh-env"
printf '%s\n' "$*" >> "$root/ssh-args"
for last; do :; done
if [ -e "$root/no-delivery" ]; then
  case "$last" in *'cat >"$p"'*) echo "the pipe broke" >&2; exit 1 ;; esac
fi
HOME="$root/home"
export HOME
exec sh -c "$last"
"#,
                root = root.display()
            ),
        );
        let service = RunnerService::for_test(root.join("runners"), ssh);
        let (env, runner) = service.ssh_env_for_mavi(None, "devbox").unwrap();
        assert_eq!(runner, None);
        let host = Self {
            env,
            _service: RunnerService::override_global(&service),
            _vars: vars,
            root,
            _tmp: tmp,
        };
        host.install("claude", CLAUDE);
        host
    }

    fn install(&self, name: &str, body: &str) {
        script(&self.root.join("home/.local/bin").join(name), body);
    }

    fn read(&self, name: &str) -> String {
        std::fs::read_to_string(self.root.join(name)).unwrap_or_default()
    }

    fn settings(&self, settings: Value) {
        std::fs::write(self.root.join("tools.json"), settings.to_string()).unwrap();
        crate::tool_config::invalidate_cache();
    }

    /// Whether any ssh was given a variable it has no use for.
    fn assert_confined(&self) {
        let given = self.read("ssh-env");
        assert!(given.contains("HOME="), "nothing was run");
        // Not printed: it may hold what the machine the test runs on keeps secret.
        assert!(!given.contains(LEAK), "ssh was given more than it needs");
    }

    fn pipes(&self) -> Vec<String> {
        let Ok(held) = std::fs::read_dir(self.root.join("home/.waylode-mavi")) else {
            return Vec::new();
        };
        held.map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .filter(|name| name.starts_with("token-"))
            .collect()
    }

    fn launch(&self, sign_in: SignIn) -> Arc<SshLaunch> {
        SshLaunch::new(self.env.clone(), "devbox", sign_in).unwrap()
    }
}

fn script(path: &Path, body: &str) {
    crate::procguard::with_inheritance_lock(|| {
        std::fs::write(path, body)?;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755))
    })
    .unwrap();
}

/// Answers the sign-in `times` times, then says the host uses none.
fn signed_in(times: usize) -> (SignIn, Arc<AtomicUsize>) {
    let asked = Arc::new(AtomicUsize::new(0));
    let count = Arc::clone(&asked);
    let sign_in: SignIn = Box::new(move || {
        let nth = count.fetch_add(1, Ordering::SeqCst);
        Ok((nth < times).then(|| Token::new(TOKEN).unwrap()))
    });
    (sign_in, asked)
}

fn over_ssh(more: Value) -> StartRequest {
    let mut request = json!({"host": "devbox", "dir": "~/repo", "mode": "ask"});
    for (name, value) in more.as_object().unwrap() {
        request[name] = value.clone();
    }
    serde_json::from_value(request).unwrap()
}

fn start(state: &MaviState, request: StartRequest) -> Result<MaviSummary, String> {
    start_inner(state, request, Arc::new(|_, _| {}), None, None).map_err(|e| e.into_message())
}

/// Every call that carries a command for a thread is given only what ssh needs:
/// the probe, the files, the diff, the attachments, the sign-in and the end.
#[test]
fn no_batch_call_gives_ssh_the_apps_environment() {
    let host = Host::new();
    let (env, name) = (&host.env, "devbox");
    let claude = ssh::AgentProgram::of(MaviBackend::Claude, None).unwrap();
    let calls: [(&str, &dyn Fn()); 6] = [
        ("probe", &|| {
            ssh::probe_in_env(env, name, "~/repo", &claude);
        }),
        ("list", &|| {
            ssh::list_remote_files_in_env(env, name, "~/repo").unwrap();
        }),
        ("read", &|| {
            std::fs::write(host.root.join("home/repo/a.txt"), "a\n").unwrap();
            let read = ssh::read_remote_file_in_env(env, name, "~/repo", "a.txt").unwrap();
            assert_eq!(read.content, "a\n");
        }),
        ("directory", &|| {
            ssh::resolve_agent_dir(env, name, "~/repo", &claude).unwrap();
        }),
        ("sign-in", &|| {
            let pipe = ssh::make_signin_pipe(env, name).unwrap();
            std::fs::remove_file(&pipe).unwrap();
            let token = Token::new(TOKEN).unwrap();
            ssh::deliver_signin(env, name, &pipe, &token).unwrap_err();
        }),
        ("end", &|| {
            ssh::end_remote_agents_in_env(env, name, "nobody", None).unwrap();
        }),
    ];
    for (what, call) in calls {
        let _ = std::fs::remove_file(host.root.join("ssh-env"));
        call();
        let given = host.read("ssh-env");
        assert!(given.contains("HOME="), "{what} ran no ssh");
        assert!(!given.contains(LEAK), "{what} gave ssh more than it needs");
    }
    // The calls above are all there are: nothing here starts ssh unconfined.
    let source = include_str!("ssh.rs");
    assert!(
        !source.contains("runner_ssh::run("),
        "an unconfined ssh call"
    );
}

/// The Mac's sign-in reaches the agent's environment and nothing else, and the
/// agent that takes over after a dropped connection gets it as well, asked for
/// anew.
#[test]
fn the_mac_sign_in_reaches_the_agent_and_the_one_after_a_reconnect() {
    let host = Host::new();
    let (sign_in, asked) = signed_in(2);
    let launch = host.launch(sign_in);
    let conversation = ssh::new_uuid().unwrap();
    let run = |mut command: Command| {
        let out = command.stdin(Stdio::null()).output_locked().unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8_lossy(&out.stdout).into_owned()
    };

    let (command, handover) = launch.start_claude("~/repo", &[], &conversation).unwrap();
    launch.hand_over(handover.expect("a sign-in to hand over"));
    assert_eq!(run(command), "started\n");
    let saw = format!("{TOKEN} 1\n");
    assert_eq!(host.read("home/claude-saw"), saw);

    let command = launch.restart_claude("~/repo", &[], &conversation).unwrap();
    let said = run(command);
    assert!(said.contains(ssh::REMOTE_UP_MARK), "{said}");
    assert_eq!(host.read("home/claude-saw"), format!("{saw}{saw}"));
    assert_eq!(asked.load(Ordering::SeqCst), 2);

    // Turned off meanwhile: no agent runs there signed out in its place.
    let refused = launch
        .restart_claude("~/repo", &[], &conversation)
        .unwrap_err();
    assert!(refused.contains("no longer uses"), "{refused}");
    assert_eq!(host.read("home/claude-saw"), format!("{saw}{saw}"));

    assert!(!host.read("ssh-args").contains(TOKEN));
    assert!(!host.read("ssh-env").contains(TOKEN));
    assert!(host.pipes().is_empty(), "{:?}", host.pipes());
}

/// A sign-in that does not get there ends the thread and says why, well before
/// the host's own bound. The agent does not run.
#[test]
fn a_sign_in_that_is_not_delivered_ends_the_thread_and_says_so() {
    let host = Host::new();
    std::fs::write(host.root.join("no-delivery"), "").unwrap();
    let launch = host.launch(signed_in(1).0);
    let (command, handover) = launch
        .start_claude("~/repo", &[], &ssh::new_uuid().unwrap())
        .unwrap();
    let emit: Emit = Arc::new(|_, _| {});
    let session = Session::spawn_with_reconnect(
        "t".into(),
        MaviTarget::Ssh {
            host: "devbox".into(),
            dir: "~/repo".into(),
            runner_id: None,
        },
        "ask".into(),
        None,
        command,
        emit,
        history::History::default(),
        None,
        session::ThreadTies::default(),
    )
    .unwrap();
    launch.attach(&session);
    launch.hand_over(handover.unwrap());
    assert!(
        wait_until(LIMIT, || session.summary().phase == MaviPhase::Ended),
        "the thread hangs"
    );
    let said = || {
        let (entries, _) = session.replay(0);
        entries.iter().any(|entry| {
            entry.line.contains("did not reach the host") && entry.line.contains("the pipe broke")
        })
    };
    assert!(wait_until(LIMIT, said), "{:?}", session.replay(0).0);
    assert_eq!(host.read("home/claude-saw"), "", "the agent ran");
    assert!(host.pipes().is_empty(), "{:?}", host.pipes());
}

/// With nobody there to hand it anything, or only a scrap of a token, the
/// script on the host ends by itself.
#[test]
fn the_wait_for_a_sign_in_ends_by_itself() {
    let host = Host::new();
    let agent = ssh::RemoteAgent {
        conversation: "0d235a3d-03cf-44a9-ad04-effb59321456",
        owner: "11111111-1111-4111-8111-111111111111",
    };
    let wait = format!("sleep {}", crate::runner::launch::MAC_SIGNIN_WAIT_SECS);
    for (sent, seconds) in [(None, 1), (Some("short\n"), 60)] {
        let pipe = ssh::make_signin_pipe(&host.env, "devbox").unwrap();
        let command =
            ssh::remote_agent_command("~/repo", "claude", &[], &agent, Some(&pipe), false);
        assert!(command.contains(&wait), "{command}");
        let command = command.replace(&wait, &format!("sleep {seconds}"));
        let mut child = Command::new("sh")
            .args(["-c", &command])
            .env("HOME", host.root.join("home"))
            .stdin(Stdio::null())
            .stderr(Stdio::piped())
            .spawn_locked()
            .unwrap();
        if let Some(sent) = sent {
            std::fs::write(&pipe, sent).unwrap();
        }
        assert!(
            wait_until(LIMIT, || child.try_wait().unwrap().is_some()),
            "{sent:?}: it waits for good"
        );
        assert_eq!(
            child.wait().unwrap().code(),
            Some(ssh::EXIT_NO_SIGNIN),
            "{sent:?}"
        );
        assert!(!Path::new(&pipe).exists());
    }
    assert_eq!(host.read("home/claude-saw"), "");
}

/// A Codex or custom agent runs on a host only once the person turned that on.
/// It is then told where its folder is as an absolute path, and its long-lived
/// ssh gets none of the app's environment.
#[test]
fn start_inner_accepts_non_claude_backends_over_ssh() {
    let host = Host::new();
    host.install("codex", &codex_script("", ""));
    host.install("my-agent", &acp_script("", ""));
    let launcher = json!([{"id": "mine", "label": "Mine", "binary": "my-agent", "mode": "acp"}]);
    let state = MaviState::default();
    for (backend, asks) in [("codex", "thread/start"), ("acp", "session/new")] {
        let request = || over_ssh(json!({"backend": backend, "launcherId": "mine"}));
        host.settings(json!({"version": 1, "custom_launchers": launcher}));
        assert_eq!(start(&state, request()).unwrap_err(), REMOTE_AGENTS_OFF);
        assert_eq!(host.read("ssh-args"), "", "{backend}: the host was reached");

        host.settings(json!({
            "version": 1, "custom_launchers": launcher, "mavi_remote_agents": true,
        }));
        let id = start(&state, request()).unwrap().id;
        assert!(
            wait_until(LIMIT, || state
                .summary(&id)
                .unwrap()
                .conversation_id
                .is_some()),
            "{backend}: {:?}",
            state.summary(&id)
        );
        let asked = host.read("home/.local/bin/asked");
        let start = asked
            .lines()
            .map(|line| serde_json::from_str::<Value>(line).unwrap())
            .find(|call| call["method"] == asks)
            .expect(asks);
        let cwd = host.root.join("home/repo");
        assert_eq!(start["params"]["cwd"], json!(cwd), "{backend}");
        host.assert_confined();
        state.get(&id).unwrap().stop();
        assert!(wait_until(LIMIT, || {
            state.summary(&id).unwrap().phase == MaviPhase::Ended
        }));
        for file in ["ssh-args", "ssh-env", "home/.local/bin/asked"] {
            let _ = std::fs::remove_file(host.root.join(file));
        }
    }
}

/// Codex on a host asks before each edit in the one mode there that lets it
/// write. The modes that only read are what they are on this computer.
#[test]
fn codex_on_a_host_asks_before_it_edits() {
    for (mode, approval, sandbox) in [
        ("inspect", "never", "read-only"),
        ("ask", "on-request", "read-only"),
        ("edit", "untrusted", "workspace-write"),
    ] {
        let host = Host::new();
        host.install("codex", &codex_script("", ""));
        host.settings(json!({"version": 1, "mavi_remote_agents": true}));
        let state = MaviState::default();
        let request = over_ssh(json!({"backend": "codex", "mode": mode}));
        let id = start(&state, request).unwrap().id;
        assert!(
            wait_until(LIMIT, || state
                .summary(&id)
                .unwrap()
                .conversation_id
                .is_some()),
            "{mode}: {:?}",
            state.summary(&id)
        );
        let asked = host.read("home/.local/bin/asked");
        let start = asked
            .lines()
            .map(|line| serde_json::from_str::<Value>(line).unwrap())
            .find(|call| call["method"] == "thread/start")
            .expect("thread/start");
        let params = &start["params"];
        assert_eq!(params["approvalPolicy"], approval, "{mode}");
        assert_eq!(params["sandbox"], sandbox, "{mode}");
        assert_eq!(params["approvalsReviewer"], "user", "{mode}");
        state.get(&id).unwrap().stop();
        assert!(wait_until(LIMIT, || {
            state.summary(&id).unwrap().phase == MaviPhase::Ended
        }));
    }
}

/// No agent runs unattended on a host, whichever it is: Waylode's command gate
/// is not there. Nothing is asked of the host first.
#[test]
fn refuse_unattended_remote_applies_to_all_ssh_backends() {
    let host = Host::new();
    host.settings(json!({"version": 1, "mavi_remote_agents": true}));
    let state = MaviState::default();
    for backend in ["claude", "codex", "acp"] {
        for mode in ["auto_review", "preapproved", "bypass"] {
            let request = over_ssh(json!({
                "backend": backend, "launcherId": "mine", "mode": mode, "acknowledged": true,
            }));
            let refused = start(&state, request).unwrap_err();
            assert_eq!(refused, SSH_UNGATED_REFUSAL, "{backend} {mode}");
        }
    }
    // Manvi runs threads on this computer alone, in any mode.
    let manvi = over_ssh(json!({"backend": "manvi"}));
    assert!(start(&state, manvi).is_err());
    assert_eq!(host.read("ssh-args"), "", "the host was reached");
}

/// What is missing on the host is named as the person knows it.
#[test]
fn the_probe_looks_for_the_agent_that_was_picked() {
    let host = Host::new();
    host.settings(json!({"version": 1, "custom_launchers": [
        {"id": "mine", "label": "My helper", "binary": "waylode-test-no-such-agent", "mode": "acp"},
    ]}));
    std::fs::remove_file(host.root.join("home/.local/bin/claude")).unwrap();
    let missing = |agent: &ssh::AgentProgram| {
        let probe = ssh::probe_in_env(&host.env, "devbox", "~/repo", agent);
        assert_eq!(probe.kind, ssh::MaviProbeKind::AgentMissing, "{probe:?}");
        let start = ssh::resolve_agent_dir(&host.env, "devbox", "~/repo", agent).unwrap_err();
        assert_eq!(start, probe.message);
        probe.message
    };
    let named = |program: &str, label: &str| ssh::AgentProgram {
        program: program.into(),
        label: label.into(),
    };
    let mine = ssh::AgentProgram::of(MaviBackend::Acp, Some("mine")).unwrap();
    assert_eq!(mine, named("waylode-test-no-such-agent", "My helper"));
    assert!(missing(&mine).starts_with("My helper is not installed on the host"));
    let codex = ssh::AgentProgram::of(MaviBackend::Codex, None).unwrap();
    assert_eq!(codex, named("codex", "Codex"));
    // The machine the test runs on may have a real one.
    let codex = named("waylode-test-no-such-codex", &codex.label);
    assert!(missing(&codex).starts_with("Codex is not installed on the host"));
    assert!(ssh::AgentProgram::of(MaviBackend::Manvi, None).is_err());
}

/// A saved runner's key is checked against its own pin, which a terminal does
/// not change, so that is not what a refusal sends the person to do.
#[test]
fn a_key_other_than_the_pinned_one_is_put_right_under_runners() {
    let host = Host::new();
    let refusing = host.root.join("refusing-ssh");
    script(
        &refusing,
        "#!/bin/sh\necho 'Host key verification failed.' >&2\nexit 255\n",
    );
    let mut env = host.env.clone();
    env.ssh = refusing;
    let claude = ssh::AgentProgram::of(MaviBackend::Claude, None).unwrap();
    for pinned in [false, true] {
        env.known_hosts_file = pinned.then(|| host.root.join("pinned_hosts"));
        let probe = ssh::probe_in_env(&env, "devbox", "~/repo", &claude);
        assert_eq!(probe.kind, ssh::MaviProbeKind::HostKey, "{probe:?}");
        let said = &probe.message;
        assert_eq!(
            said.contains("remove the runner under Runners and add it again"),
            pinned,
            "{said}"
        );
        assert_eq!(said.contains("from a terminal"), !pinned, "{said}");
        let start = ssh::resolve_agent_dir(&env, "devbox", "~/repo", &claude).unwrap_err();
        assert_eq!(&start, said);
    }
}

/// The saved runner a thread started with is gone: the thread goes on over plain
/// ssh, signed in as the host is, and says so. It is no way to pick an account on
/// a host that never was a saved runner.
#[test]
fn a_thread_whose_runner_was_removed_goes_on_without_the_macs_sign_in() {
    let host = Host::new();
    let state = MaviState::default();
    let id = start(
        &state,
        over_ssh(json!({"runnerId": "r-000000000000", "signinAccount": "work"})),
    )
    .unwrap()
    .id;
    let session = state.get(&id).unwrap();
    assert!(
        matches!(
            &session.target,
            MaviTarget::Ssh {
                runner_id: None,
                ..
            }
        ),
        "{:?}",
        session.target
    );
    assert!(
        wait_until(LIMIT, || !host.read("home/claude-saw").is_empty()),
        "the agent did not run"
    );
    assert_eq!(host.read("home/claude-saw"), "none 0\n");
    let said = session.replay(0).0;
    assert!(
        said.iter()
            .any(|entry| entry.line.contains("no longer a saved runner")),
        "{said:?}"
    );

    let refused = start(&state, over_ssh(json!({"signinAccount": "work"}))).unwrap_err();
    assert!(refused.contains("used only on a saved runner"), "{refused}");
}

/// Only a run that ran out of time is one: an ssh that cannot be started says that.
#[test]
fn a_probe_whose_ssh_does_not_start_is_not_a_timeout() {
    let host = Host::new();
    let mut env = host.env.clone();
    env.ssh = host.root.join("broken-ssh");
    script(&env.ssh, "#!/nowhere/no-such-interpreter\n");
    let claude = ssh::AgentProgram::of(MaviBackend::Claude, None).unwrap();
    let probe = ssh::probe_in_env(&env, "devbox", "~/repo", &claude);
    assert_eq!(probe.kind, ssh::MaviProbeKind::Failed, "{probe:?}");
    assert!(
        probe.message.contains("could not be started"),
        "{}",
        probe.message
    );
}

/// The list and the preview of a host's files are answered only once the person
/// turned them on.
#[test]
fn remote_files_are_read_only_when_turned_on() {
    let host = Host::new();
    let list = || {
        tauri::async_runtime::block_on(cmd_mavi_list_remote_files(
            "devbox".into(),
            "~/repo".into(),
            None,
        ))
    };
    // A file is read by the thread it belongs to: the host and the folder are
    // that thread's, and there is none to read before one exists.
    let state = MaviState::default();
    let id = start(&state, over_ssh(json!({}))).unwrap().id;
    assert!(wait_until(LIMIT, || {
        state.summary(&id).unwrap().phase == MaviPhase::Ended
    }));
    std::fs::remove_file(host.root.join("ssh-args")).unwrap();
    let read = |id: &str, path: &str| read_thread_file(&state, id, path);
    std::fs::write(host.root.join("home/repo/a.txt"), "a\n").unwrap();
    std::fs::write(host.root.join("home/other.txt"), "other\n").unwrap();
    assert!(list().is_err() && read(&id, "a.txt").is_err());
    assert_eq!(host.read("ssh-args"), "", "the host was reached");
    host.settings(json!({"version": 1, "mavi_remote_files": true}));
    assert_eq!(list().unwrap().files, ["a.txt"]);
    assert_eq!(read(&id, "a.txt").unwrap().content, "a\n");
    let outside = host.root.join("home/other.txt");
    assert!(read(&id, outside.to_str().unwrap()).is_err());
    let _ = std::fs::remove_file(host.root.join("ssh-args"));
    assert!(read("mavi-no-such-thread", "a.txt").is_err());
    assert_eq!(host.read("ssh-args"), "", "the host was reached");
}
