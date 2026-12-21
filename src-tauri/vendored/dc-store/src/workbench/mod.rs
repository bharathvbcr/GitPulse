//! Profile-scoped work items and durable repository groups. These tables are
//! separate from repository-local execution tasks and never acquire their leases.
//! Every accepted mutation, revision and event commits in one transaction.

mod agent;
mod attention;
mod automation;
mod backups;
mod briefs;
mod compaction;
mod decisions;
mod enhancements;
mod input;
mod items;
mod legacy;
mod notifications;
mod outbox;
mod queue;
mod refine;
mod runs;
mod schema;
mod scope;
mod signals;
mod vacuum;

pub use backups::{
    BackupRetention, DEFAULT_KEPT_BACKUPS, DowngradeRestoreReport, KEEP_BACKUPS_ENV,
    MAX_MOVED_ASIDE, PruneReport, moved_aside_copies,
};
pub use briefs::{AGENT_GUIDANCE, AGENT_GUIDANCE_HEADING};
pub use legacy::Retired;
pub(crate) use legacy::{require_retired as require_legacy_retired, retire as retire_legacy_tasks};
pub use runs::{DEFAULT_ACTIVE_RUNS, MAX_ACTIVE_RUNS_CEILING, RUN_KINDS};
pub use schema::{WORKBENCH_METHOD_SCHEMAS_JSON, workbench_method_schemas};

use crate::Store;
use input::Input;
use rusqlite::{Connection, OptionalExtension, Transaction, TransactionBehavior, params};
use std::collections::HashSet;

const SCHEMA: &str = include_str!("schema.sql");
/// The workbench schema this build reads and writes. A profile at any other
/// version is refused, so every host sharing a profile must be built at the
/// same one; `dcstore --version` reports it so a host can check that before
/// handing a profile to a store it did not build.
pub const WORKBENCH_SCHEMA: i64 = 20;
const MAX_INTEGER: i64 = 9_007_199_254_740_990;
// Reserve envelope/cursor space within a 2 MiB response. The collector stops
// fetching rows at this bound, including for full revision and event documents.
const MAX_PAGE_DOCUMENTS: usize = 2 * 1024 * 1024 - 4096;
/// The repository an item must name as its primary for this store's host to
/// work it. A repository-local store holds one repository's tasks, so "this
/// repo" is a fixed id rather than a lookup by checkout path: a board that syncs
/// items in addresses them to it, and an item whose primary is any other
/// repository is somebody else's work and never offered here.
pub const LOCAL_REPOSITORY_ID: &str = "this-repo";
const LOCAL_REPOSITORY_IDENTITY: &str = "devcouncil:this-repo";
const STATUSES: &[&str] = &["backlog", "ready", "in_progress", "review", "done"];
/// The name the Backlog column had before the Inbox status was merged into it
/// (schema 16). It is still accepted from a caller, as an alias, and is never
/// stored as a task's status or returned as one.
const LEGACY_INBOX: &str = "inbox";

/// Validates a canonical relay account ID: `gh:<1-18 digits>`, `g:<sub>`, or `oidc:<sub>`
/// (1-255 ASCII graphic characters).
fn is_valid_owner_account_id(id: &str) -> bool {
    if let Some(digits) = id.strip_prefix("gh:") {
        return !digits.is_empty()
            && digits.len() <= 18
            && digits.bytes().all(|b| b.is_ascii_digit());
    }
    if let Some(sub) = id.strip_prefix("g:") {
        return !sub.is_empty() && sub.len() <= 255 && sub.bytes().all(|b| b.is_ascii_graphic());
    }
    if let Some(sub) = id.strip_prefix("oidc:") {
        return !sub.is_empty() && sub.len() <= 255 && sub.bytes().all(|b| b.is_ascii_graphic());
    }
    false
}

/// The one place a task status from outside is read, for a save and for a
/// listing alike: the legacy `inbox` is `backlog`, and any other word outside
/// the vocabulary is refused. The alias is the exact lowercase word, with no
/// trimming and no case folding, so nothing else is silently accepted.
fn task_status(raw: &str) -> Result<&'static str> {
    let named = if raw == LEGACY_INBOX { "backlog" } else { raw };
    STATUSES
        .iter()
        .copied()
        .find(|known| *known == named)
        .ok_or_else(|| Error::invalid("unknown task status"))
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CapExceeded {
    pub cap: &'static str,
    pub limit: i64,
    pub current: i64,
}

#[derive(Debug)]
pub struct Error {
    pub code: &'static str,
    pub message: String,
    pub cap: Option<CapExceeded>,
}
type Result<T> = std::result::Result<T, Error>;

impl Error {
    fn invalid(message: impl Into<String>) -> Self {
        Self {
            code: "invalid_input",
            message: message.into(),
            cap: None,
        }
    }
    fn missing() -> Self {
        Self {
            code: "not_found",
            message: "the requested record does not exist".into(),
            cap: None,
        }
    }
    fn cap_exceeded(
        cap: &'static str,
        limit: i64,
        current: i64,
        message: impl Into<String>,
    ) -> Self {
        Self {
            code: "cap_exceeded",
            message: message.into(),
            cap: Some(CapExceeded {
                cap,
                limit,
                current,
            }),
        }
    }
}
impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}: {}", self.code, self.message)
    }
}
impl std::error::Error for Error {}
impl From<rusqlite::Error> for Error {
    fn from(error: rusqlite::Error) -> Self {
        Self {
            code: "store_error",
            message: error.to_string(),
            cap: None,
        }
    }
}

#[derive(Clone, Copy)]
enum Entity {
    Workspace,
    Repository,
    Item,
    Enhancement,
    Automation,
    Run,
    Attention,
    NotificationSettings,
    NotificationDelivery,
    Decision,
    Queue,
    IssueSync,
    Outbox,
}
impl Entity {
    fn table(self) -> &'static str {
        match self {
            Self::Workspace => "work_workspaces",
            Self::Repository => "work_repositories",
            Self::Item => "work_items",
            Self::Enhancement => "work_enhancements",
            Self::Automation => "work_automation",
            Self::Run => "work_runs",
            Self::Attention => "work_attention",
            Self::NotificationSettings => "work_notification_settings",
            Self::NotificationDelivery => "work_notification_deliveries",
            Self::Decision => "work_decisions",
            Self::Queue => "work_queue",
            Self::IssueSync => "work_issue_sync",
            Self::Outbox => "work_outbox",
        }
    }
    fn name(self) -> &'static str {
        match self {
            Self::Workspace => "workspace",
            Self::Repository => "repository",
            Self::Item => "item",
            Self::Enhancement => "enhancement",
            Self::Automation => "automation",
            Self::Run => "run",
            Self::Attention => "attention",
            Self::NotificationSettings => "notification_settings",
            Self::NotificationDelivery => "notification_delivery",
            Self::Decision => "decision",
            Self::Queue => "queue",
            Self::IssueSync => "issue_sync",
            Self::Outbox => "outbox",
        }
    }
    fn live(self) -> &'static str {
        match self {
            Self::Repository
            | Self::Enhancement
            | Self::Automation
            | Self::Run
            | Self::Attention
            | Self::NotificationSettings
            | Self::NotificationDelivery
            | Self::Decision
            | Self::Queue
            | Self::IssueSync
            | Self::Outbox => "1",
            _ => "deleted=0",
        }
    }
}

impl Store {
    /// Brings the workbench profile to this build's schema, taking the online
    /// backup first. The explicit path for the host that owns the profile (the
    /// desktop app, at startup): a read never upgrades, and a handle that
    /// called [`Store::refuse_workbench_upgrades`] refuses this too.
    pub fn upgrade_workbench_profile(&self) -> Result<UpgradeReport> {
        if !self.workbench_upgrades {
            return Err(Error {
                code: "schema_upgrade_required",
                message: "this host does not upgrade a shared workbench profile".into(),
                cap: None,
            });
        }
        ensure_schema(&self.conn, true, self.backup_retention)
    }

    /// Registers [`LOCAL_REPOSITORY_ID`] if the profile does not hold it, so an
    /// item can name it as its primary repository. Idempotent: the request is
    /// receipted, and a repository that already exists answers the same.
    pub fn ensure_local_repository(&self) -> Result<()> {
        match self.workbench_request("repositories.put", &local_repository_request()) {
            Ok(_) => Ok(()),
            Err(error) if error.code == "revision_conflict" => Ok(()),
            Err(error) => Err(error),
        }
    }

    /// Shared CLI/served boundary for the workbench. The Go host supplies a
    /// distinct profile database; no task operation reads or changes repo leases.
    pub fn workbench_request(&self, method: &str, raw: &str) -> Result<String> {
        let input = Input::new(&self.conn, raw)?;
        let writing = matches!(
            method,
            "workspaces.put"
                | "workspaces.delete"
                | "repositories.put"
                | "repositories.relink"
                | "items.put"
                | "items.delete"
                | "items.restore"
                | "agent.propose_item"
                | "agent.update_item"
                | "enhancements.create"
                | "enhancements.complete"
                | "enhancements.accept"
                | "enhancements.dismiss"
                | "enhancements.undo"
                | "enhancements.claim"
                | "enhancements.recover"
                | "enhancements.revise"
                | "automation.put"
                | "automation.prepare"
                | "runs.prepare"
                | "runs.claim"
                | "runs.started"
                | "runs.bind_thread"
                | "runs.protocol"
                | "runs.finish"
                | "runs.reconcile"
                | "runs.cancel"
                | "attention.update"
                | "notifications.settings.put"
                | "notifications.claim"
                | "notifications.finish"
                | "notifications.activate"
                | "notifications.ack"
                | "decisions.create"
                | "decisions.decide"
                | "decisions.claim"
                | "decisions.resolve"
                | "signals.record"
                | "queue.enqueue"
                | "queue.acquire"
                | "queue.member.update"
                | "queue.verify"
                | "queue.sweep"
                | "queue.cancel"
                | "github_sync.link"
                | "github_sync.observe"
                | "github_sync.accept"
                | "github_sync.dismiss"
                | "outbox.enqueue"
                | "outbox.claim"
                | "outbox.sweep_restart"
                | "outbox.mark_unknown"
                | "outbox.preflight"
                | "outbox.complete"
                | "outbox.fail"
                | "outbox.cancel"
                | "store.compact"
                | "store.upgrade"
                | "store.vacuum"
        );
        if !writing
            && !matches!(
                method,
                "workspaces.list"
                    | "workspaces.get"
                    | "repositories.list"
                    | "repositories.get"
                    | "items.list"
                    | "items.get"
                    | "items.brief.get"
                    | "items.readiness"
                    | "events.list"
                    | "items.history"
                    | "enhancements.get"
                    | "enhancements.list"
                    | "automation.get"
                    | "automation.list"
                    | "runs.get"
                    | "runs.list"
                    | "attention.get"
                    | "attention.list"
                    | "notifications.settings.get"
                    | "notifications.delivery.get"
                    | "notifications.pending.list"
                    | "notifications.activations.list"
                    | "decisions.get"
                    | "decisions.list"
                    | "queue.get"
                    | "queue.list"
                    | "github_sync.get"
                    | "github_sync.list"
                    | "outbox.preview"
                    | "outbox.get"
                    | "outbox.list"
            )
        {
            return Err(Error {
                code: "unknown_method",
                message: format!("unknown workbench method {method}"),
                cap: None,
            });
        }
        // Reads never upgrade a profile; a write upgrades it only when this
        // handle may, and only after an online backup.
        //
        // `store.vacuum` is the exception: it rewrites the whole file, so it
        // never runs as part of a migration. An older profile is refused with
        // `schema_upgrade_required` and upgraded (with its backup) by a request
        // that is allowed to, then vacuumed by a later one.
        let may_upgrade = writing && self.workbench_upgrades && method != "store.vacuum";
        let upgraded = ensure_schema(&self.conn, may_upgrade, self.backup_retention)?;
        if method == "store.vacuum" {
            return vacuum::vacuum(&input);
        }
        if method == "store.compact" {
            // Deletes commit before the WAL checkpoint. Inside this request's
            // transaction a checkpoint cannot see those pages, so the receipt
            // would report freelist progress the WAL still holds.
            let now_ms = self.workbench_now_millis()?;
            return compaction::compact(&input, now_ms / 1000);
        }
        let behavior = if writing {
            TransactionBehavior::Immediate
        } else {
            TransactionBehavior::Deferred
        };
        let tx = Transaction::new_unchecked(&self.conn, behavior)?;
        let result = if writing {
            let now_ms = self.workbench_now_millis()?;
            if method == "store.upgrade" {
                // The upgrade already ran, with its backup, above; this
                // reports it. It commits no event, like `store.compact`.
                input.fields(&[])?;
                let prune = prune_json(&self.conn, &upgraded.prune)?;
                self.conn.query_row(
                    "SELECT json_object('ok',json('true'),'item',json_object('id','schema','revision',?1,'from',?2,'to',?1,'upgraded',json(CASE WHEN ?2>0 AND ?2<?1 THEN 'true' ELSE 'false' END),'backup',?3,'pruned_backups',json(?4)))",
                    params![upgraded.to, upgraded.from, upgraded.backup, prune],
                    |r| r.get(0),
                )?
            } else {
                mutate(&input, method, now_ms / 1000, now_ms)?
            }
        } else {
            let now = if matches!(
                method,
                "attention.get"
                    | "attention.list"
                    | "notifications.pending.list"
                    | "decisions.get"
                    | "decisions.list"
                    | "outbox.list"
            ) {
                self.workbench_now_millis()? / 1000
            } else {
                0
            };
            read(&input, method, now)?
        };
        tx.commit()?;
        Ok(result)
    }

    fn workbench_now_millis(&self) -> Result<i64> {
        let invalid = || Error::invalid("clock is outside the workbench timestamp range");
        let now = match &self.now_fn {
            Some(clock) => clock().checked_mul(1000).ok_or_else(invalid)?,
            None => i64::try_from(
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map_err(|_| invalid())?
                    .as_millis(),
            )
            .map_err(|_| invalid())?,
        };
        if !(0..=MAX_INTEGER).contains(&now) {
            return Err(invalid());
        }
        Ok(now)
    }
}

/// Copies the profile to `<profile>.pre-schema-<version>.bak` with SQLite's
/// own `VACUUM INTO` before the first migration step, so an upgrade — which
/// older hosts cannot undo by refusing the profile — can be rolled back by
/// restoring the copy. An in-memory profile has nothing to lose. A backup that
/// cannot be made, or that does not read back, refuses the upgrade; one already
/// made for this version (an earlier, interrupted upgrade) is kept, not
/// overwritten. When this call wrote the backup, older `pre-schema` copies
/// beyond `retention` are removed (see `backups`).
fn backup_before_upgrade(
    conn: &Connection,
    version: i64,
    retention: BackupRetention,
) -> Result<(Option<String>, PruneReport)> {
    let refusal = |backup: &std::path::Path, detail: String| {
        format!(
            "the workbench profile is at schema {version} and cannot be upgraded to {WORKBENCH_SCHEMA} \
             because its backup {} could not be written: {detail}",
            backup.display()
        )
    };
    let Some(backup) = backup_profile(
        conn,
        &format!("pre-schema-{version}"),
        Some(version),
        None,
        refusal,
    )?
    else {
        return Ok((None, PruneReport::default()));
    };
    let pruned = match (backup.created, conn.path()) {
        (true, Some(profile)) => {
            backups::prune(std::path::Path::new(profile), &backup.path, retention)
        }
        _ => PruneReport::default(),
    };
    let mut pruned = pruned;
    pruned.unverified.extend(backup.displaced);
    Ok((Some(backup.path.display().to_string()), pruned))
}

/// `report` as the JSON `store.upgrade` returns, encoded by SQLite so names are
/// escaped exactly as every other reply's text is.
fn prune_json(conn: &Connection, report: &PruneReport) -> Result<String> {
    let array = |items: &[String]| -> Result<String> {
        let mut out = String::from("[");
        for (index, item) in items.iter().enumerate() {
            if index > 0 {
                out.push(',');
            }
            let quoted: String = conn.query_row("SELECT json_quote(?1)", [item], |r| r.get(0))?;
            out.push_str(&quoted);
        }
        out.push(']');
        Ok(out)
    };
    Ok(conn.query_row(
        "SELECT json_object('removed',json(?1),'unverified',json(?2),'errors',json(?3))",
        params![
            array(&report.removed)?,
            array(&report.unverified)?,
            array(&report.errors)?
        ],
        |r| r.get(0),
    )?)
}

thread_local! {
    static BACKUP_WINDOW_HOOK: std::cell::RefCell<Option<std::sync::Arc<dyn Fn() + Send + Sync>>> =
        const { std::cell::RefCell::new(None) };
}

/// Installs a hook that runs on this thread inside [`backup_profile`], after
/// it found no backup and before it writes one: the window two hosts used to
/// race through. Production never installs one. Tests do, because an
/// integration test links this library without `cfg(test)`.
#[doc(hidden)]
pub fn set_backup_window_hook(hook: Option<std::sync::Arc<dyn Fn() + Send + Sync>>) {
    BACKUP_WINDOW_HOOK.with(|slot| *slot.borrow_mut() = hook);
}

fn backup_window() {
    let hook = BACKUP_WINDOW_HOOK.with(|slot| slot.borrow().clone());
    if let Some(hook) = hook {
        hook();
    }
}

/// A backup file, and whether this call is the one that wrote it.
struct Backup {
    path: std::path::PathBuf,
    created: bool,
    /// What was found at the backup name and moved aside, when something was.
    displaced: Option<String>,
}

/// The shared `VACUUM INTO` copy: `<profile>.<stamp>.bak`, written beside the
/// profile, verified readable (and, when `expected_version` is given, at that
/// schema) and only then renamed into place, so no file carries the `.bak` name
/// until it has been read back.
///
/// The exists-check, the copy and the rename share one write lock
/// (`BEGIN IMMEDIATE`), so a second host cannot pass the exists-check beside
/// this one, and a host that waited for the lock finds the copy the first one
/// made instead of replacing it with a copy of a profile that has since moved
/// on. `VACUUM INTO` cannot run on a connection with a transaction open, so
/// the copy is read by a second connection while this one holds the lock; a
/// writer lock lets readers in, in WAL and in rollback-journal mode alike.
/// The lock is released before this returns, because the caller's migration
/// opens its own transactions. `locking_mode=EXCLUSIVE` is not used: with
/// another connection already open it never acquires the file lock.
fn backup_profile(
    conn: &Connection,
    stamp: &str,
    expected_version: Option<i64>,
    must_hold_table: Option<&str>,
    refusal: impl Fn(&std::path::Path, String) -> String,
) -> Result<Option<Backup>> {
    let Some(path) = conn.path().filter(|path| !path.is_empty()) else {
        return Ok(None);
    };
    let backup = std::path::PathBuf::from(format!("{path}.{stamp}.bak"));
    let fail = |detail: String| Error {
        code: "backup_failed",
        message: refusal(&backup, detail),
        cap: None,
    };
    let tx = Transaction::new_unchecked(conn, TransactionBehavior::Immediate)
        .map_err(|error| fail(error.to_string()))?;
    let outcome = write_backup_under_lock(conn, path, &backup, expected_version, must_hold_table)
        .map_err(&fail);
    match outcome {
        Ok(made) => {
            tx.commit().map_err(|error| fail(error.to_string()))?;
            Ok(Some(made))
        }
        Err(mut error) => {
            if let Err(rollback) = tx.rollback() {
                error.message.push_str(&format!(
                    "; rolling back the backup lock also failed: {rollback}"
                ));
            }
            Err(error)
        }
    }
}

/// A file already at the backup name is a backup only if it reads back: it
/// verifies at `expected_version` and holds `must_hold_table` with its rows
/// readable. One that does not (empty, truncated, another schema, no legacy
/// table, or one that no longer matches the profile) is never deleted, because
/// it may be someone's only copy: it is moved to
/// `<name>.invalid-<unix seconds>[-n]`, which no prune rule matches, and a
/// fresh copy is written in its place.
fn existing_backup_verdict(
    backup: &std::path::Path,
    expected_version: Option<i64>,
    must_hold_table: Option<&str>,
) -> std::result::Result<(), String> {
    backups::verify(backup, expected_version)?;
    match must_hold_table {
        Some(table) => backups::verify_holds_table(backup, table),
        None => Ok(()),
    }
}

/// A backup that reads back is still not the backup of this profile when the
/// profile has changed since it was written (a restore followed by new rows, a
/// `pre-tasks-retire` copy older than the rows now in `tasks`). The copy is
/// compared with the profile under the write lock: the rows of
/// `must_hold_table` when there is one, else every table of a versioned
/// `pre-schema` copy. An interrupted upgrade leaves the profile as it was, so
/// its resumption still finds the copy current. A comparison that cannot be
/// made is neither: it is an `Err`, and the file is left where it is, because
/// an always-failing comparison must not spend a moved-aside slot per attempt.
fn backup_is_current(
    conn: &Connection,
    backup: &std::path::Path,
    expected_version: Option<i64>,
    must_hold_table: Option<&str>,
) -> std::result::Result<std::result::Result<(), String>, String> {
    let scope = match (must_hold_table, expected_version) {
        (Some(table), _) => Some(Some(table)),
        (None, Some(_)) => Some(None),
        (None, None) => None,
    };
    let Some(table) = scope else {
        return Ok(Ok(()));
    };
    // A profile another host has already moved past `expected_version` cannot
    // be compared: the copy is that host's pre-upgrade backup, which is what
    // this call would otherwise have kept.
    if let Some(expected) = expected_version
        && current_version(conn).map_err(|error| error.message)? != expected
    {
        return Ok(Ok(()));
    }
    let copy = Connection::open_with_flags(
        backup,
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .map_err(|error| format!("it cannot be compared with the profile: {error}"))?;
    let compare =
        |error: rusqlite::Error| format!("it cannot be compared with the profile: {error}");
    let profile_rows = backups::content_digest(conn, table).map_err(compare)?;
    let copy_rows = backups::content_digest(&copy, table).map_err(compare)?;
    Ok(if profile_rows == copy_rows {
        Ok(())
    } else {
        Err("it is out of date: the profile has changed since it was written".to_string())
    })
}

/// Moves the unusable file at `backup` to a name beside it that is not taken,
/// and returns that name. Refuses when [`backups::MAX_MOVED_ASIDE`] copies are
/// already beside it: nothing is deleted to make room.
fn move_aside(backup: &std::path::Path) -> std::result::Result<std::path::PathBuf, String> {
    let held = backups::moved_aside_from(backup).map_err(|error| {
        format!("the moved-aside copies beside it cannot be counted, so none is added: {error}")
    })?;
    if held.len() >= backups::MAX_MOVED_ASIDE {
        let dir = backup.parent().unwrap_or(std::path::Path::new("."));
        let pattern = format!(
            "{}.invalid-*",
            backup
                .file_name()
                .and_then(|name| name.to_str())
                .unwrap_or("<backup>")
        );
        let listed: Vec<String> = held.iter().map(|path| path.display().to_string()).collect();
        return Err(format!(
            "{} moved-aside copies already sit beside it in {} (the limit is {}): {}; none is \
             deleted automatically, so remove or archive the `{pattern}` files you do not need \
             in that directory, then retry",
            held.len(),
            dir.display(),
            backups::MAX_MOVED_ASIDE,
            listed.join(", ")
        ));
    }
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_secs());
    let mut name = backup.as_os_str().to_owned();
    name.push(format!(".invalid-{stamp}"));
    let base = std::path::PathBuf::from(&name);
    let mut aside = base.clone();
    let mut n = 0u32;
    // The write lock is held, so no other host picks the same name between the
    // check and the rename.
    while std::fs::symlink_metadata(&aside).is_ok() {
        n += 1;
        let mut next = base.as_os_str().to_owned();
        next.push(format!("-{n}"));
        aside = std::path::PathBuf::from(next);
    }
    std::fs::rename(backup, &aside).map_err(|error| error.to_string())?;
    Ok(aside)
}

/// The body of [`backup_profile`], run while the caller holds the write lock.
fn write_backup_under_lock(
    conn: &Connection,
    path: &str,
    backup: &std::path::Path,
    expected_version: Option<i64>,
    must_hold_table: Option<&str>,
) -> std::result::Result<Backup, String> {
    // A legacy table another host already retired is not required of a copy.
    let must_hold_table = match must_hold_table {
        Some(table) if backups::table_present(conn, table).map_err(|e| e.to_string())? => {
            Some(table)
        }
        _ => None,
    };
    let mut displaced = None;
    if std::fs::symlink_metadata(backup).is_ok() {
        let verdict = match existing_backup_verdict(backup, expected_version, must_hold_table) {
            Ok(()) => backup_is_current(conn, backup, expected_version, must_hold_table)
                .map_err(|error| {
                    // Not a verdict on the file: it stays where it is.
                    format!(
                        "the file already at {} could not be compared with the profile and was left in place: {error}",
                        backup.display()
                    )
                })?,
            unusable => unusable,
        };
        match verdict {
            Ok(()) => {
                return Ok(Backup {
                    path: backup.to_path_buf(),
                    created: false,
                    displaced: None,
                });
            }
            Err(reason) => {
                let aside = move_aside(backup).map_err(|error| {
                    format!(
                        "the file already at {} does not read back ({reason}) and could not be moved aside: {error}",
                        backup.display()
                    )
                })?;
                let note = format!(
                    "{}: {reason}; moved aside to {}",
                    backup.display(),
                    aside.display()
                );
                eprintln!("dc-store: workbench backup {note}");
                displaced = Some(note);
            }
        }
    }
    // The old file now lives only under its moved-aside name, so a failure to
    // write the new copy (a full disk, say) must say where it went.
    let mut made =
        write_fresh_copy(path, backup, expected_version, must_hold_table).map_err(|detail| {
            match &displaced {
                Some(note) => format!("{detail}; the earlier backup was moved aside: {note}"),
                None => detail,
            }
        })?;
    made.displaced = displaced;
    Ok(made)
}

/// Writes `backup` as a verified copy of the profile: `VACUUM INTO` a
/// `.partial`, read it back, then rename it into place.
fn write_fresh_copy(
    path: &str,
    backup: &std::path::Path,
    expected_version: Option<i64>,
    must_hold_table: Option<&str>,
) -> std::result::Result<Backup, String> {
    backup_window();
    let partial = backup.with_extension("bak.partial");
    let _ = std::fs::remove_file(&partial);
    let target = partial
        .to_str()
        .ok_or_else(|| "the path is not UTF-8".to_string())?;
    // A copy that did not complete is removed at once: left behind it would be
    // a second profile-sized file on a disk that was already short of space.
    let discard = |detail: String| {
        let _ = std::fs::remove_file(&partial);
        detail
    };
    // Read-only: a profile that vanished must fail the copy, not be created
    // empty and copied. `VACUUM INTO` only reads the source.
    let reader = Connection::open_with_flags(
        path,
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .map_err(|error| discard(error.to_string()))?;
    reader
        .busy_timeout(crate::BUSY_TIMEOUT)
        .map_err(|error| discard(error.to_string()))?;
    reader
        .execute("VACUUM INTO ?1", [target])
        .map_err(|error| discard(error.to_string()))?;
    backups::set_private_file_permissions(&partial)
        .map_err(|error| discard(format!("could not set 0600 permissions on backup: {error}")))?;
    existing_backup_verdict(&partial, expected_version, must_hold_table)
        .map_err(|reason| discard(format!("the copy it wrote does not read back: {reason}")))?;
    std::fs::rename(&partial, backup).map_err(|error| discard(error.to_string()))?;
    let _ = backups::set_private_file_permissions(backup);
    Ok(Backup {
        path: backup.to_path_buf(),
        created: true,
        displaced: None,
    })
}

/// Inspects `profile` read-only and, when its workbench `work_meta` schema
/// version exceeds [`WORKBENCH_SCHEMA`], archives the newer database file with
/// a timestamped suffix and restores the highest compatible verified
/// `<profile>.pre-schema-<v>.bak` snapshot (`1 <= v <= WORKBENCH_SCHEMA`)
/// automatically.
///
/// Returns `Ok(None)` without modifying `profile` when the file does not exist,
/// is not a workbench database, is already at or below [`WORKBENCH_SCHEMA`], or
/// has no compatible verified snapshot beside it.
pub fn restore_downgrade_snapshot_if_newer(
    profile: &std::path::Path,
) -> std::result::Result<Option<DowngradeRestoreReport>, String> {
    restore_downgrade_snapshot_in_range(profile, 1, WORKBENCH_SCHEMA)
}

/// Same as [`restore_downgrade_snapshot_if_newer`], restricted to a verified
/// snapshot matching [`WORKBENCH_SCHEMA`] exactly so [`Store::open`] can open
/// the restored database immediately for both reads and writes without
/// requiring a follow-up upgrade step.
pub(crate) fn restore_exact_downgrade_snapshot_if_newer(
    profile: &std::path::Path,
) -> std::result::Result<Option<DowngradeRestoreReport>, String> {
    restore_downgrade_snapshot_in_range(profile, WORKBENCH_SCHEMA, WORKBENCH_SCHEMA)
}

fn restore_downgrade_snapshot_in_range(
    profile: &std::path::Path,
    min_compatible_version: i64,
    max_compatible_version: i64,
) -> std::result::Result<Option<DowngradeRestoreReport>, String> {
    if !profile.is_file() {
        return Ok(None);
    }
    let found_version = {
        let Ok(conn) = Connection::open_with_flags(
            profile,
            rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX,
        ) else {
            return Ok(None);
        };
        let _ = conn.busy_timeout(crate::BUSY_TIMEOUT);
        match work_meta_version(&conn) {
            Ok(Some(v)) => v,
            _ => return Ok(None),
        }
    };
    if found_version <= max_compatible_version {
        return Ok(None);
    }
    backups::restore_downgrade_snapshot(
        profile,
        found_version,
        min_compatible_version,
        max_compatible_version,
    )
}

fn local_repository_request() -> String {
    format!(
        r#"{{"request_id":"local-repository","id":"{LOCAL_REPOSITORY_ID}","expected_revision":0,"name":"this repository","identity_key":"{LOCAL_REPOSITORY_IDENTITY}"}}"#
    )
}

/// What [`Store::upgrade_workbench_profile`] did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UpgradeReport {
    /// The schema the profile was at; 0 when this call created it.
    pub from: i64,
    pub to: i64,
    /// The online backup taken before the first step, when there was one.
    pub backup: Option<String>,
    /// Older `pre-schema` backups removed once that backup was verified.
    pub prune: PruneReport,
}

/// The profile's schema version; `None` when the database has no workbench
/// schema at all (a zero-byte file, an empty database, or one holding only
/// other components' tables). `work_meta` is the workbench's own marker:
/// every store handle also creates its non-workbench tables on open, so
/// "no tables" is not a usable test for a fresh profile.
fn work_meta_version(conn: &Connection) -> Result<Option<i64>> {
    let exists: bool = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='work_meta')",
        [],
        |r| r.get(0),
    )?;
    if !exists {
        return Ok(None);
    }
    Ok(Some(current_version(conn)?))
}

fn current_version(conn: &Connection) -> Result<i64> {
    Ok(conn.query_row("SELECT version FROM work_meta WHERE id=1", [], |r| r.get(0))?)
}

/// Builds a profile that does not exist yet and migrates it to
/// [`WORKBENCH_SCHEMA`]. When `own_transaction` is set, that work is one
/// immediate transaction: a second creator waits on the busy timeout, then
/// finds the finished schema and creates nothing. When it is not, the caller
/// already holds the transaction and this function does not commit, so a
/// later refusal rolls the new profile back with everything else.
/// Returns whether this call created it.
fn create_profile(conn: &Connection, own_transaction: bool) -> Result<bool> {
    let build = |conn: &Connection| -> Result<bool> {
        if work_meta_version(conn)?.is_some() {
            return Ok(false);
        }
        conn.execute_batch(SCHEMA)?;
        let mut version = current_version(conn)?;
        while version < WORKBENCH_SCHEMA {
            migrate_step(conn, version)?;
            version = current_version(conn)?;
        }
        Ok(true)
    };
    if !own_transaction {
        return build(conn);
    }
    let tx = Transaction::new_unchecked(conn, TransactionBehavior::Immediate)?;
    let created = build(conn)?;
    tx.commit()?;
    Ok(created)
}

/// One schema step, `from` to `from + 1`. Runs inside the caller's transaction.
fn migrate_step(conn: &Connection, from: i64) -> Result<()> {
    match from {
        1 => conn.execute_batch(include_str!("enhancements.sql"))?,
        2 => {
            conn.execute("UPDATE work_meta SET version=3 WHERE id=1", [])?;
        }
        3 => conn.execute_batch(include_str!("automation.sql"))?,
        4 => conn.execute_batch(include_str!("runs.sql"))?,
        5 => conn.execute_batch(include_str!("attention.sql"))?,
        6 => conn.execute_batch(include_str!("notifications.sql"))?,
        7 => conn.execute_batch(include_str!("decisions.sql"))?,
        8 => {
            // New run kinds and claim/protocol invariants require every host to
            // understand this contract before it may open the profile.
            conn.execute("UPDATE work_meta SET version=9 WHERE id=1", [])?;
        }
        9 => {
            // Native process identity now precedes provider initialization;
            // failed initialization has no fabricated thread or configuration.
            conn.execute("UPDATE work_meta SET version=10 WHERE id=1", [])?;
        }
        10 => {
            // Archive, completion time, checklists and task links. A host that
            // builds a task body without them would unarchive and unlink every
            // task it saves, so older hosts must refuse this profile.
            conn.execute_batch(include_str!("items.sql"))?;
        }
        11 => {
            // Refinement proposals: enhancement bodies gain `kind`, and the
            // lock vocabulary gains `acceptance_criteria`. No table changes. A
            // host that does not know them would complete a refinement as a
            // title/description proposal or ignore a criteria lock, so older
            // hosts must refuse this profile.
            conn.execute("UPDATE work_meta SET version=12 WHERE id=1", [])?;
        }
        12 => {
            // A request's receipt keeps its sequence instead of a copy of the
            // response, and a retry rebuilds the response from the event. A
            // schema 12 host would replay that short receipt verbatim as the
            // response, so older hosts must refuse this profile. Receipts
            // already stored in full keep replaying as written.
            conn.execute("UPDATE work_meta SET version=13 WHERE id=1", [])?;
        }
        13 => {
            // Items gain a validated `scope` (planned files, forbidden changes,
            // allowed commands, expected tests, requirement links): the gate's
            // one definition of a task's authority. No table changes. A host
            // that builds an item body without it would erase the scope of
            // every task it saves, so older hosts must refuse this profile.
            conn.execute("UPDATE work_meta SET version=14 WHERE id=1", [])?;
        }
        14 => {
            // CI results arrive as `signals.record` attention rows of kind
            // `run_ci_passed`, `run_ci_failed` and `run_ci_cancelled`, each with
            // a `body.signal` object, and the attention query judges a signal
            // row by its branch key rather than by revision. No table changes. A
            // host that does not know those kinds would refuse the whole
            // attention page on the first one, and an older store would stale
            // a signal row by revision comparison, so older hosts must refuse
            // this profile.
            conn.execute("UPDATE work_meta SET version=15 WHERE id=1", [])?;
        }
        15 => {
            // The Inbox status is merged into Backlog: no task is stored as
            // `inbox` any more, and every stored copy of one is rewritten
            // (`status_merge.sql`). No table changes. A schema 15 host would
            // keep offering an Inbox column, empty now that its tasks moved to
            // Backlog, and would save `inbox` into the profile, which this
            // build refuses to read as a status. Older hosts must refuse this
            // profile.
            conn.execute_batch(include_str!("status_merge.sql"))?;
        }
        16 => {
            // Cross-repository execution queue (`work_queue`, `work_queue_members`),
            // two-way GitHub issue sync (`work_issue_sync`), and opt-in confirmed
            // durable outbox (`work_outbox`). Older hosts do not know these
            // tables or their invariants and must refuse this profile.
            conn.execute_batch(include_str!("queue_outbox.sql"))?;
        }
        17 => {
            // Structured assignee identity: items gain optional `owner_account_id`
            // (`gh:<digits>`, `g:<sub>`, or `oidc:<sub>`) alongside plain-text `owner`.
            // No table changes; existing items without `owner_account_id` remain
            // readable and editable. Older hosts that rewrite item bodies without
            // preserving `owner_account_id` must refuse this profile.
            conn.execute("UPDATE work_meta SET version=18 WHERE id=1", [])?;
        }
        18 => {
            // Dedicated store-native agent workbench RPCs (`agent.propose_item`,
            // `agent.update_item`) enforcing field bounds, per-task budgets,
            // per-repository caps, replay detection, and agent log-region
            // appends atomically. No table changes; older hosts do not know
            // these event kinds and must refuse this profile.
            conn.execute("UPDATE work_meta SET version=19 WHERE id=1", [])?;
        }
        19 => {
            // Task symbol scopes: `scope.planned_symbols` in item bodies, read
            // with `planned_symbols_json` from `task_scope_appends`. No
            // workbench table changes; a schema 19 host rejects
            // `planned_symbols` as `invalid_scope` and drops symbol scopes on
            // read, so it must refuse this profile.
            conn.execute("UPDATE work_meta SET version=20 WHERE id=1", [])?;
        }
        other => {
            return Err(Error {
                code: "schema_unsupported",
                message: format!("workbench schema {other} is not supported"),
                cap: None,
            });
        }
    }
    let after = current_version(conn)?;
    if after != from + 1 {
        return Err(Error {
            code: "store_error",
            message: format!("workbench schema step {from} left the profile at {after}"),
            cap: None,
        });
    }
    Ok(())
}

fn ensure_schema(
    conn: &Connection,
    may_upgrade: bool,
    retention: BackupRetention,
) -> Result<UpgradeReport> {
    ensure_schema_in(conn, may_upgrade, true, retention)
}

/// The same steps as [`ensure_schema`], run inside the caller's transaction.
/// `PRAGMA foreign_keys` and `VACUUM INTO` are illegal inside a transaction,
/// so the caller does both before `BEGIN`. Migrate steps and a profile this
/// call creates are not committed here.
fn ensure_schema_within(conn: &Connection, may_upgrade: bool) -> Result<UpgradeReport> {
    // No backup is taken here (the caller took it before BEGIN), so there is
    // nothing for a retention to prune.
    ensure_schema_in(conn, may_upgrade, false, BackupRetention::KeepAll)
}

fn ensure_schema_in(
    conn: &Connection,
    may_upgrade: bool,
    own_transaction: bool,
    retention: BackupRetention,
) -> Result<UpgradeReport> {
    let mut report = UpgradeReport {
        from: 0,
        to: WORKBENCH_SCHEMA,
        backup: None,
        prune: PruneReport::default(),
    };
    if own_transaction {
        conn.pragma_update(None, "foreign_keys", true)?;
    }
    let foreign_keys: bool = conn.pragma_query_value(None, "foreign_keys", |r| r.get(0))?;
    if !foreign_keys {
        return Err(Error {
            code: "store_error",
            message: "foreign key enforcement is unavailable".into(),
            cap: None,
        });
    }
    // A profile this call creates holds nothing to protect and has nothing to
    // refuse: it is built and brought to the current schema whoever asked.
    // With its own transaction, no other handle can observe a half-migrated
    // profile and mistake it for a stale one. Inside the caller's transaction
    // the same steps roll back with that transaction.
    let created = if work_meta_version(conn)?.is_none() {
        create_profile(conn, own_transaction)?
    } else {
        false
    };
    let mut version = work_meta_version(conn)?.ok_or_else(|| Error {
        code: "store_error",
        message: "the workbench profile has no schema version".into(),
        cap: None,
    })?;
    if !created {
        report.from = version;
    }
    if version < WORKBENCH_SCHEMA && !created {
        if !may_upgrade {
            return Err(Error {
                code: "schema_upgrade_required",
                message: format!(
                    "workbench schema {version} must be upgraded to {WORKBENCH_SCHEMA} before this request, \
                     and this host does not upgrade a shared profile; open the desktop app once to upgrade it"
                ),
                cap: None,
            });
        }
        // VACUUM INTO cannot run inside a transaction. A caller that already
        // holds one took the backup before BEGIN.
        if own_transaction {
            (report.backup, report.prune) = backup_before_upgrade(conn, version, retention)?;
        }
    }
    // An existing profile moves one step per transaction when this call owns
    // them, re-reading the version under the write lock so a concurrent
    // upgrader's step is not repeated. Inside the caller's transaction the
    // steps share it and commit only when that caller commits.
    while version < WORKBENCH_SCHEMA {
        if own_transaction {
            let tx = Transaction::new_unchecked(conn, TransactionBehavior::Immediate)?;
            version = current_version(conn)?;
            if version < WORKBENCH_SCHEMA {
                migrate_step(conn, version)?;
                version = current_version(conn)?;
            }
            tx.commit()?;
        } else {
            migrate_step(conn, version)?;
            version = current_version(conn)?;
        }
    }
    if version != WORKBENCH_SCHEMA {
        return Err(Error {
            code: "schema_unsupported",
            message: format!("workbench schema {version} is not supported"),
            cap: None,
        });
    }
    ensure_index(conn, MEMBER_INDEX, MEMBER_INDEX_SQL, own_transaction)?;
    Ok(report)
}

/// Lets a workspace's membership join check `deleted` and read `position`
/// without loading each member's whole task row. A query aid, not a contract,
/// so it is not a schema version: a host that does not know it is unaffected.
const MEMBER_INDEX: &str = "work_items_member";
const MEMBER_INDEX_SQL: &str =
    "CREATE INDEX IF NOT EXISTS work_items_member ON work_items(id,deleted,position)";

/// Creates `name` when missing. Looked up first so opening an indexed profile
/// takes no write lock; created under an immediate transaction otherwise.
fn ensure_index(conn: &Connection, name: &str, create: &str, own_transaction: bool) -> Result<()> {
    let present = || -> Result<bool> {
        Ok(conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='index' AND name=?1)",
            [name],
            |r| r.get(0),
        )?)
    };
    if present()? {
        return Ok(());
    }
    if !own_transaction {
        conn.execute_batch(create)?;
        return Ok(());
    }
    let tx = Transaction::new_unchecked(conn, TransactionBehavior::Immediate)?;
    if !present()? {
        conn.execute_batch(create)?;
    }
    tx.commit()?;
    Ok(())
}

fn mutate(input: &Input<'_>, method: &str, now: i64, now_ms: i64) -> Result<String> {
    let request = input.id("request_id")?;
    let normalized = input.normalized()?;
    let prior: Option<(String, String, String)> = input
        .conn
        .query_row(
            "SELECT method,input,response FROM work_requests WHERE id=?1",
            [&request],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional()?;
    if let Some((old_method, old_input, response)) = prior {
        if old_method != method || old_input != normalized {
            return Err(Error {
                code: "idempotency_conflict",
                message: "request_id was already used for a different request".into(),
                cap: None,
            });
        }
        // A mutation receipt can be replayed; permission to create an external
        // process cannot. Inspect runs.get after an uncertain claim response.
        if matches!(
            method,
            "runs.claim" | "notifications.claim" | "decisions.claim"
        ) {
            return Err(Error {
                code: "claim_consumed",
                message: "this launch claim was already consumed; inspect the run instead of spawning again".into(),
                cap: None,
            });
        }
        return replay_response(input.conn, &response);
    }
    if method == "agent.propose_item" || method == "agent.update_item" {
        let response = if method == "agent.propose_item" {
            agent::propose_item(input, now)?
        } else {
            agent::update_item(input, now)?
        };
        input.conn.execute(
            "INSERT INTO work_requests(id,method,input,response,sequence) VALUES(?1,?2,?3,?4,json_extract(?4,'$.sequence'))",
            params![request, method, normalized, receipt_response(input.conn, &response)?],
        )?;
        return Ok(response);
    }
    if method == "signals.record" {
        // A signal has no record of its own to revise: it is create-only, and
        // its idempotency is its key, not an expected revision. The reply is
        // kept verbatim because a repeat with a new request_id answers
        // `recorded: false`, which the event alone cannot rebuild.
        let response = signals::record(input, now)?;
        input.conn.execute(
            "INSERT INTO work_requests(id,method,input,response,sequence) VALUES(?1,?2,?3,?4,json_extract(?4,'$.sequence'))",
            params![request, method, normalized, response],
        )?;
        return Ok(response);
    }
    let id = input.id("id")?;
    let expected = input.integer("expected_revision", None, MAX_INTEGER)?;
    // A restore is checked against the deleted row's revision, which is the
    // one the caller read from history; every other write against the live row.
    let live = if method == "items.restore" {
        items::refuse_live_restore(input.conn, &id)?;
        "deleted=1"
    } else {
        ""
    };
    let entity = match method {
        "workspaces.put" | "workspaces.delete" => Entity::Workspace,
        "repositories.put" | "repositories.relink" => Entity::Repository,
        "automation.put" => Entity::Automation,
        "attention.update" => Entity::Attention,
        "notifications.settings.put" => Entity::NotificationSettings,
        "decisions.create" | "decisions.decide" | "decisions.claim" | "decisions.resolve" => {
            Entity::Decision
        }
        "notifications.claim"
        | "notifications.finish"
        | "notifications.activate"
        | "notifications.ack" => Entity::NotificationDelivery,
        "runs.prepare" | "runs.claim" | "runs.started" | "runs.bind_thread" | "runs.protocol"
        | "runs.finish" | "runs.reconcile" | "runs.cancel" => Entity::Run,
        "queue.enqueue"
        | "queue.acquire"
        | "queue.member.update"
        | "queue.verify"
        | "queue.sweep"
        | "queue.cancel" => Entity::Queue,
        "github_sync.link"
        | "github_sync.observe"
        | "github_sync.accept"
        | "github_sync.dismiss" => Entity::IssueSync,
        "outbox.enqueue"
        | "outbox.claim"
        | "outbox.sweep_restart"
        | "outbox.mark_unknown"
        | "outbox.preflight"
        | "outbox.complete"
        | "outbox.fail"
        | "outbox.cancel" => Entity::Outbox,
        "enhancements.create"
        | "enhancements.complete"
        | "enhancements.accept"
        | "enhancements.dismiss"
        | "enhancements.undo"
        | "enhancements.claim"
        | "enhancements.recover"
        | "enhancements.revise"
        | "automation.prepare" => Entity::Enhancement,
        _ => Entity::Item,
    };
    let current: Option<i64> = input
        .conn
        .query_row(
            &format!(
                "SELECT revision FROM {} WHERE id=?1 AND {}",
                entity.table(),
                if live.is_empty() { entity.live() } else { live }
            ),
            [&id],
            |r| r.get(0),
        )
        .optional()?;
    if current.unwrap_or(0) != expected {
        return Err(Error {
            code: "revision_conflict",
            message: format!(
                "expected revision {expected}; current revision is {}",
                current.unwrap_or(0)
            ),
            cap: None,
        });
    }
    let revision = expected + 1;
    let affected = match method {
        method if matches!(entity, Entity::Decision) => {
            decisions::mutate(input, method, &id, revision, now)?;
            Affected::none()
        }
        "notifications.settings.put" => {
            notifications::settings(input, &id, revision, now)?;
            Affected::none()
        }
        method if matches!(entity, Entity::NotificationDelivery) => {
            notifications::mutate(input, method, &id, revision, now)?;
            Affected::none()
        }
        "attention.update" => {
            attention::update(input, &id, revision, now)?;
            Affected::none()
        }
        "workspaces.put" => {
            put_workspace(input, &id, revision, now)?;
            Affected::none()
        }
        "repositories.put" => {
            put_repository(input, &id, revision, now)?;
            Affected::none()
        }
        "repositories.relink" => {
            if current.is_none() {
                return Err(Error::missing());
            }
            relink_repository(input, &id, revision, now)?;
            Affected::none()
        }
        "items.put" => {
            put_item(input, &id, revision, now, now_ms)?;
            Affected::none()
        }
        "items.restore" => {
            items::restore(input, &id, revision, now)?;
            Affected::none()
        }
        "automation.put" => {
            automation::put(input, &id, revision, now)?;
            Affected::none()
        }
        "automation.prepare" => {
            automation::prepare(input, &id, revision, now, now_ms)?;
            Affected::none()
        }
        method if matches!(entity, Entity::Enhancement) => {
            enhancements::mutate(input, method, &id, revision, now)?;
            Affected::none()
        }
        method if matches!(entity, Entity::Run) => {
            runs::mutate(input, method, &id, revision, now)?;
            Affected::none()
        }
        method if matches!(entity, Entity::Queue) => {
            queue::mutate(input, method, &id, revision, now)?;
            Affected::none()
        }
        method if matches!(entity, Entity::IssueSync | Entity::Outbox) => {
            outbox::mutate(input, entity, method, &id, revision, now)?;
            Affected::none()
        }
        _ => {
            input.fields(&["request_id", "id", "expected_revision", "even_if_running"])?;
            if current.is_none() {
                return Err(Error::missing());
            }
            // Every entry point to a task delete — the board's raw delete, an
            // agent's tool, a merge — meets the same refusal here, in the
            // transaction that deletes, rather than each host checking first
            // and racing a run that prepares in between.
            if matches!(entity, Entity::Item) && !input.boolean("even_if_running", false)? {
                refuse_live_runs(input, &id, now)?;
            }
            delete(input, entity, &id, revision, now)?
        }
    };
    let response = record_change(input.conn, entity, &id, revision, method, now, &affected)?;
    let response = if method == "items.put" {
        automation::receipt(input.conn, &response, &id, &request)?
    } else {
        response
    };
    input.conn.execute(
        "INSERT INTO work_requests(id,method,input,response,sequence) VALUES(?1,?2,?3,?4,json_extract(?4,'$.sequence'))",
        params![request, method, normalized, receipt_response(input.conn, &response)?],
    )?;
    Ok(response)
}

/// What a request's receipt keeps of its response. The response is the event's
/// payload (the record's body) plus `ok` and `sequence`, and the event is kept
/// at least as long as any receipt pointing at it, so the receipt keeps only
/// the sequence and the one field that is not in the event: the body is stored
/// once there, not a second time here. [`replay_response`] puts it back.
fn receipt_response(conn: &Connection, response: &str) -> Result<String> {
    Ok(conn.query_row(
        "SELECT json_object('ok',json('true'),'sequence',json_extract(?1,'$.sequence'),'replay','event','automatic_enhancement_queued',json_extract(?1,'$.automatic_enhancement_queued'))",
        [response],
        |r| r.get(0),
    )?)
}

/// The response a receipt stands for: the stored one as written by an earlier
/// build, or one rebuilt from the event it names. A rebuild whose event is gone
/// fails loudly rather than answering a retry with something else.
fn replay_response(conn: &Connection, stored: &str) -> Result<String> {
    let marked: bool = conn.query_row(
        "SELECT coalesce(json_extract(?1,'$.replay')='event',0)",
        [stored],
        |r| r.get(0),
    )?;
    if !marked {
        return Ok(stored.to_string());
    }
    conn.query_row(
        "SELECT CASE WHEN json_extract(?1,'$.automatic_enhancement_queued') IS NULL THEN base ELSE json_set(base,'$.automatic_enhancement_queued',json(CASE WHEN json_extract(?1,'$.automatic_enhancement_queued') THEN 'true' ELSE 'false' END)) END FROM (SELECT json_set(e.payload,'$.ok',json('true'),'$.sequence',e.sequence) AS base FROM work_events e WHERE e.sequence=json_extract(?1,'$.sequence'))",
        [stored],
        |r| r.get(0),
    )
    .optional()?
    .ok_or_else(|| Error {
        code: "receipt_unreadable",
        message: "the event this request's receipt names is gone; the original response cannot be replayed".into(),
        cap: None,
    })
}

/// Refuses to delete a task a run may still be working on: one that is
/// starting, running or unresolved, or prepared and not yet expired.
fn refuse_live_runs(input: &Input<'_>, id: &str, now: i64) -> Result<()> {
    let (live, first): (i64, Option<String>) = input.conn.query_row(
        "SELECT count(*), min(id) FROM work_runs
         WHERE task_id=?1 AND (state IN ('starting','running','unresolved') OR (state='prepared' AND expires_at>?2))",
        params![id, now],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
    if live > 0 {
        return Err(Error {
            code: "task_in_use",
            message: format!(
                "task {id} has {live} run(s) that may still be working on it (for example {}); pass even_if_running to delete it anyway",
                first.unwrap_or_default()
            ),
            cap: None,
        });
    }
    Ok(())
}

fn record_change(
    conn: &Connection,
    entity: Entity,
    id: &str,
    revision: i64,
    method: &str,
    now: i64,
    affected: &Affected,
) -> Result<String> {
    let body: String = if matches!(entity, Entity::Attention) {
        attention::body(conn, id, now)?
    } else if matches!(entity, Entity::Decision) {
        decisions::projection(conn, id, now)?
    } else {
        conn.query_row(
            &format!("SELECT body FROM {} WHERE id=?1", entity.table()),
            [&id],
            |r| r.get(0),
        )?
    };
    conn.execute(
        "INSERT INTO work_revisions(entity_type,entity_id,revision,body) VALUES(?1,?2,?3,?4)",
        params![entity.name(), id, revision, body],
    )?;
    let payload:String=conn.query_row("SELECT json_object('item',json(?1),'affected_item_ids',json(?2),'affected_item_count',?3,'affected_item_ids_truncated',json(CASE WHEN ?3>200 THEN 'true' ELSE 'false' END))",params![body,affected.ids,affected.total],|r|r.get(0))?;
    conn.execute(
        "INSERT INTO work_events(kind,entity_id,revision,at,payload) VALUES(?1,?2,?3,?4,?5)",
        params![method, id, revision, now, payload],
    )?;
    let sequence = conn.last_insert_rowid();
    attention::record_event(conn, method, &body, sequence, now)?;
    let response: String = conn.query_row(
        "SELECT json_set(?1,'$.ok',json('true'),'$.sequence',?2)",
        params![payload, sequence],
        |r| r.get(0),
    )?;
    Ok(response)
}

fn repository_ids(input: &Input<'_>, required: bool) -> Result<Vec<String>> {
    let ids = input.strings(
        "repository_ids",
        if required { 64 } else { 10_000 },
        128,
        required,
    )?;
    if required && ids.is_empty() {
        return Err(Error::invalid(
            "a saved task requires at least one repository",
        ));
    }
    let mut seen = HashSet::new();
    for id in &ids {
        if !seen.insert(id) {
            return Err(Error::invalid("repository_ids contains duplicates"));
        }
        let exists: bool = input.conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM work_repositories WHERE id=?1)",
            [id],
            |r| r.get(0),
        )?;
        if !exists {
            return Err(Error::invalid("a linked repository is not registered"));
        }
    }
    Ok(ids)
}

fn put_workspace(input: &Input<'_>, id: &str, revision: i64, now: i64) -> Result<()> {
    input.fields(&[
        "request_id",
        "id",
        "expected_revision",
        "name",
        "description",
        "icon",
        "color",
        "position",
        "archived",
        "pinned",
        "repository_ids",
    ])?;
    let name = input.header_required_text("name", 300)?;
    let description = input.text("description", 16_384)?.unwrap_or_default();
    let icon = input.text("icon", 64)?.unwrap_or_default();
    let color = input.text("color", 64)?.unwrap_or_default();
    let position = input.integer("position", Some(0), MAX_INTEGER)?;
    let archived = input.boolean("archived", false)?;
    let pinned = input.boolean("pinned", false)?;
    let ids = repository_ids(input, false)?;
    let body:String=input.conn.query_row(
        "SELECT json_object('id',?1,'revision',?2,'name',?3,'description',?4,'icon',?5,'color',?6,'position',?7,'archived',json(CASE WHEN ?8 THEN 'true' ELSE 'false' END),'pinned',json(CASE WHEN ?9 THEN 'true' ELSE 'false' END),'repository_ids',json(coalesce(json_extract(?10,'$.repository_ids'),'[]')),'updated_at',?11)",
        params![id,revision,name,description,icon,color,position,archived,pinned,input.raw,now],|r|r.get(0))?;
    put_body(input.conn, Entity::Workspace, id, revision, &body)?;
    replace_links(
        input.conn,
        "work_workspace_repositories",
        "workspace_id",
        id,
        &ids,
    )?;
    Ok(())
}

fn put_repository(input: &Input<'_>, id: &str, revision: i64, now: i64) -> Result<()> {
    input.fields(&[
        "request_id",
        "id",
        "expected_revision",
        "name",
        "identity_key",
        "remote_url",
    ])?;
    let name = input.header_required_text("name", 300)?;
    let identity = input.required_text("identity_key", 4096)?;
    let remote = input.text("remote_url", 4096)?;
    let old: Option<String> = input
        .conn
        .query_row(
            "SELECT identity_key FROM work_repositories WHERE id=?1",
            [id],
            |r| r.get(0),
        )
        .optional()?;
    if old.as_ref().is_some_and(|old| old != &identity) {
        return Err(Error::invalid(
            "repository identity is immutable; relink its checkout instead",
        ));
    }
    let duplicate: bool = input.conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM work_repositories WHERE identity_key=?1 AND id<>?2)",
        params![identity, id],
        |r| r.get(0),
    )?;
    if duplicate {
        return Err(Error::invalid("repository identity is already registered"));
    }
    let body:String=input.conn.query_row("SELECT json_object('id',?1,'revision',?2,'name',?3,'identity_key',?4,'remote_url',?5,'updated_at',?6)",params![id,revision,name,identity,remote,now],|r|r.get(0))?;
    put_body(input.conn, Entity::Repository, id, revision, &body)
}

/// Point a registered repository at the checkout it now lives in.
///
/// The repository keeps its id, so every task link, workspace membership, run
/// and revision stays attached; only `identity_key` (and optionally the display
/// name) changes, and the previous identity remains in `work_revisions`.
///
/// Two distinct clones are never merged by this method. A target identity that
/// another repository already holds is refused, unless the caller names that
/// repository in `absorb_id` *and* it holds nothing: no task links, no
/// workspace memberships and no runs. That is the record a host registers on
/// its own the first time it opens the moved checkout, before anyone relinks.
/// It is removed in the same transaction, so the identity has one owner.
fn relink_repository(input: &Input<'_>, id: &str, revision: i64, now: i64) -> Result<()> {
    input.fields(&[
        "request_id",
        "id",
        "expected_revision",
        "identity_key",
        "name",
        "absorb_id",
    ])?;
    let identity = input.required_text("identity_key", 4096)?;
    let name = input.header_text("name", 300)?;
    if name.as_deref().is_some_and(|name| name.trim().is_empty()) {
        return Err(Error::invalid("name must not be blank"));
    }
    let absorb = input.optional_id("absorb_id")?;
    if absorb.as_deref() == Some(id) {
        return Err(Error::invalid("a repository cannot absorb its own record"));
    }
    let old: String = input.conn.query_row(
        "SELECT identity_key FROM work_repositories WHERE id=?1",
        [id],
        |r| r.get(0),
    )?;
    if old == identity {
        return Err(Error::invalid(
            "the repository is already linked to that checkout",
        ));
    }
    if runs::active_on_repository(input.conn, id, now)?
        || queue::active_on_repository(input.conn, id)?
    {
        return Err(Error {
            code: "repository_busy",
            message: "a run or queue lease is active on this repository; finish or cancel it before relinking"
                .into(),
                cap: None,
        });
    }
    let holder: Option<String> = input
        .conn
        .query_row(
            "SELECT id FROM work_repositories WHERE identity_key=?1 AND id<>?2",
            params![identity, id],
            |r| r.get(0),
        )
        .optional()?;
    match (holder, absorb) {
        (None, None) => {}
        (None, Some(_)) => {
            return Err(Error::invalid(
                "absorb_id does not hold the requested identity",
            ));
        }
        (Some(_), None) => {
            return Err(Error::invalid(
                "repository identity is already registered; name that record in absorb_id to absorb it if it is empty",
            ));
        }
        (Some(holder), Some(absorb)) if holder != absorb => {
            return Err(Error::invalid(
                "absorb_id does not hold the requested identity",
            ));
        }
        (Some(holder), Some(_)) => {
            let (links, members, runs): (i64, i64, i64) = input.conn.query_row(
                "SELECT (SELECT count(*) FROM work_item_repositories WHERE repository_id=?1),(SELECT count(*) FROM work_workspace_repositories WHERE repository_id=?1),(SELECT count(*) FROM work_runs WHERE repository_id=?1)",
                [&holder],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )?;
            let queue_members = queue::member_count_for_repository(input.conn, &holder)?;
            if links + members + runs + queue_members > 0 {
                return Err(Error {
                    code: "repository_not_empty",
                    message: format!(
                        "the repository registered at that checkout holds {links} task link(s), {members} workspace membership(s), {runs} run(s) and {queue_members} queue membership(s); distinct records are never merged"
                    ),
                    cap: None,
                });
            }
            input
                .conn
                .execute("DELETE FROM work_repositories WHERE id=?1", [&holder])?;
        }
    }
    let body: String = input.conn.query_row(
        "SELECT json_set(body,'$.identity_key',?2,'$.name',coalesce(?3,json_extract(body,'$.name')),'$.revision',?4,'$.updated_at',?5) FROM work_repositories WHERE id=?1",
        params![id, identity, name, revision, now],
        |r| r.get(0),
    )?;
    put_body(input.conn, Entity::Repository, id, revision, &body)
}

fn put_item(input: &Input<'_>, id: &str, revision: i64, now: i64, now_ms: i64) -> Result<()> {
    input.fields(&[
        "request_id",
        "id",
        "expected_revision",
        "title",
        "description",
        "kind",
        "status",
        "priority",
        "severity",
        "owner",
        "owner_account_id",
        "due_at",
        "labels",
        "acceptance_criteria",
        "repository_ids",
        "primary_repository_id",
        "home_workspace_id",
        "position",
        "locked_fields",
        "logs",
        "archived",
        "checklist",
        "links",
        "scope",
        "scan_sequence",
        "caps",
    ])?;
    // Optimistic guard for a host that decided to create this task from a scan
    // of the board (the related-task check): when it passes the newest event
    // sequence it scanned at, a creation after the board has changed since is
    // refused, so the scan and the write are one decision. Other edits of the
    // same board also trip it; the host rescans and retries.
    if revision == 1 && input.kind("scan_sequence")?.is_some() {
        let scanned = input.integer("scan_sequence", Some(0), MAX_INTEGER)?;
        let moved: i64 = input.conn.query_row(
            "SELECT count(*) FROM work_events WHERE sequence>?1 AND kind IN ('items.put','items.delete','items.restore')",
            [scanned],
            |r| r.get(0),
        )?;
        if moved > 0 {
            return Err(Error {
                code: "board_changed",
                message: format!(
                    "{moved} task change(s) were recorded after sequence {scanned}; scan the board again before creating this task"
                ),
                cap: None,
            });
        }
    }
    enhancements::locks(input, "locked_fields")?;
    input.text("logs", input::MAX_LOGS_BYTES)?;
    let title = input.header_required_text("title", 1200)?;
    if title.chars().count() > 300 {
        return Err(Error::invalid("title exceeds 300 characters"));
    }
    let description = input.text("description", 65_536)?.unwrap_or_default();
    let kind = input
        .header_text("kind", 64)?
        .unwrap_or_else(|| "feature".into());
    if kind.trim().is_empty() {
        return Err(Error::invalid("kind must not be blank"));
    }
    let status = task_status(
        input
            .header_text("status", 32)?
            .as_deref()
            .unwrap_or("backlog"),
    )?;
    let priority = input.integer("priority", Some(1), 3)?;
    let position = input.integer("position", Some(0), MAX_INTEGER)?;
    let severity = input.header_text("severity", 32)?;
    if severity
        .as_deref()
        .is_some_and(|v| !["low", "medium", "high", "critical"].contains(&v))
    {
        return Err(Error::invalid("unknown severity"));
    }
    let owner = input.header_text("owner", 300)?;
    let owner_account_id_kind = input.kind("owner_account_id")?;
    let owner_account_id_explicit = owner_account_id_kind.is_some();
    let owner_account_id = match owner_account_id_kind.as_deref() {
        None | Some("null") => None,
        Some(_) => {
            let raw_id = input.header_text("owner_account_id", 300)?;
            match raw_id {
                None => None,
                Some(ref val) if val.trim().is_empty() => None,
                Some(val) => {
                    let trimmed = val.trim();
                    if !is_valid_owner_account_id(trimmed) {
                        return Err(Error::invalid(
                            "owner_account_id must be a canonical relay account id (gh:<digits>, g:<sub>, or oidc:<sub>)",
                        ));
                    }
                    Some(trimmed.to_string())
                }
            }
        }
    };
    input.integer("due_at", Some(0), MAX_INTEGER)?;
    input.header_strings("labels", 64, 128, false)?;
    input.strings("acceptance_criteria", 128, 4096, false)?;
    let ids = repository_ids(input, true)?;
    let primary = input.id("primary_repository_id")?;
    if !ids.contains(&primary) {
        return Err(Error::invalid(
            "primary repository must be among repository_ids",
        ));
    }
    let home = input.optional_id("home_workspace_id")?;
    if let Some(home) = &home {
        let exists: bool = input.conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM work_workspaces WHERE id=?1 AND deleted=0)",
            [home],
            |r| r.get(0),
        )?;
        if !exists {
            return Err(Error::invalid("home workspace does not exist"));
        }
    }
    let body:String=input.conn.query_row(
        "SELECT json_object('id',?1,'revision',?2,'title',?3,'description',?4,'kind',?5,'status',?6,'priority',?7,'severity',?8,'owner',?9,'position',?10,'primary_repository_id',?11,'home_workspace_id',?12,'repository_ids',json(json_extract(?13,'$.repository_ids')),'labels',json(coalesce(json_extract(?13,'$.labels'),'[]')),'acceptance_criteria',json(coalesce(json_extract(?13,'$.acceptance_criteria'),'[]')),'due_at',json_extract(?13,'$.due_at'),'updated_at',?14)",
        params![id,revision,title,description,kind,status,priority,severity,owner,position,primary,home,input.raw,now],|r|r.get(0))?;
    // Older hosts do not know field locks or logs. Omission must preserve them;
    // only an explicit empty array / empty string clears. This also keeps
    // ordinary edits from wiping evidence a previous revision stored.
    let body: String = input.conn.query_row("SELECT json_set(?1,'$.locked_fields',json(coalesce(json_extract(?2,'$.locked_fields'),(SELECT json_extract(body,'$.locked_fields') FROM work_items WHERE id=?3),'[]')),'$.logs',coalesce(json_extract(?2,'$.logs'),(SELECT json_extract(body,'$.logs') FROM work_items WHERE id=?3),''))", params![body,input.raw,id], |r|r.get(0))?;
    // Preserve `owner_account_id` when omitted by callers that do not edit
    // assignment; an explicit null or empty string clears it.
    let body: String = if owner_account_id_explicit {
        input.conn.query_row(
            "SELECT json_set(?1,'$.owner_account_id',?2)",
            params![body, owner_account_id],
            |r| r.get(0),
        )?
    } else {
        input.conn.query_row(
            "SELECT json_set(?1,'$.owner_account_id',(SELECT json_extract(body,'$.owner_account_id') FROM work_items WHERE id=?2))",
            params![body, id],
            |r| r.get(0),
        )?
    };
    let deleted: bool = input.conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM work_items WHERE id=?1 AND deleted=1)",
        [id],
        |r| r.get(0),
    )?;
    if deleted {
        return Err(Error::invalid(
            "deleted task IDs cannot be reused; restore the task instead",
        ));
    }
    enforce_caps(input, &ids, now)?;
    let (body, links) = items::apply(input, id, status, body, now)?;
    let body = scope::apply(input, id, body)?;
    let text_changed: bool = input.conn.query_row(
        "SELECT NOT EXISTS(SELECT 1 FROM work_items WHERE id=?1 AND title=?2 AND description=?3)",
        params![id, title, description],
        |r| r.get(0),
    )?;
    input.conn.execute("INSERT INTO work_items(id,revision,body,home_workspace_id,primary_repository_id) VALUES(?1,?2,?3,?4,?5) ON CONFLICT(id) DO UPDATE SET revision=excluded.revision,body=excluded.body,home_workspace_id=excluded.home_workspace_id,primary_repository_id=excluded.primary_repository_id",params![id,revision,body,home,primary])?;
    replace_links(input.conn, "work_item_repositories", "item_id", id, &ids)?;
    if let Some(links) = &links {
        items::replace_links(input.conn, id, links)?;
    }
    automation::after_save(input, id, &body, text_changed, now_ms)?;
    Ok(())
}

/// Evaluates optional repository-wide cap policies inside `items.put`'s
/// `IMMEDIATE` write transaction, so concurrent writers (including across
/// separate processes) cannot both pass a limit only one of them fits.
fn enforce_caps(input: &Input<'_>, repository_ids: &[String], now: i64) -> Result<()> {
    match input.kind("caps")?.as_deref() {
        None | Some("null") => return Ok(()),
        Some("object") => {}
        _ => return Err(Error::invalid("caps must be an object")),
    }
    let raw: String =
        input
            .conn
            .query_row("SELECT json_extract(?1,'$.caps')", [input.raw], |r| {
                r.get(0)
            })?;
    let caps = Input {
        conn: input.conn,
        raw: &raw,
    };
    caps.fields(&[
        "label",
        "open_proposed_per_repository",
        "created_per_repository_per_hour",
    ])?;
    let label = match caps.header_text("label", 128)? {
        Some(value) => {
            if value.trim().is_empty() {
                return Err(Error::invalid("caps.label must not be blank"));
            }
            value
        }
        None => "agent-proposed".to_string(),
    };
    let open_limit = match caps.kind("open_proposed_per_repository")?.as_deref() {
        None | Some("null") => None,
        Some(_) => Some(caps.integer("open_proposed_per_repository", None, MAX_INTEGER)?),
    };
    let hourly_limit = match caps.kind("created_per_repository_per_hour")?.as_deref() {
        None | Some("null") => None,
        Some(_) => Some(caps.integer("created_per_repository_per_hour", None, MAX_INTEGER)?),
    };
    let cutoff = now.saturating_sub(3600);
    for repo in repository_ids {
        if let Some(limit) = open_limit {
            let open: i64 = input.conn.query_row(
                "SELECT count(*)
                 FROM work_item_repositories r
                 JOIN work_items i ON i.id = r.item_id
                 WHERE r.repository_id = ?1
                   AND i.deleted = 0
                   AND i.status = 'backlog'
                   AND EXISTS (SELECT 1 FROM json_each(i.body, '$.labels') WHERE value = ?2)",
                params![repo, label],
                |r| r.get(0),
            )?;
            if open >= limit {
                return Err(Error::cap_exceeded(
                    "open_proposed_per_repository",
                    limit,
                    open,
                    format!(
                        "cap open_proposed_per_repository exceeded: {open} of {limit} open agent-proposed backlog tasks; nothing was written"
                    ),
                ));
            }
        }
        if let Some(limit) = hourly_limit {
            let recent: i64 = input.conn.query_row(
                "SELECT count(*)
                 FROM work_item_repositories r
                 JOIN work_items i ON i.id = r.item_id
                 WHERE r.repository_id = ?1
                   AND i.deleted = 0
                   AND json_extract(i.body, '$.updated_at') >= ?2
                   AND EXISTS (SELECT 1 FROM json_each(i.body, '$.labels') WHERE value = ?3)",
                params![repo, cutoff, label],
                |r| r.get(0),
            )?;
            if recent >= limit {
                return Err(Error::cap_exceeded(
                    "created_per_repository_per_hour",
                    limit,
                    recent,
                    format!(
                        "cap created_per_repository_per_hour exceeded: {recent} of {limit} in the last hour; nothing was written"
                    ),
                ));
            }
        }
    }
    Ok(())
}

fn put_body(conn: &Connection, entity: Entity, id: &str, revision: i64, body: &str) -> Result<()> {
    if matches!(entity, Entity::Workspace) {
        let deleted: bool = conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM work_workspaces WHERE id=?1 AND deleted=1)",
            [id],
            |r| r.get(0),
        )?;
        if deleted {
            return Err(Error::invalid("deleted workspace IDs cannot be reused"));
        }
    }
    conn.execute(&format!("INSERT INTO {}(id,revision,body) VALUES(?1,?2,?3) ON CONFLICT(id) DO UPDATE SET revision=excluded.revision,body=excluded.body",entity.table()),params![id,revision,body])?;
    Ok(())
}

fn replace_links(
    conn: &Connection,
    table: &'static str,
    key: &'static str,
    id: &str,
    repositories: &[String],
) -> Result<()> {
    conn.execute(&format!("DELETE FROM {table} WHERE {key}=?1"), [id])?;
    let mut insert = conn.prepare_cached(&format!(
        "INSERT INTO {table}({key},repository_id,position) VALUES(?1,?2,?3)"
    ))?;
    for (position, repo) in repositories.iter().enumerate() {
        let position =
            i64::try_from(position).map_err(|_| Error::invalid("too many repository links"))?;
        insert.execute(params![id, repo, position])?;
    }
    Ok(())
}

struct Affected {
    ids: String,
    total: i64,
}
impl Affected {
    fn none() -> Self {
        Self {
            ids: "[]".into(),
            total: 0,
        }
    }
}

fn delete(
    input: &Input<'_>,
    entity: Entity,
    id: &str,
    revision: i64,
    now: i64,
) -> Result<Affected> {
    let mut affected = Affected::none();
    if matches!(entity, Entity::Workspace) {
        // Live tasks only. A deleted task keeps the revision and time its
        // deletion gave it — what a restore is checked against and what the
        // deleted list is ordered by — and drops a home that no longer
        // exists when it is restored.
        affected.total = input.conn.query_row(
            "SELECT count(*) FROM work_items WHERE home_workspace_id=?1 AND deleted=0",
            [id],
            |r| r.get(0),
        )?;
        affected.ids=input.conn.query_row("SELECT json_group_array(id) FROM (SELECT id FROM work_items WHERE home_workspace_id=?1 AND deleted=0 ORDER BY id LIMIT 200)",[id],|r|r.get(0))?;
        input.conn.execute("INSERT INTO work_revisions(entity_type,entity_id,revision,body) SELECT 'item',id,revision+1,json_set(body,'$.home_workspace_id',NULL,'$.revision',revision+1,'$.updated_at',?2) FROM work_items WHERE home_workspace_id=?1 AND deleted=0",params![id,now])?;
        input.conn.execute("UPDATE work_items SET home_workspace_id=NULL,revision=revision+1,body=json_set(body,'$.home_workspace_id',NULL,'$.revision',revision+1,'$.updated_at',?2) WHERE home_workspace_id=?1 AND deleted=0",params![id,now])?;
        input.conn.execute(
            "DELETE FROM work_workspace_repositories WHERE workspace_id=?1",
            [id],
        )?;
    }
    input.conn.execute(&format!("UPDATE {} SET deleted=1,revision=?2,body=json_set(body,'$.deleted',json('true'),'$.revision',?2,'$.updated_at',?3) WHERE id=?1",entity.table()),params![id,revision,now])?;
    if matches!(entity, Entity::Item) {
        input
            .conn
            .execute("DELETE FROM work_enhancement_queue WHERE task_id=?1", [id])?;
    }
    Ok(affected)
}

fn read(input: &Input<'_>, method: &str, now: i64) -> Result<String> {
    match method {
        "decisions.get" => decisions::get(input, now),
        "decisions.list" => decisions::list(input, now),
        "workspaces.get" => get(input, Entity::Workspace),
        "repositories.get" => get_repository(input),
        "items.get" => get(input, Entity::Item),
        "items.brief.get" => briefs::get(input),
        "items.readiness" => items::readiness(input),
        "enhancements.get" => get(input, Entity::Enhancement),
        "enhancements.list" => enhancements::list(input),
        "automation.get" => get(input, Entity::Automation),
        "automation.list" => automation::list(input),
        "runs.get" => runs::get(input),
        "runs.list" => runs::list(input),
        "queue.get" => get(input, Entity::Queue),
        "queue.list" => queue::list(input),
        "github_sync.get" => outbox::get_sync(input),
        "github_sync.list" => outbox::list_sync(input),
        "outbox.preview" => outbox::preview(input),
        "outbox.get" => get(input, Entity::Outbox),
        "outbox.list" => outbox::list_outbox(input, now),
        "notifications.settings.get" => get(input, Entity::NotificationSettings),
        "notifications.delivery.get" => get(input, Entity::NotificationDelivery),
        "notifications.pending.list" => notifications::pending(input, now),
        "notifications.activations.list" => notifications::activations(input),
        "attention.get" => attention::get(input, now),
        "attention.list" => attention::list(input, now),
        "items.list" => list_items(input),
        "workspaces.list" => list_workspaces(input),
        "repositories.list" => list_repositories(input),
        "events.list" => list_events(input),
        "items.history" => history(input),
        _ => Err(Error {
            code: "unknown_method",
            message: "unknown workbench read".into(),
            cap: None,
        }),
    }
}

fn get(input: &Input<'_>, entity: Entity) -> Result<String> {
    input.fields(&["id"])?;
    let id = input.id("id")?;
    input.conn.query_row(&format!("SELECT json_object('ok',json('true'),'item',json(body)) FROM {} WHERE id=?1 AND {}",entity.table(),entity.live()),[id],|r|r.get(0)).optional()?.ok_or_else(Error::missing)
}

/// `repositories.get` by `id`, or by `identity_key` through the UNIQUE index on
/// it, so a host that knows a repository only by identity asks once instead of
/// paging the whole registry. Exactly one of the two.
fn get_repository(input: &Input<'_>) -> Result<String> {
    input.fields(&["id", "identity_key"])?;
    let Some(identity) = input.text("identity_key", 4096)? else {
        return get(input, Entity::Repository);
    };
    if input.kind("id")?.is_some() {
        return Err(Error::invalid("give id or identity_key, not both"));
    }
    input
        .conn
        .query_row(
            "SELECT json_object('ok',json('true'),'item',json(body)) FROM work_repositories WHERE identity_key=?1",
            [identity],
            |r| r.get(0),
        )
        .optional()?
        .ok_or_else(Error::missing)
}

struct Page {
    limit: i64,
    position: i64,
    id: String,
}

/// The order a task list is read in. Each has its own cursor prefix, so a
/// cursor from one order is refused by the other instead of resuming at a
/// position that means something else there.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Order {
    /// Board order: `position`, then id, ascending. Cursor `1:`.
    Board,
    /// Most recently completed first: `completed_at` (0 for a task not
    /// Done), then id, both descending. Cursor `2:`.
    Completed,
    /// Most recently changed first: `updated_at`, then id, both descending.
    /// For deleted tasks that is when they were deleted. Cursor `3:`. Not
    /// indexed: it is meant for the deleted list, not a whole board.
    Updated,
}
impl Order {
    fn cursor(self) -> u8 {
        match self {
            Self::Board => 1,
            Self::Completed => 2,
            Self::Updated => 3,
        }
    }
    /// The task column the page is keyed and ordered on.
    fn key(self) -> &'static str {
        match self {
            Self::Board => "t.position",
            Self::Completed => "t.completed_at",
            Self::Updated => "coalesce(json_extract(t.body,'$.updated_at'),0)",
        }
    }
    /// How a row compares with the cursor to come after it.
    fn after(self) -> &'static str {
        match self {
            Self::Board => ">",
            Self::Completed | Self::Updated => "<",
        }
    }
    fn direction(self) -> &'static str {
        match self {
            Self::Board => "",
            Self::Completed | Self::Updated => " DESC",
        }
    }
}

fn page(input: &Input<'_>) -> Result<Page> {
    page_in(input, Order::Board)
}

fn page_in(input: &Input<'_>, order: Order) -> Result<Page> {
    let limit = input.integer("limit", Some(100), 200)?;
    if limit == 0 {
        return Err(Error::invalid("limit must be at least one"));
    }
    let (position, id) = if let Some(cursor) = input.text("cursor", 180)? {
        let prefix = format!("{}:", order.cursor());
        let Some((position, id)) = cursor
            .strip_prefix(prefix.as_str())
            .and_then(|c| c.split_once(':'))
        else {
            return Err(Error::invalid("invalid cursor"));
        };
        let position = position
            .parse::<i64>()
            .map_err(|_| Error::invalid("invalid cursor position"))?;
        if !(0..=MAX_INTEGER).contains(&position)
            || id.is_empty()
            || id.len() > 128
            || !id
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
        {
            return Err(Error::invalid("invalid cursor"));
        }
        (position, id.to_string())
    } else if order != Order::Board {
        // Descending: start above every key. Ids are ASCII, so DEL sorts
        // after every one of them.
        (MAX_INTEGER, "\u{7f}".into())
    } else {
        (0, String::new())
    };
    Ok(Page {
        limit,
        position,
        id,
    })
}

struct PageRows {
    records: Vec<(String, i64, String)>,
    has_more: bool,
}

fn collect_page(rows: &mut rusqlite::Rows<'_>, limit: i64) -> Result<PageRows> {
    collect_page_with(rows, limit, |_| Ok(()))
}

/// [`collect_page`], also handing every fetched row to `each`, lookahead
/// included, so a query can carry a value beside its records.
fn collect_page_with(
    rows: &mut rusqlite::Rows<'_>,
    limit: i64,
    mut each: impl FnMut(&rusqlite::Row<'_>) -> Result<()>,
) -> Result<PageRows> {
    let mut records = Vec::new();
    let mut bytes = 0;
    let mut count = 0;
    while let Some(row) = rows.next()? {
        each(row)?;
        if count == limit {
            return Ok(PageRows {
                records,
                has_more: true,
            });
        }
        let body: String = row.get(0)?;
        if bytes + body.len() + 1 > MAX_PAGE_DOCUMENTS {
            if records.is_empty() {
                return Err(Error {
                    code: "response_too_large",
                    message: "one record exceeds the page byte budget".into(),
                    cap: None,
                });
            }
            return Ok(PageRows {
                records,
                has_more: true,
            });
        }
        bytes += body.len() + 1;
        records.push((body, row.get(1)?, row.get(2)?));
        count += 1;
    }
    Ok(PageRows {
        records,
        has_more: false,
    })
}

fn page_response(conn: &Connection, page: PageRows, total: i64) -> Result<String> {
    page_response_in(conn, page, total, Order::Board)
}

fn page_response_in(conn: &Connection, page: PageRows, total: i64, order: Order) -> Result<String> {
    let PageRows { records, has_more } = page;
    let cursor = if has_more {
        records
            .last()
            .map(|(_, position, id)| format!("{}:{position}:{id}", order.cursor()))
    } else {
        None
    };
    let shown = i64::try_from(records.len()).map_err(|_| Error::invalid("page too large"))?;
    // Each document is generated by SQLite and stored under a json_valid CHECK.
    // Joining complete JSON values avoids reparsing every body in another engine.
    let documents = format!(
        "[{}]",
        records
            .into_iter()
            .map(|(body, _, _)| body)
            .collect::<Vec<_>>()
            .join(",")
    );
    Ok(conn.query_row("SELECT json_object('ok',json('true'),'items',json(?1),'total',?2,'shown',?3,'has_more',json(CASE WHEN ?4 THEN 'true' ELSE 'false' END),'next_cursor',?5)",params![documents,total,shown,has_more,cursor],|r|r.get(0))?)
}

fn list_workspaces(input: &Input<'_>) -> Result<String> {
    input.fields(&["limit", "cursor", "include_archived"])?;
    let p = page(input)?;
    let archived = input.boolean("include_archived", false)?;
    let total = input.conn.query_row(
        "SELECT count(*) FROM work_workspaces WHERE deleted=0 AND (?1 OR archived=0)",
        [archived],
        |r| r.get(0),
    )?;
    let mut stmt=input.conn.prepare("SELECT json_set(json_remove(body,'$.description','$.repository_ids'),'$.repository_count',json_array_length(body,'$.repository_ids')),position,id FROM work_workspaces WHERE deleted=0 AND (?1 OR archived=0) AND (position,id)>(?2,?3) ORDER BY position,id LIMIT ?4")?;
    let rows = collect_page(
        &mut stmt.query(params![archived, p.position, p.id, p.limit + 1])?,
        p.limit,
    )?;
    page_response(input.conn, rows, total)
}

fn require_record(
    input: &Input<'_>,
    entity: Entity,
    id: Option<&str>,
    include_deleted: bool,
) -> Result<()> {
    if let Some(id) = id {
        let exists: bool = input.conn.query_row(
            &format!(
                "SELECT EXISTS(SELECT 1 FROM {} WHERE id=?1 AND (?2 OR {}))",
                entity.table(),
                entity.live()
            ),
            params![id, include_deleted],
            |r| r.get(0),
        )?;
        if !exists {
            return Err(Error::missing());
        }
    }
    Ok(())
}

fn list_repositories(input: &Input<'_>) -> Result<String> {
    input.fields(&["limit", "cursor", "workspace_id", "ungrouped"])?;
    let p = page(input)?;
    let workspace = input.optional_id("workspace_id")?;
    let ungrouped = input.boolean("ungrouped", false)?;
    if ungrouped && workspace.is_some() {
        return Err(Error::invalid(
            "workspace and ungrouped scopes are exclusive",
        ));
    }
    require_record(input, Entity::Workspace, workspace.as_deref(), false)?;
    const FILTER: &str = "(?1 IS NULL OR EXISTS(SELECT 1 FROM work_workspace_repositories m WHERE m.repository_id=r.id AND m.workspace_id=?1)) AND (NOT ?2 OR NOT EXISTS(SELECT 1 FROM work_workspace_repositories m WHERE m.repository_id=r.id))";
    let total = input.conn.query_row(
        &format!("SELECT count(*) FROM work_repositories r WHERE {FILTER}"),
        params![workspace, ungrouped],
        |r| r.get(0),
    )?;
    let mut stmt=input.conn.prepare(&format!("SELECT r.body,coalesce(m.position,0) AS sort_position,r.id FROM work_repositories r LEFT JOIN work_workspace_repositories m ON m.repository_id=r.id AND m.workspace_id=?1 WHERE {FILTER} AND (coalesce(m.position,0),r.id)>(?3,?4) ORDER BY sort_position,r.id LIMIT ?5"))?;
    let rows = collect_page(
        &mut stmt.query(params![workspace, ungrouped, p.position, p.id, p.limit + 1])?,
        p.limit,
    )?;
    page_response(input.conn, rows, total)
}

fn list_items(input: &Input<'_>) -> Result<String> {
    input.fields(&[
        "limit",
        "cursor",
        "workspace_id",
        "repository_id",
        "status",
        "query",
        "archived",
        "order",
        "deleted",
        "label",
        "updated_since",
    ])?;
    let order = match input.text("order", 32)?.as_deref() {
        None | Some("board") => Order::Board,
        Some("completed") => Order::Completed,
        Some("updated") => Order::Updated,
        Some(_) => {
            return Err(Error::invalid("order must be board, completed or updated"));
        }
    };
    let p = page_in(input, order)?;
    // None reads both; the archive and the board each name the side they show.
    let archived = match input.kind("archived")?.as_deref() {
        None | Some("null") => None,
        Some(_) => Some(input.boolean("archived", false)?),
    };
    // Deleted tasks instead of live ones: what a restore is chosen from.
    let deleted = input.boolean("deleted", false)?;
    let workspace = input.optional_id("workspace_id")?;
    let repo = input.optional_id("repository_id")?;
    if workspace.is_some() && repo.is_some() {
        return Err(Error::invalid(
            "workspace and repository scopes are exclusive",
        ));
    }
    require_record(input, Entity::Workspace, workspace.as_deref(), false)?;
    require_record(input, Entity::Repository, repo.as_deref(), false)?;
    let status = input
        .text("status", 32)?
        .map(|named| task_status(&named))
        .transpose()?;
    let label = input.text("label", 128)?;
    if let Some(ref value) = label
        && value.trim().is_empty()
    {
        return Err(Error::invalid("label must not be blank"));
    }
    let updated_since = match input.kind("updated_since")?.as_deref() {
        None | Some("null") => None,
        Some(_) => Some(input.integer("updated_since", None, MAX_INTEGER)?),
    };
    let query = input.text("query", 512)?;
    let fts = query.filter(|q| !q.trim().is_empty()).map(|q| {
        let tokens = q
            .split(|c: char| !c.is_alphanumeric() && c != '_')
            .filter(|s| !s.is_empty())
            .map(|s| format!("\"{s}\"*"))
            .collect::<Vec<_>>();
        if tokens.is_empty() {
            "\"\"".into()
        } else {
            tokens.join(" AND ")
        }
    });
    let filter = ItemFilter {
        status,
        archived,
        deleted,
        label: label.as_deref(),
        updated_since,
    };
    let (query, values) = item_query(
        workspace.as_deref(),
        repo.as_deref(),
        filter,
        fts.as_deref(),
        false,
    );
    if workspace.is_some() || (repo.is_some() && fts.is_some()) {
        return list_scoped_items(input, &query, values, p, order);
    }
    let total = match fts.as_deref() {
        Some(fts)
            if repo.is_none()
                && status.is_none()
                && archived.is_none()
                && label.is_none()
                && updated_since.is_none()
                && !deleted =>
        {
            global_search_total(input.conn, fts)?
        }
        _ => input.conn.query_row(
            &format!("SELECT count(*) {query}"),
            rusqlite::params_from_iter(values.iter()),
            |r| r.get(0),
        )?,
    };
    // A result set that fits the maximum page stays driven by indexed hits.
    // For larger global searches, materialize the FTS row IDs once and scan
    // the covering board index until the page fills. Reopening MATCH for every
    // ordered candidate is substantially slower, especially for absent hits.
    let (query, mut values) =
        if fts.is_some() && workspace.is_none() && repo.is_none() && total > 200 {
            item_query(None, None, filter, fts.as_deref(), true)
        } else {
            (query, values)
        };
    let bound = values.len();
    // Select at most a page plus one lookahead before reading/formatting bodies.
    // FTS and membership candidates may arrive in reverse board order, causing
    // a top-N sorter to replace every candidate. The materialization fence
    // prevents discarded candidates from paying JSON projection costs.
    let (key, after, dir) = (order.key(), order.after(), order.direction());
    let mut stmt = input.conn.prepare(&format!(
        "WITH page AS MATERIALIZED (
            SELECT t.rowid AS item_rowid,{key} AS position,t.id {query}
            AND ({key},t.id){after}(?{},?{}) ORDER BY {key}{dir},t.id{dir} LIMIT ?{}
        ) SELECT json_remove(t.body,{CARD_OMITS}),page.position,page.id
          FROM page CROSS JOIN work_items t ON t.rowid=page.item_rowid
          ORDER BY page.position{dir},page.id{dir}",
        bound + 1,
        bound + 2,
        bound + 3
    ))?;
    values.extend([
        rusqlite::types::Value::Integer(p.position),
        rusqlite::types::Value::Text(p.id),
        rusqlite::types::Value::Integer(p.limit + 1),
    ]);
    let rows = collect_page(
        &mut stmt.query(rusqlite::params_from_iter(values.iter()))?,
        p.limit,
    )?;
    page_response_in(input.conn, rows, total, order)
}

/// Body fields a card leaves out: read in full with `items.get`.
const CARD_OMITS: &str =
    "'$.description','$.acceptance_criteria','$.logs','$.checklist','$.links','$.scope'";

/// The filters a task list applies besides its scope and search.
#[derive(Clone, Copy)]
struct ItemFilter<'a> {
    status: Option<&'a str>,
    archived: Option<bool>,
    /// Read deleted tasks instead of live ones.
    deleted: bool,
    label: Option<&'a str>,
    updated_since: Option<i64>,
}

/// Live tasks matching an unscoped, unfiltered search.
///
/// Every task row has exactly one full-text row: the insert trigger adds it,
/// the update trigger replaces it, and tasks are only ever soft-deleted. So
/// MATCH alone counts every hit, live or deleted, from the index, and the
/// deleted hits are subtracted. Checking each hit's own row for `deleted`
/// instead read every matching task row, which at 100,000 hits was most of a
/// broad search. The deleted side walks only deleted rows in the board index
/// and builds the hit set only if there is one.
fn global_search_total(conn: &Connection, fts: &str) -> Result<i64> {
    let hits: i64 = conn.query_row(
        "SELECT count(*) FROM work_items_fts WHERE work_items_fts MATCH ?1",
        [fts],
        |r| r.get(0),
    )?;
    let deleted: i64 = conn.query_row(DELETED_SEARCH_HITS, [fts], |r| r.get(0))?;
    Ok(hits - deleted)
}

/// Deleted tasks that match `?1`, found from the deleted side: two ranges of
/// the board index (`deleted<>0` would scan every task), each probing the hit
/// set. The unary `+` keeps the planner from driving the other way — from
/// every hit to its task row, the very cost this count exists to avoid.
const DELETED_SEARCH_HITS: &str = "SELECT count(*) FROM work_items t
    WHERE (t.deleted<0 OR t.deleted>0)
      AND +t.rowid IN(SELECT rowid FROM work_items_fts WHERE work_items_fts MATCH ?1)";

/// A workspace's tasks, or a repository's narrowed by search.
///
/// Finding these candidates is the cost — the workspace membership union, the
/// full-text hit set — and counting them and selecting a page each paid it in
/// full, in two statements. One statement materializes them once; the total is
/// counted from that set and the page cut from it, so the work is done once.
/// Bodies are still read only for the page and its lookahead row.
fn list_scoped_items(
    input: &Input<'_>,
    query: &str,
    values: Vec<rusqlite::types::Value>,
    p: Page,
    order: Order,
) -> Result<String> {
    let bound = values.len();
    let (key, after, dir) = (order.key(), order.after(), order.direction());
    let mut stmt = input.conn.prepare(&format!(
        "WITH candidates AS MATERIALIZED (
            SELECT t.rowid AS item_rowid,{key} AS position,t.id {query}
        ), page AS MATERIALIZED (
            SELECT item_rowid,position,id FROM candidates
            WHERE (position,id){after}(?{},?{}) ORDER BY position{dir},id{dir} LIMIT ?{}
        ) SELECT json_remove(t.body,{CARD_OMITS}),page.position,page.id,
                 (SELECT count(*) FROM candidates)
          FROM page CROSS JOIN work_items t ON t.rowid=page.item_rowid
          ORDER BY page.position{dir},page.id{dir}",
        bound + 1,
        bound + 2,
        bound + 3
    ))?;
    let mut paged = values.clone();
    paged.extend([
        rusqlite::types::Value::Integer(p.position),
        rusqlite::types::Value::Text(p.id),
        rusqlite::types::Value::Integer(p.limit + 1),
    ]);
    let mut total = None;
    let rows = collect_page_with(
        &mut stmt.query(rusqlite::params_from_iter(paged.iter()))?,
        p.limit,
        |row| {
            if total.is_none() {
                total = Some(row.get(3)?);
            }
            Ok(())
        },
    )?;
    // An empty page carries no row to read the total from. That is a cursor
    // past the end or no match at all, so counting again is rare.
    let total = match total {
        Some(total) => total,
        None => input.conn.query_row(
            &format!("SELECT count(*) {query}"),
            rusqlite::params_from_iter(values.iter()),
            |r| r.get(0),
        )?,
    };
    page_response_in(input.conn, rows, total, order)
}

// One query owner supplies both total and page selection. Tests measure the
// actual generated SQL with the same bundled engine used by the public API.
fn item_query(
    workspace: Option<&str>,
    repo: Option<&str>,
    filter: ItemFilter<'_>,
    fts: Option<&str>,
    ordered_search: bool,
) -> (String, Vec<rusqlite::types::Value>) {
    let mut values = Vec::new();
    let mut bind = |value: rusqlite::types::Value| {
        values.push(value);
        format!("?{}", values.len())
    };
    // A literal: one of two program constants, which keeps the board index usable.
    let deleted = i64::from(filter.deleted);
    let mut filters = vec![format!("t.deleted={deleted}")];
    let source = if let Some(workspace) = workspace {
        let parameter = bind(rusqlite::types::Value::Text(workspace.into()));
        // UNION deduplicates home membership and every matching linked repo.
        // CROSS JOIN keeps indexed members as the outer loop: an absent or
        // small workspace must not walk the entire profile's live tasks.
        format!(
            "(SELECT id FROM work_items WHERE home_workspace_id={parameter} AND deleted={deleted} UNION SELECT ir.item_id FROM work_workspace_repositories wr CROSS JOIN work_item_repositories ir ON ir.repository_id=wr.repository_id WHERE wr.workspace_id={parameter}) selected CROSS JOIN work_items t ON t.id=selected.id"
        )
    } else if let Some(repo) = repo {
        filters.push(format!(
            "selected.repository_id={}",
            bind(rusqlite::types::Value::Text(repo.into()))
        ));
        "work_item_repositories selected CROSS JOIN work_items t ON t.id=selected.item_id".into()
    } else if fts.is_some() && !ordered_search {
        "work_items_fts CROSS JOIN work_items t ON t.rowid=work_items_fts.rowid".into()
    } else {
        "work_items t".into()
    };
    if let Some(status) = filter.status {
        filters.push(format!(
            "t.status={}",
            bind(rusqlite::types::Value::Text(status.into()))
        ));
    }
    if let Some(archived) = filter.archived {
        // A literal, not a parameter: it is one of two program constants, and
        // the planner can then use the archive index for it.
        filters.push(format!("t.archived={}", i64::from(archived)));
    }
    if let Some(label) = filter.label {
        let parameter = bind(rusqlite::types::Value::Text(label.into()));
        filters.push(format!(
            "EXISTS(SELECT 1 FROM json_each(coalesce(json_extract(t.body,'$.labels'),'[]')) WHERE type='text' AND value={parameter})"
        ));
    }
    if let Some(updated_since) = filter.updated_since {
        let parameter = bind(rusqlite::types::Value::Integer(updated_since));
        filters.push(format!(
            "coalesce(json_extract(t.body,'$.updated_at'),0)>={parameter}"
        ));
    }
    if let Some(fts) = fts {
        let parameter = bind(rusqlite::types::Value::Text(fts.into()));
        filters.push(if workspace.is_some() || repo.is_some() || ordered_search {
            // Evaluate MATCH once. A correlated rowid constraint still reopens
            // the virtual-table search for every member, and its work is not
            // reflected in SQLite's outer VM-step counter.
            format!("t.rowid IN(SELECT rowid FROM work_items_fts WHERE work_items_fts MATCH {parameter})")
        } else {
            format!("work_items_fts MATCH {parameter}")
        });
    }
    (
        format!("FROM {source} WHERE {}", filters.join(" AND ")),
        values,
    )
}

#[cfg(test)]
mod backup_lock_tests;
#[cfg(test)]
mod enhancement_lifecycle_tests;
#[cfg(test)]
mod item_query_tests;
#[cfg(test)]
mod logs_tests;

/// The most rows a page's `total` counts past its own. A listing of a log that
/// only grows must not walk all of it to answer every page.
const TOTAL_CAP: i64 = 10_000;

/// Rows matching `from_where` beyond a page, counted at most `cap` of them.
/// `(total, exact)`: a last page needs no count (it is what it shows), and a
/// count that reached `cap` is a floor, said so by `exact = false`.
fn bounded_total(
    conn: &Connection,
    from_where: &str,
    args: &[&dyn rusqlite::ToSql],
    shown: i64,
    has_more: bool,
    cap: i64,
) -> Result<(i64, bool)> {
    if !has_more {
        return Ok((shown, true));
    }
    let counted: i64 = conn.query_row(
        &format!("SELECT count(*) FROM (SELECT 1 {from_where} LIMIT {cap})"),
        args,
        |r| r.get(0),
    )?;
    Ok((counted.max(shown), counted < cap))
}

fn list_events(input: &Input<'_>) -> Result<String> {
    input.fields(&["limit", "after"])?;
    let limit = input.integer("limit", Some(100), 200)?;
    if limit == 0 {
        return Err(Error::invalid("limit must be at least one"));
    }
    let after = input.integer("after", Some(0), MAX_INTEGER)?;
    let mut stmt=input.conn.prepare("SELECT json_object('sequence',sequence,'kind',kind,'entity_id',entity_id,'revision',revision,'at',at,'payload',json(payload)),sequence,'' FROM work_events WHERE sequence>?1 ORDER BY sequence LIMIT ?2")?;
    let rows = collect_page(&mut stmt.query(params![after, limit + 1])?, limit)?;
    let shown = i64::try_from(rows.records.len()).map_err(|_| Error::invalid("page too large"))?;
    let (total, exact) = bounded_total(
        input.conn,
        "FROM work_events WHERE sequence>?1",
        &[&after],
        shown,
        rows.has_more,
        TOTAL_CAP,
    )?;
    let page = series_response(input.conn, rows, total, exact, after)?;
    // The high-water mark, so a host can name "the board as I scanned it".
    Ok(input.conn.query_row(
        "SELECT json_set(?1,'$.latest_sequence',(SELECT coalesce(max(sequence),0) FROM work_events))",
        [page],
        |r| r.get(0),
    )?)
}

/// An item's revisions, oldest first from `after_revision`, or with
/// `newest_first` the newest first from below `before_revision`: the latest
/// revision is one request of `limit: 1`, not a walk from revision 0.
fn history(input: &Input<'_>) -> Result<String> {
    input.fields(&[
        "id",
        "limit",
        "after_revision",
        "newest_first",
        "before_revision",
    ])?;
    let id = input.id("id")?;
    require_record(input, Entity::Item, Some(&id), true)?;
    let limit = input.integer("limit", Some(100), 200)?;
    if limit == 0 {
        return Err(Error::invalid("limit must be at least one"));
    }
    let newest_first = input.boolean("newest_first", false)?;
    if !newest_first && input.kind("before_revision")?.is_some() {
        return Err(Error::invalid("before_revision needs newest_first"));
    }
    if newest_first && input.kind("after_revision")?.is_some() {
        return Err(Error::invalid(
            "newest_first pages with before_revision, not after_revision",
        ));
    }
    let (select, bound, from_where) = if newest_first {
        (
            "SELECT body,revision,'' FROM work_revisions WHERE entity_type='item' AND entity_id=?1 AND revision<?2 ORDER BY revision DESC LIMIT ?3",
            input.integer("before_revision", Some(MAX_INTEGER), MAX_INTEGER)?,
            "FROM work_revisions WHERE entity_type='item' AND entity_id=?1 AND revision<?2",
        )
    } else {
        (
            "SELECT body,revision,'' FROM work_revisions WHERE entity_type='item' AND entity_id=?1 AND revision>?2 ORDER BY revision LIMIT ?3",
            input.integer("after_revision", Some(0), MAX_INTEGER)?,
            "FROM work_revisions WHERE entity_type='item' AND entity_id=?1 AND revision>?2",
        )
    };
    let mut stmt = input.conn.prepare(select)?;
    let rows = collect_page(&mut stmt.query(params![id, bound, limit + 1])?, limit)?;
    let shown = i64::try_from(rows.records.len()).map_err(|_| Error::invalid("page too large"))?;
    let (total, exact) = bounded_total(
        input.conn,
        from_where,
        &[&id, &bound],
        shown,
        rows.has_more,
        TOTAL_CAP,
    )?;
    series_response(input.conn, rows, total, exact, bound)
}

fn series_response(
    conn: &Connection,
    page: PageRows,
    total: i64,
    exact: bool,
    after: i64,
) -> Result<String> {
    let cursor = page
        .records
        .last()
        .map(|(_, sequence, _)| *sequence)
        .unwrap_or(after);
    let shown = i64::try_from(page.records.len()).map_err(|_| Error::invalid("page too large"))?;
    let docs = format!(
        "[{}]",
        page.records
            .into_iter()
            .map(|(body, _, _)| body)
            .collect::<Vec<_>>()
            .join(",")
    );
    Ok(conn.query_row("SELECT json_object('ok',json('true'),'items',json(?1),'total',?2,'total_exact',json(CASE WHEN ?6 THEN 'true' ELSE 'false' END),'shown',?3,'next_cursor',?4,'has_more',json(CASE WHEN ?5 THEN 'true' ELSE 'false' END))",params![docs,total,shown,cursor,page.has_more,exact],|r|r.get(0))?)
}

#[cfg(test)]
mod bounded_total_tests {
    use super::*;

    #[test]
    fn a_count_that_reaches_the_cap_is_a_floor_not_a_total() {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(
            "CREATE TABLE n(v INTEGER); INSERT INTO n VALUES (1),(2),(3),(4),(5),(6)",
        )
        .unwrap();
        let after = 0_i64;
        let (total, exact) =
            bounded_total(&conn, "FROM n WHERE v>?1", &[&after], 2, true, 4).unwrap();
        assert_eq!((total, exact), (4, false));
        let (total, exact) =
            bounded_total(&conn, "FROM n WHERE v>?1", &[&after], 2, true, 100).unwrap();
        assert_eq!((total, exact), (6, true));
        // A last page is exact without a count at all (no table needed).
        let (total, exact) = bounded_total(&conn, "FROM missing", &[], 2, false, 4).unwrap();
        assert_eq!((total, exact), (2, true));
    }
}

#[cfg(test)]
mod comparison_tests {
    use super::*;

    /// A copy that cannot be read for the comparison is neither current nor out
    /// of date: the outer result is an error, so the caller leaves the file where
    /// it is instead of spending a moved-aside slot on it.
    #[test]
    fn a_comparison_that_cannot_be_made_is_an_error_not_an_out_of_date_verdict() {
        let dir = std::env::temp_dir().join(format!("dc-store-compare-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let unreadable = dir.join("not-a-database.bak");
        std::fs::write(&unreadable, vec![0xA5u8; 8192]).unwrap();
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(
            "CREATE TABLE work_meta (id INTEGER PRIMARY KEY, version INTEGER NOT NULL);
             INSERT INTO work_meta VALUES (1, 11);",
        )
        .unwrap();
        let verdict = backup_is_current(&conn, &unreadable, Some(11), None);
        let _ = std::fs::remove_dir_all(&dir);
        let error = verdict.expect_err("a copy that cannot be read was given a verdict");
        assert!(error.contains("cannot be compared"), "{error}");
    }
}
