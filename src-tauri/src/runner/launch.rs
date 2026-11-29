//! What runs on the runner: the agent's argument vector and the `start.sh`
//! that execs it.
//!
//! The flags come from the one table every local launch uses
//! (`workbench::terminal_command::interactive_args`, which expands the
//! permission mode through `policy()`), with two differences that are both
//! about what exists on the runner. The launch options that inject the laptop's
//! own paths (the notification flags and the gate hook binary) are off, because
//! neither a hook binary nor GitPulse's socket exists there. And the two modes
//! that only make sense behind a gate, `bypass` and `preapproved`, are refused:
//! nothing on a runner can stop what they allow, so until a remote gate exists
//! they are not offered at all (`mode_not_allowed_remotely`).
//!
//! `start.sh` is written by GitPulse and holds only quoted constants: the
//! recorded login `PATH`, the recorded agent path, the policy flags and, as a
//! `$(cat …)` of a file written over stdin, the prompt. The prompt is the
//! person's own text and is never on any command line.

use super::error::{Code, RunnerRefusal};
use super::registry::Tools;
use super::ssh::{is_remote_text, quote_for_script};
use super::wire;
use crate::tool_config::ModelChoice;
use crate::workbench::terminal_command::{interactive_args, LaunchOptions};
use std::path::Path;

/// The agents a runner can run.
pub const LAUNCHERS: [&str; 2] = ["claude", "codex"];

/// The permission modes a runner refuses: every one that approves tool use
/// without asking the person. `auto_review` is one of them (claude's
/// `--permission-mode auto`, codex's `--approve-for-me`). Only `inspect`, `ask`
/// and `edit` run remotely, until a gate exists on the runner.
pub const REFUSED_MODES: [&str; 3] = ["bypass", "preapproved", "auto_review"];

/// Environment names the terminal sets on a session's child, and the tab's
/// hooks read. Every one is removed from the ssh child's environment and named
/// again with `env -u` in the tab's command and in git's `core.sshCommand`
/// (see [`crate::runner::ssh::scrubbed_names`], which adds every other
/// `GITPULSE_*` name the laptop's own environment holds).
pub const STRIPPED_ENV: [&str; 12] = [
    crate::terminal::orchestrate::SESSION_TOKEN_ENV,
    crate::terminal::orchestrate::LEGACY_SESSION_TOKEN_ENV,
    crate::terminal::TERMINAL_SESSION_ENV,
    crate::terminal::LEGACY_TERMINAL_SESSION_ENV,
    crate::sysload::RUN_ID_ENV,
    crate::sysload::LEGACY_RUN_ID_ENV,
    crate::alerts::bridge::SESSION_ENV,
    crate::alerts::bridge::LEGACY_SESSION_ENV,
    crate::alerts::bridge::SOCKET_ENV,
    crate::alerts::bridge::LEGACY_SOCKET_ENV,
    crate::hooks::AGENT_KIND_ENV,
    crate::hooks::LEGACY_AGENT_KIND_ENV,
];

fn refusal(code: Code, message: impl Into<String>) -> RunnerRefusal {
    RunnerRefusal::new(code, message)
}

/// Whether `launcher` is one a runner can run.
pub fn validate_launcher(launcher: &str) -> Result<(), RunnerRefusal> {
    if LAUNCHERS.contains(&launcher) {
        Ok(())
    } else {
        Err(refusal(
            Code::RunnerNotReady,
            "A runner runs claude or codex.",
        ))
    }
}

/// Refuses a permission mode that approves without asking. The one place the
/// rule lives: a session start, an attempt's preparation and the tests all ask
/// it, so a mode the page sends is judged here whatever the page believes.
pub fn refuse_mode(permission_mode: Option<&str>) -> Result<(), RunnerRefusal> {
    match permission_mode.map(str::trim) {
        Some(mode) if REFUSED_MODES.contains(&mode) => Err(refusal(
            Code::ModeNotAllowedRemotely,
            format!(
                "'{mode}' is not available on a runner: it lets the agent act without asking, \
                 and Waylode's command gate does not run there, so nothing would stand \
                 between the agent and the machine. Use inspect, ask or edit."
            ),
        )),
        _ => Ok(()),
    }
}

/// The agent's flags for a remote session: policy flags first, then the
/// person's model default, all before the prompt.
pub fn agent_flags(
    launcher: &str,
    permission_mode: Option<&str>,
    acknowledged: bool,
    repo: &Path,
    model: Option<&ModelChoice>,
) -> Result<Vec<String>, RunnerRefusal> {
    validate_launcher(launcher)?;
    refuse_mode(permission_mode)?;
    let options = LaunchOptions {
        notify: false,
        setting_sources: None,
        model,
        hook: None,
    };
    let flags = interactive_args(
        Some(launcher),
        permission_mode,
        acknowledged,
        &options,
        repo,
        None,
        None,
        false,
        None,
    )
    .map_err(|message| refusal(Code::InvalidConfig, message))?;
    Ok(flags.unwrap_or_default())
}

/// How long `start.sh` waits for the Mac's sign-in before it gives up. Longer
/// than the Mac's own delivery bound (20 s), so a delivery in progress wins.
pub const MAC_SIGNIN_WAIT_SECS: u32 = 30;

/// How the agent signs in, which `start.sh` is written for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SignIn {
    /// The host's own login. A Claude that was signed out at the last probe
    /// signs in first, in this pane.
    Host,
    /// The Mac's token (spec 004 T-54): `start.sh` reads it from the session's
    /// pipe and gives it to the agent alone. Claude only; no sign-in step runs.
    MacToken,
}

/// The text of `sessions/<sid>/start.sh`.
///
/// It exports the recorded login `PATH`, changes into the session's checkout
/// and execs the agent (after `claude auth login`, when Claude was signed out,
/// or after reading the Mac's token, with [`SignIn::MacToken`]). With a prompt,
/// the agent gets it as the one positional argument after `--`, read from
/// `prompt.txt` at run time.
pub fn start_script(
    tools: &Tools,
    sid: &str,
    launcher: &str,
    flags: &[String],
    has_prompt: bool,
    sign_in: SignIn,
) -> Result<String, RunnerRefusal> {
    validate_launcher(launcher)?;
    let agent = tools.agent(launcher).ok_or_else(|| {
        refusal(
            Code::RunnerNotReady,
            format!("The runner has no {launcher} on its login PATH."),
        )
    })?;
    if !is_remote_text(&tools.login_path) || !is_remote_text(agent) {
        return Err(refusal(
            Code::RunnerNotReady,
            "A recorded runner path has characters Waylode will not put in a script.",
        ));
    }
    if sid.len() != 16 || !sid.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')) {
        return Err(refusal(Code::UnknownSession, "That is not a session id."));
    }
    let mut script = String::new();
    script.push_str("#!/bin/sh\n");
    script.push_str("# Written by Waylode. Constants only; the prompt is read from prompt.txt.\n");
    script.push_str(&format!("PATH={}\n", quote_for_script(&tools.login_path)?));
    script.push_str("export PATH\n");
    script.push_str(&format!(
        "cd \"{}\" || exit 1\n",
        wire::worktree_dir_shell(sid)
    ));
    // A Claude session on a runner that was signed out at the last probe signs
    // in first, in this same pane: `claude auth login` prints its URL and takes
    // the code the person pastes, once. Asked again when the script runs, so a
    // sign-in done since the probe is not asked for twice, and only an exit code
    // of exactly 1 means signed out: anything else goes straight to the agent,
    // which asks by itself. No token or credential is read or passed here.
    if sign_in == SignIn::MacToken {
        if launcher != "claude" {
            return Err(refusal(
                Code::RunnerNotReady,
                "Only Claude takes the Mac's sign-in.",
            ));
        }
        // The token arrives once, on a named pipe Waylode made in this folder
        // and writes over ssh: `read` and `export` are the shell's own, so the
        // value is in no command line, no regular file and no tmux setting. The pipe is
        // removed as soon as it has been read, and a read that gets nothing
        // (the Mac gave up) stops here, never starting a signed-out agent.
        let pipe = wire::session_file_shell(sid, wire::TOKEN_PIPE);
        // The prompt is read BEFORE the token exists, so `cat` (a child of this
        // shell) never inherits it; the token is also unset before the read so
        // an inherited value cannot reach `rm`.
        if has_prompt {
            script.push_str(&format!(
                "WL_PROMPT=$(cat \"{}\")\n",
                wire::session_file_shell(sid, "prompt.txt")
            ));
        }
        script.push_str(&format!("unset {}\n", super::mac_signin::TOKEN_ENV));
        script.push_str("echo 'Waiting for your Mac sign-in from Waylode...' >&2\n");
        // POSIX sh (dash on Debian/Ubuntu) has neither `read -t` nor `read -u`,
        // and `read < pipe` blocks in open() until a writer appears, so the wait
        // cannot be bounded that way. Instead the pipe is opened read-write on
        // fd 3 (`<>` does not block on Linux), and a watchdog writes one empty
        // line into it after the bound: the read then returns empty and the
        // script fails closed. The Mac's real write wins whenever it is first.
        script.push_str(&format!(
            "exec 3<>\"{pipe}\" || {{ echo 'Waylode did not hand over the sign-in.' >&2; exit 1; }}\n"
        ));
        script.push_str(&format!(
            "( sleep {MAC_SIGNIN_WAIT_SECS}; echo >&3 ) &\nWL_WATCHDOG=$!\n"
        ));
        script.push_str(&format!(
            "IFS= read -r {env} <&3 || {{ echo 'Waylode did not hand over the sign-in.' >&2; exit 1; }}\n",
            env = super::mac_signin::TOKEN_ENV
        ));
        script.push_str("kill $WL_WATCHDOG 2>/dev/null\nexec 3<&-\n");
        script.push_str(&format!("rm -f \"{pipe}\"\n"));
        script.push_str(&format!(
            "[ -n \"${env}\" ] || {{ echo 'Waylode did not hand over the sign-in.' >&2; exit 1; }}\n",
            env = super::mac_signin::TOKEN_ENV
        ));
        script.push_str(&format!("export {}\n", super::mac_signin::TOKEN_ENV));
    } else if launcher == "claude" && tools.claude_signed_in == Some(false) {
        let agent = quote_for_script(agent)?;
        script.push_str(&format!("{agent} auth status >/dev/null 2>&1\n"));
        script.push_str("if [ \"$?\" = 1 ]; then\n");
        script.push_str(&format!("  {agent} auth login\n"));
        script.push_str("fi\n");
    }
    let mut words = vec![format!("exec {}", quote_for_script(agent)?)];
    for flag in flags {
        words.push(quote_for_script(flag)?);
    }
    if has_prompt {
        words.push("--".to_string());
        if sign_in == SignIn::MacToken {
            words.push("\"$WL_PROMPT\"".to_string());
        } else {
            words.push(format!(
                "\"$(cat \"{}\")\"",
                wire::session_file_shell(sid, "prompt.txt")
            ));
        }
    }
    script.push_str(&words.join(" "));
    script.push('\n');
    Ok(script)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::procguard::LockedSpawn as _;
    use std::process::{Command, Stdio};

    fn tools() -> Tools {
        Tools {
            git: "/usr/bin/git".into(),
            git_receive_pack: "/usr/lib/git-core/git-receive-pack".into(),
            git_upload_pack: "/usr/lib/git-core/git-upload-pack".into(),
            tmux: "/usr/bin/tmux".into(),
            claude: Some("/home/a/.local/bin/claude".into()),
            codex: Some("/usr/local/bin/codex".into()),
            login_path: "/usr/local/bin:/usr/bin".into(),
            claude_version: None,
            claude_signed_in: None,
        }
    }

    const SID: &str = "0123456789abcdef";

    #[test]
    fn remote_flags_are_policy_flags_before_the_separator() {
        let repo = Path::new("/Users/a/repo");
        let flags = agent_flags("claude", Some("edit"), false, repo, None).unwrap();
        assert_eq!(flags, ["--permission-mode", "acceptEdits"]);
        let model = ModelChoice {
            model: Some("opus".into()),
            ..ModelChoice::default()
        };
        let flags = agent_flags("claude", Some("inspect"), false, repo, Some(&model)).unwrap();
        assert_eq!(
            &flags[..2],
            ["--permission-mode", "plan"],
            "policy flags come first"
        );
        assert!(
            flags.windows(2).any(|w| w == ["--model", "opus"]),
            "{flags:?}"
        );
        let script = start_script(&tools(), SID, "claude", &flags, true, SignIn::Host).unwrap();
        let exec = script.lines().find(|l| l.starts_with("exec ")).unwrap();
        let separator = exec.find(" -- ").expect("a prompt follows a separator");
        for flag in &flags {
            let at = exec
                .find(&format!("'{flag}'"))
                .unwrap_or_else(|| panic!("{flag} missing: {exec}"));
            assert!(
                at < separator,
                "{flag} must come before the separator: {exec}"
            );
        }
        assert!(
            exec.ends_with(
                "\"$(cat \"$HOME/.waylode-runner/sessions/0123456789abcdef/prompt.txt\")\""
            ),
            "{exec}"
        );
        // No prompt, no separator.
        let bare = start_script(&tools(), SID, "claude", &flags, false, SignIn::Host).unwrap();
        assert!(!bare.contains(" -- "), "{bare}");
        // codex goes through the same table.
        let codex = agent_flags("codex", Some("ask"), false, repo, None).unwrap();
        assert_eq!(
            codex,
            ["--sandbox", "read-only", "--ask-for-approval", "on-request"]
        );
    }

    #[test]
    fn bypass_and_preapproved_are_refused_on_a_runner() {
        let repo = Path::new("/Users/a/repo");
        for launcher in LAUNCHERS {
            for mode in ["bypass", "preapproved"] {
                // However the acknowledgement is spelled: refusing is not a
                // matter of whether the person agreed.
                for ack in [false, true] {
                    let error = agent_flags(launcher, Some(mode), ack, repo, None).unwrap_err();
                    assert_eq!(
                        error.code,
                        Code::ModeNotAllowedRemotely,
                        "{launcher} {mode} {ack}"
                    );
                }
            }
            for mode in ["inspect", "ask", "edit"] {
                assert!(
                    agent_flags(launcher, Some(mode), false, repo, None).is_ok(),
                    "{launcher} {mode}"
                );
            }
        }
    }

    #[test]
    fn no_laptop_hook_path_reaches_the_runner() {
        let repo = Path::new("/Users/a/repo");
        let mut flags = agent_flags("claude", Some("edit"), false, repo, None).unwrap();
        flags.extend(agent_flags("codex", Some("edit"), false, repo, None).unwrap());
        let script = start_script(&tools(), SID, "claude", &flags, true, SignIn::Host).unwrap();
        for forbidden in [
            "gitpulse-hook",
            "hook",
            "--settings",
            "notify",
            "/Users/",
            "GITPULSE",
            "socket",
        ] {
            assert!(!script.contains(forbidden), "{forbidden} in\n{script}");
        }
        assert!(
            !script.contains(repo.to_str().unwrap()),
            "the laptop's repository path stays on the laptop"
        );
    }

    #[test]
    fn the_prompt_is_never_on_a_command_line() {
        // `start_script` takes no prompt text at all: it can only name the file.
        let script = start_script(&tools(), SID, "claude", &[], true, SignIn::Host).unwrap();
        assert!(script.contains("prompt.txt"));
        // And what a person types is not interpreted if it reaches a script as a
        // flag value: it is one quoted word.
        let nasty = [
            "--append-system-prompt".to_string(),
            "'; touch /tmp/pwned; echo '".to_string(),
        ];
        let script = start_script(&tools(), SID, "claude", &nasty, false, SignIn::Host).unwrap();
        let out = std::process::Command::new("/bin/sh")
            .arg("-c")
            .arg(format!(
                "set -- {}; printf '%s|' \"$@\"",
                script
                    .lines()
                    .find(|l| l.starts_with("exec "))
                    .unwrap()
                    .trim_start_matches("exec ")
            ))
            .output_locked()
            .unwrap();
        let printed = String::from_utf8(out.stdout).unwrap();
        assert!(
            printed.starts_with(
                "/home/a/.local/bin/claude|--append-system-prompt|'; touch /tmp/pwned; echo '|"
            ),
            "{printed}"
        );
    }

    #[test]
    fn the_script_refuses_what_it_cannot_quote_or_run() {
        let mut odd = tools();
        // Shell syntax in a PATH is data (quoted into the script), not a refusal.
        odd.login_path = "/a:$(b)".into();
        assert!(start_script(&odd, SID, "claude", &[], false, SignIn::Host).is_ok());
        // A line break cannot be one word of a PATH assignment.
        odd.login_path = "/a\n/b".into();
        assert!(start_script(&odd, SID, "claude", &[], false, SignIn::Host).is_err());
        let mut none = tools();
        none.claude = None;
        assert_eq!(
            start_script(&none, SID, "claude", &[], false, SignIn::Host)
                .unwrap_err()
                .code,
            Code::RunnerNotReady
        );
        assert_eq!(
            start_script(&tools(), "x'y", "claude", &[], false, SignIn::Host)
                .unwrap_err()
                .code,
            Code::UnknownSession
        );
        assert!(validate_launcher("grok").is_err());
        assert!(start_script(&tools(), SID, "claude", &["a\0b".to_string()], false, SignIn::Host).is_err());
    }

    /// T-39: every option goes to the runner's own tmux server (`-L waylode`),
    /// in the same invocation that starts or finds that server, so it applies
    /// whether the server is new or already running, and the person's default
    /// tmux server is never addressed. Written with the literal text, not the
    /// constants, so a changed spelling shows up here.
    #[test]
    fn runner_tmux_options_are_set_on_its_own_socket() {
        let first = crate::runner::ssh::attach_command("/usr/bin/tmux", SID).unwrap();
        assert_eq!(
            first,
            "'/usr/bin/tmux' -L waylode start-server ';' \
             set-option -sq extended-keys on ';' \
             set-option -sq focus-events on ';' \
             set-option -sq set-clipboard on ';' \
             set-option -gq allow-passthrough on ';' \
             new-session -A -s 'wl-0123456789abcdef' '/bin/sh' \
             '.waylode-runner/sessions/0123456789abcdef/start.sh'"
        );
        // One tmux invocation, and it names the runner's socket before any
        // command: nothing in it can reach the default server.
        let words: Vec<&str> = first.split(' ').collect();
        assert_eq!(words.iter().filter(|w| w.contains("tmux")).count(), 1);
        assert_eq!(words[1..3], ["-L", "waylode"]);
        assert_eq!(words.iter().filter(|w| **w == "-L").count(), 1);
        // The later tabs only attach: no option, no server start.
        let later = crate::runner::ssh::reattach_command("/usr/bin/tmux", SID).unwrap();
        assert_eq!(
            later,
            "'/usr/bin/tmux' -L waylode attach-session -t 'wl-0123456789abcdef'"
        );
    }

    /// A Claude session on a runner signed out at the probe signs in first, in
    /// the same pane, then runs the agent. Every other state goes straight to
    /// the agent.
    #[test]
    fn a_signed_out_claude_signs_in_first_in_the_same_pane() {
        let flags = ["--permission-mode".to_string(), "plan".to_string()];
        let with = |signed_in: Option<bool>| {
            let mut t = tools();
            t.claude_signed_in = signed_in;
            start_script(&t, SID, "claude", &flags, true, SignIn::Host).unwrap()
        };
        let out = with(Some(false));
        let lines: Vec<&str> = out.lines().collect();
        assert_eq!(
            lines[lines.len() - 5..],
            [
                "'/home/a/.local/bin/claude' auth status >/dev/null 2>&1",
                "if [ \"$?\" = 1 ]; then",
                "  '/home/a/.local/bin/claude' auth login",
                "fi",
                "exec '/home/a/.local/bin/claude' '--permission-mode' 'plan' -- \
                 \"$(cat \"$HOME/.waylode-runner/sessions/0123456789abcdef/prompt.txt\")\"",
            ]
        );
        // Signed in, or not known (a timeout, garbage, no reading): no login step.
        for state in [Some(true), None] {
            let script = with(state);
            assert!(!script.contains("auth"), "{state:?}: {script}");
            assert!(script.lines().last().unwrap().starts_with("exec "));
        }
        // Never for codex, whatever was recorded about claude.
        let mut t = tools();
        t.claude_signed_in = Some(false);
        let codex = start_script(&t, SID, "codex", &[], false, SignIn::Host).unwrap();
        assert!(!codex.contains("auth"), "{codex}");
        // No credential, token or environment value is in the script.
        for forbidden in [
            "TOKEN",
            "token",
            "CLAUDE_CODE_OAUTH",
            "export ",
            "credentials",
        ] {
            let found = out
                .lines()
                .filter(|l| l.contains(forbidden) && !l.starts_with("export PATH"))
                .count();
            assert_eq!(found, 0, "{forbidden} in\n{out}");
        }
    }

    #[test]
    fn the_stripped_env_names_the_session_token() {
        assert!(STRIPPED_ENV.contains(&"GITPULSE_SESSION_TOKEN"));
        assert!(STRIPPED_ENV.contains(&"GITPULSE_TERMINAL_SESSION"));
    }

    /// Every name the terminal itself puts in a session's environment is
    /// stripped, not just the three the first version knew. The terminal spawn
    /// sets these six (`terminal/mod.rs`, `workbench::terminal_command::launch_env`).
    #[test]
    fn the_stripped_env_names_every_variable_the_terminal_sets_on_a_session() {
        for name in [
            "WAYLODE_SESSION_TOKEN",
            "WAYLODE_TERMINAL_SESSION",
            "WAYLODE_RUN_ID",
            "WAYLODE_SESSION_ID",
            "WAYLODE_NOTIFY_SOCKET",
            "WAYLODE_AGENT_KIND",
            "GITPULSE_SESSION_TOKEN",
            "GITPULSE_TERMINAL_SESSION",
            "GITPULSE_RUN_ID",
            "GITPULSE_SESSION_ID",
            "GITPULSE_NOTIFY_SOCKET",
            "GITPULSE_AGENT_KIND",
        ] {
            assert!(STRIPPED_ENV.contains(&name), "{name} is not stripped");
        }
        assert!(STRIPPED_ENV
            .iter()
            .all(|n| n.starts_with("WAYLODE_") || n.starts_with("GITPULSE_")));
    }

    /// `auto_review` approves without asking (claude `--permission-mode auto`,
    /// codex `--approve-for-me`), so a runner refuses it like bypass and
    /// preapproved, acknowledged or not, for both agents.
    #[test]
    fn every_mode_that_approves_without_asking_is_refused_on_a_runner() {
        let repo = Path::new("/Users/a/repo");
        for launcher in LAUNCHERS {
            for mode in ["bypass", "preapproved", "auto_review"] {
                for acknowledged in [false, true] {
                    let error = agent_flags(launcher, Some(mode), acknowledged, repo, None)
                        .expect_err("a mode that approves without asking must be refused");
                    assert_eq!(
                        error.code,
                        Code::ModeNotAllowedRemotely,
                        "{launcher} {mode} {acknowledged}"
                    );
                }
            }
            for mode in ["inspect", "ask", "edit"] {
                assert!(
                    agent_flags(launcher, Some(mode), false, repo, None).is_ok(),
                    "{launcher} {mode}"
                );
            }
        }
        assert_eq!(REFUSED_MODES, ["bypass", "preapproved", "auto_review"]);
    }

    /// T-54: with the Mac's sign-in, `start.sh` reads the token from the
    /// session's pipe with the shell's own `read`, exports it and execs the
    /// agent, and never runs a sign-in step of its own.
    #[test]
    fn the_mac_sign_in_is_read_from_the_pipe_and_replaces_the_host_login() {
        let mut signed_out = tools();
        signed_out.claude_signed_in = Some(false);
        let host = start_script(&signed_out, SID, "claude", &[], false, SignIn::Host).unwrap();
        assert!(host.contains("auth login"), "unchanged when it is off: {host}");
        assert!(!host.contains("CLAUDE_CODE_OAUTH_TOKEN"));

        let mac = start_script(&signed_out, SID, "claude", &[], false, SignIn::MacToken).unwrap();
        assert!(!mac.contains("auth login") && !mac.contains("auth status"), "{mac}");
        let pipe = "$HOME/.waylode-runner/sessions/0123456789abcdef/token.pipe";
        let open = format!("exec 3<>\"{pipe}\"");
        let read = "IFS= read -r CLAUDE_CODE_OAUTH_TOKEN <&3".to_string();
        let at = |needle: &str| mac.find(needle).unwrap_or_else(|| panic!("{needle} missing: {mac}"));
        // Bounded: the pipe is opened read-write (so the open never blocks), and a
        // watchdog ends the wait; the descriptor is closed before the pipe goes.
        assert!(at(&open) < at("sleep 30"), "{mac}");
        assert!(at("sleep 30") < at(&read), "the watchdog is armed before the read");
        assert!(at(&read) < at("exec 3<&-") && at("exec 3<&-") < at("rm -f"));
        assert!(!mac.contains("< \""), "no blocking redirect-open of the pipe: {mac}");
        assert!(at("rm -f") < at("export CLAUDE_CODE_OAUTH_TOKEN"));
        assert!(
            at("export CLAUDE_CODE_OAUTH_TOKEN") < mac.rfind("exec ").unwrap(),
            "the agent is exec'd with it"
        );
        // Nothing prints it, traces it or passes it to another program.
        for banned in ["set -x", "echo \"$", "printf", "env CLAUDE", "CLAUDE_CODE_OAUTH_TOKEN="] {
            assert!(!mac.contains(banned), "{banned}: {mac}");
        }
        // Only Claude has a token to take.
        assert!(start_script(&tools(), SID, "codex", &[], false, SignIn::MacToken).is_err());
    }

    /// Runs the real script under `/bin/sh` (dash on the Linux hosts) with a
    /// pipe nobody writes to, and the wait shortened to one second: it must
    /// leave by itself, closed, with the message, and never start the agent. On
    /// the unbounded script this test never finishes, so it polls a deadline.
    #[test]
    fn a_mac_that_never_writes_ends_the_wait_and_never_starts_the_agent() {
        let mut t = tools();
        t.login_path = "/bin:/usr/bin".into();
        let script = start_script(&t, SID, "claude", &[], false, SignIn::MacToken)
            .unwrap()
            .replace(&format!("sleep {MAC_SIGNIN_WAIT_SECS}"), "sleep 1");
        let home = tempfile::tempdir().unwrap();
        let session = home.path().join(".waylode-runner/sessions").join(SID);
        std::fs::create_dir_all(&session).unwrap();
        std::fs::create_dir_all(home.path().join(".waylode-runner/worktrees").join(SID)).unwrap();
        let made = Command::new("/usr/bin/mkfifo")
            .arg(session.join(wire::TOKEN_PIPE))
            .status()
            .unwrap();
        assert!(made.success());
        std::fs::write(home.path().join("start.sh"), &script).unwrap();
        let mut child = Command::new("/bin/sh")
            .arg(home.path().join("start.sh"))
            .env("HOME", home.path())
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn_locked()
            .unwrap();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(15);
        let status = loop {
            if let Some(status) = child.try_wait().unwrap() {
                break status;
            }
            if std::time::Instant::now() > deadline {
                let _ = child.kill();
                let _ = child.wait();
                panic!("start.sh is still waiting on the pipe after 15 s");
            }
            std::thread::sleep(std::time::Duration::from_millis(50));
        };
        assert_eq!(status.code(), Some(1));
        let mut said = String::new();
        std::io::Read::read_to_string(&mut child.stderr.take().unwrap(), &mut said).unwrap();
        assert!(said.contains("did not hand over the sign-in"), "{said}");
    }

    /// With a prompt, no program other than the agent runs once the token is in
    /// the environment: the prompt is read first, and the token is unset before
    /// the read so even the pipe's `rm` cannot inherit it.
    #[test]
    fn no_child_runs_after_the_token_is_exported() {
        let mac = start_script(&tools(), SID, "claude", &[], true, SignIn::MacToken).unwrap();
        let exported = mac.find("export CLAUDE_CODE_OAUTH_TOKEN").expect("exported");
        assert!(!mac[exported..].contains("$("), "a substitution runs after export: {mac}");
        assert!(mac.contains("WL_PROMPT=$(cat"), "{mac}");
        let unset = mac.find("unset CLAUDE_CODE_OAUTH_TOKEN").expect("unset first");
        assert!(unset < mac.find("exec 3<>").unwrap() && unset < mac.find("IFS= read").unwrap());
        assert!(mac.find("WL_PROMPT=").unwrap() < unset);
    }
}
