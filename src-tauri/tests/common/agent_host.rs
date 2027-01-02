// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! An agent host as the shipped binaries see one, and the hook and tool calls
//! made under it. For suites that talk to `waylode-hook` and `waylode-mcp` as a
//! real session does. Declare it as `mod agent_host;`, beside `mod common;`.

// A suite that needs no stderr of its own reads as not using all of it.
#![allow(dead_code)]

use super::common;
use serde_json::{json, Value};
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use tempfile::TempDir;
use waylode_lib::procguard::LockedSpawn;

pub const HOOK: &str = env!("CARGO_BIN_EXE_waylode-hook");
pub const MCP: &str = env!("CARGO_BIN_EXE_waylode-mcp");

/// Set in a host process: it runs [`agent_host_mode`].
const HOST_ROLE: &str = "WAYLODE_TEST_E2E_AGENT_HOST";
/// How a host's answer starts, apart from the test harness's own output.
const HOST_REPLY: &str = "e2e-agent-host-reply ";

fn log_dir() -> PathBuf {
    PathBuf::from(std::env::var_os("HOME").expect("HOME")).join("logs")
}

/// An agent host as the binaries see one: a process named as the host's CLI
/// (`claude`, `agy`), which the process scan classifies as that agent, alive
/// for the whole test, with every hook and tool call made for that session run
/// as its child.
///
/// That is what the sender check works from. A hook binds its peer to the agent
/// process above it, and a tool call proves which peer it may speak for by
/// walking up to its own agent process. With no agent above the test, a hook
/// binds both peers to the test binary itself and no tool call can prove it is
/// either of them, so every send is refused as a spoof. That is the case on CI
/// (run 46797642555); on a developer's machine the agent running the tests was
/// the process above both peers, and the tests passed there by accident.
///
/// The host is a copy of this test binary under the CLI's name, running
/// [`agent_host_mode`].
pub struct Host {
    child: Child,
    commands: Option<ChildStdin>,
    replies: BufReader<ChildStdout>,
    _exe: TempDir,
}

impl Host {
    pub fn start(cli: &str, cwd: &Path) -> Self {
        let dir = tempfile::tempdir().expect("a directory for the host");
        let exe = dir
            .path()
            .join(format!("{cli}{}", std::env::consts::EXE_SUFFIX));
        common::copy_program(std::env::current_exe().expect("this test binary"), &exe)
            .expect("copy this test binary as the host");
        let mut child = Command::new(&exe)
            .args([
                // As both suites declare it: `mod agent_host;`.
                "agent_host::agent_host_mode",
                "--exact",
                "--nocapture",
                "--test-threads=1",
            ])
            .current_dir(cwd)
            .env(HOST_ROLE, "1")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .spawn_locked()
            .expect("start the agent host");
        let commands = child.stdin.take();
        let replies = BufReader::new(child.stdout.take().expect("the host's stdout"));
        Self {
            child,
            commands,
            replies,
            _exe: dir,
        }
    }

    /// Runs `program` with `args` in `cwd` as this host's child, with `input`
    /// on its stdin: (exit code, stdout, stderr).
    pub fn run(
        &mut self,
        program: &str,
        args: &[String],
        cwd: &Path,
        input: &str,
    ) -> (i32, String, String) {
        self.run_with(program, args, cwd, input, &[])
    }

    /// [`Host::run`] with more environment for the child.
    pub fn run_with(
        &mut self,
        program: &str,
        args: &[String],
        cwd: &Path,
        input: &str,
        extra: &[(&str, &str)],
    ) -> (i32, String, String) {
        let logs = log_dir();
        let mut env = vec![(
            waylode_lib::logging::LOG_DIR_ENV,
            logs.to_str().expect("a UTF-8 path"),
        )];
        env.extend_from_slice(extra);
        let command = json!({
            "program": program,
            "args": args,
            "cwd": cwd.to_str().expect("a UTF-8 path"),
            "env": env,
            "stdin": input,
        });
        let commands = self.commands.as_mut().expect("the host's stdin");
        writeln!(commands, "{command}")
            .and_then(|()| commands.flush())
            .expect("send the host a command");
        let mut line = String::new();
        loop {
            line.clear();
            let read = self.replies.read_line(&mut line).expect("read the host");
            assert!(read > 0, "the agent host exited before answering");
            // The harness has already written `test agent_host_mode ... ` on this
            // line, so the answer is found after the marker, not at the start.
            if let Some((_, reply)) = line.trim_end().split_once(HOST_REPLY) {
                let reply: Value = serde_json::from_str(reply).expect("the host's answer");
                return (
                    i32::try_from(reply["code"].as_i64().expect("an exit code"))
                        .expect("an exit code"),
                    reply["stdout"].as_str().expect("stdout").to_owned(),
                    reply["stderr"].as_str().expect("stderr").to_owned(),
                );
            }
        }
    }
}

impl Drop for Host {
    fn drop(&mut self) {
        // Closing its stdin ends the host; the kill is for one that is stuck.
        drop(self.commands.take());
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// Not a test of its own: the body of a [`Host`], run in a copy of this test
/// binary. It runs each command it is sent as its own child and answers with
/// what the command did, until its stdin closes.
#[test]
fn agent_host_mode() {
    if std::env::var_os(HOST_ROLE).is_none() {
        return;
    }
    let mut out = std::io::stdout();
    for line in std::io::stdin().lock().lines() {
        let line = line.expect("read a command");
        let command: Value = serde_json::from_str(&line).expect("a command");
        let text = |v: &Value| v.as_str().expect("a string").to_owned();
        let mut cmd = Command::new(text(&command["program"]));
        cmd.args(command["args"].as_array().expect("args").iter().map(text))
            .current_dir(text(&command["cwd"]))
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        for pair in command["env"].as_array().expect("env") {
            cmd.env(text(&pair[0]), text(&pair[1]));
        }
        let mut child = cmd.spawn_locked().expect("spawn the host's command");
        child
            .stdin
            .take()
            .expect("stdin")
            .write_all(text(&command["stdin"]).as_bytes())
            .expect("write the command's stdin");
        let done = child.wait_with_output().expect("the command's output");
        let reply = json!({
            "code": done.status.code().unwrap_or(-1),
            "stdout": String::from_utf8_lossy(&done.stdout),
            "stderr": String::from_utf8_lossy(&done.stderr),
        });
        writeln!(out, "{HOST_REPLY}{reply}")
            .and_then(|()| out.flush())
            .expect("answer the test");
    }
}

/// One `waylode-mcp call` from `host`: (exit code, parsed stdout, raw text).
pub fn call(host: &mut Host, tool: &str, args: &[(&str, String)]) -> (i32, Value, String) {
    let mut argv = vec!["call".to_owned(), tool.to_owned()];
    argv.extend(args.iter().map(|(k, v)| format!("{k}={v}")));
    argv.extend(["--write".to_owned(), "--compact".to_owned()]);
    let cwd = std::env::current_dir().expect("the test's directory");
    let (code, stdout, stderr) = host.run(MCP, &argv, &cwd, "");
    let v = serde_json::from_str(stdout.trim()).unwrap_or(Value::Null);
    (code, v, format!("{stdout}{stderr}"))
}

/// One hook invocation from `host` with `stdin` as the host would send it.
pub fn hook(host: &mut Host, args: &[&str], cwd: &Path, stdin: &Value) -> (i32, String) {
    let argv: Vec<String> = args.iter().map(|a| (*a).to_owned()).collect();
    let (code, stdout, stderr) = host.run(HOOK, &argv, cwd, &stdin.to_string());
    (code, format!("{stdout}{stderr}"))
}
