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

/// Default per-session turn limit injected into remote agent launches when
/// spend breakers are armed.
pub const DEFAULT_REMOTE_MAX_TURNS: u32 = 50;

/// Explicit per-session budget and turn limits injected into remote agent CLI
/// invocations (`start.sh`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SessionCap {
    /// Per-session USD cap passed to Claude Code via `--max-budget-usd`.
    pub max_budget_usd: Option<f64>,
    /// Per-session turn limit passed to Claude Code (`--max-turns`) and Codex
    /// (`-c max_turns=<n>`).
    pub max_turns: Option<u32>,
}

/// Builds explicit CLI budget and turn cap flags for a remote agent launcher.
pub fn session_cap_flags(launcher: &str, cap: &SessionCap) -> Vec<String> {
    let mut flags = Vec::new();
    match launcher {
        "claude" => {
            if let Some(usd) = cap.max_budget_usd.filter(|v| v.is_finite() && *v > 0.0) {
                flags.push("--max-budget-usd".to_string());
                flags.push(format!("{usd:.2}"));
            }
            if let Some(turns) = cap.max_turns.filter(|t| *t > 0) {
                flags.push("--max-turns".to_string());
                flags.push(turns.to_string());
            }
        }
        "codex" => {
            if let Some(turns) = cap.max_turns.filter(|t| *t > 0) {
                flags.push("-c".to_string());
                flags.push(format!("max_turns={turns}"));
            }
        }
        _ => {}
    }
    flags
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
    agent_flags_with_cap(launcher, permission_mode, acknowledged, repo, model, None)
}

/// The agent's flags for a remote session including optional per-session budget
/// and turn caps.
pub fn agent_flags_with_cap(
    launcher: &str,
    permission_mode: Option<&str>,
    acknowledged: bool,
    repo: &Path,
    model: Option<&ModelChoice>,
    cap: Option<&SessionCap>,
) -> Result<Vec<String>, RunnerRefusal> {
    validate_launcher(launcher)?;
    refuse_mode(permission_mode)?;
    let options = LaunchOptions {
        notify: false,
        setting_sources: None,
        model,
        hook: None,
    };
    let mut flags = interactive_args(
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
    .map_err(|message| refusal(Code::InvalidConfig, message))?
    .unwrap_or_default();
    if let Some(cap) = cap {
        flags.extend(session_cap_flags(launcher, cap));
    }
    Ok(flags)
}

/// How long `start.sh` waits for the Mac's sign-in before it gives up. Longer
/// than the Mac's own delivery bound (20 s), so a delivery in progress wins.
pub const MAC_SIGNIN_WAIT_SECS: u32 = 30;

/// The variable that makes Claude Code strip credentials from the subprocesses
/// it starts (Bash commands, hooks, stdio MCP servers). Set with the Mac's
/// token. It asks Claude Code to strip it (one layer, not shown to remove this
/// variable yet).
pub const SUBPROCESS_ENV_SCRUB: &str = "CLAUDE_CODE_SUBPROCESS_ENV_SCRUB";

/// The first Claude Code version whose subprocess scrub removes credential
/// variables by name. An older one removes only a short list of API keys, so
/// the Mac's token would reach every command the agent runs; such a host, and
/// one whose version is not known, is refused.
pub const MIN_SCRUB_CLAUDE: (u32, u32, u32) = (2, 1, 251);

/// Exported by every `start.sh` just before the agent starts, so a command run
/// from the agent can tell it runs under one. A dedicated name: the hooks read
/// `AGENT_KIND_ENV` to choose behaviour, and [`STRIPPED_ENV`] removes it on
/// purpose. Lane 2 adds this same name to `agent_env::AGENT_MARKERS`.
pub const RUNNER_AGENT_ENV: &str = "WAYLODE_RUNNER_AGENT";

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
    // The script runs with exactly the recorded login PATH. A record that does
    // not find the helpers it uses (stale, or a probe that read a banner) stops
    // here with the true cause, before the sign-in wait or the agent.
    script.push_str(
        "command -v cat >/dev/null 2>&1 && command -v sleep >/dev/null 2>&1 && command -v rm >/dev/null 2>&1 \\\n  || { echo 'Waylode: the recorded login PATH does not find cat, sleep and rm. Run the runner check again.' >&2; exit 1; }\n",
    );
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
        match tools.claude_at_least(MIN_SCRUB_CLAUDE) {
            Some(true) => {}
            known => {
                let (a, b, c) = MIN_SCRUB_CLAUDE;
                let found = match (&tools.claude_version, known) {
                    (Some(version), Some(false)) => format!("it reports {version}"),
                    _ => "its version is not known".to_string(),
                };
                return Err(refusal(
                    Code::RunnerNotReady,
                    format!(
                        "The Mac's sign-in needs Claude Code {a}.{b}.{c} or newer on the host: \
                         that is the first version that can keep the token out of the commands \
                         the agent runs, and {found}. Update Claude Code there and run the \
                         runner check again, or turn the Mac's sign-in off for this host."
                    ),
                ));
            }
        }
        // The token arrives once, on a named pipe Waylode made in this folder
        // and writes over ssh: `read` and `export` are the shell's own, so the
        // value is in no command line, no regular file and no tmux setting. The pipe is
        // removed as soon as it has been read, and a read that gets nothing
        // (the Mac gave up) stops here, never starting a signed-out agent.
        let pipe = wire::session_file_shell(sid, wire::TOKEN_PIPE);
        // Written by the watchdog before it ends the wait, so the message can
        // say a timeout from an abort. A regular, empty file in the session's
        // private folder: nothing secret is ever in it, and nothing is written
        // into the pipe to tell the two apart.
        let timeout_mark = wire::session_file_shell(sid, wire::TOKEN_TIMEOUT_MARK);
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
            "( sleep {MAC_SIGNIN_WAIT_SECS}; : > \"{timeout_mark}\"; echo >&3 ) &\nWL_WATCHDOG=$!\n"
        ));
        // The script holds the pipe's write end itself (`exec 3<>`), so `read`
        // never sees EOF: a half line is completed by the watchdog's newline or
        // by the Mac's abort newline, and `read` then succeeds with it. So what
        // was read is not trusted: whenever either mark exists, or the value is
        // shorter than a setup token can be, the variable is unset.
        let abort_mark = wire::session_file_shell(sid, wire::TOKEN_ABORT_MARK);
        script.push_str(&format!(
            "IFS= read -r {env} <&3 || {{ unset {env}; }}\nif [ -e \"{timeout_mark}\" ] || [ -e \"{abort_mark}\" ] || [ \"${{#{env}}}\" -lt {floor} ]; then unset {env}; fi\n",
            env = super::mac_signin::TOKEN_ENV,
            floor = crate::harness::claude_key::MIN_TOKEN_LEN
        ));
        script.push_str("kill $WL_WATCHDOG 2>/dev/null\nexec 3<&-\n");
        script.push_str(&format!("rm -f \"{pipe}\"\n"));
        script.push_str(&format!(
            "if [ -z \"${{{env}:-}}\" ]; then\n  if [ -e \"{timeout_mark}\" ]; then\n    echo 'Waylode did not hand over the sign-in: no answer from your Mac after {MAC_SIGNIN_WAIT_SECS} seconds.' >&2\n  else\n    echo 'Waylode did not hand over the sign-in: your Mac reported it could not hand it over. See Waylode on your Mac.' >&2\n  fi\n  rm -f \"{timeout_mark}\" \"{abort_mark}\"\n  exit 1\nfi\n",
            env = super::mac_signin::TOKEN_ENV
        ));
        script.push_str(&format!("rm -f \"{timeout_mark}\" \"{abort_mark}\"\n"));
        // Claude Code strips credentials from the commands, hooks and MCP
        // servers it starts when this is set: it asks Claude Code to strip the
        // token (one layer, not shown to remove this variable yet).
        script.push_str(&format!(
            "{SUBPROCESS_ENV_SCRUB}=1\nexport {SUBPROCESS_ENV_SCRUB}\n"
        ));
        script.push_str(&format!("export {}\n", super::mac_signin::TOKEN_ENV));
    } else if launcher == "claude" && tools.claude_signed_in == Some(false) {
        let agent = quote_for_script(agent)?;
        script.push_str(&format!("{agent} auth status >/dev/null 2>&1\n"));
        script.push_str("if [ \"$?\" = 1 ]; then\n");
        script.push_str(&format!("  {agent} auth login\n"));
        script.push_str("fi\n");
    }
    script.push_str(&format!(
        "{RUNNER_AGENT_ENV}=1\nexport {RUNNER_AGENT_ENV}\n"
    ));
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
    // Only the `#[cfg(unix)]` tests spawn `/bin/sh` and `mkfifo`.
    #[cfg(unix)]
    use crate::procguard::LockedSpawn as _;
    #[cfg(unix)]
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

    /// A runner whose Claude is new enough for the Mac's token.
    fn scrub_tools() -> Tools {
        let mut t = tools();
        t.claude_version = Some("2.1.251 (Claude Code)".into());
        t
    }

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
    fn session_cap_flags_are_injected_for_claude_and_codex_before_prompt_separator() {
        let repo = Path::new("/Users/a/repo");
        let cap = SessionCap {
            max_budget_usd: Some(5.0),
            max_turns: Some(DEFAULT_REMOTE_MAX_TURNS),
        };
        let claude_flags =
            agent_flags_with_cap("claude", Some("edit"), false, repo, None, Some(&cap)).unwrap();
        assert_eq!(
            claude_flags,
            [
                "--permission-mode",
                "acceptEdits",
                "--max-budget-usd",
                "5.00",
                "--max-turns",
                "50",
            ]
        );
        let script =
            start_script(&tools(), SID, "claude", &claude_flags, true, SignIn::Host).unwrap();
        let exec = script.lines().find(|l| l.starts_with("exec ")).unwrap();
        assert!(exec.contains("'--max-budget-usd' '5.00'"), "{exec}");
        assert!(exec.contains("'--max-turns' '50'"), "{exec}");

        let codex_flags =
            agent_flags_with_cap("codex", Some("ask"), false, repo, None, Some(&cap)).unwrap();
        assert_eq!(
            codex_flags,
            [
                "--sandbox",
                "read-only",
                "--ask-for-approval",
                "on-request",
                "-c",
                "max_turns=50",
            ]
        );
        let codex_script =
            start_script(&tools(), SID, "codex", &codex_flags, true, SignIn::Host).unwrap();
        let codex_exec = codex_script
            .lines()
            .find(|l| l.starts_with("exec "))
            .unwrap();
        assert!(codex_exec.contains("'-c' 'max_turns=50'"), "{codex_exec}");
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

    // Windows: runs the script under `/bin/sh`, which is not there.
    #[cfg(unix)]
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
        assert!(start_script(
            &tools(),
            SID,
            "claude",
            &["a\0b".to_string()],
            false,
            SignIn::Host
        )
        .is_err());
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
            lines[lines.len() - 7..],
            [
                "'/home/a/.local/bin/claude' auth status >/dev/null 2>&1",
                "if [ \"$?\" = 1 ]; then",
                "  '/home/a/.local/bin/claude' auth login",
                "fi",
                "WAYLODE_RUNNER_AGENT=1",
                "export WAYLODE_RUNNER_AGENT",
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
                .filter(|l| {
                    l.contains(forbidden)
                        && !l.starts_with("export PATH")
                        && !l.starts_with(&format!("export {RUNNER_AGENT_ENV}"))
                })
                .count();
            assert_eq!(found, 0, "{forbidden} in\n{out}");
        }
        // The only variables a host-login script exports are PATH and the
        // constant runner marker.
        let exported: Vec<&str> = out.lines().filter(|l| l.starts_with("export ")).collect();
        assert_eq!(
            exported,
            ["export PATH", &format!("export {RUNNER_AGENT_ENV}")],
            "{out}"
        );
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
        let mut signed_out = scrub_tools();
        signed_out.claude_signed_in = Some(false);
        let host = start_script(&signed_out, SID, "claude", &[], false, SignIn::Host).unwrap();
        assert!(
            host.contains("auth login"),
            "unchanged when it is off: {host}"
        );
        assert!(!host.contains("CLAUDE_CODE_OAUTH_TOKEN"));

        let mac = start_script(&signed_out, SID, "claude", &[], false, SignIn::MacToken).unwrap();
        assert!(
            !mac.contains("auth login") && !mac.contains("auth status"),
            "{mac}"
        );
        let pipe = "$HOME/.waylode-runner/sessions/0123456789abcdef/token.pipe";
        let open = format!("exec 3<>\"{pipe}\"");
        let read = "IFS= read -r CLAUDE_CODE_OAUTH_TOKEN <&3".to_string();
        let at = |needle: &str| {
            mac.find(needle)
                .unwrap_or_else(|| panic!("{needle} missing: {mac}"))
        };
        // Bounded: the pipe is opened read-write (so the open never blocks), and a
        // watchdog ends the wait; the descriptor is closed before the pipe goes.
        assert!(at(&open) < at("sleep 30"), "{mac}");
        assert!(
            at("sleep 30") < at(&read),
            "the watchdog is armed before the read"
        );
        assert!(at(&read) < at("exec 3<&-") && at("exec 3<&-") < at("rm -f"));
        assert!(
            !mac.contains("< \""),
            "no blocking redirect-open of the pipe: {mac}"
        );
        assert!(at("rm -f") < at("export CLAUDE_CODE_OAUTH_TOKEN"));
        assert!(
            at("export CLAUDE_CODE_OAUTH_TOKEN") < mac.rfind("exec ").unwrap(),
            "the agent is exec'd with it"
        );
        // Nothing prints it, traces it or passes it to another program.
        for banned in [
            "set -x",
            "echo \"$",
            "printf",
            "env CLAUDE",
            "CLAUDE_CODE_OAUTH_TOKEN=",
        ] {
            assert!(!mac.contains(banned), "{banned}: {mac}");
        }
        // Only Claude has a token to take.
        assert!(start_script(&tools(), SID, "codex", &[], false, SignIn::MacToken).is_err());
    }

    /// Runs the real script under `/bin/sh` (dash on the Linux hosts) with a
    /// pipe nobody writes to, and the wait shortened to one second: it must
    /// leave by itself, closed, with the message, and never start the agent. On
    /// the unbounded script this test never finishes, so it polls a deadline.
    // Windows: needs `/bin/sh` and `/usr/bin/mkfifo`.
    #[cfg(unix)]
    #[test]
    fn a_mac_that_never_writes_ends_the_wait_and_never_starts_the_agent() {
        let mut t = scrub_tools();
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
            .status_locked()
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
        assert!(
            said.contains("no answer from your Mac"),
            "a timeout says so: {said}"
        );
        assert!(!said.contains("reported it could not"), "{said}");
    }

    /// The Mac's own abort (an empty line) ends the wait at once and says that
    /// the Mac gave up, not that time ran out; nothing but the empty line is
    /// written into the pipe.
    #[cfg(unix)]
    #[test]
    fn a_mac_that_aborts_is_told_apart_from_a_timeout() {
        let mut t = scrub_tools();
        t.login_path = "/bin:/usr/bin".into();
        let script = start_script(&t, SID, "claude", &[], false, SignIn::MacToken)
            .unwrap()
            .replace(&format!("sleep {MAC_SIGNIN_WAIT_SECS}"), "sleep 10");
        let home = tempfile::tempdir().unwrap();
        let session = home.path().join(".waylode-runner/sessions").join(SID);
        std::fs::create_dir_all(&session).unwrap();
        std::fs::create_dir_all(home.path().join(".waylode-runner/worktrees").join(SID)).unwrap();
        let pipe = session.join(wire::TOKEN_PIPE);
        assert!(Command::new("/usr/bin/mkfifo")
            .arg(&pipe)
            .status_locked()
            .unwrap()
            .success());
        std::fs::write(home.path().join("start.sh"), &script).unwrap();
        let mut child = Command::new("/bin/sh")
            .arg(home.path().join("start.sh"))
            .env("HOME", home.path())
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn_locked()
            .unwrap();
        let writer = std::thread::spawn(move || {
            use std::io::Write as _;
            let mut file = std::fs::OpenOptions::new().write(true).open(pipe).unwrap();
            file.write_all(b"\n").unwrap();
        });
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(8);
        let status = loop {
            if let Some(status) = child.try_wait().unwrap() {
                break status;
            }
            if std::time::Instant::now() > deadline {
                let _ = child.kill();
                let _ = child.wait();
                panic!("start.sh did not end on the Mac's abort");
            }
            std::thread::sleep(std::time::Duration::from_millis(50));
        };
        writer.join().unwrap();
        assert_eq!(status.code(), Some(1));
        let mut said = String::new();
        std::io::Read::read_to_string(&mut child.stderr.take().unwrap(), &mut said).unwrap();
        assert!(
            said.contains("your Mac reported it could not hand it over"),
            "{said}"
        );
        assert!(!said.contains("no answer from your Mac"), "{said}");
    }

    /// Runs the Mac-sign-in `start.sh` (its wait shortened) against a pipe
    /// that `feed` writes to, as the Mac would. Returns the exit code (the
    /// agent path ends in 127, since the agent binary does not exist) and what
    /// the script said on stderr.
    #[cfg(unix)]
    fn drive_mac_signin(
        wait_secs: u32,
        feed: impl FnOnce(std::path::PathBuf, std::path::PathBuf) + Send + 'static,
    ) -> (Option<i32>, String) {
        let mut t = scrub_tools();
        t.login_path = "/bin:/usr/bin".into();
        let script = start_script(&t, SID, "claude", &[], false, SignIn::MacToken)
            .unwrap()
            .replace(
                &format!("sleep {MAC_SIGNIN_WAIT_SECS}"),
                &format!("sleep {wait_secs}"),
            );
        let home = tempfile::tempdir().unwrap();
        let session = home.path().join(".waylode-runner/sessions").join(SID);
        std::fs::create_dir_all(&session).unwrap();
        std::fs::create_dir_all(home.path().join(".waylode-runner/worktrees").join(SID)).unwrap();
        let pipe = session.join(wire::TOKEN_PIPE);
        assert!(Command::new("/usr/bin/mkfifo")
            .arg(&pipe)
            .status_locked()
            .unwrap()
            .success());
        std::fs::write(home.path().join("start.sh"), &script).unwrap();
        let mut child = Command::new("/bin/sh")
            .arg(home.path().join("start.sh"))
            .env("HOME", home.path())
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn_locked()
            .unwrap();
        let writer = std::thread::spawn(move || feed(pipe, session));
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
        let status = loop {
            if let Some(status) = child.try_wait().unwrap() {
                break status;
            }
            if std::time::Instant::now() > deadline {
                let _ = child.kill();
                let _ = child.wait();
                panic!("start.sh did not end");
            }
            std::thread::sleep(std::time::Duration::from_millis(50));
        };
        writer.join().unwrap();
        let mut said = String::new();
        std::io::Read::read_to_string(&mut child.stderr.take().unwrap(), &mut said).unwrap();
        (status.code(), said)
    }

    /// A line cut short is never exported. The script holds the pipe's write end
    /// itself (`exec 3<>`), so `read` never sees EOF: the watchdog's newline or
    /// the Mac's abort newline completes the half line and `read` succeeds.
    /// The script must refuse on the timeout mark whatever was read.
    #[cfg(unix)]
    #[test]
    fn a_half_line_completed_by_the_watchdog_is_never_exported() {
        let long = "a".repeat(40);
        let (code, said) = drive_mac_signin(1, move |pipe, _| {
            use std::io::Write as _;
            let mut file = std::fs::OpenOptions::new().write(true).open(pipe).unwrap();
            // No newline: the writer died mid-line (the pipe stays open on
            // the script's own descriptor).
            file.write_all(long.as_bytes()).unwrap();
            drop(file);
        });
        assert_eq!(
            code,
            Some(1),
            "the agent was started on a half line: {said}"
        );
        assert!(said.contains("no answer from your Mac"), "{said}");
    }

    /// The same half line completed by the Mac's abort: the abort command
    /// creates the abort mark before its empty line, and the script refuses on
    /// the mark even though the half line is long enough to look like a token.
    #[cfg(unix)]
    #[test]
    fn a_half_line_completed_by_the_macs_abort_is_never_exported() {
        let long = "a".repeat(40);
        let (code, said) = drive_mac_signin(10, move |pipe, session| {
            use std::io::Write as _;
            let mut file = std::fs::OpenOptions::new().write(true).open(pipe).unwrap();
            file.write_all(long.as_bytes()).unwrap();
            // What `RunnerService::abort_command` does, in its order.
            std::fs::write(session.join(wire::TOKEN_ABORT_MARK), b"").unwrap();
            file.write_all(b"\n").unwrap();
        });
        assert_eq!(
            code,
            Some(1),
            "the agent was started on a half line: {said}"
        );
        assert!(said.contains("reported it could not"), "{said}");
    }

    /// A line shorter than a setup token can be is refused, mark or not.
    #[cfg(unix)]
    #[test]
    fn a_line_below_the_token_length_floor_is_never_exported() {
        let (code, said) = drive_mac_signin(10, |pipe, _| {
            use std::io::Write as _;
            let mut file = std::fs::OpenOptions::new().write(true).open(pipe).unwrap();
            file.write_all(b"abc\n").unwrap();
        });
        assert_eq!(
            code,
            Some(1),
            "the agent was started on a short value: {said}"
        );
    }

    /// The Mac's failed delivery leaves the abort mark before it writes.
    #[test]
    fn the_macs_abort_command_marks_before_it_writes() {
        let command = crate::runner::service::RunnerService::abort_command(SID).unwrap();
        let mark = command.find(wire::TOKEN_ABORT_MARK).expect("mark named");
        let echo = command.find("echo").expect("echo");
        assert!(mark < echo, "{command}");
    }

    /// The Mac's token is given to Claude Code with its subprocess scrub asked
    /// for (one layer, not shown to remove this variable yet); the host's own
    /// login is not.
    #[test]
    fn the_mac_token_start_turns_on_claude_codes_subprocess_scrub() {
        let mac = start_script(&scrub_tools(), SID, "claude", &[], true, SignIn::MacToken).unwrap();
        let scrub = format!("export {SUBPROCESS_ENV_SCRUB}");
        let at = |needle: &str| {
            mac.find(needle)
                .unwrap_or_else(|| panic!("{needle} missing: {mac}"))
        };
        assert!(
            mac.contains(&format!("{SUBPROCESS_ENV_SCRUB}=1\n")),
            "{mac}"
        );
        assert!(
            at(&scrub) < mac.rfind("exec ").unwrap(),
            "set before the agent starts"
        );
        let host = start_script(&scrub_tools(), SID, "claude", &[], true, SignIn::Host).unwrap();
        assert!(!host.contains(SUBPROCESS_ENV_SCRUB), "{host}");
    }

    /// A host whose Claude is older than the scrub's floor, or whose version is
    /// not known, is refused, naming the minimum: the token would otherwise
    /// reach every command the agent runs.
    #[test]
    fn the_mac_token_is_refused_where_the_scrub_cannot_be_relied_on() {
        for (version, ok) in [
            (None, false),
            (Some("not a version"), false),
            (Some("2.1.250 (Claude Code)"), false),
            (Some("1.9.999 (Claude Code)"), false),
            (Some("2.1.251 (Claude Code)"), true),
            (Some("2.2.0 (Claude Code)"), true),
            (Some("3.0.1"), true),
        ] {
            let mut t = tools();
            t.claude_version = version.map(str::to_string);
            let made = start_script(&t, SID, "claude", &[], false, SignIn::MacToken);
            assert_eq!(made.is_ok(), ok, "{version:?}");
            if let Err(refused) = made {
                assert_eq!(refused.code, Code::RunnerNotReady);
                assert!(refused.message.contains("2.1.251"), "{}", refused.message);
            }
            // The host's own login never needed the floor.
            assert!(start_script(&t, SID, "claude", &[], false, SignIn::Host).is_ok());
        }
    }

    /// Every start script marks the agent's environment as a runner's, whichever
    /// agent and sign-in; the marker is a constant, never the hooks' agent kind.
    #[test]
    fn every_start_script_exports_the_runner_marker_before_the_agent() {
        assert_ne!(RUNNER_AGENT_ENV, crate::hooks::AGENT_KIND_ENV);
        assert!(!STRIPPED_ENV.contains(&RUNNER_AGENT_ENV));
        let export = format!("{RUNNER_AGENT_ENV}=1\nexport {RUNNER_AGENT_ENV}\n");
        for (launcher, sign_in) in [
            ("claude", SignIn::Host),
            ("codex", SignIn::Host),
            ("claude", SignIn::MacToken),
        ] {
            let script = start_script(&scrub_tools(), SID, launcher, &[], true, sign_in).unwrap();
            let at = script
                .find(&export)
                .unwrap_or_else(|| panic!("{launcher}: {script}"));
            assert!(at < script.rfind("exec ").unwrap(), "{launcher}: {script}");
        }
    }

    /// `start.sh` runs with PATH exactly the recorded login PATH, so it checks
    /// that PATH finds its helpers before anything uses one or waits for the
    /// Mac, and stops with the true cause when it does not.
    #[cfg(unix)]
    #[test]
    fn a_recorded_path_that_misses_the_helpers_stops_the_script_first() {
        let script =
            start_script(&scrub_tools(), SID, "claude", &[], true, SignIn::MacToken).unwrap();
        let guard = script.find("command -v cat").expect("guard");
        assert!(guard < script.find("WL_PROMPT=$(cat").unwrap());
        assert!(guard < script.find("exec 3<>").unwrap());
        let mut t = scrub_tools();
        t.login_path = "/nonexistent-waylode-dir".into();
        let script = start_script(&t, SID, "claude", &[], false, SignIn::Host).unwrap();
        let home = tempfile::tempdir().unwrap();
        std::fs::write(home.path().join("start.sh"), &script).unwrap();
        let out = Command::new("/bin/sh")
            .arg(home.path().join("start.sh"))
            .env("HOME", home.path())
            .stdin(Stdio::null())
            .output_locked()
            .unwrap();
        assert_eq!(out.status.code(), Some(1));
        let said = String::from_utf8_lossy(&out.stderr);
        assert!(said.contains("does not find cat, sleep and rm"), "{said}");
    }

    /// With a prompt, no program other than the agent runs once the token is in
    /// the environment: the prompt is read first, and the token is unset before
    /// the read so even the pipe's `rm` cannot inherit it.
    #[test]
    fn no_child_runs_after_the_token_is_exported() {
        let mac = start_script(&scrub_tools(), SID, "claude", &[], true, SignIn::MacToken).unwrap();
        let exported = mac
            .find("export CLAUDE_CODE_OAUTH_TOKEN")
            .expect("exported");
        assert!(
            !mac[exported..].contains("$("),
            "a substitution runs after export: {mac}"
        );
        assert!(mac.contains("WL_PROMPT=$(cat"), "{mac}");
        let unset = mac
            .find("unset CLAUDE_CODE_OAUTH_TOKEN")
            .expect("unset first");
        assert!(unset < mac.find("exec 3<>").unwrap() && unset < mac.find("IFS= read").unwrap());
        assert!(mac.find("WL_PROMPT=").unwrap() < unset);
    }
}
