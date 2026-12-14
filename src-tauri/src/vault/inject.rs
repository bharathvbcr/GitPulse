//! Turning a repository's vault files into what a launch hands its child:
//! environment variables, and files in a private directory.
//!
//! [`prepare`] is the one function a spawn calls (`terminal::spawn_at_with`
//! calls it for every PTY session, terminal tab and agent session alike). It is
//! all or nothing: either every file in the repository's slot is delivered, or
//! none is and the returned [`VaultLaunch`] says why. A launch that asks for
//! presence and is refused proceeds without secrets, and the answer travels to
//! the UI on the spawned session; a secret is never silently missing and never
//! half-injected.
//!
//! Values leave this module in exactly two ways: as `(name, value)` pairs in
//! [`Prepared`] for the caller to put in a child's environment (never argv),
//! and as `0600` files in `<runs>/<session id>/` under a `0700` directory that
//! [`end_session`] removes when the session ends, [`end_all`] removes at quit,
//! and [`sweep`] removes at startup if a crash left one behind.

use super::dotenv;
use super::enclave::{LAUNCH_DEADLINE, LAUNCH_REASON};
use super::error::{Result, VaultError};
use super::format::{self, Kind, Payload};
use super::keyring::Keyring;
use super::reference::ReferenceResolver;
use super::store::{ensure_private_dir, write_private_file};
use super::wire::VaultLaunch;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, Instant};
use zeroize::Zeroizing;

/// The variable naming the private directory when a repository's vault holds
/// plain files.
pub const DIR_ENV: &str = "WAYLODE_VAULT_DIR";
/// Legacy variable exported alongside [`DIR_ENV`] for existing consumers.
pub const LEGACY_DIR_ENV: &str = "GITPULSE_VAULT_DIR";

/// The most time a launch spends on the vault in all (the enclave prompt,
/// references). The window's start watchdog is 15 s; a launch that outlasts it
/// is reclaimed, so the vault gives up before it and the launch proceeds without
/// its secrets and says so.
pub const LAUNCH_BUDGET: Duration = Duration::from_secs(12);

/// The most one `op read` may take inside a launch.
pub const LAUNCH_READ_DEADLINE: Duration = Duration::from_secs(8);

/// What a launch should add to the child.
pub struct Prepared {
    launch: VaultLaunch,
    session_id: String,
    env: Vec<(String, Zeroizing<String>)>,
}

impl std::fmt::Debug for Prepared {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Prepared")
            .field("launch", &self.launch)
            .field(
                "env",
                &self.env.iter().map(|(name, _)| name).collect::<Vec<_>>(),
            )
            .finish()
    }
}

impl Prepared {
    /// A launch that adds nothing, with the reason.
    pub fn empty(launch: VaultLaunch) -> Self {
        Self {
            launch,
            session_id: String::new(),
            env: Vec::new(),
        }
    }

    pub fn launch(&self) -> VaultLaunch {
        self.launch
    }

    /// The names of the variables added, never their values.
    pub fn names(&self) -> Vec<String> {
        self.env.iter().map(|(name, _)| name.clone()).collect()
    }

    /// Puts the variables in `env` (a launch's environment map), over any value
    /// the caller set for the same name: the person put these in the vault on
    /// purpose. Registers decrypted literal values (length >= 8 bytes) in
    /// [`super::mask::SessionMasker`] so terminal screen reads, transcripts,
    /// and ledger records scrub them to `<redacted>`. Returns the outcome and
    /// the names set.
    pub fn apply(
        self,
        env: &mut std::collections::HashMap<String, String>,
    ) -> (VaultLaunch, Vec<String>) {
        let names = self.names();
        let mut mask_values: Vec<String> = Vec::new();
        for (name, value) in self.env {
            if name != DIR_ENV && name != LEGACY_DIR_ENV && value.len() >= super::mask::MIN_MASK_LEN
            {
                mask_values.push((*value).clone());
            }
            env.retain(|existing, _| !existing.eq_ignore_ascii_case(&name));
            env.insert(name, (*value).clone());
        }
        if !self.session_id.is_empty() && !mask_values.is_empty() {
            super::mask::SessionMasker::global().register_session(&self.session_id, mask_values);
        }
        (self.launch, names)
    }
}

pub struct Context<'a> {
    pub keyring: &'a Keyring,
    pub resolver: &'a dyn ReferenceResolver,
    /// `<vault root>/run`: where private session directories live.
    pub runs_root: &'a Path,
}

/// The session ids a private directory may be named for: what `next_session_id`
/// makes, and nothing that could climb out of `runs_root`.
fn plain_session_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 128
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
        && !id.starts_with('.')
}

/// Builds the launch's secrets for the repository whose slot is `repo`.
/// `session_id` names the private directory if any file needs one.
pub fn prepare(ctx: &Context<'_>, repo: &format::RepoId, session_id: &str) -> Prepared {
    let files = match ctx.keyring.store().files(repo) {
        Ok(files) => files,
        Err(_) => return Prepared::empty(VaultLaunch::Unreadable),
    };
    if files.is_empty() {
        return Prepared::empty(VaultLaunch::NotUsed);
    }
    match build(ctx, repo, &files, session_id) {
        Ok(prepared) => prepared,
        Err(error) => Prepared::empty(match error {
            VaultError::PresenceRefused => VaultLaunch::PresenceRefused,
            VaultError::PresenceUnavailable => VaultLaunch::PresenceUnavailable,
            VaultError::OpNotInstalled
            | VaultError::ReferenceFailed
            | VaultError::InvalidReference => VaultLaunch::ReferenceFailed,
            _ => VaultLaunch::Unreadable,
        }),
    }
}

fn build(
    ctx: &Context<'_>,
    repo: &format::RepoId,
    files: &[format::FileId],
    session_id: &str,
) -> Result<Prepared> {
    // A locked vault asks for presence here, and a refusal is the caller's
    // `PresenceRefused`: nothing below runs.
    let started = Instant::now();
    ctx.keyring.unlock(LAUNCH_REASON, LAUNCH_DEADLINE)?;
    let mut payloads: Vec<Payload> = ctx.keyring.with_key(|master| {
        files
            .iter()
            .map(|file| {
                ctx.keyring
                    .store()
                    .read_current(master, repo, file)
                    .map(|(_, payload)| payload)
            })
            .collect()
    })?;
    // File ids are random, so their order says nothing: sorted by name, a clash
    // between two dotenv files is won by the same file every launch.
    payloads.sort_by(|a, b| a.name.cmp(&b.name));

    // Names are unique by construction in a slot; a later file wins a clash
    // between two dotenv files.
    let mut env: BTreeMap<String, Zeroizing<String>> = BTreeMap::new();
    let mut plain: Vec<&Payload> = Vec::new();
    for payload in &payloads {
        match payload.kind {
            Kind::Dotenv => {
                let text =
                    std::str::from_utf8(&payload.content).map_err(|_| VaultError::Unreadable)?;
                for entry in dotenv::parse(text).map_err(|_| VaultError::Unreadable)? {
                    let value = if entry.is_reference() {
                        let left = LAUNCH_BUDGET
                            .checked_sub(started.elapsed())
                            .filter(|left| !left.is_zero())
                            .ok_or(VaultError::ReferenceFailed)?;
                        ctx.resolver
                            .resolve(&entry.value, left.min(LAUNCH_READ_DEADLINE))?
                    } else {
                        entry.value
                    };
                    env.insert(entry.name, value);
                }
            }
            Kind::File => plain.push(payload),
        }
    }

    if !plain.is_empty() {
        if !plain_session_id(session_id) {
            return Err(VaultError::Unreadable);
        }
        let dir = ctx.runs_root.join(session_id);
        ensure_private_dir(ctx.runs_root)?;
        ensure_private_dir(&dir)?;
        let written = (|| {
            for payload in &plain {
                // The name is a validated relative path: no `..`, no empty or
                // absolute component, so it cannot leave `dir`.
                let target = dir.join(&payload.name);
                if let Some(parent) = target.parent() {
                    ensure_private_dir(parent)?;
                }
                write_private_file(&target, &payload.content)?;
            }
            Ok::<(), VaultError>(())
        })();
        if let Err(error) = written {
            let _ = std::fs::remove_dir_all(&dir);
            return Err(error);
        }
        register(session_id, dir.clone());
        let dir_text = dir.to_string_lossy().into_owned();
        env.insert(DIR_ENV.to_owned(), Zeroizing::new(dir_text.clone()));
        env.insert(LEGACY_DIR_ENV.to_owned(), Zeroizing::new(dir_text));
    }

    Ok(Prepared {
        launch: VaultLaunch::Injected,
        session_id: session_id.to_owned(),
        env: env.into_iter().collect(),
    })
}

static RUNS: Mutex<BTreeMap<String, PathBuf>> = Mutex::new(BTreeMap::new());

fn runs() -> std::sync::MutexGuard<'static, BTreeMap<String, PathBuf>> {
    RUNS.lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

fn register(session_id: &str, dir: PathBuf) {
    runs().insert(session_id.to_owned(), dir);
}

/// Removes a session's private directory and wipes its registered secret
/// literals from [`super::mask::SessionMasker`]. Idempotent; a session that
/// never had either is a no-op.
pub fn end_session(session_id: &str) {
    super::mask::SessionMasker::global().clear_session(session_id);
    let dir = runs().remove(session_id);
    if let Some(dir) = dir {
        let _ = std::fs::remove_dir_all(dir);
    }
}

/// Removes every private directory this process made and wipes all active
/// masked literals: the quit path.
pub fn end_all() {
    super::mask::SessionMasker::global().clear_all();
    let all = std::mem::take(&mut *runs());
    for dir in all.into_values() {
        let _ = std::fs::remove_dir_all(dir);
    }
}

/// Startup: removes whatever a crash left in `runs_root`, except the directory
/// of a session in `live` (a terminal host kept it running across the app's
/// quit, and its files are its own). Returns how many entries were removed.
pub fn sweep(runs_root: &Path, live: &[String]) -> usize {
    let Ok(entries) = std::fs::read_dir(runs_root) else {
        return 0;
    };
    let mut removed = 0;
    for entry in entries.flatten() {
        let path = entry.path();
        let is_dir = entry.file_type().map(|t| t.is_dir()).unwrap_or(false);
        if is_dir
            && entry
                .file_name()
                .to_str()
                .is_some_and(|name| live.iter().any(|id| id == name))
        {
            continue;
        }
        let gone = if is_dir {
            std::fs::remove_dir_all(&path).is_ok()
        } else {
            std::fs::remove_file(&path).is_ok()
        };
        if gone {
            removed += 1;
        }
    }
    removed
}
