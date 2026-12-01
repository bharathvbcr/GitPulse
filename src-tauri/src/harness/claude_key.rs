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

use crate::ipc_error::CommandError;
use crate::secitem::GenericPasswords;
use std::path::PathBuf;
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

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
/// `security`'s exit status for "no such item".
const NOT_FOUND: i32 = 44;
/// Long enough for a person to answer a Keychain unlock prompt; a locked
/// keychain otherwise blocks the call until someone does.
const KEYCHAIN_TIMEOUT: Duration = Duration::from_secs(60);
const OUTPUT_CAP: usize = 16 * 1024;
const MIN_KEY_LEN: usize = 20;
const MAX_KEY_LEN: usize = 256;

/// Whether this process has declared itself the Waylode app. Only the app's
/// signed binary may read or write the key: the headless binaries
/// (`waylode-mcp`, `wayloded`, `waylode-hook`, `waylode-ptyd`) are unsigned
/// or differently signed, run inside agent lanes, and have no business with it.
static KEY_OWNER: AtomicBool = AtomicBool::new(false);

/// Why a process that is not the app is refused the key. Names the way out for
/// a headless caller: the account registry, which needs no Keychain item.
const NOT_OWNER: &str = "The Claude key saved in Waylode is available only to the Waylode app. \
Set up ~/.anthropic-accounts, or run this from the app.";

/// Declares this process the Waylode app, the one owner of the Claude key.
/// Called once, by the app's entry point, and by nothing else (a contract test
/// holds that), so a process that never reaches it cannot obtain a [`Keychain`].
pub(crate) fn declare_key_owner() {
    KEY_OWNER.store(true, Ordering::SeqCst);
}

/// Whether [`declare_key_owner`] ran in this process.
pub(crate) fn is_key_owner() -> bool {
    KEY_OWNER.load(Ordering::SeqCst)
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

/// The program and item store of the login Keychain, or `None` off macOS.
fn system_backend() -> Option<(PathBuf, Arc<dyn GenericPasswords>)> {
    #[cfg(target_os = "macos")]
    {
        Some((
            PathBuf::from("/usr/bin/security"),
            Arc::new(crate::secitem::SecItems),
        ))
    }
    #[cfg(not(target_os = "macos"))]
    {
        None
    }
}

/// The login Keychain: the app-owned item through an in-process store, and the
/// legacy items through one `security` program.
pub(crate) struct Keychain {
    program: PathBuf,
    items: Arc<dyn GenericPasswords>,
}

impl Keychain {
    /// The system's Keychain, for the Waylode app only: a process that has not
    /// called [`declare_key_owner`] is refused before anything touches the
    /// Keychain or spawns `security`. This is the one constructor of a system
    /// [`Keychain`], so every caller (the spawn path, the status probes, the
    /// settings commands) is gated here and nowhere else.
    pub(crate) fn system() -> Result<Self, String> {
        Self::system_as(is_key_owner(), system_backend)
    }

    /// [`Self::system`] with the owner decision and the backend passed in, so a
    /// test can ask as a non-owner or as the owner without the process-wide
    /// flag. `backend` is not called for a refusal.
    fn system_as(
        owner: bool,
        backend: impl FnOnce() -> Option<(PathBuf, Arc<dyn GenericPasswords>)>,
    ) -> Result<Self, String> {
        if !owner {
            return Err(NOT_OWNER.into());
        }
        #[cfg(target_os = "macos")]
        if let Some(why) = super::login_keychain::refusal() {
            return Err(format!(
                "The Claude API key cannot use the login Keychain: {why}"
            ));
        }
        // Keychain storage exists only on macOS; on any other platform every
        // operation is refused rather than silently storing nothing.
        let (program, items) =
            backend().ok_or("Saving a Claude API key needs the macOS Keychain.")?;
        Ok(Self { program, items })
    }

    /// [`Self::system`] as `owner` would see it, over a fake program and item
    /// store, so a test never touches the process-wide owner flag.
    #[cfg(all(test, unix))]
    pub(crate) fn system_with(
        owner: bool,
        program: PathBuf,
        items: Arc<dyn GenericPasswords>,
    ) -> Result<Self, String> {
        Self::system_as(owner, || Some((program, items)))
    }

    #[cfg(all(test, unix))]
    pub(crate) fn at(program: PathBuf, items: Arc<dyn GenericPasswords>) -> Self {
        Self { program, items }
    }

    /// Stores `raw` (validated first), replacing any key already saved.
    pub(crate) fn save(&self, raw: &str) -> Result<(), CommandError> {
        let key = validate(raw)?;
        self.store(SERVICE, key)?;
        // The new item wins over old ones on every read, so leftover old items
        // are stale, not wrong; they are removed so that Remove cannot be
        // undone by them. Failing to remove one does not fail the save.
        self.remove_legacy_items();
        Ok(())
    }

    fn remove_legacy_items(&self) {
        for legacy in LEGACY_SERVICES {
            if let Err(error) = self.remove(legacy) {
                log::warn!(target: "harness", "the pre-rename Claude API key item ({legacy}) was not removed: {error}", error = error.message());
            }
        }
    }

    /// Writes `key` as the app-owned item and confirms it by reading it back.
    /// An existing item is deleted and re-added, never updated: an update keeps
    /// the item's access list, and only an item this app created trusts this app
    /// alone.
    fn store(&self, service: &str, key: &str) -> Result<(), CommandError> {
        self.items
            .delete(service, ACCOUNT)
            .map_err(|e| format!("The Keychain refused the key: {e}"))?;
        self.items
            .add(service, ACCOUNT, key.as_bytes())
            .map_err(|e| format!("The Keychain refused the key: {e}"))?;
        match self.load_service(service)? {
            Some(stored) if stored == key => Ok(()),
            _ => Err("The Keychain did not keep the key: reading it back found a different value or none.".into()),
        }
    }

    /// The saved key, or `None` when there is none. A stored value that is not
    /// a key is an error, not a key: it would only fail later as a 401.
    ///
    /// Keys made by `security` live under [`LEGACY_SERVICES`] (ordered
    /// newest-first). The first tier that holds a key is read once, copied to
    /// the app-owned [`SERVICE`] item, and legacy items are deleted only once
    /// the copy reads back. Any step of that move can fail without losing the key.
    pub(crate) fn load(&self) -> Result<Option<String>, CommandError> {
        if let Some(key) = self.load_service(SERVICE)? {
            return Ok(Some(key));
        }
        for legacy in LEGACY_SERVICES {
            let Some(key) = self.load_service(legacy)? else {
                continue;
            };
            match self.store(SERVICE, &key) {
                Ok(()) => self.remove_legacy_items(),
                Err(error) => {
                    log::warn!(target: "harness", "the Claude API key was not moved from {legacy} to its new Keychain item: {error}", error = error.message());
                }
            }
            return Ok(Some(key));
        }
        Ok(None)
    }

    fn load_service(&self, service: &str) -> Result<Option<String>, CommandError> {
        let stdout =
            if service == SERVICE {
                match self.items.read(service, ACCOUNT).map_err(|e| {
                    format!("Could not read the Claude API key from the Keychain: {e}")
                })? {
                    Some(bytes) => String::from_utf8_lossy(&bytes).into_owned(),
                    None => return Ok(None),
                }
            } else {
                let (ok, stdout, stderr, code) = self.run_with_code(
                    &["find-generic-password", "-s", service, "-a", ACCOUNT, "-w"],
                    None,
                    "",
                )?;
                if code == NOT_FOUND {
                    return Ok(None);
                }
                if !ok {
                    return Err(format!(
                        "Could not read the Claude API key from the Keychain: {stderr}"
                    )
                    .into());
                }
                stdout
            };
        let key = validate(&stdout).map_err(|_| {
            "The Keychain item for the Claude API key does not hold a valid key; save it again."
                .to_string()
        })?;
        Ok(Some(key.to_string()))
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
        // Keys not yet moved to the new service still count: the check must
        // not report a saved key missing just because nothing has read it yet.
        if self.item_exists_in(SERVICE)? {
            return Ok(true);
        }
        for legacy in LEGACY_SERVICES {
            if self.item_exists_in(legacy)? {
                return Ok(true);
            }
        }
        Ok(false)
    }

    fn item_exists_in(&self, service: &str) -> Result<bool, CommandError> {
        if service == SERVICE {
            return self.items.exists(service, ACCOUNT).map_err(|e| {
                format!("Could not check the Claude API key in the Keychain: {e}").into()
            });
        }
        let (ok, _, stderr, code) = self.run_with_code(
            &["find-generic-password", "-s", service, "-a", ACCOUNT],
            None,
            "",
        )?;
        if code == NOT_FOUND {
            return Ok(false);
        }
        if !ok {
            return Err(
                format!("Could not check the Claude API key in the Keychain: {stderr}").into(),
            );
        }
        Ok(true)
    }

    /// Removes the saved key, under all service names: a key removed from the
    /// new item alone would come back from a legacy one. Removing a key that is
    /// not there succeeds.
    pub(crate) fn delete(&self) -> Result<(), CommandError> {
        let mut first_err = self.remove(SERVICE).err();
        for legacy in LEGACY_SERVICES {
            if let Err(err) = self.remove(legacy) {
                if first_err.is_none() {
                    first_err = Some(err);
                }
            }
        }
        match first_err {
            Some(err) => Err(err),
            None => Ok(()),
        }
    }

    fn remove(&self, service: &str) -> Result<(), CommandError> {
        if service == SERVICE {
            return self.items.delete(service, ACCOUNT).map_err(|e| {
                format!("Could not remove the Claude API key from the Keychain: {e}").into()
            });
        }
        let (ok, _, stderr, code) = self.run_with_code(
            &["delete-generic-password", "-s", service, "-a", ACCOUNT],
            None,
            "",
        )?;
        if ok || code == NOT_FOUND {
            Ok(())
        } else {
            Err(format!("Could not remove the Claude API key from the Keychain: {stderr}").into())
        }
    }

    /// Runs `security` with a minimal environment and returns its success,
    /// stdout, stderr (with `secret` scrubbed) and exit status. Only the
    /// legacy items go through it.
    fn run_with_code(
        &self,
        args: &[&str],
        stdin: Option<&[u8]>,
        secret: &str,
    ) -> Result<(bool, String, String, i32), CommandError> {
        let mut command = Command::new(&self.program);
        command.args(args).env_clear();
        // `security` finds the login keychain through the user's home.
        for name in ["HOME", "USER", "LOGNAME", "TMPDIR"] {
            if let Some(value) = std::env::var_os(name) {
                command.env(name, value);
            }
        }
        let run = run_bounded_capped(command, "security", KEYCHAIN_TIMEOUT, stdin, OUTPUT_CAP)?
            .require_complete("security")?;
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
        Ok((
            run.success,
            String::from_utf8_lossy(&run.stdout).into_owned(),
            scrub(&run.stderr),
            run.status_code,
        ))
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
        let error = Keychain::system_as(true, || panic!("the backend must not be built"))
            .err()
            .expect("the login Keychain must not be asked under a foreign HOME");
        assert!(error.contains("not the account's home"), "{error}");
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

        let lib = std::fs::read_to_string(src.join("lib.rs")).unwrap();
        let run = lib.find("pub fn run()").expect("lib.rs defines run()");
        let end = lib[run..].find("\n}\n").expect("run() ends") + run;
        let at = lib.find(&call).unwrap();
        assert!(
            run < at && at < end,
            "the declaration must sit inside run()"
        );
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
}
