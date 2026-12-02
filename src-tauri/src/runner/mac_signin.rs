//! Using the Mac's Claude sign-in on a remote host the person opted in (spec 004
//! T-54; "Which account a remote session uses").
//!
//! Waylode keeps one `claude setup-token` token in the macOS Keychain
//! ([`crate::harness::claude_key::Keychain`], under its own service), entered by
//! the person and never read from Claude's own files. For a host with the
//! switch on ([`super::approval::RemoteApproval::use_mac_signin`]) the runner
//! hands it to the Claude agent it starts there, and to nothing else.
//!
//! **How it travels.** It never rides a command line, an environment Waylode
//! sets up on the host, a regular file, or the tmux server. The one thing made
//! on the host for it is a **named pipe** (a file-system entry, never a file
//! with contents), which exists from the start of the session until the agent
//! has read it:
//!
//! 1. The agent is a child of the host's tmux server, not of ssh, so nothing
//!    exported on the ssh side, and no tmux argument (`new-session -e`,
//!    `send-keys`, `set-environment`), can reach it without also reaching tmux's
//!    argv or environment.
//! 2. So `start.sh` blocks reading a **named pipe** that the runner made beside
//!    it (`mkfifo`, mode 0600, in the session's private folder). A pipe has no
//!    contents on disk: the bytes pass from one process to the other through the
//!    kernel and are gone. If the Mac never writes, `start.sh` gives up after
//!    [`super::launch::MAC_SIGNIN_WAIT_SECS`] (30) seconds and exits 1; the Mac's own
//!    delivery gives up after 20 seconds and writes an abort line (an empty
//!    line), which ends the wait at once.
//! 3. The Mac writes the token to that pipe over a batch ssh call, on that call's
//!    **stdin** (`[ -p pipe ] && cat > pipe`; the command line is a constant).
//!    The `-p` test means a pipe that is missing is a refusal, never a regular
//!    file that would hold the token.
//! 4. `start.sh` reads it with the shell's own `read` into a variable, removes
//!    the pipe, `export`s it, turns on Claude Code's subprocess scrub
//!    (`CLAUDE_CODE_SUBPROCESS_ENV_SCRUB`) and `exec`s the agent. The agent is
//!    the process that holds it.
//!
//! **Security impact.** The scrub asks Claude Code to remove credentials from
//! the commands, hooks and MCP servers the agent starts. It is one layer, not a
//! guarantee, and nothing here has yet shown that it removes this variable
//! (the real-host test, T-55, is what would): so nothing may claim the token is
//! hidden from the agent's children. A host whose Claude Code is older than
//! [`super::launch::MIN_SCRUB_CLAUDE`] or of unknown version is refused. With
//! the scrub on, on Linux the agent's shell commands lose `ps`, `pgrep` and
//! `kill` visibility of the host's other processes, `CLAUDE_CONFIG_DIR` and
//! other credential-shaped variables are stripped from hooks and MCP servers,
//! and `GITHUB_TOKEN` is left in place. Any other process running as that user
//! on the host can still read the token from the agent's environment, and a
//! compromised host could take a token that lasts a year. That is why it is
//! per host, off by default, confirmed on the Mac, and labelled
//! ([`LABEL`]). The provider's documentation does not say how a setup token is
//! revoked, so a leaked one cannot be assumed recoverable.
//!
//! **At rest on the Mac.** The token is an app-owned login-Keychain item
//! (`dev.vbcr.waylode.claude-setup-token.app`), created and read in-process
//! through `Security.framework` by [`crate::harness::claude_key`], never through
//! `/usr/bin/security`, like the Claude API key. Its access list trusts only the
//! signed app, so another process asking for it meets the Keychain's own
//! prompt, and only a process that declared itself the key owner may read it.
//! A token an older build saved in the `security`-made item is read once
//! through `security`, copied, and that item deleted. In memory it is held in
//! wiping buffers on a best-effort basis: the pipe of that one-time `security`
//! read and the kernel's buffers cannot be wiped.

use super::types::{CheckStatus, ProbeCheck, RunnerProbe};
use crate::harness::claude_key::{Keychain, SETUP_TOKEN_ENV};
use crate::ipc_error::CommandError;
use zeroize::Zeroizing;

/// The name of the control that saves the token, as the Runners panel shows
/// it. The refusals that send a person there say this; a test reads the panel
/// to prove the control exists under this name.
pub const TOKEN_CONTROL: &str = "Mac sign-in token";

/// What a host that gets the Mac's sign-in is called wherever it is shown.
pub const LABEL: &str = "uses your Mac's sign-in";

/// The environment variable the agent reads the token from.
pub const TOKEN_ENV: &str = SETUP_TOKEN_ENV;

/// A token that cannot be printed: it has no `Display`, and its `Debug` is
/// redacted, so it cannot reach a log through a format string.
pub struct Token(Zeroizing<String>);

impl zeroize::ZeroizeOnDrop for Token {}

impl Token {
    /// A token that holds only what [`crate::harness::claude_key::validate_setup_token`] allows.
    pub fn new(raw: &str) -> Result<Self, CommandError> {
        crate::harness::claude_key::validate_setup_token(raw)
            .map(|token| Self(Zeroizing::new(token.to_string())))
            .map_err(CommandError::from)
    }

    /// The token, for the one place that writes it to the pipe.
    pub(crate) fn expose(&self) -> &str {
        &self.0
    }
}

impl std::fmt::Debug for Token {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("Token(redacted)")
    }
}

/// Where the saved token is read from. The production one is the Keychain.
pub trait TokenSource: Send + Sync {
    /// The saved token, `None` when there is none.
    fn load(&self) -> Result<Option<Token>, CommandError>;
    /// Whether one is saved, without decrypting it.
    fn present(&self) -> Result<bool, CommandError>;
}

/// The login Keychain.
pub struct KeychainTokens;

impl TokenSource for KeychainTokens {
    fn load(&self) -> Result<Option<Token>, CommandError> {
        match Keychain::system()?.load_setup_token()? {
            Some(raw) => Token::new(&raw).map(Some),
            None => Ok(None),
        }
    }

    fn present(&self) -> Result<bool, CommandError> {
        Keychain::system()?.setup_token_present()
    }
}

/// The production source.
pub fn system() -> std::sync::Arc<dyn TokenSource> {
    std::sync::Arc::new(KeychainTokens)
}

/// Saves the token the person typed (validated first), replacing any saved one.
pub fn save(raw: &str) -> Result<(), CommandError> {
    Keychain::system()?.save_setup_token(raw)
}

/// Removes the saved token. Hosts that were opted in stay opted in and are
/// refused at their next start until a token is saved again.
pub fn remove() -> Result<(), CommandError> {
    Keychain::system()?.delete_setup_token()
}

/// A source with nothing in it, for a service that is not to reach a Keychain.
pub struct NoTokens;

impl TokenSource for NoTokens {
    fn load(&self) -> Result<Option<Token>, CommandError> {
        Ok(None)
    }

    fn present(&self) -> Result<bool, CommandError> {
        Ok(false)
    }
}

/// Says on the probe's sign-in line that this host gets the Mac's sign-in, in
/// place of what the host itself reported: the host's own login is not what
/// the agent will use.
pub fn label_probe(probe: &mut RunnerProbe) {
    let detail = format!(
        "This host {LABEL}: Waylode hands Claude agents it starts here the token saved in your \
         Mac's Keychain, so the host's own Claude login is not used."
    );
    set_signin_line(probe, CheckStatus::Pass, detail);
}

/// For a host whose switch is on but whose approval could not be checked just
/// now (its ssh configuration could not be read in time): never a pass, and
/// not the host's own login line either.
pub fn label_probe_unverified(probe: &mut RunnerProbe) {
    set_signin_line(
        probe,
        CheckStatus::NotRun,
        "Mac sign-in is on for this host; not verified just now. Waylode could not read where the \
         host's address goes, so it cannot say the approval still holds."
            .to_string(),
    );
}

fn set_signin_line(probe: &mut RunnerProbe, status: CheckStatus, detail: String) {
    match probe.checks.iter_mut().find(|c| c.id == "claude_signin") {
        Some(check) => {
            check.status = status;
            check.detail = detail;
        }
        None => probe.checks.push(ProbeCheck {
            id: "claude_signin".into(),
            status,
            detail,
            required: false,
        }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn wipes_on_drop<T: zeroize::ZeroizeOnDrop>() {}

    /// A refusal that names a place must name one that exists: the control is
    /// in the Runners panel, under the name the refusals use, and the switch
    /// they mention is there too.
    #[test]
    fn the_control_the_refusals_name_exists_in_the_panel() {
        let approvals = include_str!("../../../src/lib/components/runners/RunnerApprovals.svelte");
        let panel = include_str!("../../../src/lib/components/runners/RunnersPanel.svelte");
        assert!(approvals.contains(&format!("<div class=\"gp-label\">{TOKEN_CONTROL}</div>")));
        assert!(approvals.contains("Use my Mac's Claude sign-in"));
        assert!(approvals.contains("type=\"password\""));
        assert!(
            panel.contains("<RunnerApprovals"),
            "the panel mounts the approvals section"
        );
    }

    /// The token and what the Keychain loader hands out wipe themselves when
    /// dropped. A change back to a plain `String` fails to compile here.
    #[test]
    fn the_token_and_its_loader_wipe_what_they_hold() {
        wipes_on_drop::<Token>();
        wipes_on_drop::<Zeroizing<String>>();
        let _: fn(&Keychain) -> Result<Option<Zeroizing<String>>, CommandError> =
            Keychain::load_setup_token;
    }
}
