// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! The Claude API key GitPulse hands Manvi when a person picks Claude as
//! Manvi's model.
//!
//! It lives in the login Keychain and is read only at the moment a `manvi
//! serve` child is spawned with a Claude selection: never written to the
//! profile, a settings file, the log or the webview. The webview can store a
//! key, delete it and ask whether one is present, and that is all.
//!
//! The item is created and read in-process through `Security.framework» (see
//! [`crate::secitem`]), so its access list trusts Waylode and nothing else. It
//! is deliberately not made with `/usr/bin/security`: an item made by that tool
//! trusts it, and any process of the same user, a sandboxed agent lane
//! included, could run `security find-generic-password -w` and read the key
//! with no prompt. `/usr/bin/security` is still used for the pre-existing
//! items under [`LEGACY_SERVICES`], which only it can read without a prompt:
//! each is read once, copied into the app-owned item, and deleted.
//!
//! The `claude setup-token` token Waylode hands to agents on the remote hosts
//! the person opted in (spec 004 T-54) is kept the same way: its own app-owned
//! item, under its own service and account, so it can never be read as, or
//! delete, the API key. Secrets read here are wiped from memory when dropped.
//!
//! On a Linux desktop the API key, and only that, can be kept in the keyring
//! ([`crate::secret_tool`]). That is a weaker place than the Keychain: any
//! process of the same user can read it without a prompt, which the page says
//! beside the button that saves one.

use crate::ipc_error::CommandError;
use crate::secitem::GenericPasswords;
use std::path::PathBuf;
use std::process::Command;
use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::Arc;
use std::time::Duration;
use zeroize::{Zeroize, Zeroizing};

use crate::engine::process::run_bounded_capped;

/// The variable Manvi's Anthropic adapter reads its key from. Also the name
/// the spawned harness must promise to withhold from its own children.
pub(crate) const CLAUDE_KEY_ENV: &str = "ANTHROPIC_API_KEY";

/// The app-owned item. Its name differs from every legacy one on purpose: the
/// item under the previous name was made by `security` and keeps an access
/// list that trusts it, and an update or an overwrite would keep that list.
pub(crate) const SERVICE: &str = "dev.vbcr.waylode.anthropic-api-key.app";
/// Items made by `/usr/bin/security`, ordered newest-first: the pre-in-process
/// name of the current service, then the pre-rename names. Read as a fallback
/// and moved to [`SERVICE`] on first use; see [`Keychain::load`].
const LEGACY_SERVICES: [&str; 3] = [
    "dev.vbcr.waylode.anthropic-api-key",
    "dev.vbcr.gitpulse.anthropic-api-key",
    "com.gitpulse.desktop.anthropic-api-key",
];
pub(crate) const ACCOUNT: &str = "manvi";

/// The app-owned item for the `claude setup-token` token (spec 004 T-54).
/// Named apart from the item `/usr/bin/security` made for it before, for the
/// same reason as [`SERVICE`].
const SETUP_TOKEN_SERVICE: &str = "dev.vbcr.waylode.claude-setup-token.app";
/// The token's item as `/usr/bin/security` made it: read once, moved to
/// [`SETUP_TOKEN_SERVICE`], and deleted, like [`LEGACY_SERVICES`].
const LEGACY_SETUP_TOKEN_SERVICES: [&str; 1] = ["dev.vbcr.waylode.claude-setup-token"];
const SETUP_TOKEN_ACCOUNT: &str = "remote-hosts";
/// The variable Claude Code reads that token from.
pub(crate) const SETUP_TOKEN_ENV: &str = "CLAUDE_CODE_OAUTH_TOKEN";
/// The longest name a named sign-in account may have.
pub(crate) const MAX_SIGNIN_ACCOUNT_LEN: usize = 32;
/// The name the unnamed token (the one saved before accounts had names) goes
/// by on the page. Refused as a name so it can never mean two items.
pub(crate) const DEFAULT_SIGNIN_ACCOUNT: &str = "default";
pub(crate) const MIN_TOKEN_LEN: usize = 20;
const MAX_TOKEN_LEN: usize = 512;

/// One secret kept in the login Keychain: its app-owned item, the items
/// `security` made for it before, which account it is under, what it is called
/// in a message, and what it must look like.
#[derive(Clone, Copy)]
struct Item<'a> {
    /// Created, read and deleted in-process; never passed to `security`.
    service: &'a str,
    /// Items made by `/usr/bin/security`, newest-first; see [`Keychain::load_item`].
    legacy: &'static [&'static str],
    account: &'static str,
    what: &'a str,
    validate: fn(&str) -> Result<&str, String>,
}

const API_KEY: Item<'static> = Item {
    service: SERVICE,
    legacy: &LEGACY_SERVICES,
    account: ACCOUNT,
    what: "Claude API key",
    validate,
};

const SETUP_TOKEN: Item<'static> = Item {
    service: SETUP_TOKEN_SERVICE,
    legacy: &LEGACY_SETUP_TOKEN_SERVICES,
    account: SETUP_TOKEN_ACCOUNT,
    what: "Claude sign-in token",
    validate: validate_setup_token,
};
/// `security`'s exit status for "no such item".
const NOT_FOUND: i32 = super::absence_memo::SECURITY_NOT_FOUND;
/// Long enough for a person to answer a Keychain unlock prompt; a locked
/// keychain otherwise blocks the call until someone does.
const KEYCHAIN_TIMEOUT: Duration = Duration::from_secs(60);
const OUTPUT_CAP: usize = 16 * 1024;
const MIN_KEY_LEN: usize = 20;
const MAX_KEY_LEN: usize = 256;

const OWNER_NONE: u8 = 0;
const OWNER_DESKTOP: u8 = 1;
const OWNER_HEADLESS: u8 = 2;

/// Explicit credential-ownership capability boundary for this process:
/// - `OWNER_NONE`: unprivileged helpers (`waylode-hook`, `waylode-ptyd`) and
///   unprovisioned headless binaries; always refused with [`NOT_OWNER`].
/// - `OWNER_DESKTOP`: the desktop app (`lib.rs::run`), declared via
///   [`declare_key_owner`].
/// - `OWNER_HEADLESS`: authorized headless entrypoints (`wayloded`,
///   `waylode-mcp`) launched with a provisioned FD or validated sealed keyfile,
///   declared via [`declare_headless_key_owner`].
static KEY_OWNER: AtomicU8 = AtomicU8::new(OWNER_NONE);

/// Why a process that is not the app (or an authorized headless entrypoint
/// with provisioned credentials) is refused the key. Names the way out for
/// a headless caller: the account registry, which needs no Keychain item.
const NOT_OWNER: &str = "The Claude key saved in Waylode is available only to the Waylode app. \
Set up ~/.anthropic-accounts, or run this from the app.";

/// Declares this process the Waylode desktop app, the owner of the macOS
/// Keychain Claude key. Called once, by the app's entry point, and by nothing
/// else (a contract test holds that).
pub(crate) fn declare_key_owner() {
    KEY_OWNER.store(OWNER_DESKTOP, Ordering::SeqCst);
}

/// Claims any inherited headless credential FD (`WAYLODE_CREDENTIAL_FD`) and,
/// when a valid headless credential source (claimed FD or validated `0400`/`0600`
/// sealed file) is provisioned, grants headless credential ownership to an
/// authorized headless entrypoint (`wayloded`, `waylode-mcp`).
///
/// Unprivileged helpers (`waylode-hook`, `waylode-ptyd`) MUST NOT call this
/// (enforced by contract test) and remain refused with [`NOT_OWNER`].
pub fn declare_headless_key_owner() -> Result<bool, String> {
    let claimed_fd = crate::headless_credentials::claim_fd()?;
    let provisioned = claimed_fd || crate::headless_credentials::has_headless_claude_source();
    if provisioned {
        let _ = KEY_OWNER.compare_exchange(
            OWNER_NONE,
            OWNER_HEADLESS,
            Ordering::SeqCst,
            Ordering::SeqCst,
        );
    }
    Ok(provisioned)
}

/// Whether [`declare_key_owner`] or [`declare_headless_key_owner`] granted
/// credential ownership to this process.
pub(crate) fn is_key_owner() -> bool {
    KEY_OWNER.load(Ordering::SeqCst) != OWNER_NONE
}

/// Whether this process is the desktop app, the one program the app's own
/// Keychain items open to without a prompt, and the only one that signs
/// approval tickets ([`super::approval_ticket`]).
pub(crate) fn is_desktop_app() -> bool {
    key_owner_capability() == OWNER_DESKTOP
}

fn key_owner_capability() -> u8 {
    KEY_OWNER.load(Ordering::SeqCst)
}

/// Moves the text out of a wiping wrapper without copying it. The caller owns
/// the returned string (the Manvi credential type is a plain `String`).
fn into_string(mut secret: Zeroizing<String>) -> String {
    std::mem::take(&mut *secret)
}

/// Checks that `raw` looks like an Anthropic API key and returns it trimmed.
///
/// Strict on purpose. Only characters that cannot split or quote a command
/// line are accepted (the key also reaches Manvi through its environment), and
/// the `sk-ant-` prefix catches a paste of the wrong thing (a workspace id, an
/// OAuth token) before it is stored and only fails later as a 401.
pub(crate) fn validate(raw: &str) -> Result<&str, String> {
    let key = raw.trim();
    if !key.starts_with("sk-ant-") {
        return Err("That is not an Anthropic API key: keys start with `sk-ant-`.".into());
    }
    if key.len() < MIN_KEY_LEN || key.len() > MAX_KEY_LEN {
        return Err(format!(
            "An Anthropic API key is between {MIN_KEY_LEN} and {MAX_KEY_LEN} characters."
        ));
    }
    if !key
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
    {
        return Err("An Anthropic API key contains only letters, digits, `-` and `_`.".into());
    }
    Ok(key)
}

/// Checks that `raw` can name a sign-in account and returns it trimmed.
///
/// The name becomes part of its item's Keychain service name and is shown in
/// messages and dialogs, so it is held to lowercase letters, digits and `-`,
/// starting with a letter or digit, at most [`MAX_SIGNIN_ACCOUNT_LEN`]
/// characters, and is never [`DEFAULT_SIGNIN_ACCOUNT`].
pub(crate) fn validate_signin_account(raw: &str) -> Result<&str, String> {
    let name = raw.trim();
    let first_ok = name
        .bytes()
        .next()
        .is_some_and(|b| b.is_ascii_lowercase() || b.is_ascii_digit());
    if !first_ok
        || name.len() > MAX_SIGNIN_ACCOUNT_LEN
        || !name
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
    {
        return Err(format!(
            "An account name is 1 to {MAX_SIGNIN_ACCOUNT_LEN} lowercase letters, digits or `-`, \
             starting with a letter or digit."
        ));
    }
    if name == DEFAULT_SIGNIN_ACCOUNT {
        return Err(format!(
            "`{DEFAULT_SIGNIN_ACCOUNT}` names the token saved without a name; choose another name."
        ));
    }
    Ok(name)
}

/// The Keychain service of a named sign-in account's app-owned item: the
/// unnamed token's service with `.<name>` after it, so no name (`app`
/// included) can mean the unnamed item or one `security` made.
pub(crate) fn named_setup_token_service(name: &str) -> Result<String, String> {
    let name = validate_signin_account(name)?;
    Ok(format!("{SETUP_TOKEN_SERVICE}.{name}"))
}

/// Checks that `raw` can be a `claude setup-token` token and returns it trimmed.
///
/// Only what is needed to keep it from splitting a shell word or a line on a
/// pipe: letters, digits, `-`, `_` and `.`, between [`MIN_TOKEN_LEN`] and
/// [`MAX_TOKEN_LEN`] characters. Nothing is assumed of its prefix or shape,
/// which the provider may change.
pub(crate) fn validate_setup_token(raw: &str) -> Result<&str, String> {
    let token = raw.trim();
    if token.len() < MIN_TOKEN_LEN || token.len() > MAX_TOKEN_LEN {
        return Err(format!(
            "A sign-in token is between {MIN_TOKEN_LEN} and {MAX_TOKEN_LEN} characters."
        ));
    }
    if !token
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
    {
        return Err("A sign-in token contains only letters, digits, `-`, `_` and `.`.".into());
    }
    Ok(token)
}

/// What the saved key's usual place on this system is called in a message.
pub(crate) const STORE_NAME: &str = if cfg!(target_os = "linux") {
    "keyring"
} else {
    "Keychain"
};

/// Why a sign-in token has no store here. The keyring keeps the API key only,
/// so what a missing `secret-tool` says does not apply.
const NO_SETUP_TOKEN_STORE: &str = "Saving or loading a Claude sign-in token requires the macOS Keychain or a provisioned headless credential source (WAYLODE_CREDENTIAL_FD / WAYLODE_CREDENTIALS_FILE).";

/// Why there is no backend for a process that may have one.
fn no_backend(cap: u8) -> &'static str {
    if cap == OWNER_DESKTOP && cfg!(windows) {
        return "Waylode can't save a Claude key on Windows yet: it has no safe way to hand the key to Manvi there.";
    }
    if cap == OWNER_DESKTOP && cfg!(all(unix, not(target_os = "macos"))) {
        return "Saving a key needs secret-tool. Install it (the libsecret-tools package on Debian and Ubuntu).";
    }
    "Saving or loading a Claude API key requires the macOS Keychain or a provisioned headless credential source (WAYLODE_CREDENTIAL_FD / WAYLODE_CREDENTIALS_FILE)."
}

/// `why` as [`Keychain::system`] said it, unless it is about the API key's store.
fn setup_token_refusal(cap: u8, why: String) -> String {
    if why == no_backend(cap) {
        NO_SETUP_TOKEN_STORE.into()
    } else {
        why
    }
}

/// The Linux backend: a provisioned headless source wins, and the keyring is
/// only for the desktop app. `wayloded`, `waylode-mcp` and the helpers never
/// reach it.
#[cfg(all(unix, not(target_os = "macos")))]
fn linux_backend(
    cap: u8,
    headless: bool,
    secret_tool: impl FnOnce() -> Option<String>,
) -> Option<(Option<PathBuf>, Arc<dyn GenericPasswords>)> {
    if headless {
        return Some((
            None,
            Arc::new(crate::headless_credentials::HeadlessGenericPasswords),
        ));
    }
    if cap != OWNER_DESKTOP {
        return None;
    }
    let tool = secret_tool()?;
    Some((
        None,
        Arc::new(crate::secret_tool::SecretToolItems::new(tool)),
    ))
}

/// The program and item store of the login Keychain (macOS), the headless FD /
/// sealed-file store or the keyring (Linux), or `None` when unavailable. Windows
/// has none: its FD and sealed-file readers refuse, so no headless source is
/// ever found there.
fn system_backend(cap: u8) -> Option<(Option<PathBuf>, Arc<dyn GenericPasswords>)> {
    #[cfg(target_os = "macos")]
    {
        if cap == OWNER_HEADLESS {
            return if crate::headless_credentials::has_headless_claude_source() {
                Some((
                    None,
                    Arc::new(crate::headless_credentials::HeadlessGenericPasswords),
                ))
            } else {
                None
            };
        }
        Some((
            Some(PathBuf::from("/usr/bin/security")),
            Arc::new(crate::secitem::SecItems),
        ))
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        linux_backend(
            cap,
            crate::headless_credentials::has_headless_claude_source(),
            crate::secret_tool::find,
        )
    }
    #[cfg(not(unix))]
    {
        let _ = cap;
        crate::headless_credentials::has_headless_claude_source().then(|| {
            let items: Arc<dyn GenericPasswords> =
                Arc::new(crate::headless_credentials::HeadlessGenericPasswords);
            (None, items)
        })
    }
}

/// No-op [`GenericPasswords`] placeholder used when [`Keychain`] is backed by
/// the read-only ephemeral credential broker (never called).
struct BrokerPlaceholderItems;

impl GenericPasswords for BrokerPlaceholderItems {
    fn read(&self, _service: &str, _account: &str) -> Result<Option<Vec<u8>>, String> {
        Err("local Keychain item store is unused when backed by the credential broker".into())
    }
    fn exists(&self, _service: &str, _account: &str) -> Result<bool, String> {
        Err("local Keychain item store is unused when backed by the credential broker".into())
    }
    fn add(&self, _service: &str, _account: &str, _secret: &[u8]) -> Result<(), String> {
        Err("ephemeral credential broker secrets are read-only".into())
    }
    fn delete(&self, _service: &str, _account: &str) -> Result<(), String> {
        Err("ephemeral credential broker secrets are read-only".into())
    }
}

/// Maps a Claude [`Item`] to its key name in the broker's `claude_key` scope.
fn broker_key_for_item(item: Item<'_>) -> Result<String, CommandError> {
    if item.service == SERVICE {
        return Ok("api_key".to_string());
    }
    if item.service == SETUP_TOKEN_SERVICE {
        return Ok("setup_token".to_string());
    }
    let prefix = format!("{SETUP_TOKEN_SERVICE}.");
    if let Some(account) = item.service.strip_prefix(&prefix) {
        return Ok(format!("setup_token:{account}"));
    }
    Err(format!("Unsupported broker claude_key item '{}'", item.service).into())
}

/// The login Keychain (macOS), headless FD/sealed-file credential store, or
/// read-only ephemeral credential broker: the primary item through an
/// in-process store, macOS legacy items through `security` when `program` is
/// `Some`, or headless broker lookups when `broker` is `Some`.
pub(crate) struct Keychain {
    program: Option<PathBuf>,
    items: Arc<dyn GenericPasswords>,
    broker: Option<crate::cred_broker::BrokerClient>,
    /// Legacy items `security` recently said are not there, so presence
    /// checks do not spawn it again for each one
    /// ([`super::absence_memo::AbsenceMemo`]). The system Keychain shares the
    /// process-wide memo; a test Keychain has none unless it asks for one.
    absent: Option<Arc<super::absence_memo::AbsenceMemo>>,
}

impl Keychain {
    /// The system's Keychain (or provisioned headless store): a process that
    /// has not declared desktop or headless credential ownership is refused
    /// before anything touches the Keychain or spawns `security`. When an
    /// ephemeral credential broker is configured on Unix, `wayloded` and
    /// `waylode-mcp` (via [`crate::cred_broker::declare_broker_reader`]) are
    /// also authorized for read-only broker lookups without relaxing desktop
    /// `KEY_OWNER` gating.
    pub(crate) fn system() -> Result<Self, String> {
        if crate::cred_broker::is_configured() {
            return Self::system_broker(
                crate::cred_broker::is_authorized_reader(),
                crate::cred_broker::BrokerClient::from_env(),
            );
        }
        let cap = key_owner_capability();
        let mut keychain = Self::system_as(cap, || system_backend(cap))?;
        keychain.absent = Some(super::absence_memo::AbsenceMemo::shared());
        Ok(keychain)
    }

    /// [`Self::system`] for a caller after a sign-in token, which must not be
    /// told how to get a store that keeps only the API key.
    pub(crate) fn system_for_setup_tokens() -> Result<Self, String> {
        Self::system().map_err(|why| setup_token_refusal(key_owner_capability(), why))
    }

    fn system_broker(
        authorized: bool,
        client: crate::cred_broker::BrokerClient,
    ) -> Result<Self, String> {
        if !authorized {
            return Err(NOT_OWNER.into());
        }
        Ok(Self {
            program: None,
            items: Arc::new(BrokerPlaceholderItems),
            broker: Some(client),
            absent: None,
        })
    }

    /// [`Self::system`] with the owner decision and the backend passed in, so a
    /// test can ask as a non-owner or as the owner without the process-wide
    /// flag. `backend` is not called for a refusal.
    fn system_as(
        cap: u8,
        backend: impl FnOnce() -> Option<(Option<PathBuf>, Arc<dyn GenericPasswords>)>,
    ) -> Result<Self, String> {
        if cap == OWNER_NONE {
            return Err(NOT_OWNER.into());
        }
        #[cfg(target_os = "macos")]
        if cap != OWNER_HEADLESS {
            if let Some(why) = super::login_keychain::refusal() {
                return Err(format!(
                    "The Claude API key cannot use the login Keychain: {why}"
                ));
            }
        }
        let (program, items) = backend().ok_or_else(|| no_backend(cap))?;
        Ok(Self {
            program,
            items,
            broker: None,
            absent: None,
        })
    }

    /// [`Self::system`] as `owner` would see it, over a fake program and item
    /// store, so a test never touches the process-wide owner flag.
    #[cfg(all(test, unix))]
    pub(crate) fn system_with(
        owner: bool,
        program: PathBuf,
        items: Arc<dyn GenericPasswords>,
    ) -> Result<Self, String> {
        let cap = if owner { OWNER_DESKTOP } else { OWNER_NONE };
        Self::system_as(cap, || Some((Some(program), items)))
    }

    /// Headless system Keychain constructor for tests (no legacy `security` binary).
    #[cfg(all(test, unix))]
    pub(crate) fn system_headless_for_test(owner: bool) -> Result<Self, String> {
        let cap = if owner { OWNER_HEADLESS } else { OWNER_NONE };
        Self::system_as(cap, || {
            if crate::headless_credentials::has_headless_claude_source() {
                Some((
                    None,
                    Arc::new(crate::headless_credentials::HeadlessGenericPasswords),
                ))
            } else {
                None
            }
        })
    }

    #[cfg(all(test, unix))]
    pub(crate) fn at(program: PathBuf, items: Arc<dyn GenericPasswords>) -> Self {
        Self {
            program: Some(program),
            items,
            broker: None,
            absent: None,
        }
    }

    /// [`Self::at`] sharing `memo`, as the system Keychain shares the
    /// process-wide one.
    #[cfg(all(test, unix))]
    pub(crate) fn at_with_memo(
        program: PathBuf,
        items: Arc<dyn GenericPasswords>,
        memo: Arc<super::absence_memo::AbsenceMemo>,
    ) -> Self {
        Self {
            absent: Some(memo),
            ..Self::at(program, items)
        }
    }

    /// Whether `security` recently said `service`'s item is not there.
    fn known_absent(&self, item: Item<'_>, service: &str) -> bool {
        match (&self.absent, &self.program) {
            (Some(memo), Some(program)) => {
                memo.is_absent(program, service, item.account, std::time::Instant::now())
            }
            _ => false,
        }
    }

    /// Remembers that `security` said `service`'s item is not there.
    fn note_absent(&self, item: Item<'_>, service: &str) {
        if let (Some(memo), Some(program)) = (&self.absent, &self.program) {
            memo.record_absent(program, service, item.account, std::time::Instant::now());
        }
    }

    /// Stores `raw` (validated first), replacing any key already saved.
    pub(crate) fn save(&self, raw: &str) -> Result<(), CommandError> {
        let key = validate(raw)?;
        self.save_item(API_KEY, key)
    }

    /// Writes `secret` as `item`'s app-owned item, then removes the items
    /// `security` made for it. The new item wins over old ones on every read,
    /// so leftover old items are stale, not wrong; they are removed so that
    /// Remove cannot be undone by them. Failing to remove one does not fail
    /// the save.
    fn save_item(&self, item: Item<'_>, secret: &str) -> Result<(), CommandError> {
        if self.broker.is_some() {
            return Err(format!(
                "The {} is served read-only by the ephemeral credential broker; rotate it via the broker.",
                item.what
            )
            .into());
        }
        self.store(item, secret)?;
        self.remove_legacy_items(item);
        Ok(())
    }

    fn remove_legacy_items(&self, item: Item<'_>) {
        if self.program.is_none() {
            return;
        }
        for legacy in item.legacy {
            if let Err(error) = self.remove(item, legacy) {
                log::warn!(target: "harness", "the earlier {what} item ({legacy}) was not removed: {error}", what = item.what, error = error.message());
            }
        }
    }

    /// Writes `secret` as `item`'s app-owned item and confirms it by reading
    /// it back. In the Keychain an existing item is deleted and re-added, never
    /// updated: an update keeps the item's access list, and only an item this
    /// app created trusts this app alone. The Linux keyring has no such list
    /// and replaces in one step, so a refusal there keeps the earlier key.
    fn store(&self, item: Item<'_>, secret: &str) -> Result<(), CommandError> {
        let store = self.items.store_name();
        self.items
            .replace(item.service, item.account, secret.as_bytes())
            .map_err(|e| format!("The {store} refused the {}: {e}", item.what))?;
        match self.load_service(item, item.service)? {
            Some(stored) if stored.as_str() == secret => Ok(()),
            _ => Err(format!(
                "The {store} did not keep the {}: reading it back found a different value or none.",
                item.what
            )
            .into()),
        }
    }

    /// The saved key, or `None` when there is none. A stored value that is not
    /// a key is an error, not a key: it would only fail later as a 401.
    pub(crate) fn load(&self) -> Result<Option<String>, CommandError> {
        Ok(self.load_item(API_KEY)?.map(into_string))
    }

    /// `item`'s secret, or `None` when there is none. The returned value
    /// wipes itself when dropped.
    ///
    /// Secrets made by `security` live under `item.legacy` (ordered
    /// newest-first). The first tier that holds one is read once, copied to the
    /// app-owned item, and legacy items are deleted only once the copy reads
    /// back. Any step of that move can fail without losing the secret.
    fn load_item(&self, item: Item<'_>) -> Result<Option<Zeroizing<String>>, CommandError> {
        if let Some(broker) = &self.broker {
            let key = broker_key_for_item(item)?;
            let Some(raw) = broker.fetch_claude_key(&key).map_err(|e| {
                format!(
                    "Could not read the {} from the credential broker: {e}",
                    item.what
                )
            })?
            else {
                return Ok(None);
            };
            let secret = (item.validate)(&raw).map_err(|_| {
                format!(
                    "The credential broker item for the {} does not hold a valid key.",
                    item.what
                )
            })?;
            return Ok(Some(Zeroizing::new(secret.to_string())));
        }
        if let Some(secret) = self.load_service(item, item.service)? {
            return Ok(Some(secret));
        }
        if self.program.is_none() {
            return Ok(None);
        }
        for legacy in item.legacy {
            let Some(secret) = self.load_service(item, legacy)? else {
                continue;
            };
            match self.store(item, &secret) {
                Ok(()) => self.remove_legacy_items(item),
                Err(error) => {
                    log::warn!(target: "harness", "the {what} was not moved from {legacy} to its new Keychain item: {error}", what = item.what, error = error.message());
                }
            }
            return Ok(Some(secret));
        }
        Ok(None)
    }

    /// The secret under `service`: the app-owned item in-process, a legacy one
    /// through `security`. The returned value wipes itself when dropped, and so
    /// does what it was read from.
    fn load_service(
        &self,
        item: Item<'_>,
        service: &str,
    ) -> Result<Option<Zeroizing<String>>, CommandError> {
        let stdout = if service == item.service {
            match self.items.read(service, item.account).map_err(|e| {
                format!(
                    "Could not read the {} from the {}: {e}",
                    item.what,
                    self.items.store_name()
                )
            })? {
                Some(mut bytes) => {
                    let text = Zeroizing::new(String::from_utf8_lossy(&bytes).into_owned());
                    bytes.zeroize();
                    text
                }
                None => return Ok(None),
            }
        } else {
            if self.known_absent(item, service) {
                return Ok(None);
            }
            let (ok, stdout, stderr, code) = self.run_with_code(
                &[
                    "find-generic-password",
                    "-s",
                    service,
                    "-a",
                    item.account,
                    "-w",
                ],
                None,
                "",
            )?;
            if code == NOT_FOUND {
                self.note_absent(item, service);
                return Ok(None);
            }
            if !ok {
                return Err(format!(
                    "Could not read the {} from the Keychain: {stderr}",
                    item.what
                )
                .into());
            }
            stdout
        };
        let secret = (item.validate)(&stdout).map_err(|_| {
            format!(
                "The {} item for the {} does not hold a valid key; save it again.",
                self.items.store_name(),
                item.what
            )
        })?;
        Ok(Some(Zeroizing::new(secret.to_string())))
    }

    /// Whether a key is saved, without handing it to the caller.
    pub(crate) fn present(&self) -> Result<bool, CommandError> {
        self.load().map(|key| key.is_some())
    }

    /// Whether the Keychain holds an item for Waylode's Claude key, checked
    /// from its unencrypted attributes (no secret requested) so periodic
    /// background checks never decrypt the secret into memory or
    /// trigger a macOS login-Keychain unlock prompt while the screen is locked.
    pub(crate) fn item_exists(&self) -> Result<bool, CommandError> {
        self.item_exists_for(API_KEY)
    }

    fn item_exists_for(&self, item: Item<'_>) -> Result<bool, CommandError> {
        if let Some(broker) = &self.broker {
            let key = broker_key_for_item(item)?;
            return broker.exists_claude_key(&key).map_err(|e| {
                format!(
                    "Could not check the {} in the credential broker: {e}",
                    item.what
                )
                .into()
            });
        }
        // Secrets not yet moved to the app-owned item still count: the check
        // must not report one missing just because nothing has read it yet.
        if self.item_exists_in(item, item.service)? {
            return Ok(true);
        }
        if self.program.is_none() {
            return Ok(false);
        }
        for legacy in item.legacy {
            if self.item_exists_in(item, legacy)? {
                return Ok(true);
            }
        }
        Ok(false)
    }

    fn item_exists_in(&self, item: Item<'_>, service: &str) -> Result<bool, CommandError> {
        if service == item.service {
            return self.items.exists(service, item.account).map_err(|e| {
                format!(
                    "Could not check the {} in the {}: {e}",
                    item.what,
                    self.items.store_name()
                )
                .into()
            });
        }
        if self.known_absent(item, service) {
            return Ok(false);
        }
        let (ok, _, stderr, code) = self.run_with_code(
            &["find-generic-password", "-s", service, "-a", item.account],
            None,
            "",
        )?;
        if code == NOT_FOUND {
            self.note_absent(item, service);
            return Ok(false);
        }
        if !ok {
            return Err(format!(
                "Could not check the {} in the Keychain: {stderr}",
                item.what
            )
            .into());
        }
        Ok(true)
    }

    /// Removes the saved key, under all service names: a key removed from the
    /// new item alone would come back from a legacy one. Removing a key that is
    /// not there succeeds.
    pub(crate) fn delete(&self) -> Result<(), CommandError> {
        self.delete_item(API_KEY)
    }

    fn delete_item(&self, item: Item<'_>) -> Result<(), CommandError> {
        if self.broker.is_some() {
            return Err(format!(
                "The {} is served read-only by the ephemeral credential broker; rotate or stop the broker to revoke it.",
                item.what
            )
            .into());
        }
        let mut first_err = self.remove(item, item.service).err();
        if self.program.is_some() {
            for legacy in item.legacy {
                if let Err(err) = self.remove(item, legacy) {
                    if first_err.is_none() {
                        first_err = Some(err);
                    }
                }
            }
        }
        match first_err {
            Some(err) => Err(err),
            None => Ok(()),
        }
    }

    fn remove(&self, item: Item<'_>, service: &str) -> Result<(), CommandError> {
        if service == item.service {
            return self.items.delete(service, item.account).map_err(|e| {
                format!(
                    "Could not remove the {} from the {}: {e}",
                    item.what,
                    self.items.store_name()
                )
                .into()
            });
        }
        // A remove always asks `security`, whatever the memo says: a person
        // removing their key must not have an old item come back.
        let (ok, _, stderr, code) = self.run_with_code(
            &["delete-generic-password", "-s", service, "-a", item.account],
            None,
            "",
        )?;
        if ok || code == NOT_FOUND {
            self.note_absent(item, service);
            Ok(())
        } else {
            Err(format!(
                "Could not remove the {} from the Keychain: {stderr}",
                item.what
            )
            .into())
        }
    }

    /// Runs `f` on the item of a sign-in account's token: [`SETUP_TOKEN`] for
    /// the unnamed one (`None`), and for a named one an app-owned item of its
    /// own. Named accounts came after the move to app-owned items, so they have
    /// no `security`-made items to read, move or remove. A name that is not
    /// one is refused before either backend is asked, and so is every name when
    /// the store is one that keeps the API key only.
    fn with_setup_token<T>(
        &self,
        account: Option<&str>,
        f: impl FnOnce(Item<'_>) -> Result<T, CommandError>,
    ) -> Result<T, CommandError> {
        if self.broker.is_none() && !self.items.keeps_setup_tokens() {
            return Err(NO_SETUP_TOKEN_STORE.into());
        }
        match account {
            None => f(SETUP_TOKEN),
            Some(name) => {
                let service = named_setup_token_service(name)?;
                let what = format!("Claude sign-in token of the '{name}' account");
                f(Item {
                    service: &service,
                    legacy: &[],
                    what: &what,
                    ..SETUP_TOKEN
                })
            }
        }
    }

    /// Stores a sign-in account's `claude setup-token` token (validated
    /// first), replacing any saved one.
    pub(crate) fn save_setup_token(
        &self,
        account: Option<&str>,
        raw: &str,
    ) -> Result<(), CommandError> {
        let token = validate_setup_token(raw)?;
        self.with_setup_token(account, |item| self.save_item(item, token))
    }

    /// A sign-in account's saved token, or `None` when there is none.
    pub(crate) fn load_setup_token(
        &self,
        account: Option<&str>,
    ) -> Result<Option<Zeroizing<String>>, CommandError> {
        self.with_setup_token(account, |item| self.load_item(item))
    }

    /// Whether a sign-in account's token is saved, read from the item's
    /// attributes: the secret is not decrypted, so asking costs no Keychain
    /// prompt.
    pub(crate) fn setup_token_present(&self, account: Option<&str>) -> Result<bool, CommandError> {
        self.with_setup_token(account, |item| self.item_exists_for(item))
    }

    /// Removes a sign-in account's token, under every name it was kept.
    /// Removing one that is not there succeeds.
    pub(crate) fn delete_setup_token(&self, account: Option<&str>) -> Result<(), CommandError> {
        self.with_setup_token(account, |item| self.delete_item(item))
    }

    /// Runs `security` with a minimal environment and returns its success,
    /// stdout, stderr (with `secret` scrubbed) and exit status. Only the
    /// legacy items go through it.
    fn run_with_code(
        &self,
        args: &[&str],
        stdin: Option<&[u8]>,
        secret: &str,
    ) -> Result<(bool, Zeroizing<String>, String, i32), CommandError> {
        let Some(program) = &self.program else {
            return Err("Legacy macOS Keychain lookup is unavailable in headless mode.".into());
        };
        let mut command = Command::new(program);
        command.args(args).env_clear();
        // `security` finds the login keychain through the user's home.
        for name in ["HOME", "USER", "LOGNAME", "TMPDIR"] {
            if let Some(value) = std::env::var_os(name) {
                command.env(name, value);
            }
        }
        let mut run = run_bounded_capped(command, "security", KEYCHAIN_TIMEOUT, stdin, OUTPUT_CAP)?
            .require_complete("security")?;
        // What `security` printed may be the secret: the text copy wipes itself
        // and the raw bytes are wiped here, once the copy is made.
        let stdout = Zeroizing::new(String::from_utf8_lossy(&run.stdout).into_owned());
        run.stdout.zeroize();
        let scrub = |bytes: &[u8]| {
            let text = String::from_utf8_lossy(bytes).trim().to_string();
            // A tool that echoes its command line on a parse error would echo
            // the key with it.
            if secret.is_empty() {
                text
            } else {
                text.replace(secret, "[redacted]")
            }
        };
        Ok((run.success, stdout, scrub(&run.stderr), run.status_code))
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use crate::secitem::MemGenericPasswords as MemItems;
    use std::os::unix::fs::PermissionsExt;
    use std::sync::atomic::Ordering;

    const KEY: &str = "sk-ant-api03-Test_key-0123456789abcdef";

    /// A `security` stand-in for the legacy items, with the real tool's exit
    /// statuses. Any call for the app-owned service is a failure of the test's
    /// premise: that item must never reach `security`.
    fn fake_security(dir: &std::path::Path) -> (Keychain, Arc<MemItems>) {
        fake_security_with(dir, false)
    }

    /// Legacy items are kept per service: `item` for `dev.vbcr.waylode.anthropic-api-key`,
    /// `item-v2` for `dev.vbcr.gitpulse.*`, and `item-v1` for
    /// `com.gitpulse.desktop.*` (which `protect_legacy` refuses to delete).
    fn fake_security_with(
        dir: &std::path::Path,
        protect_legacy: bool,
    ) -> (Keychain, Arc<MemItems>) {
        let argv = dir.join("argv");
        let tier3 = dir.join("item");
        let legacy_v2 = dir.join("item-v2");
        let legacy_v1 = dir.join("item-v1");
        let setup = dir.join("item-setup");
        let refuse = if protect_legacy {
            r#"[ "$item" = '{legacy_v2}' ] || [ "$item" = '{legacy_v1}' ] && exit 1"#
                .replace("{legacy_v2}", &legacy_v2.display().to_string())
                .replace("{legacy_v1}", &legacy_v1.display().to_string())
        } else {
            ":".to_string()
        };
        let script = format!(
            r#"#!/bin/sh
printf '%s\n' "$*" >> '{argv}'
pick() {{
  case "$1" in
    dev.vbcr.waylode.anthropic-api-key) item='{tier3}' ;;
    dev.vbcr.waylode.claude-setup-token) item='{setup}' ;;
    dev.vbcr.gitpulse*) item='{legacy_v2}' ;;
    com.gitpulse.desktop*) item='{legacy_v1}' ;;
    *) echo "unexpected service $1" >&2; exit 2 ;;
  esac
}}
case "$1" in
  find-generic-password)
    pick "$3"
    [ -f "$item" ] || {{ echo "could not be found" >&2; exit 44; }}
    cat "$item"; echo; exit 0 ;;
  delete-generic-password)
    pick "$3"
    [ -f "$item" ] || exit 44
    {refuse}
    rm "$item"; exit 0 ;;
esac
exit 2
"#,
            argv = argv.display(),
            tier3 = tier3.display(),
            legacy_v2 = legacy_v2.display(),
            legacy_v1 = legacy_v1.display(),
            setup = setup.display(),
        );
        let program = dir.join("security");
        std::fs::write(&program, script).unwrap();
        std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o755)).unwrap();
        let mem = Arc::new(MemItems::default());
        (Keychain::at(program, mem.clone()), mem)
    }

    fn argv(dir: &std::path::Path) -> String {
        std::fs::read_to_string(dir.join("argv")).unwrap_or_default()
    }

    fn no_secret_flags(argv: &str) {
        for line in argv.lines() {
            assert!(
                !line
                    .split_whitespace()
                    .any(|arg| arg == "-w" || arg == "-g"),
                "must never pass -w or -g: {line}"
            );
        }
    }

    #[test]
    fn validate_accepts_keys_and_refuses_what_could_split_a_command_line() {
        assert_eq!(validate(&format!("  {KEY}\n")), Ok(KEY));
        for bad in [
            "",
            "sk-proj-0123456789abcdefghij",
            "sk-ant-short",
            "sk-ant-api03-has space-0123456789",
            "sk-ant-api03-0123456789abcdef\n-w other",
            "sk-ant-api03-0123456789abcdef;rm",
            "sk-ant-api03-0123456789abcdef\"quoted",
            &format!("sk-ant-{}", "a".repeat(300)),
        ] {
            assert!(validate(bad).is_err(), "accepted {bad:?}");
        }
    }

    /// K1: the item must be created by the app itself (in-process), so its
    /// access list trusts Waylode and not `/usr/bin/security`, which any
    /// same-user process, a sandboxed agent lane included, can run without a
    /// prompt.
    #[test]
    fn save_never_routes_the_key_through_security_1() {
        let dir = tempfile::TempDir::new().unwrap();
        let (keychain, mem) = fake_security(dir.path());
        keychain.save(KEY).unwrap();
        let argv = argv(dir.path());
        assert!(
            !argv
                .lines()
                .any(|l| l.split_whitespace().next() == Some("-i")
                    || l.contains("add-generic-password")),
            "save must not write through security: {argv}"
        );
        assert!(!argv.contains(SERVICE), "{argv}");
        assert_eq!(mem.get(SERVICE, ACCOUNT).as_deref(), Some(KEY));
    }

    #[test]
    fn save_load_delete_round_trip_and_the_key_never_reaches_argv() {
        let dir = tempfile::TempDir::new().unwrap();
        let (keychain, mem) = fake_security(dir.path());
        assert_eq!(keychain.load(), Ok(None));
        assert_eq!(keychain.present(), Ok(false));
        keychain.save(&format!(" {KEY} ")).unwrap();
        assert_eq!(keychain.load(), Ok(Some(KEY.to_string())));
        assert_eq!(keychain.present(), Ok(true));
        keychain.delete().unwrap();
        assert_eq!(keychain.load(), Ok(None));
        assert_eq!(mem.get(SERVICE, ACCOUNT), None);
        // Deleting what is not there is not a failure.
        keychain.delete().unwrap();
        assert!(
            !argv(dir.path()).contains(KEY),
            "the key must never be on argv"
        );
    }

    #[test]
    fn saving_over_an_existing_item_deletes_then_adds_never_updates() {
        let dir = tempfile::TempDir::new().unwrap();
        let (keychain, mem) = fake_security(dir.path());
        keychain.save(KEY).unwrap();
        let newer = "sk-ant-api03-Newer_key-0123456789abcdef";
        keychain.save(newer).unwrap();
        assert_eq!(mem.get(SERVICE, ACCOUNT).as_deref(), Some(newer));
        let ops = mem.ops();
        let second_delete = ops
            .iter()
            .enumerate()
            .filter(|(_, o)| o.starts_with("delete"))
            .nth(1)
            .map(|(i, _)| i)
            .expect("the second save must delete the old item first");
        assert!(
            ops[second_delete + 1].starts_with("add"),
            "delete must be followed by add: {ops:?}"
        );
    }

    #[test]
    fn save_refuses_when_the_keychain_did_not_keep_the_key() {
        let dir = tempfile::TempDir::new().unwrap();
        let (keychain, mem) = fake_security(dir.path());
        mem.drop_add.store(true, Ordering::SeqCst);
        let error = keychain.save(KEY).unwrap_err();
        assert!(
            error.contains("did not keep"),
            "{error}",
            error = error.message()
        );
    }

    #[test]
    fn save_refuses_when_the_app_item_cannot_be_written_and_leaves_legacy_items() {
        let dir = tempfile::TempDir::new().unwrap();
        let (keychain, mem) = fake_security(dir.path());
        std::fs::write(dir.path().join("item"), KEY).unwrap();
        mem.fail_add.store(true, Ordering::SeqCst);
        let error = keychain.save(KEY).unwrap_err();
        assert!(
            error.contains("refused"),
            "{error}",
            error = error.message()
        );
        assert!(
            dir.path().join("item").exists(),
            "a failed save must not delete legacy items"
        );
    }

    /// Lib tests run under the hermetic `HOME`, which has no login Keychain:
    /// asking there puts a "Keychain Not Found" dialog on screen.
    #[cfg(target_os = "macos")]
    #[test]
    fn the_system_keychain_is_refused_under_a_home_that_is_not_the_accounts() {
        let error = Keychain::system_as(OWNER_DESKTOP, || panic!("the backend must not be built"))
            .err()
            .expect("the login Keychain must not be asked under a foreign HOME");
        assert!(error.contains("not the account's home"), "{error}");
    }

    /// Who gets the keyring: the desktop app, when no headless source was
    /// provisioned and `secret-tool` is there. Nobody else, and the tool is not
    /// even looked for on their behalf.
    #[cfg(not(target_os = "macos"))]
    #[test]
    fn only_the_desktop_app_is_given_the_keyring() {
        let name = |cap, headless| {
            linux_backend(cap, headless, || Some("/usr/bin/secret-tool".into()))
                .map(|(program, items)| (program, items.store_name()))
        };
        assert_eq!(name(OWNER_DESKTOP, false), Some((None, "keyring")));
        assert_eq!(name(OWNER_DESKTOP, true), Some((None, "Keychain")));
        assert_eq!(name(OWNER_HEADLESS, true), Some((None, "Keychain")));
        for cap in [OWNER_HEADLESS, OWNER_NONE] {
            assert!(linux_backend(cap, false, || panic!("looked for the keyring")).is_none());
        }
        assert!(linux_backend(OWNER_DESKTOP, false, || None).is_none());

        let missing = Keychain::system_as(OWNER_DESKTOP, || None).err().unwrap();
        assert!(missing.contains("Install it"), "{missing}");
        let headless = Keychain::system_as(OWNER_HEADLESS, || None).err().unwrap();
        assert!(headless.contains("WAYLODE_CREDENTIAL_FD"), "{headless}");

        // The keyring would not take a sign-in token, so nobody is sent to install it for one.
        assert_eq!(
            setup_token_refusal(OWNER_DESKTOP, missing),
            NO_SETUP_TOKEN_STORE
        );
        assert_eq!(setup_token_refusal(OWNER_NONE, NOT_OWNER.into()), NOT_OWNER);
    }

    #[cfg(not(target_os = "macos"))]
    #[test]
    fn the_keyring_keeps_the_api_key_and_a_refused_save_leaves_the_earlier_one() {
        let dir = tempfile::TempDir::new().unwrap();
        let items: Arc<dyn GenericPasswords> =
            Arc::new(crate::secret_tool::fake_keyring(dir.path()));
        let keychain = Keychain::system_as(OWNER_DESKTOP, || Some((None, items))).unwrap();
        assert_eq!(keychain.item_exists(), Ok(false));
        assert!(keychain.load().unwrap().is_none());
        keychain.save(KEY).unwrap();
        assert_eq!(keychain.item_exists(), Ok(true));
        assert!(keychain.load().unwrap().as_deref() == Some(KEY));

        let newer = KEY.replace("Test", "Newer");
        let newer = newer.as_str();
        keychain.save(newer).unwrap();
        assert!(
            !argv(dir.path()).contains("clear "),
            "replacing must not remove the earlier key first"
        );
        std::fs::write(dir.path().join("fail"), "The keyring is locked").unwrap();
        let refused = keychain.save(KEY).unwrap_err();
        assert!(refused
            .message()
            .ends_with("keyring refused the Claude API key: The keyring is locked"));
        assert!(
            keychain.item_exists().is_err(),
            "a store that can't answer is not one without a key"
        );
        std::fs::remove_file(dir.path().join("fail")).unwrap();
        assert!(keychain.load().unwrap().as_deref() == Some(newer));

        keychain.delete().unwrap();
        assert_eq!(keychain.item_exists(), Ok(false));
        assert!(!argv(dir.path()).contains("sk-ant-"), "a key was on argv");
    }

    /// The setup token goes to remote hosts and was never offered here.
    #[cfg(not(target_os = "macos"))]
    #[test]
    fn the_keyring_is_never_asked_about_a_setup_token() {
        let dir = tempfile::TempDir::new().unwrap();
        let items: Arc<dyn GenericPasswords> =
            Arc::new(crate::secret_tool::fake_keyring(dir.path()));
        let keychain = Keychain::system_as(OWNER_DESKTOP, || Some((None, items))).unwrap();
        for account in [None, Some("work")] {
            assert!(keychain
                .save_setup_token(account, SETUP_TOKEN_VALUE)
                .is_err());
            assert!(keychain.load_setup_token(account).is_err());
            assert!(keychain.setup_token_present(account).is_err());
            assert!(keychain.delete_setup_token(account).is_err());
        }
        assert_eq!(argv(dir.path()), "");
    }

    #[test]
    fn save_refuses_an_invalid_key_before_running_anything() {
        let dir = tempfile::TempDir::new().unwrap();
        let (keychain, mem) = fake_security(dir.path());
        assert!(keychain.save("sk-ant-x -w injected").is_err());
        assert!(!dir.path().join("argv").exists(), "security must not run");
        assert!(mem.ops().is_empty(), "the item store must not be touched");
    }

    #[test]
    fn a_stored_value_that_is_not_a_key_is_an_error_not_a_key() {
        let dir = tempfile::TempDir::new().unwrap();
        let (keychain, mem) = fake_security(dir.path());
        mem.put(SERVICE, ACCOUNT, "not-a-key");
        let error = keychain.load().unwrap_err();
        assert!(
            error.contains("does not hold a valid key"),
            "{error}",
            error = error.message()
        );
        assert!(
            !error.contains("not-a-key"),
            "the stored value must not be echoed: {error}",
            error = error.message()
        );
    }

    #[test]
    fn item_exists_checks_metadata_without_reading_the_secret() {
        let dir = tempfile::TempDir::new().unwrap();
        let (keychain, mem) = fake_security(dir.path());
        assert_eq!(keychain.item_exists(), Ok(false));
        mem.put(SERVICE, ACCOUNT, KEY);
        assert_eq!(keychain.item_exists(), Ok(true));
        assert!(
            !mem.ops().iter().any(|o| o.starts_with("read")),
            "item_exists must not read the secret: {:?}",
            mem.ops()
        );
        no_secret_flags(&argv(dir.path()));
    }

    #[test]
    fn the_service_is_under_the_vbcr_namespace() {
        assert_eq!(SERVICE, "dev.vbcr.waylode.anthropic-api-key.app");
        assert_eq!(
            LEGACY_SERVICES,
            [
                "dev.vbcr.waylode.anthropic-api-key",
                "dev.vbcr.gitpulse.anthropic-api-key",
                "com.gitpulse.desktop.anthropic-api-key",
            ]
        );
    }

    #[test]
    fn a_key_saved_by_security_is_read_once_moved_to_the_app_item_and_deleted() {
        for tier in ["item", "item-v2", "item-v1"] {
            let dir = tempfile::TempDir::new().unwrap();
            let (keychain, mem) = fake_security(dir.path());
            std::fs::write(dir.path().join(tier), KEY).unwrap();
            assert_eq!(keychain.load(), Ok(Some(KEY.to_string())));
            assert_eq!(
                mem.get(SERVICE, ACCOUNT).as_deref(),
                Some(KEY),
                "the key must now live in the app-owned item ({tier})"
            );
            assert!(
                !dir.path().join(tier).exists(),
                "the old item goes only after the copy read back ({tier})"
            );
            let reads = argv(dir.path())
                .lines()
                .filter(|l| l.starts_with("find-generic-password") && l.contains(" -w"))
                .count();
            // One read per legacy tier up to the one that held the key.
            let expected = ["item", "item-v2", "item-v1"]
                .iter()
                .position(|t| *t == tier)
                .unwrap()
                + 1;
            assert_eq!(reads, expected, "legacy must be read once ({tier})");
            // Idempotent: the second read is served by the app item alone.
            let before = argv(dir.path());
            assert_eq!(keychain.load(), Ok(Some(KEY.to_string())));
            assert_eq!(
                argv(dir.path()),
                before,
                "a migrated key must not consult security"
            );
            assert!(
                !argv(dir.path()).contains(KEY),
                "the key must stay off argv"
            );
        }
    }

    #[test]
    fn newest_legacy_tier_wins_over_older_ones() {
        let dir = tempfile::TempDir::new().unwrap();
        let (keychain, mem) = fake_security(dir.path());
        let v1_stale = "sk-ant-api03-Stale_v1-0123456789abcdef";
        let v2_fresh = "sk-ant-api03-Fresh_v2-0123456789abcdef";
        std::fs::write(dir.path().join("item-v1"), v1_stale).unwrap();
        std::fs::write(dir.path().join("item-v2"), v2_fresh).unwrap();

        assert_eq!(keychain.load(), Ok(Some(v2_fresh.to_string())));
        assert_eq!(mem.get(SERVICE, ACCOUNT).as_deref(), Some(v2_fresh));
        assert!(!dir.path().join("item-v2").exists());
        assert!(!dir.path().join("item-v1").exists());
    }

    #[test]
    fn a_failed_copy_keeps_the_old_item_and_still_returns_the_key() {
        for (fail_add, drop_add) in [(true, false), (false, true)] {
            let dir = tempfile::TempDir::new().unwrap();
            let (keychain, mem) = fake_security(dir.path());
            mem.fail_add.store(fail_add, Ordering::SeqCst);
            mem.drop_add.store(drop_add, Ordering::SeqCst);
            std::fs::write(dir.path().join("item-v2"), KEY).unwrap();
            assert_eq!(keychain.load(), Ok(Some(KEY.to_string())));
            assert_eq!(
                std::fs::read_to_string(dir.path().join("item-v2")).unwrap(),
                KEY,
                "an unconfirmed copy must never cost the only copy"
            );
            assert_eq!(mem.get(SERVICE, ACCOUNT), None);
        }
    }

    #[test]
    fn a_failed_delete_of_the_old_item_does_not_lose_or_hide_the_key() {
        let dir = tempfile::TempDir::new().unwrap();
        let (keychain, mem) = fake_security_with(dir.path(), true);
        std::fs::write(dir.path().join("item-v2"), KEY).unwrap();
        assert_eq!(keychain.load(), Ok(Some(KEY.to_string())));
        assert_eq!(mem.get(SERVICE, ACCOUNT).as_deref(), Some(KEY));
        // The new item answers from now on.
        assert_eq!(keychain.load(), Ok(Some(KEY.to_string())));
    }

    #[test]
    fn the_new_item_wins_over_stale_old_ones() {
        let dir = tempfile::TempDir::new().unwrap();
        let (keychain, mem) = fake_security(dir.path());
        let newer = "sk-ant-api03-Newer_key-0123456789abcdef";
        std::fs::write(dir.path().join("item-v1"), KEY).unwrap();
        std::fs::write(dir.path().join("item-v2"), KEY).unwrap();
        mem.put(SERVICE, ACCOUNT, newer);
        assert_eq!(keychain.load(), Ok(Some(newer.to_string())));
        assert!(argv(dir.path()).is_empty(), "security must not be asked");
    }

    #[test]
    fn saving_replaces_old_items_and_deleting_removes_every_tier() {
        let dir = tempfile::TempDir::new().unwrap();
        let (keychain, mem) = fake_security(dir.path());
        for tier in ["item", "item-v2", "item-v1"] {
            std::fs::write(dir.path().join(tier), KEY).unwrap();
        }
        let newer = "sk-ant-api03-Newer_key-0123456789abcdef";
        keychain.save(newer).unwrap();
        for tier in ["item", "item-v2", "item-v1"] {
            assert!(!dir.path().join(tier).exists(), "{tier}");
        }
        assert_eq!(keychain.load(), Ok(Some(newer.to_string())));

        // A removed key must not come back out of any tier.
        for tier in ["item", "item-v2", "item-v1"] {
            std::fs::write(dir.path().join(tier), KEY).unwrap();
        }
        keychain.delete().unwrap();
        for tier in ["item", "item-v2", "item-v1"] {
            assert!(!dir.path().join(tier).exists(), "{tier}");
        }
        assert_eq!(mem.get(SERVICE, ACCOUNT), None);
        assert_eq!(keychain.load(), Ok(None));
        assert_eq!(keychain.present(), Ok(false));
    }

    #[test]
    fn item_exists_counts_an_unmigrated_key_without_decrypting_it() {
        for tier in ["item", "item-v2", "item-v1"] {
            let dir = tempfile::TempDir::new().unwrap();
            let (keychain, mem) = fake_security(dir.path());
            assert_eq!(keychain.item_exists(), Ok(false));
            std::fs::write(dir.path().join(tier), KEY).unwrap();
            assert_eq!(keychain.item_exists(), Ok(true));
            assert!(
                dir.path().join(tier).exists() && mem.get(SERVICE, ACCOUNT).is_none(),
                "the metadata check must not migrate, which would need the secret"
            );
            no_secret_flags(&argv(dir.path()));
        }
    }

    /// A process that has not declared itself the Waylode app (every test
    /// binary, and the headless binaries) is never given the Keychain.
    #[test]
    fn a_process_that_is_not_the_app_is_refused_the_system_keychain() {
        let error = Keychain::system()
            .err()
            .expect("a process that never declared itself the app must not get the Keychain");
        assert!(
            error.contains("available only to the Waylode app"),
            "{error}"
        );
        assert!(error.contains("~/.anthropic-accounts"), "{error}");
    }

    fn rust_sources(dir: &std::path::Path, out: &mut Vec<std::path::PathBuf>) {
        for entry in std::fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                rust_sources(&path, out);
            } else if path.extension().is_some_and(|ext| ext == "rs") {
                out.push(path);
            }
        }
    }

    const SETUP_TOKEN_VALUE: &str = "test-token-not-real-0123456789";

    #[test]
    fn a_setup_token_is_checked_for_what_could_split_a_command_line_and_nothing_more() {
        assert_eq!(
            validate_setup_token(&format!(" {SETUP_TOKEN_VALUE}\n")),
            Ok(SETUP_TOKEN_VALUE)
        );
        for bad in [
            "",
            "short",
            "test token with spaces 0123456789",
            "test-token-0123456789abc\n-w other",
            "test-token-0123456789abc;rm",
            "test-token-0123456789abc\"q",
            "test-token-0123456789abc'q",
            &"a".repeat(600),
        ] {
            assert!(validate_setup_token(bad).is_err(), "accepted {bad:?}");
        }
    }

    /// The saved setup token as plain text, for an assertion. `load_setup_token`
    /// returns a wiping wrapper, which the signature itself pins here.
    fn saved_token(keychain: &Keychain) -> Option<String> {
        let loaded: Option<Zeroizing<String>> = keychain.load_setup_token(None).unwrap();
        loaded.map(|token| token.to_string())
    }

    /// The token lives in its own app-owned item, under its own service and
    /// account: saving, reading and deleting it never touches the Manvi key,
    /// and the other way round. Like the key, it never reaches `security`.
    #[test]
    fn the_setup_token_has_its_own_app_owned_item_and_never_reaches_security() {
        let dir = tempfile::TempDir::new().unwrap();
        let (keychain, mem) = fake_security(dir.path());
        keychain.save(KEY).unwrap();
        assert_eq!(saved_token(&keychain), None, "the key is not the token");
        assert_eq!(keychain.setup_token_present(None), Ok(false));

        keychain
            .save_setup_token(None, &format!(" {SETUP_TOKEN_VALUE} "))
            .unwrap();
        assert_eq!(saved_token(&keychain), Some(SETUP_TOKEN_VALUE.to_string()));
        assert_eq!(keychain.setup_token_present(None), Ok(true));
        assert_eq!(
            mem.get(SETUP_TOKEN_SERVICE, SETUP_TOKEN_ACCOUNT).as_deref(),
            Some(SETUP_TOKEN_VALUE)
        );
        assert_eq!(
            keychain.load(),
            Ok(Some(KEY.to_string())),
            "the key is untouched"
        );

        keychain.delete_setup_token(None).unwrap();
        assert_eq!(saved_token(&keychain), None);
        assert_eq!(mem.get(SETUP_TOKEN_SERVICE, SETUP_TOKEN_ACCOUNT), None);
        assert_eq!(
            keychain.load(),
            Ok(Some(KEY.to_string())),
            "deleting the token kept the key"
        );
        keychain.delete_setup_token(None).unwrap();
        keychain.delete().unwrap();
        assert_eq!(keychain.load(), Ok(None));

        let argv = argv(dir.path());
        assert!(
            !argv.contains(SETUP_TOKEN_VALUE),
            "the token must never be on argv:\n{argv}"
        );
        assert!(
            !argv.contains(SETUP_TOKEN_SERVICE),
            "the app-owned token item must never reach security:\n{argv}"
        );
    }

    #[test]
    fn a_token_the_keychain_did_not_keep_is_refused_not_pretended() {
        let dir = tempfile::TempDir::new().unwrap();
        let (keychain, mem) = fake_security(dir.path());
        mem.drop_add.store(true, Ordering::SeqCst);
        let error = keychain
            .save_setup_token(None, SETUP_TOKEN_VALUE)
            .unwrap_err();
        assert!(
            error.message().contains("did not keep"),
            "{}",
            error.message()
        );
        assert_eq!(saved_token(&keychain), None);
    }

    #[test]
    fn a_signin_account_name_is_held_to_what_a_service_name_can_carry() {
        for ok in [
            "work",
            "alt-2",
            "0team",
            "app",
            &"a".repeat(MAX_SIGNIN_ACCOUNT_LEN),
        ] {
            assert_eq!(validate_signin_account(ok), Ok(ok), "{ok}");
        }
        assert_eq!(validate_signin_account(" work\n"), Ok("work"));
        for bad in [
            "",
            " ",
            "-work",
            "Work",
            "work space",
            "work;rm",
            "work\n-w x",
            "wörk",
            "a.b",
            "a/b",
            DEFAULT_SIGNIN_ACCOUNT,
            &"a".repeat(MAX_SIGNIN_ACCOUNT_LEN + 1),
        ] {
            assert!(validate_signin_account(bad).is_err(), "accepted {bad:?}");
        }
        assert_ne!(
            named_setup_token_service("app").unwrap(),
            SETUP_TOKEN_SERVICE,
            "no name means the unnamed item"
        );
        for legacy in LEGACY_SETUP_TOKEN_SERVICES {
            assert_ne!(named_setup_token_service("app").unwrap(), legacy);
        }
    }

    /// Each named account has its own app-owned item beside the unnamed one:
    /// saving, reading and deleting one never touches another, nothing named
    /// reaches `security`, and a name that is not one is refused before
    /// either backend is asked.
    #[test]
    fn named_signin_accounts_have_their_own_app_owned_items() {
        let dir = tempfile::TempDir::new().unwrap();
        let (keychain, mem) = fake_security(dir.path());
        let work = "test-token-work-0123456789";
        let alt = "test-token-alt-0123456789";
        keychain.save_setup_token(None, SETUP_TOKEN_VALUE).unwrap();
        keychain.save_setup_token(Some("work"), work).unwrap();
        keychain.save_setup_token(Some("alt"), alt).unwrap();
        let read = |account| {
            keychain
                .load_setup_token(account)
                .unwrap()
                .map(|token| token.to_string())
        };
        assert_eq!(read(None).as_deref(), Some(SETUP_TOKEN_VALUE));
        assert_eq!(read(Some("work")).as_deref(), Some(work));
        assert_eq!(read(Some("alt")).as_deref(), Some(alt));
        assert_eq!(read(Some("other")), None);
        assert_eq!(
            mem.get(&format!("{SETUP_TOKEN_SERVICE}.work"), SETUP_TOKEN_ACCOUNT)
                .as_deref(),
            Some(work)
        );

        keychain.delete_setup_token(Some("work")).unwrap();
        assert_eq!(keychain.setup_token_present(Some("work")), Ok(false));
        assert_eq!(keychain.setup_token_present(Some("alt")), Ok(true));
        assert_eq!(keychain.setup_token_present(None), Ok(true));

        let asked = mem.ops().len();
        let ran = argv(dir.path());
        for bad in ["Work", "a b", "x\n-w y", DEFAULT_SIGNIN_ACCOUNT] {
            assert!(
                keychain.save_setup_token(Some(bad), work).is_err(),
                "{bad:?}"
            );
            assert!(keychain.load_setup_token(Some(bad)).is_err(), "{bad:?}");
            assert!(keychain.setup_token_present(Some(bad)).is_err(), "{bad:?}");
            assert!(keychain.delete_setup_token(Some(bad)).is_err(), "{bad:?}");
        }
        assert_eq!(
            mem.ops().len(),
            asked,
            "a refused name asked the item store"
        );
        let argv = argv(dir.path());
        assert_eq!(ran, argv, "a refused name ran security");
        assert!(
            !argv.contains(".work") && !argv.contains(".alt"),
            "a named item reached security:\n{argv}"
        );
        assert!(!argv.contains(work) && !argv.contains(alt));
    }

    /// A named account never falls back to the unnamed token's older item:
    /// with that item seeded, a named lookup, presence check and delete find
    /// nothing, run no `security` and leave the old item where it is. The
    /// unnamed lookup still moves it, so the seed is one a fallback would find.
    #[test]
    fn a_named_account_never_reads_moves_or_removes_the_unnamed_tokens_old_item() {
        let dir = tempfile::TempDir::new().unwrap();
        let (keychain, mem) = fake_security(dir.path());
        let old = dir.path().join("item-setup");
        std::fs::write(&old, SETUP_TOKEN_VALUE).unwrap();

        assert_eq!(
            keychain
                .load_setup_token(Some("work"))
                .unwrap()
                .map(|t| t.to_string()),
            None
        );
        assert_eq!(keychain.setup_token_present(Some("work")), Ok(false));
        keychain.delete_setup_token(Some("work")).unwrap();
        assert_eq!(argv(dir.path()), "", "a named account ran security");
        assert!(old.exists(), "the old item was left alone");
        assert_eq!(
            mem.get(&format!("{SETUP_TOKEN_SERVICE}.work"), SETUP_TOKEN_ACCOUNT),
            None
        );

        assert_eq!(saved_token(&keychain), Some(SETUP_TOKEN_VALUE.to_string()));
        assert!(!old.exists(), "the unnamed lookup moved it");
    }

    /// A token in the item `security` made for it before is moved to the
    /// app-owned item on first read, and the old item deleted once the copy
    /// reads back; presence counts it before that.
    #[test]
    fn a_token_in_the_security_made_item_is_moved_to_the_app_owned_one() {
        let dir = tempfile::TempDir::new().unwrap();
        let (keychain, mem) = fake_security(dir.path());
        let old = dir.path().join("item-setup");
        std::fs::write(&old, SETUP_TOKEN_VALUE).unwrap();
        assert_eq!(keychain.setup_token_present(None), Ok(true));
        assert_eq!(saved_token(&keychain), Some(SETUP_TOKEN_VALUE.to_string()));
        assert_eq!(
            mem.get(SETUP_TOKEN_SERVICE, SETUP_TOKEN_ACCOUNT).as_deref(),
            Some(SETUP_TOKEN_VALUE)
        );
        assert!(
            !old.exists(),
            "the security-made item is deleted after the move"
        );

        // Delete removes it under every name, so it cannot come back.
        std::fs::write(&old, SETUP_TOKEN_VALUE).unwrap();
        keychain.delete_setup_token(None).unwrap();
        assert!(!old.exists());
        assert_eq!(saved_token(&keychain), None);
    }

    /// The owner declaration is made by the app entry point and by nothing
    /// else: not a headless binary, not another module that could call it
    /// first. The call is spelled in pieces so this file does not match itself.
    #[test]
    fn only_the_app_entry_declares_the_key_owner() {
        let call = ["declare_key_", "owner("].concat();
        let src = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        let mut files = Vec::new();
        rust_sources(&src, &mut files);
        let mut holders: Vec<String> = files
            .iter()
            .filter(|path| path.file_name().is_some_and(|n| n != "claude_key.rs"))
            .filter(|path| std::fs::read_to_string(path).unwrap().contains(&call))
            .map(|path| path.strip_prefix(&src).unwrap().display().to_string())
            .collect();
        holders.sort();
        assert_eq!(
            holders,
            ["lib.rs"],
            "only lib.rs's run() may declare the owner"
        );

        // `run()` is the app's entry point and hands over to
        // `run_with_extension`, the same start for an edition with its own
        // extension. The declaration sits there, once.
        let lib = std::fs::read_to_string(src.join("lib.rs")).unwrap();
        let body = |start: &str| {
            let from = lib
                .find(start)
                .unwrap_or_else(|| panic!("lib.rs defines {start}"));
            let end = lib[from..].find("\n}\n").expect("the function ends") + from;
            &lib[from..end]
        };
        let entry = ["run_with_", "extension"].concat();
        assert!(body("pub fn run()").contains(&format!("{entry}(")));
        assert_eq!(lib.matches(&call).count(), 1);
        assert!(
            body(&format!("pub fn {entry}")).contains(&call),
            "the declaration must sit inside the app's start"
        );
        // So nothing but the app may start it either: a headless binary that
        // called it would become the owner.
        let starters: Vec<String> = files
            .iter()
            .filter(|path| path.file_name().is_some_and(|n| n != "claude_key.rs"))
            .filter(|path| std::fs::read_to_string(path).unwrap().contains(&entry))
            .map(|path| path.strip_prefix(&src).unwrap().display().to_string())
            .collect();
        assert_eq!(starters, ["lib.rs"], "only run() may start the app");
    }

    /// A non-owner is refused before the item store or `security` is touched,
    /// whatever is seeded: the key, every legacy item, all of them stay as they
    /// were and nothing is asked of either backend.
    #[test]
    fn a_non_owner_never_touches_either_backend_or_the_legacy_items() {
        let dir = tempfile::TempDir::new().unwrap();
        let (_, mem) = fake_security(dir.path());
        let program = dir.path().join("security");
        mem.put(SERVICE, ACCOUNT, KEY);
        for tier in ["item", "item-v2", "item-v1"] {
            std::fs::write(dir.path().join(tier), KEY).unwrap();
        }
        let error = Keychain::system_with(false, program.clone(), mem.clone())
            .err()
            .expect("a non-owner must be refused");
        assert!(
            error.contains("available only to the Waylode app"),
            "{error}"
        );
        assert!(
            mem.ops().is_empty(),
            "the item store was asked: {:?}",
            mem.ops()
        );
        assert!(!dir.path().join("argv").exists(), "security was run");
        for tier in ["item", "item-v2", "item-v1"] {
            assert!(
                dir.path().join(tier).exists(),
                "legacy item {tier} was touched"
            );
        }
        assert_eq!(mem.get(SERVICE, ACCOUNT).as_deref(), Some(KEY));

        // The owner decision is the only thing that differs: asked as the owner
        // the refusal is not the owner one (on macOS a hermetic HOME refuses it
        // for its own reason, elsewhere it succeeds).
        if let Err(error) = Keychain::system_with(true, program, mem) {
            assert!(!error.contains("only to the Waylode app"), "{error}");
        }
    }

    /// Existence and presence checks have no Keychain to run on for a non-owner:
    /// they fail, they never answer `false`.
    #[test]
    fn a_non_owner_present_and_item_exists_are_errors_not_false() {
        let dir = tempfile::TempDir::new().unwrap();
        let (_, mem) = fake_security(dir.path());
        let program = dir.path().join("security");
        let ask = |check: fn(&Keychain) -> Result<bool, CommandError>| {
            Keychain::system_with(false, program.clone(), mem.clone())
                .and_then(|keychain| check(&keychain).map_err(CommandError::into_message))
        };
        assert!(ask(Keychain::present).is_err());
        assert!(ask(Keychain::item_exists).is_err());
        assert!(mem.ops().is_empty());
    }

    /// Only authorized headless entrypoints (`wayloded`, `waylode-mcp`) may
    /// declare headless credential ownership; unprivileged agent-lane helpers
    /// (`waylode-hook`, `waylode-ptyd`) must never call it and remain refused
    /// with `NOT_OWNER`.
    #[test]
    fn only_authorized_headless_binaries_declare_headless_key_owner() {
        let call = ["declare_headless_key_", "owner("].concat();
        let src = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        let mut files = Vec::new();
        rust_sources(&src, &mut files);
        let mut holders: Vec<String> = files
            .iter()
            .filter(|path| path.file_name().is_some_and(|n| n != "claude_key.rs"))
            .filter(|path| std::fs::read_to_string(path).unwrap().contains(&call))
            .map(|path| path.strip_prefix(&src).unwrap().display().to_string())
            .collect();
        holders.sort();
        assert_eq!(
            holders,
            ["bin/waylode-mcp.rs", "bin/wayloded.rs"],
            "only wayloded and waylode-mcp may declare headless credential ownership"
        );
        for forbidden in ["bin/waylode-hook.rs", "bin/waylode-ptyd.rs"] {
            let content = std::fs::read_to_string(src.join(forbidden)).unwrap();
            assert!(
                !content.contains(&call),
                "{forbidden} must remain denied from headless credential ownership"
            );
        }
    }

    /// Headless Linux FD and `0600` sealed keyfile provider loads Claude API
    /// keys and setup tokens without macOS SecItems or D-Bus `secret-tool`,
    /// while refusing non-owners with `NOT_OWNER`.
    #[test]
    fn headless_provider_loads_claude_key_and_setup_token_from_fd_and_sealed_file() {
        let serial = crate::test_support::env::env_serial();
        crate::headless_credentials::reset_fd_secrets_for_test();

        // Non-owner is refused even when FD secrets are seeded.
        crate::headless_credentials::seed_fd_secrets_for_test(&[
            (CLAUDE_KEY_ENV, KEY),
            (SETUP_TOKEN_ENV, SETUP_TOKEN_VALUE),
        ]);
        let denied = Keychain::system_headless_for_test(false)
            .err()
            .expect("non-owner must be refused");
        assert!(
            denied.contains("available only to the Waylode app"),
            "{denied}"
        );

        // Authorized headless owner reads both API key and setup token cleanly.
        let kc = Keychain::system_headless_for_test(true).expect("headless owner should succeed");
        assert_eq!(kc.load(), Ok(Some(KEY.to_string())));
        assert_eq!(kc.present(), Ok(true));
        assert_eq!(
            kc.load_setup_token(None).unwrap().map(|s| s.to_string()),
            Some(SETUP_TOKEN_VALUE.to_string())
        );
        assert_eq!(kc.setup_token_present(None), Ok(true));
        // Headless store is read-only.
        assert!(kc.save(KEY).is_err());

        // Sealed 0600 keyfile fallback works when FD is empty.
        crate::headless_credentials::reset_fd_secrets_for_test();
        let dir = tempfile::TempDir::new().unwrap();
        let keyfile = dir.path().join("creds.json");
        std::fs::write(
            &keyfile,
            format!(
                r#"{{"ANTHROPIC_API_KEY":"{KEY}","CLAUDE_CODE_OAUTH_TOKEN":"{SETUP_TOKEN_VALUE}"}}"#
            ),
        )
        .unwrap();
        std::fs::set_permissions(&keyfile, std::fs::Permissions::from_mode(0o600)).unwrap();
        let _env = crate::test_support::env::bind_env(&serial)
            .set(crate::headless_credentials::CREDENTIALS_FILE_ENV, &keyfile);
        let kc2 =
            Keychain::system_headless_for_test(true).expect("0600 sealed file should succeed");
        assert_eq!(kc2.load(), Ok(Some(KEY.to_string())));
        assert_eq!(
            kc2.load_setup_token(None).unwrap().map(|s| s.to_string()),
            Some(SETUP_TOKEN_VALUE.to_string())
        );
        crate::headless_credentials::reset_fd_secrets_for_test();
    }

    fn memo(ttl: Duration) -> Arc<crate::harness::absence_memo::AbsenceMemo> {
        Arc::new(crate::harness::absence_memo::AbsenceMemo::new(ttl))
    }

    /// With no key saved anywhere every legacy name answers "not found", and
    /// each presence check used to spawn `security` once per name: 26k spawns
    /// in one session drained the spawn budget git shares. The system Keychain
    /// is rebuilt on every call, so the memo must hold across instances.
    #[test]
    fn repeated_presence_checks_ask_security_once_per_legacy_item() {
        let dir = tempfile::TempDir::new().unwrap();
        let program = dir.path().join("security");
        let (_, mem) = fake_security(dir.path());
        let shared = memo(Duration::from_secs(300));
        for _ in 0..10 {
            let keychain = Keychain::at_with_memo(program.clone(), mem.clone(), shared.clone());
            assert_eq!(keychain.item_exists(), Ok(false));
            assert_eq!(keychain.present(), Ok(false));
            assert_eq!(keychain.load(), Ok(None));
            assert_eq!(keychain.setup_token_present(None), Ok(false));
            assert!(keychain.load_setup_token(None).unwrap().is_none());
        }
        let asked = argv(dir.path());
        assert_eq!(
            asked.lines().count(),
            LEGACY_SERVICES.len() + LEGACY_SETUP_TOKEN_SERVICES.len(),
            "each legacy item must be asked about once, not once per check:\n{asked}"
        );
    }

    /// Only "not found" is remembered. A failure (a locked keychain, a refused
    /// spawn) is an error every time it happens, never a remembered "no key".
    #[test]
    fn a_failed_lookup_is_not_remembered_as_absent() {
        let dir = tempfile::TempDir::new().unwrap();
        let argv_path = dir.path().join("argv");
        let program = dir.path().join("security");
        std::fs::write(
            &program,
            format!(
                "#!/bin/sh\nprintf '%s\\n' \"$*\" >> '{}'\necho locked >&2\nexit 51\n",
                argv_path.display()
            ),
        )
        .unwrap();
        std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o755)).unwrap();
        let shared = memo(Duration::from_secs(300));
        let keychain =
            Keychain::at_with_memo(program, Arc::new(MemItems::default()), shared.clone());
        assert!(keychain.item_exists().is_err());
        assert!(keychain.item_exists().is_err());
        assert!(keychain.setup_token_present(None).is_err());
        assert_eq!(argv(dir.path()).lines().count(), 3);
        assert_eq!(shared.len(), 0, "a failure must not be stored as absence");
    }

    /// An item `security` makes after the app found none is seen once the
    /// remembered answer is older than the TTL (zero here).
    #[test]
    fn an_item_that_appears_is_found_once_the_answer_expires() {
        let dir = tempfile::TempDir::new().unwrap();
        let (_, mem) = fake_security(dir.path());
        let keychain =
            Keychain::at_with_memo(dir.path().join("security"), mem, memo(Duration::ZERO));
        assert_eq!(keychain.item_exists(), Ok(false));
        std::fs::write(dir.path().join("item-v2"), KEY).unwrap();
        assert_eq!(keychain.item_exists(), Ok(true));
        assert_eq!(keychain.load(), Ok(Some(KEY.to_string())));
    }

    /// Removing a key always asks `security`, whatever was remembered: an old
    /// item must not survive Remove because an earlier check found none.
    #[test]
    fn remove_never_trusts_a_remembered_absence() {
        let dir = tempfile::TempDir::new().unwrap();
        let (_, mem) = fake_security(dir.path());
        let keychain = Keychain::at_with_memo(
            dir.path().join("security"),
            mem,
            memo(Duration::from_secs(300)),
        );
        assert_eq!(keychain.item_exists(), Ok(false));
        std::fs::write(dir.path().join("item-v2"), KEY).unwrap();
        keychain.delete().unwrap();
        assert!(
            !dir.path().join("item-v2").exists(),
            "the old item must be removed"
        );
    }
}
