// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! What the person has approved on a remote host, kept on this Mac only
//! (spec 004, `data-model.md` "RemoteApproval"). A separate kind beside
//! repository trust: approving a repository here never approves a host, and
//! the reverse.
//!
//! **Grants are human-only.** [`Store::grant_confirmed`] and
//! [`Store::set_mac_signin_confirmed`] ask the person through a native dialog
//! the webview cannot answer (the `confirm` they take is `desktop::confirm`
//! in production), the way `repository_trust::grant_confirmed` does. Nothing
//! else writes a grant: not the MCP server, an agent, a repository file or
//! the environment (`approvals_are_not_grantable_from_mcp` pins the MCP
//! catalogue).
//!
//! **Validity is derived, never cached.** A record says what was approved;
//! [`RemoteApproval::verdict`] compares it with what the host is *now*
//! ([`Current`]), so a changed host key, a changed target or 90 idle days
//! cannot be missed by a place that forgot to clear a flag. The records of an
//! approval that is no longer valid are deleted by [`Store::sweep`], so a host
//! key that later changes back does not bring an old approval (and its Mac
//! sign-in switch) back to life.
//!
//! A record is one small JSON file in the profile directory, read the way
//! `repository_trust` reads its records: bounded, regular files only, never a
//! symlink, never a FIFO.

use crate::repository_trust::bounded_text;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::fs::{self, OpenOptions};
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

/// An approval nobody has used for this long is gone.
pub const APPROVAL_TTL_MS: i64 = 90 * 24 * 60 * 60 * 1000;
/// The directory beside `runners.json` that holds the records.
pub const STORE_DIR: &str = "runner-approvals-v1";
const RECORD_VERSION: u32 = 1;
const RECORD_SUFFIX: &str = ".approval.json";
/// A record is a few hundred bytes; anything past this is not one.
const MAX_RECORD_BYTES: u64 = 16 * 1024;
/// The most records one listing reads. A listing that stopped here says so.
pub const MAX_RECORDS: usize = 256;
const MAX_HOST_KEYS: usize = 64;
const MAX_PATH_BYTES: usize = 4096;

/// Why an approval operation did not happen.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ApprovalError {
    /// The person was asked and said no (or the dialog could not be shown).
    Declined(String),
    /// It was refused without asking, or the store could not be used.
    Refused(String),
}

impl ApprovalError {
    pub fn message(&self) -> &str {
        match self {
            Self::Declined(message) | Self::Refused(message) => message,
        }
    }
}

impl std::fmt::Display for ApprovalError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(self.message())
    }
}

impl From<crate::ipc_error::CommandError> for ApprovalError {
    fn from(error: crate::ipc_error::CommandError) -> Self {
        Self::Refused(error.message().to_owned())
    }
}

/// What an approval lets Waylode start on the host.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Tier {
    /// A plain shell on the host.
    Host,
    /// An agent (inspect, ask or edit) in one folder.
    Folder,
}

/// One approval, as stored.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RemoteApproval {
    pub v: u32,
    pub runner_id: String,
    /// `SHA256:` fingerprints pinned for the host, sorted and without repeats.
    /// A `@cert-authority` pin contributes the fingerprint of the CA's key.
    pub host_key_set: Vec<String>,
    /// `runner::ssh::resolved_target_hash` when it was approved.
    pub resolved_target_hash: String,
    /// The folder's canonical path on the host (the home folder for `host`).
    pub remote_path: String,
    pub tier: Tier,
    /// Change detector only: the folder's inode when it was approved.
    pub remote_inode: Option<u64>,
    /// Change detector only: the folder's birth time in nanoseconds, when the
    /// host can say (a whole second at best).
    pub remote_birth_ns: Option<u64>,
    /// Unix ms.
    pub granted_at: i64,
    /// Unix ms. Moved by [`Store::touch`] each time the approval is used.
    pub last_used_at: i64,
    /// Opt-in per approved host, off by default: agents Waylode starts here
    /// get the Mac's `claude setup-token` token (spec 004 T-54).
    #[serde(default)]
    pub use_mac_signin: bool,
    /// The named sign-in account those agents get while the switch is on;
    /// absent for the unnamed token. Left out of the file when absent, so a
    /// record that uses no named account reads the same as before.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mac_signin_account: Option<String>,
}

/// What the host is, read just now.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Current {
    pub host_key_set: Vec<String>,
    pub resolved_target_hash: String,
    /// What the host says of the approved folder, when it could be asked.
    pub remote: Option<RemoteStat>,
}

/// A folder as the host reports it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemoteStat {
    pub path: String,
    pub inode: u64,
    pub birth_ns: Option<u64>,
}

/// Whether an approval may be used.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Verdict {
    Valid,
    /// Not used for [`APPROVAL_TTL_MS`].
    Expired,
    /// The pinned host keys are not the ones that were approved.
    HostKeyChanged,
    /// The alias resolves to somewhere else than it did.
    TargetChanged,
    /// The folder is not provably the one that was approved: another inode or
    /// birth time, another path, or the host could not be asked.
    Reask,
}

impl Verdict {
    /// Whether the record should be deleted rather than kept for a re-ask.
    pub fn is_gone(self) -> bool {
        matches!(
            self,
            Verdict::Expired | Verdict::HostKeyChanged | Verdict::TargetChanged
        )
    }
}

impl RemoteApproval {
    /// A stable name for the record: one approval per runner, tier and folder.
    pub fn id(&self) -> String {
        record_id(&self.runner_id, self.tier, &self.remote_path)
    }

    /// Everything about the host that is not the folder: expiry, host keys,
    /// target. This is what the host-wide Mac sign-in switch depends on.
    pub fn host_verdict(&self, now_ms: i64, current: &Current) -> Verdict {
        if now_ms.saturating_sub(self.last_used_at) > APPROVAL_TTL_MS {
            return Verdict::Expired;
        }
        if self.host_key_set != current.host_key_set {
            return Verdict::HostKeyChanged;
        }
        if self.resolved_target_hash != current.resolved_target_hash {
            return Verdict::TargetChanged;
        }
        Verdict::Valid
    }

    /// [`Self::host_verdict`], and then the folder: it must be the same path
    /// with the same inode and birth time. A host that could not be asked is
    /// never a match.
    pub fn verdict(&self, now_ms: i64, current: &Current) -> Verdict {
        let host = self.host_verdict(now_ms, current);
        if host != Verdict::Valid {
            return host;
        }
        match &current.remote {
            Some(stat)
                if stat.path == self.remote_path
                    && Some(stat.inode) == self.remote_inode
                    && stat.birth_ns == self.remote_birth_ns =>
            {
                Verdict::Valid
            }
            _ => Verdict::Reask,
        }
    }
}

fn record_id(runner_id: &str, tier: Tier, remote_path: &str) -> String {
    let tier = match tier {
        Tier::Host => "host",
        Tier::Folder => "folder",
    };
    let digest = Sha256::digest(format!("{runner_id}\0{tier}\0{remote_path}").as_bytes());
    digest[..16].iter().map(|b| format!("{b:02x}")).collect()
}

fn is_record_id(text: &str) -> bool {
    text.len() == 32 && text.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

/// A runner id is `r-` and 12 lowercase hex characters.
fn is_runner_id(text: &str) -> bool {
    text.strip_prefix("r-").is_some_and(|rest| {
        rest.len() == 12 && rest.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
    })
}

fn fail(message: impl Into<String>) -> ApprovalError {
    ApprovalError::Refused(message.into())
}

/// What a grant is asked for.
#[derive(Debug, Clone)]
pub struct GrantRequest<'a> {
    pub runner_id: &'a str,
    /// The alias and label, for the dialog only.
    pub display: &'a str,
    pub tier: Tier,
}

/// What a listing found: the records it could read, and what it could not.
#[derive(Debug, Default)]
pub struct Listing {
    pub items: Vec<RemoteApproval>,
    /// Entries that were not readable records (a symlink, a FIFO, an oversized
    /// file, bad JSON). They are left alone and counted, never counted as
    /// approvals.
    pub refused: usize,
    /// More entries than [`MAX_RECORDS`]: this is not the whole store.
    pub truncated: bool,
}

/// Whether any of `records` has the Mac sign-in switch on.
pub fn wants_mac_signin<'a>(records: impl IntoIterator<Item = &'a RemoteApproval>) -> bool {
    records.into_iter().any(|record| record.use_mac_signin)
}

/// The record among `records` (one runner's) that gives Claude agents the Mac's
/// sign-in right now: the switch is on and the host is the approved one. The
/// one owner of that rule; [`Store::mac_signin_active`] and the runners list
/// both ask it.
pub fn mac_signin_holder<'a>(
    records: impl IntoIterator<Item = &'a RemoteApproval>,
    now_ms: i64,
    current: &Current,
) -> Option<&'a RemoteApproval> {
    mac_signin_holders(records, now_ms, current)
        .into_iter()
        .next()
}

/// Every record among `records` (one runner's) that gives Claude agents the
/// Mac's sign-in right now, ordered by id so that the same store always gives
/// the same answer. A host approved at host level and for a folder can have
/// both switched on, each set to its own account; the sign-in accounts these
/// name are the ones the person confirmed for this host.
pub fn mac_signin_holders<'a>(
    records: impl IntoIterator<Item = &'a RemoteApproval>,
    now_ms: i64,
    current: &Current,
) -> Vec<&'a RemoteApproval> {
    let mut holders: Vec<&RemoteApproval> = records
        .into_iter()
        .filter(|record| {
            record.use_mac_signin && record.host_verdict(now_ms, current) == Verdict::Valid
        })
        .collect();
    holders.sort_by_key(|record| record.id());
    holders
}

/// What the native dialog says a Mac sign-in token risks on a host, after the
/// sentence that says which token goes where. One text for turning the switch
/// on and for a start that picks an account the host was not confirmed for.
pub(crate) const MAC_SIGNIN_RISK: &str = "The agent holds it. Claude Code is told to keep it \
     out of the commands the agent runs (one layer, not a guarantee), but any other process \
     running as that user on the host can still read it from the agent's environment, and a \
     compromised host could take a token that lasts a year. On this Mac the token is an \
     app-owned login-Keychain item that only Waylode reads without the Keychain asking you \
     first. Only continue if you trust this host.";

#[cfg(test)]
thread_local! {
    /// How many times this thread has scanned a store, for a test that asserts
    /// one scan serves a whole listing.
    pub(crate) static SCANS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// The records on disk.
pub struct Store {
    root: PathBuf,
}

/// One writer at a time within this process: only the desktop writes.
static WRITE: Mutex<()> = Mutex::new(());

impl Store {
    pub fn at(root: PathBuf) -> Self {
        Self { root }
    }

    /// Beside `runners.json` (the profile directory), or in the platform's
    /// Waylode config directory when there is no registry path.
    pub fn beside(state_path: Option<&Path>) -> Result<Self, ApprovalError> {
        let base = match state_path.and_then(Path::parent) {
            Some(parent) => parent.to_path_buf(),
            None => crate::path_layout::state_dir()
                .ok_or_else(|| fail("Cannot resolve Waylode's profile folder for approvals"))?,
        };
        Ok(Self::at(base.join(STORE_DIR)))
    }

    fn record_path(&self, id: &str) -> PathBuf {
        self.root.join(format!("{id}{RECORD_SUFFIX}"))
    }

    fn ensure_root(&self) -> Result<(), ApprovalError> {
        match fs::symlink_metadata(&self.root) {
            Ok(meta) if meta.file_type().is_symlink() || !meta.is_dir() => {
                return Err(fail("The approvals folder is not a plain folder"))
            }
            Ok(_) => return Ok(()),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(fail(format!("Cannot read the approvals folder: {error}"))),
        }
        fs::create_dir_all(&self.root)
            .map_err(|e| fail(format!("Cannot create the approvals folder: {e}")))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&self.root, fs::Permissions::from_mode(0o700))
                .map_err(|e| fail(format!("Cannot protect the approvals folder: {e}")))?;
        }
        Ok(())
    }

    /// One record. `None` when there is none; an error when what is there is
    /// not a plain, bounded, well-formed record.
    fn read(&self, id: &str) -> Result<Option<RemoteApproval>, ApprovalError> {
        read_record(&self.record_path(id))
    }

    fn write(&self, record: &RemoteApproval) -> Result<(), ApprovalError> {
        self.ensure_root()?;
        let _held = WRITE
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let path = self.record_path(&record.id());
        // A symlink or FIFO already at the name is replaced by rename, never
        // followed: the record is written to a fresh private file first.
        let temporary = self.root.join(format!(
            ".approval-{}-{:016x}",
            std::process::id(),
            rand_suffix()
        ));
        let mut options = OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let mut file = options
            .open(&temporary)
            .map_err(|e| fail(format!("Cannot prepare the approval: {e}")))?;
        let saved = (|| {
            let data = serde_json::to_vec(record).map_err(|e| e.to_string())?;
            file.write_all(&data)
                .and_then(|()| file.sync_all())
                .map_err(|e| e.to_string())?;
            drop(file);
            fs::rename(&temporary, &path).map_err(|e| e.to_string())
        })();
        if let Err(error) = saved {
            let _ = fs::remove_file(&temporary);
            return Err(fail(format!("Cannot save the approval: {error}")));
        }
        Ok(())
    }

    fn remove(&self, id: &str) -> Result<bool, ApprovalError> {
        let _held = WRITE
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        match fs::remove_file(self.record_path(id)) {
            Ok(()) => Ok(true),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
            Err(error) => Err(fail(format!("Cannot remove the approval: {error}"))),
        }
    }

    /// Every readable record, at most [`MAX_RECORDS`].
    pub fn list(&self) -> Result<Listing, ApprovalError> {
        #[cfg(test)]
        SCANS.with(|scans| scans.set(scans.get() + 1));
        let entries = match fs::read_dir(&self.root) {
            Ok(entries) => entries,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                return Ok(Listing::default())
            }
            Err(error) => return Err(fail(format!("Cannot read the approvals folder: {error}"))),
        };
        let mut listing = Listing::default();
        for entry in entries {
            let Ok(entry) = entry else {
                listing.refused += 1;
                continue;
            };
            let name = entry.file_name();
            let Some(name) = name.to_str() else {
                continue;
            };
            let Some(id) = name.strip_suffix(RECORD_SUFFIX) else {
                continue;
            };
            if !is_record_id(id) {
                continue;
            }
            if listing.items.len() + listing.refused >= MAX_RECORDS {
                listing.truncated = true;
                break;
            }
            match read_record(&entry.path()) {
                Ok(Some(record)) if record.id() == id => listing.items.push(record),
                Ok(Some(_)) | Err(_) => listing.refused += 1,
                Ok(None) => {}
            }
        }
        listing.items.sort_by_key(|record| record.id());
        Ok(listing)
    }

    /// The records of one runner.
    pub fn for_runner(&self, runner_id: &str) -> Result<Listing, ApprovalError> {
        let mut listing = self.list()?;
        listing.items.retain(|record| record.runner_id == runner_id);
        Ok(listing)
    }

    /// Deletes the records of `runner_id` that are not valid for the host as it
    /// is now (expired, another host key, another target), and returns what
    /// was deleted. A folder that only needs a re-ask is kept.
    pub fn sweep(
        &self,
        runner_id: &str,
        now_ms: i64,
        current: &Current,
    ) -> Result<Vec<(RemoteApproval, Verdict)>, ApprovalError> {
        let mut gone = Vec::new();
        for record in self.for_runner(runner_id)?.items {
            let verdict = record.host_verdict(now_ms, current);
            if verdict.is_gone() {
                self.remove(&record.id())?;
                gone.push((record, verdict));
            }
        }
        Ok(gone)
    }

    /// Records an approval after the person confirmed it. `confirm` is a native
    /// dialog the webview cannot answer; nothing is written unless it says yes.
    ///
    /// Refused without asking when the grant could not be checked later: no
    /// pinned host key, or a folder the host could not be asked about.
    pub fn grant_confirmed(
        &self,
        request: &GrantRequest<'_>,
        current: &Current,
        now_ms: i64,
        confirm: &dyn Fn(&str, &str) -> bool,
    ) -> Result<RemoteApproval, ApprovalError> {
        if !is_runner_id(request.runner_id) {
            return Err(fail("That is not a runner id"));
        }
        if current.host_key_set.is_empty() || current.host_key_set.len() > MAX_HOST_KEYS {
            return Err(fail(
                "This host has no pinned host key, so an approval could not be checked later. \
                 Pin its host key first.",
            ));
        }
        let Some(stat) = &current.remote else {
            return Err(fail(
                "The host did not say what the folder is, so an approval could not be checked later.",
            ));
        };
        if stat.path.is_empty()
            || stat.path.len() > MAX_PATH_BYTES
            || !stat.path.starts_with('/')
            || stat.path.chars().any(char::is_control)
        {
            return Err(fail("The host named a folder that is not an absolute path"));
        }
        let (title, what) = match request.tier {
            Tier::Host => (
                "Approve this host?",
                "open plain shells on this host".to_string(),
            ),
            Tier::Folder => (
                "Approve this folder on the host?",
                format!(
                    "start agents in {} (inspect, ask and edit modes only)",
                    stat.path
                ),
            ),
        };
        let message = format!(
            "{}\n\nWaylode may {what}.\n\nHost keys it is pinned to:\n{}\n\nNothing on the host is \
             watched or gated by Waylode on this Mac, and anything running as that user on the \
             host can change the folder. The approval ends if the host key or the address \
             changes, or after 90 days without use.",
            request.display,
            current.host_key_set.join("\n")
        );
        if !confirm(title, &message) {
            return Err(ApprovalError::Declined(
                "The host was not approved: the approval was not confirmed".into(),
            ));
        }
        let record = RemoteApproval {
            v: RECORD_VERSION,
            runner_id: request.runner_id.to_owned(),
            host_key_set: current.host_key_set.clone(),
            resolved_target_hash: current.resolved_target_hash.clone(),
            remote_path: stat.path.clone(),
            tier: request.tier,
            remote_inode: Some(stat.inode),
            remote_birth_ns: stat.birth_ns,
            granted_at: now_ms,
            last_used_at: now_ms,
            use_mac_signin: false,
            mac_signin_account: None,
        };
        self.write(&record)?;
        Ok(record)
    }

    /// Takes an approval back. Idempotent; needs no confirmation, because it
    /// only narrows what Waylode may do.
    pub fn revoke(&self, id: &str) -> Result<bool, ApprovalError> {
        if !is_record_id(id) {
            return Err(fail("That is not an approval id"));
        }
        self.remove(id)
    }

    /// Takes back every approval of a runner (it was removed).
    pub fn revoke_runner(&self, runner_id: &str) -> Result<usize, ApprovalError> {
        let mut removed = 0;
        for record in self.for_runner(runner_id)?.items {
            if self.remove(&record.id())? {
                removed += 1;
            }
        }
        Ok(removed)
    }

    /// Notes that the approval was just used, which postpones its expiry.
    pub fn touch(&self, id: &str, now_ms: i64) -> Result<(), ApprovalError> {
        if let Some(mut record) = self.read(id)? {
            record.last_used_at = record.last_used_at.max(now_ms);
            self.write(&record)?;
        }
        Ok(())
    }

    /// Turns "use my Mac's Claude sign-in" on or off for an approved host, and
    /// says which sign-in account (`None`: the unnamed token) it hands over.
    ///
    /// Turning it **on**, or moving it to another account, is a grant (it lets
    /// a credential leave this Mac for that host), so it needs the person's
    /// native confirmation and an approval that is valid right now. Turning it
    /// off asks nothing and forgets the account.
    #[allow(clippy::too_many_arguments)]
    pub fn set_mac_signin_confirmed(
        &self,
        id: &str,
        enabled: bool,
        account: Option<&str>,
        now_ms: i64,
        current: &Current,
        display: &str,
        confirm: &dyn Fn(&str, &str) -> bool,
    ) -> Result<RemoteApproval, ApprovalError> {
        if !is_record_id(id) {
            return Err(fail("That is not an approval id"));
        }
        let Some(mut record) = self.read(id)? else {
            return Err(fail("That host is not approved"));
        };
        if enabled {
            let verdict = record.host_verdict(now_ms, current);
            if verdict != Verdict::Valid {
                return Err(fail(format!(
                    "That approval is no longer valid ({verdict:?}); approve the host again first"
                )));
            }
            let token = super::mac_signin::token_text(account);
            let message = format!(
                "{display}\n\nWaylode will hand {token} to every Claude agent it starts on this \
                 host. Picking another saved account when you start an agent asks you again.\n\n\
                 {MAC_SIGNIN_RISK}"
            );
            if !confirm("Use your Mac's Claude sign-in on this host?", &message) {
                return Err(ApprovalError::Declined(
                    "The Mac sign-in was not turned on: it was not confirmed".into(),
                ));
            }
        }
        record.use_mac_signin = enabled;
        record.mac_signin_account = if enabled {
            account.map(str::to_string)
        } else {
            None
        };
        self.write(&record)?;
        Ok(record)
    }

    /// Whether Claude agents Waylode starts on this host get the Mac's sign-in
    /// right now: some approval of the runner has the switch on and is valid
    /// for the host as it is. Expiry, a changed host key or target and a
    /// revoke all make this false with no flag to clear.
    pub fn mac_signin_active(
        &self,
        runner_id: &str,
        now_ms: i64,
        current: &Current,
    ) -> Result<Option<RemoteApproval>, ApprovalError> {
        let listing = self.for_runner(runner_id)?;
        Ok(mac_signin_holder(&listing.items, now_ms, current).cloned())
    }
}

fn rand_suffix() -> u64 {
    use std::sync::atomic::{AtomicU64, Ordering};
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos() as u64);
    nanos ^ NEXT.fetch_add(1, Ordering::Relaxed).rotate_left(48)
}

/// Reads one record, refusing anything that is not a plain regular file.
fn read_record(path: &Path) -> Result<Option<RemoteApproval>, ApprovalError> {
    match fs::symlink_metadata(path) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(fail(format!("Cannot read an approval: {error}"))),
        Ok(meta) if meta.file_type().is_symlink() || !meta.is_file() => {
            return Err(fail("An approval record is not a regular file"))
        }
        Ok(_) => {}
    }
    let text = bounded_text(path, MAX_RECORD_BYTES)?;
    let record: RemoteApproval =
        serde_json::from_str(&text).map_err(|e| fail(format!("Invalid approval record: {e}")))?;
    if record.v != RECORD_VERSION
        || !is_runner_id(&record.runner_id)
        || record.host_key_set.len() > MAX_HOST_KEYS
        || record.mac_signin_account.as_deref().is_some_and(|name| {
            crate::harness::claude_key::validate_signin_account(name) != Ok(name)
        })
    {
        return Err(fail("Invalid approval record"));
    }
    Ok(Some(record))
}

#[cfg(test)]
#[path = "approval_tests.rs"]
mod tests;
