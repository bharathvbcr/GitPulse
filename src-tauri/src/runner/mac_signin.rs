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
//!    kernel and are gone. If the Mac never writes, the pane waits on the pipe
//!    until the person closes it (delivery itself gives up after 20 seconds).
//! 3. The Mac writes the token to that pipe over a batch ssh call, on that call's
//!    **stdin** (`[ -p pipe ] && cat > pipe`; the command line is a constant).
//!    The `-p` test means a pipe that is missing is a refusal, never a regular
//!    file that would hold the token.
//! 4. `start.sh` reads it with the shell's own `read` into a variable, removes
//!    the pipe, `export`s it and `exec`s the agent: the one process that gets it.
//!
//! **Security impact.** While the agent runs, any process running as that user
//! on the host can read the token from the agent's environment, and a
//! compromised host could take a token that lasts a year. That is why it is
//! per host, off by default, confirmed on the Mac, and labelled
//! ([`LABEL`]). The provider's documentation does not say how a setup token is
//! revoked, so a leaked one cannot be assumed recoverable.

use super::types::{CheckStatus, ProbeCheck, RunnerProbe};
use crate::harness::claude_key::{Keychain, SETUP_TOKEN_ENV};
use crate::ipc_error::CommandError;

/// What a host that gets the Mac's sign-in is called wherever it is shown.
pub const LABEL: &str = "uses your Mac's sign-in";

/// The environment variable the agent reads the token from.
pub const TOKEN_ENV: &str = SETUP_TOKEN_ENV;

/// A token that cannot be printed: it has no `Display`, and its `Debug` is
/// redacted, so it cannot reach a log through a format string.
pub struct Token(String);

impl Token {
    /// A token that holds only what [`crate::harness::claude_key::validate_setup_token`] allows.
    pub fn new(raw: &str) -> Result<Self, CommandError> {
        crate::harness::claude_key::validate_setup_token(raw)
            .map(|token| Self(token.to_string()))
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
        Ok(Keychain::system()?.setup_token_present()?)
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
    match probe.checks.iter_mut().find(|c| c.id == "claude_signin") {
        Some(check) => {
            check.status = CheckStatus::Pass;
            check.detail = detail;
        }
        None => probe.checks.push(ProbeCheck {
            id: "claude_signin".into(),
            status: CheckStatus::Pass,
            detail,
            required: false,
        }),
    }
}
