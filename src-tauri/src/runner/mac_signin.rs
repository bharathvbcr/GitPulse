// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Using the Mac's Claude sign-in on a remote host the person opted in (spec 004
//! T-54; "Which account a remote session uses").
//!
//! Waylode keeps `claude setup-token` tokens in the macOS Keychain
//! ([`crate::harness::claude_key::Keychain`], under their own service), entered
//! by the person and never read from Claude's own files: one unnamed token (the
//! one saved before accounts had names), and any number of **named sign-in
//! accounts** up to [`MAX_ACCOUNTS`], one Keychain item each. Their names, and
//! nothing else, are listed in a small file beside Waylode's settings
//! ([`INDEX_FILE`]) so the page can offer them without asking the Keychain to
//! enumerate. For a host with the switch on
//! ([`super::approval::RemoteApproval::use_mac_signin`]) the runner hands the
//! chosen account's token (the host's
//! [`super::approval::RemoteApproval::mac_signin_account`], or the one picked
//! for that start) to the Claude agent it starts there, and to nothing else.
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
//! through `security`, copied, and that item deleted. A named account's token
//! is an app-owned item of its own
//! (`dev.vbcr.waylode.claude-setup-token.app.<name>`); named accounts came
//! after that move, so no `security`-made item ever held one. In memory it is held in
//! wiping buffers on a best-effort basis: the pipe of that one-time `security`
//! read and the kernel's buffers cannot be wiped.

use super::types::{CheckStatus, ProbeCheck, RunnerProbe};
use crate::harness::claude_key::{
    named_setup_token_service, validate_signin_account, Keychain, SETUP_TOKEN_ENV,
};
use crate::ipc_error::CommandError;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use zeroize::Zeroizing;

/// The most named sign-in accounts kept.
pub const MAX_ACCOUNTS: usize = 32;
/// The file, in Waylode's settings folder, that lists the named accounts.
pub const INDEX_FILE: &str = "runner-signin-accounts.json";
const INDEX_VERSION: u32 = 1;
const MAX_INDEX_BYTES: u64 = 16 * 1024;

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

/// Where saved tokens are read from. The production one is the Keychain.
///
/// `account` names a sign-in account; `None` is the unnamed token.
pub trait TokenSource: Send + Sync {
    /// The account's saved token, `None` when there is none.
    fn load(&self, account: Option<&str>) -> Result<Option<Token>, CommandError>;
    /// Whether the account's token is saved, without decrypting it.
    fn present(&self, account: Option<&str>) -> Result<bool, CommandError>;
    /// The named accounts, sorted. Says nothing of whether their tokens are
    /// still in the Keychain; [`TokenSource::present`] does.
    fn accounts(&self) -> Result<Vec<String>, CommandError>;
}

/// The login Keychain, with the named accounts listed in `index`.
pub struct KeychainTokens {
    index: Option<PathBuf>,
}

impl TokenSource for KeychainTokens {
    fn load(&self, account: Option<&str>) -> Result<Option<Token>, CommandError> {
        match Keychain::system_for_setup_tokens()?.load_setup_token(account)? {
            Some(raw) => Token::new(&raw).map(Some),
            None => Ok(None),
        }
    }

    fn present(&self, account: Option<&str>) -> Result<bool, CommandError> {
        Keychain::system_for_setup_tokens()?.setup_token_present(account)
    }

    fn accounts(&self) -> Result<Vec<String>, CommandError> {
        match &self.index {
            Some(path) => read_index(path),
            None => Ok(Vec::new()),
        }
    }
}

/// The index file in Waylode's settings folder, when that folder resolves.
fn default_index() -> Option<PathBuf> {
    crate::path_layout::state_dir().map(|dir| dir.join(INDEX_FILE))
}

/// The production source.
pub fn system() -> std::sync::Arc<dyn TokenSource> {
    std::sync::Arc::new(KeychainTokens {
        index: default_index(),
    })
}

fn index_path() -> Result<PathBuf, CommandError> {
    default_index().ok_or_else(|| {
        CommandError::from("Cannot resolve Waylode's settings folder for the sign-in accounts.")
    })
}

/// Saves the token the person typed (validated first) under `account`
/// (`None`: the unnamed token), replacing any saved one, and lists a named
/// account. The token is in the Keychain before the name is listed, so a
/// listed name never stands for nothing that was never saved.
pub fn save(account: Option<&str>, raw: &str) -> Result<(), CommandError> {
    let account = account.map(validate_signin_account).transpose()?;
    match account {
        Some(name) => save_named(
            &Keychain::system_for_setup_tokens()?,
            &index_path()?,
            name,
            raw,
        ),
        None => Keychain::system_for_setup_tokens()?.save_setup_token(None, raw),
    }
}

/// [`save`] for a named account, against `keychain` and the index at `path`.
/// The cap is checked before anything is written. A new name that cannot be
/// listed has its just-saved item deleted again: a token Waylode does not list
/// is one the person could not see or remove from Waylode. A name already
/// listed only has its token replaced.
fn save_named(keychain: &Keychain, path: &Path, name: &str, raw: &str) -> Result<(), CommandError> {
    let _lock = lock_index(path)?;
    let names = read_index(path)?;
    let listed = names.iter().any(|n| n == name);
    if !listed && names.len() >= MAX_ACCOUNTS {
        return Err(format!(
            "Waylode keeps at most {MAX_ACCOUNTS} sign-in accounts; remove one first."
        )
        .into());
    }
    keychain.save_setup_token(Some(name), raw)?;
    if listed {
        return Ok(());
    }
    let Err(listing) = add_to_index(path, name) else {
        return Ok(());
    };
    match keychain.delete_setup_token(Some(name)) {
        Ok(()) => Err(format!(
            "The '{name}' account was not saved: its name could not be listed ({}).",
            listing.message()
        )
        .into()),
        Err(undo) => Err(format!(
            "The '{name}' token is in the Keychain but its name could not be listed ({}), \
             and it could not be deleted again ({}). Delete the Keychain item '{}' \
             in Keychain Access.",
            listing.message(),
            undo.message(),
            named_setup_token_service(name)?
        )
        .into()),
    }
}

/// Removes an account's token, and a named account from the list. Hosts set to
/// that account stay set to it and are refused at their next start until a
/// token is saved under it again.
pub fn remove(account: Option<&str>) -> Result<(), CommandError> {
    let account = account.map(validate_signin_account).transpose()?;
    let Some(name) = account else {
        return Keychain::system_for_setup_tokens()?.delete_setup_token(None);
    };
    let path = index_path()?;
    let _lock = lock_index(&path)?;
    Keychain::system_for_setup_tokens()?.delete_setup_token(Some(name))?;
    remove_from_index(&path, name)
}

/// Holds the index's lock file (beside it, created 0600, never through a
/// symlink) until dropped, so two saves or removes cannot each read the list,
/// change it and write it back over the other's change. Waylode's processes
/// all go through here; the lock is advisory.
fn lock_index(path: &Path) -> Result<std::fs::File, CommandError> {
    let dir = path
        .parent()
        .ok_or_else(|| CommandError::from("The sign-in accounts file has no folder."))?;
    std::fs::create_dir_all(dir)
        .map_err(|error| format!("Cannot create Waylode's settings folder: {error}"))?;
    let mut options = std::fs::OpenOptions::new();
    options.read(true).write(true).create(true).truncate(false);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600).custom_flags(libc::O_NOFOLLOW);
    }
    let file = options
        .open(dir.join(format!(".{INDEX_FILE}.lock")))
        .map_err(|error| format!("Cannot lock the sign-in accounts: {error}"))?;
    file.lock()
        .map_err(|error| format!("Cannot lock the sign-in accounts: {error}"))?;
    Ok(file)
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Index {
    v: u32,
    names: Vec<String>,
}

/// The names listed in `path`, sorted and checked; none when there is no file.
/// A file that is not a plain one, too large, or holding a name that is not
/// one is refused, never read around.
fn read_index(path: &Path) -> Result<Vec<String>, CommandError> {
    let meta = match std::fs::symlink_metadata(path) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(format!("Cannot read the sign-in accounts: {error}").into()),
        Ok(meta) => meta,
    };
    if meta.file_type().is_symlink() || !meta.is_file() || meta.len() > MAX_INDEX_BYTES {
        return Err("The sign-in accounts file is not a plain, small file.".into());
    }
    let text = std::fs::read_to_string(path)
        .map_err(|error| format!("Cannot read the sign-in accounts: {error}"))?;
    let index: Index = serde_json::from_str(&text)
        .map_err(|error| format!("The sign-in accounts file is not valid: {error}"))?;
    if index.v != INDEX_VERSION || index.names.len() > MAX_ACCOUNTS {
        return Err("The sign-in accounts file is not valid.".into());
    }
    let mut names = Vec::with_capacity(index.names.len());
    for raw in &index.names {
        let name = validate_signin_account(raw)
            .ok()
            .filter(|name| *name == raw)
            .ok_or_else(|| {
                CommandError::from("The sign-in accounts file holds a name that is not one.")
            })?;
        names.push(name.to_string());
    }
    names.sort();
    names.dedup();
    Ok(names)
}

/// Replaces the index with `names`, through a private temporary file renamed
/// over it, so a reader sees the old list or the new one.
fn write_index(path: &Path, names: &[String]) -> Result<(), CommandError> {
    let dir = path
        .parent()
        .ok_or_else(|| CommandError::from("The sign-in accounts file has no folder."))?;
    std::fs::create_dir_all(dir)
        .map_err(|error| format!("Cannot create Waylode's settings folder: {error}"))?;
    let text = serde_json::to_string_pretty(&Index {
        v: INDEX_VERSION,
        names: names.to_vec(),
    })
    .map_err(|error| format!("Cannot write the sign-in accounts: {error}"))?;
    // A name no other writer uses, created new: an existing file or a
    // symlink planted at it is refused, never followed or reused with its mode.
    let mut random = [0u8; 8];
    getrandom::fill(&mut random)
        .map_err(|_| CommandError::from("Cannot write the sign-in accounts: no randomness."))?;
    let temp = dir.join(format!(
        ".{INDEX_FILE}.{}.{:016x}.tmp",
        std::process::id(),
        u64::from_le_bytes(random)
    ));
    let written = (|| -> std::io::Result<()> {
        use std::io::Write;
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let mut file = options.open(&temp)?;
        file.write_all(text.as_bytes())?;
        file.sync_all()?;
        std::fs::rename(&temp, path)
    })();
    if let Err(error) = written {
        let _ = std::fs::remove_file(&temp);
        return Err(format!("Cannot write the sign-in accounts: {error}").into());
    }
    Ok(())
}

/// Lists `name`. The caller holds [`lock_index`].
fn add_to_index(path: &Path, name: &str) -> Result<(), CommandError> {
    let mut names = read_index(path)?;
    if names.iter().any(|n| n == name) {
        return Ok(());
    }
    if names.len() >= MAX_ACCOUNTS {
        return Err(format!(
            "Waylode keeps at most {MAX_ACCOUNTS} sign-in accounts; remove one first."
        )
        .into());
    }
    names.push(name.to_string());
    names.sort();
    write_index(path, &names)
}

/// Unlists `name`. The caller holds [`lock_index`].
fn remove_from_index(path: &Path, name: &str) -> Result<(), CommandError> {
    let mut names = read_index(path)?;
    let before = names.len();
    names.retain(|n| n != name);
    if names.len() == before {
        return Ok(());
    }
    write_index(path, &names)
}

/// How an account is named in a message: `'work'` or `the unnamed token`.
pub fn account_text(account: Option<&str>) -> String {
    match account {
        Some(name) => format!("the '{name}' account"),
        None => "the unnamed sign-in token".to_string(),
    }
}

/// The token an account stands for, as a confirmation names it.
pub fn token_text(account: Option<&str>) -> String {
    match account {
        Some(name) => format!("the '{name}' account's Claude sign-in token, saved on this Mac,"),
        None => "the Claude sign-in token saved on this Mac".to_string(),
    }
}

/// A source with nothing in it, for a service that is not to reach a Keychain.
pub struct NoTokens;

impl TokenSource for NoTokens {
    fn load(&self, _account: Option<&str>) -> Result<Option<Token>, CommandError> {
        Ok(None)
    }

    fn present(&self, _account: Option<&str>) -> Result<bool, CommandError> {
        Ok(false)
    }

    fn accounts(&self) -> Result<Vec<String>, CommandError> {
        Ok(Vec::new())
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
        type Loader =
            fn(&Keychain, Option<&str>) -> Result<Option<Zeroizing<String>>, CommandError>;
        let _: Loader = Keychain::load_setup_token;
    }

    /// A new account whose name cannot be listed leaves no token behind, and
    /// one already listed has its token replaced without writing the index.
    #[cfg(unix)]
    #[test]
    fn an_account_that_cannot_be_listed_leaves_no_token_behind() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::TempDir::new().unwrap();
        // Named items live in the item store alone: the `security` program
        // does not exist, so a call to it would fail the test.
        let keychain = Keychain::at(
            dir.path().join("no-security"),
            std::sync::Arc::new(crate::secitem::MemGenericPasswords::default()),
        );
        let settings = dir.path().join("settings");
        std::fs::create_dir(&settings).unwrap();
        let path = settings.join(INDEX_FILE);
        let first = "test-token-not-real-0123456789";
        let second = "test-token-not-real-9876543210";
        save_named(&keychain, &path, "work", first).unwrap();
        assert_eq!(read_index(&path).unwrap(), vec!["work"]);

        std::fs::set_permissions(&settings, std::fs::Permissions::from_mode(0o500)).unwrap();
        save_named(&keychain, &path, "work", second).unwrap();
        let held = keychain.load_setup_token(Some("work")).unwrap().unwrap();
        assert_eq!(held.as_str(), second);

        let refused = save_named(&keychain, &path, "alt", first).unwrap_err();
        std::fs::set_permissions(&settings, std::fs::Permissions::from_mode(0o700)).unwrap();
        assert!(
            refused.message().contains("'alt' account was not saved"),
            "{}",
            refused.message()
        );
        assert!(!refused.message().contains(first), "{}", refused.message());
        assert!(!keychain.setup_token_present(Some("alt")).unwrap());
        assert_eq!(read_index(&path).unwrap(), vec!["work"]);
    }

    /// The index lists names only, sorted and without repeats, survives a
    /// re-add and a removal of a name it does not hold, and refuses a file it
    /// cannot trust rather than reading around it.
    #[test]
    fn the_account_index_lists_checked_names_only() {
        let dir = tempfile::TempDir::new().unwrap();
        let path = dir.path().join("settings").join(INDEX_FILE);
        assert_eq!(read_index(&path).unwrap(), Vec::<String>::new());
        add_to_index(&path, "work").unwrap();
        add_to_index(&path, "alt").unwrap();
        add_to_index(&path, "work").unwrap();
        assert_eq!(read_index(&path).unwrap(), vec!["alt", "work"]);
        remove_from_index(&path, "nope").unwrap();
        remove_from_index(&path, "alt").unwrap();
        assert_eq!(read_index(&path).unwrap(), vec!["work"]);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600);
        }
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(!text.contains("token"), "{text}");

        for bad in [
            r#"{"v":1,"names":["Work"]}"#,
            r#"{"v":1,"names":[" work"]}"#,
            r#"{"v":1,"names":["default"]}"#,
            r#"{"v":2,"names":[]}"#,
            r#"{"v":1,"names":[],"token":"x"}"#,
            "not json",
        ] {
            std::fs::write(&path, bad).unwrap();
            assert!(read_index(&path).is_err(), "read {bad}");
        }
        let many: Vec<String> = (0..=MAX_ACCOUNTS).map(|i| format!("a{i}")).collect();
        std::fs::write(
            &path,
            serde_json::to_string(&Index { v: 1, names: many }).unwrap(),
        )
        .unwrap();
        assert!(read_index(&path).is_err(), "more than the cap");
        #[cfg(unix)]
        {
            let link = dir.path().join("link.json");
            std::os::unix::fs::symlink(&path, &link).unwrap();
            assert!(read_index(&link).is_err(), "a symlink is refused");
        }
        let padded = format!(
            r#"{{"v":1,"names":["work"]}}{}"#,
            " ".repeat(MAX_INDEX_BYTES as usize)
        );
        std::fs::write(&path, padded).unwrap();
        assert!(read_index(&path).is_err(), "a file over MAX_INDEX_BYTES");
    }

    /// The 32-name cap holds on both ways in: a save refuses a new name before
    /// the Keychain is written, and listing refuses one too, while a name
    /// already listed can still have its token replaced.
    #[cfg(unix)]
    #[test]
    fn no_more_than_max_accounts_are_saved_or_listed() {
        let dir = tempfile::TempDir::new().unwrap();
        let items = std::sync::Arc::new(crate::secitem::MemGenericPasswords::default());
        let keychain = Keychain::at(dir.path().join("no-security"), items.clone());
        let path = dir.path().join("settings").join(INDEX_FILE);
        let token = "test-token-not-real-0123456789";
        for i in 0..MAX_ACCOUNTS {
            save_named(&keychain, &path, &format!("a{i}"), token).unwrap();
        }
        assert_eq!(read_index(&path).unwrap().len(), MAX_ACCOUNTS);
        let writes = items.ops().len();
        let refused = save_named(&keychain, &path, "one-more", token).unwrap_err();
        assert!(
            refused
                .message()
                .contains(&format!("at most {MAX_ACCOUNTS}")),
            "{}",
            refused.message()
        );
        assert_eq!(items.ops().len(), writes, "the Keychain was not touched");
        assert!(
            add_to_index(&path, "one-more").is_err(),
            "listing refuses it too"
        );
        assert_eq!(read_index(&path).unwrap().len(), MAX_ACCOUNTS);
        save_named(&keychain, &path, "a0", "test-token-not-real-9876543210").unwrap();
    }

    /// The index's temporary file is created new under a name no one can
    /// predict: a symlink planted where a pid-named file would go is neither
    /// followed nor written through.
    #[cfg(unix)]
    #[test]
    fn the_index_is_never_written_through_a_planted_file() {
        let dir = tempfile::TempDir::new().unwrap();
        let settings = dir.path().join("settings");
        std::fs::create_dir(&settings).unwrap();
        let path = settings.join(INDEX_FILE);
        let victim = dir.path().join("victim");
        std::fs::write(&victim, "keep").unwrap();
        let planted = settings.join(format!(".{INDEX_FILE}.{}.tmp", std::process::id()));
        std::os::unix::fs::symlink(&victim, &planted).unwrap();
        let lock = settings.join(format!(".{INDEX_FILE}.lock"));
        std::os::unix::fs::symlink(&victim, &lock).unwrap();
        assert!(
            lock_index(&path).is_err(),
            "a symlinked lock file is refused"
        );
        std::fs::remove_file(&lock).unwrap();

        let _held = lock_index(&path).unwrap();
        add_to_index(&path, "work").unwrap();
        assert_eq!(std::fs::read_to_string(&victim).unwrap(), "keep");
        assert_eq!(read_index(&path).unwrap(), vec!["work"]);
        let strays: Vec<_> = std::fs::read_dir(&settings)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .filter(|name| name.ends_with(".tmp"))
            .filter(|name| *name != planted.file_name().unwrap().to_string_lossy())
            .collect();
        assert!(strays.is_empty(), "no temporary file is left: {strays:?}");
    }

    /// Saves from several threads under the lock all end up listed: none reads
    /// the list, adds its name and writes it back over another's.
    #[cfg(unix)]
    #[test]
    fn concurrent_saves_all_end_up_listed() {
        let dir = tempfile::TempDir::new().unwrap();
        let keychain = std::sync::Arc::new(Keychain::at(
            dir.path().join("no-security"),
            std::sync::Arc::new(crate::secitem::MemGenericPasswords::default()),
        ));
        let path = dir.path().join("settings").join(INDEX_FILE);
        let threads: Vec<_> = (0..4)
            .map(|t| {
                let (keychain, path) = (keychain.clone(), path.clone());
                std::thread::spawn(move || {
                    for i in 0..6 {
                        save_named(
                            &keychain,
                            &path,
                            &format!("t{t}-{i}"),
                            "test-token-not-real-0123456789",
                        )
                        .unwrap();
                    }
                })
            })
            .collect();
        for thread in threads {
            thread.join().unwrap();
        }
        assert_eq!(read_index(&path).unwrap().len(), 24);
    }

    #[test]
    fn an_account_is_named_in_messages() {
        assert_eq!(account_text(Some("work")), "the 'work' account");
        assert_eq!(account_text(None), "the unnamed sign-in token");
        assert_eq!(
            token_text(Some("work")),
            "the 'work' account's Claude sign-in token, saved on this Mac,"
        );
        assert_eq!(
            token_text(None),
            "the Claude sign-in token saved on this Mac"
        );
    }
}
