//! The secrets vault (Labs feature `secrets_vault`).
//!
//! A person opts files that hold secrets (a repository's `.env`, a key file)
//! into an encrypted vault in GitPulse's app data directory. GitPulse hands
//! their contents to a process only when it launches one for that repository:
//! a dotenv file becomes environment variables, any other file becomes a file
//! in a private `0700` directory that lives as long as the session.
//!
//! The vault key is sealed to a Secure Enclave key that the hardware releases
//! only after Touch ID or the device password ([`enclave`]); there is no
//! Keychain item, so the vault belongs to the Mac it was made on.
//!
//! **Requires external cryptographic review before shipping; Labs only.**
//! `docs/secrets-vault.md` carries the key hierarchy, file format, unlock flow,
//! threat model and the security-impact statement a reviewer needs.
//!
//! Two rules shape every public item:
//!
//! 1. **No value ever returns to the webview, an MCP caller, a log or an
//!    error.** Output types carry names, sizes, numbers and enums
//!    ([`wire::OUTPUT_FIELD_NAMES`] is what the contract test holds them to).
//!    Secret bytes live in `Zeroizing` buffers and leave only into a child's
//!    environment or a private file.
//! 2. **A secret is never silently missing.** A launch that could not get its
//!    secrets proceeds without them and says so ([`wire::VaultLaunch`]); it
//!    never injects half of them.

pub mod dotenv;
pub mod enclave;
pub mod format;
pub mod hydrate;
pub mod inject;
pub mod keyring;
pub mod mask;
pub mod reference;
pub mod service;
pub mod store;
pub mod wire;

#[cfg(test)]
mod kat_tests;
#[cfg(test)]
pub(crate) mod tests;

mod error;
pub use error::{Result, VaultError};

/// The Labs feature id in the unified feature registry.
pub const FEATURE_ID: &str = "secrets_vault";

/// The one function every launch calls to add the repository's vault secrets to
/// its environment (`terminal::spawn_at_with`, which every terminal tab and
/// agent session goes through). Returns what happened, and the names (never
/// values) of the variables added. When disabled, signed out, or for a
/// repository with no vault files, it does nothing and says `not_used`.
pub fn inject_into_launch(
    env: &mut std::collections::HashMap<String, String>,
    repo_path: &str,
    session_id: &str,
) -> (wire::VaultLaunch, Vec<String>) {
    match service::Service::global() {
        Some(service) => service.prepare_launch(repo_path, session_id).apply(env),
        None => (wire::VaultLaunch::NotUsed, Vec::new()),
    }
}

/// How many variables a launch's vault put in, as the terminal shows it
/// ("vault: N injected"). [`inject::LEGACY_DIR_ENV`] is the private directory
/// again under its old name, set beside [`inject::DIR_ENV`] for existing
/// consumers, so it is not one more variable to the person reading the count.
/// Every name, the alias included, still reaches the launch's scrub list.
pub fn injected_count(names: &[String]) -> u32 {
    let count = names
        .iter()
        .filter(|name| name.as_str() != inject::LEGACY_DIR_ENV)
        .count();
    u32::try_from(count).unwrap_or(u32::MAX)
}

/// Removes a session's private file directory, if it had one. Called when the
/// session ends or its spawn failed; idempotent.
pub fn end_session(session_id: &str) {
    inject::end_session(session_id);
}

/// Quit, first step: wipes the vault key from memory. Idempotent; the key does
/// not wait for the terminals to stop.
pub fn lock() {
    if let Some(service) = service::Service::existing() {
        service.lock();
    }
}

/// Quit, last step: removes the private session directories this process made,
/// unless `sessions_outlive_the_app` (a terminal host keeps them running for
/// the next launch): a session's files are the session's, and live as long as
/// it does. The next launch sweeps what no live session owns
/// ([`sweep_leftovers`]).
pub fn end_private_dirs(sessions_outlive_the_app: bool) {
    if !sessions_outlive_the_app {
        inject::end_all();
    }
}

/// Startup, after the terminal host's sessions are adopted: removes the private
/// directories a crash left, keeping those of sessions still alive in the host.
/// `live` is the host's session ids, or `None` when they could not be listed:
/// then nothing is removed, because a directory a live session owns must never
/// be deleted on a guess.
pub fn sweep_leftovers(live: Option<&[String]>) {
    let Some(live) = live else {
        log::warn!(target: "vault", "the terminal host's sessions could not be listed; private session directories were left in place");
        return;
    };
    if let Some(service) = service::Service::global() {
        let swept = service.sweep_runs(live);
        if swept > 0 {
            log::info!(target: "vault", "removed {swept} leftover private session directories");
        }
    }
}

/// Startup: the supervised idle-expiry tick.
pub fn start() {
    if service::Service::global().is_some() {
        if let Err(error) =
            crate::supervisor::spawn_loop("vault-idle", std::time::Duration::from_secs(5), || {
                if let Some(service) = service::Service::existing() {
                    service.keyring().expire_if_due();
                }
            })
        {
            log::warn!(target: "vault", "the vault idle tick did not start: {error}");
        }
    }
}

/// The largest file the vault takes, in bytes. A secrets file is a few lines;
/// anything larger is not one and is refused unread past this bound.
pub const MAX_FILE_BYTES: usize = 256 * 1024;

/// Versions kept per file. Adding an eleventh deletes the oldest.
pub const MAX_VERSIONS: usize = 10;

/// Files per repository.
pub const MAX_FILES_PER_REPOSITORY: usize = 32;

/// Seconds the unlocked key stays in memory with no use. After it the key is
/// zeroized and the next launch (or the Unlock button) asks for presence again.
pub const IDLE_TIMEOUT_SECS: u64 = 5 * 60;
