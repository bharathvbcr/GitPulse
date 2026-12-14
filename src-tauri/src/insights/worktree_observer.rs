//! Bounded passive plain-Git worktree observer for hookless agent sessions.
//!
//! Hook-capable hosts (Claude Code, Cursor, canary-verified Antigravity) write
//! exact `Observed` claims via `PreToolUse` / `PostToolUse` hooks. Hookless
//! agents (older Codex, OpenCode, standalone CLI sessions) never fire hooks,
//! leaving `file-claims.jsonl` blind to their edits.
//!
//! This observer closes that blind spot safely:
//! * Activates ONLY for trusted repositories (`claims::admitted`) that have at
//!   least one live non-hooked agent session (from [`super::live_sessions`]).
//! * Automatically pauses for a repository as soon as all hookless sessions in
//!   that repository exit.
//! * Scans worktrees using read-only plain-Git status (`gix_status` with
//!   `git_cli::STATUS_ARGV` fallback — never running Git write commands or
//!   modifying index files), bounded by scan interval and per-worktree file cap.
//! * Labels inferred claims with deterministic `run_id` prefixes
//!   (`inferred:<provider>:<pid>` for a single hookless session, or
//!   `inferred:shared:<worktree>` when multiple hookless agents share one
//!   worktree) while keeping `FILE_CLAIM_SCHEMA_VERSION = 1`.
//! * Skips paths already covered by active hook-observed claims so hook-capable
//!   hosts never get duplicate observer writes.
//! * Emits a non-blocking peer alert via [`crate::agent_mailbox::Mailbox`] and
//!   [`crate::alerts::try_offer`] when a hookless session dirties a file
//!   actively claimed by another session.

use super::claims::{self, ClaimSource, FileClaim, INFERRED_RUN_PREFIX, INFERRED_SHARED_PREFIX};
use super::{LiveSession, LiveWorktree};
use crate::agent_mailbox::{EnvelopeProvenance, Mailbox};
use crate::alerts::{Notice, Origin};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

/// Minimum interval between passive scans of the same worktree.
pub const DEFAULT_OBSERVER_INTERVAL: Duration = Duration::from_secs(5);

/// Maximum number of dirty/untracked paths captured per worktree in a single
/// observer snapshot so large repositories never spike CPU or disk I/O.
pub const MAX_OBSERVER_FILES_PER_WORKTREE: usize = 256;

/// Channel label used when emitting contention alerts to the notification bridge.
pub const OBSERVER_ALERT_CHANNEL: &str = "worktree_observer";

/// A contention event detected when a hookless session dirties a path actively
/// claimed by another session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PeerContentionAlert {
    pub holder_session_id: String,
    pub worktree: String,
    pub path: String,
    pub inferred_run_id: String,
    pub message: String,
}

/// Summary of one passive observer pass over a repository.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ObserverPassReport {
    /// True when the repository is actively observed (at least one live
    /// hookless session in a trusted repository).
    pub active: bool,
    /// True when the repository was skipped because it is not trusted.
    pub skipped_untrusted: bool,
    /// True when the observer paused this repository because no hookless
    /// sessions are currently running in it.
    pub paused: bool,
    /// Number of worktrees scanned in this pass.
    pub worktrees_scanned: usize,
    /// Number of newly appended inferred claims written to `file-claims.jsonl`.
    pub claims_written: usize,
    /// Number of non-blocking peer contention alerts emitted.
    pub alerts_emitted: usize,
}

/// Sink for non-blocking peer contention alerts (injectable for unit tests).
pub trait ObserverAlertSink {
    fn emit(&mut self, alert: &PeerContentionAlert);
}

/// Production alert sink: deposits a non-blocking peer alert into the claiming
/// session's [`Mailbox`] and offers a [`Notice`] through [`crate::alerts::try_offer`].
pub struct BridgeAndMailboxAlertSink {
    mailbox: Option<Mailbox>,
}

impl BridgeAndMailboxAlertSink {
    pub fn default_sink() -> Self {
        Self {
            mailbox: Mailbox::at_default().ok(),
        }
    }
}

impl ObserverAlertSink for BridgeAndMailboxAlertSink {
    fn emit(&mut self, alert: &PeerContentionAlert) {
        if let Some(mailbox) = &self.mailbox {
            let req_id = contention_request_id(
                &alert.holder_session_id,
                &alert.worktree,
                &alert.path,
                &alert.inferred_run_id,
            );
            let provenance = EnvelopeProvenance::PeerAgent {
                msg_id: req_id.clone(),
                from_peer: alert.inferred_run_id.clone(),
                provider: "worktree-observer".to_owned(),
                branch: String::new(),
                thread_key: format!("contention:{}", alert.path),
                hop: 0,
                max_hops: 1,
                truncated_in_bus: false,
                repo_root: alert.worktree.clone(),
            };
            let _ = mailbox.deposit_peer_or_overflow(
                &alert.holder_session_id,
                &req_id,
                &alert.message,
                provenance,
                SystemTime::now(),
            );
        }

        let notice = Notice {
            key: format!("observer-{}", sanitize_token(&alert.holder_session_id, 48)),
            origin: Origin::Hook,
            label: "Waylode Collision Radar".to_owned(),
            place: Some(alert.worktree.clone()),
            event: Some("agent_needs_input"),
            detail: Some(alert.message.clone()),
            is_agent: true,
            channel: OBSERVER_ALERT_CHANNEL,
            subject: Some(alert.path.clone()),
            subagent: false,
            agent_id: None,
            fully_idle: None,
            provider_session_id: Some(alert.holder_session_id.clone()),
        };
        let _ = crate::alerts::try_offer(notice);
    }
}

/// Returns true when `session` is a non-hooked agent session that requires
/// passive worktree observation.
///
/// Hook-capable hosts (`claude`, `cursor`, `antigravity`, `agy`) and any
/// session that already has an active `ClaimSource::Observed` claim in the
/// store are excluded so hook-capable sessions are never double-tracked.
pub fn is_hookless_session(
    session: &LiveSession,
    active_observed_sessions: &HashSet<String>,
) -> bool {
    if let Some(sid) = session
        .session_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        if active_observed_sessions.contains(sid) {
            return false;
        }
    }
    let kind = session.kind.trim().to_ascii_lowercase();
    !matches!(kind.as_str(), "claude" | "cursor" | "antigravity" | "agy")
}

/// Builds the deterministic `run_id` for a worktree's hookless sessions:
/// * 1 hookless session -> `inferred:<provider>:<pid>`
/// * >= 2 hookless sessions -> `inferred:shared:<worktree>` (explicitly
///   ambiguous rather than guessing a single session ID).
pub fn inferred_run_id_for_worktree(worktree: &Path, hookless: &[&LiveSession]) -> Option<String> {
    match hookless {
        [] => None,
        [single] => {
            let provider = sanitize_token(&single.kind, 32);
            let provider = if provider.is_empty() {
                "agent".to_owned()
            } else {
                provider
            };
            Some(format!("{INFERRED_RUN_PREFIX}{provider}:{}", single.pid))
        }
        _ => {
            let label = worktree
                .file_name()
                .and_then(|n| n.to_str())
                .map(|n| sanitize_token(n, 48))
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| "worktree".to_owned());
            Some(format!("{INFERRED_SHARED_PREFIX}{label}"))
        }
    }
}

/// Parses NUL-separated `git status --porcelain=v1 -u -z` output into
/// repo-relative dirty/untracked file paths, bounded to `max_files`.
pub fn parse_porcelain_z_paths(porcelain_z: &str, max_files: usize) -> Vec<String> {
    if porcelain_z.is_empty() || max_files == 0 {
        return Vec::new();
    }
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    let mut fields = porcelain_z.split('\0').peekable();
    while let Some(record) = fields.next() {
        if record.is_empty() {
            continue;
        }
        let bytes = record.as_bytes();
        if bytes.len() < 4 || bytes[2] != b' ' {
            continue;
        }
        let x = bytes[0];
        let y = bytes[1];
        let path_part = &record[3..];
        if let Ok(rel) = claims::normalize_rel(path_part) {
            if seen.insert(rel.clone()) {
                out.push(rel);
                if out.len() >= max_files {
                    break;
                }
            }
        }
        // Renames ('R') and copies ('C') carry a second NUL-terminated
        // source path immediately following the destination path.
        if matches!(x, b'R' | b'C') || matches!(y, b'R' | b'C') {
            let _ = fields.next();
        }
    }
    out
}

/// Read-only plain-Git status snapshot for `worktree`, bounded to `max_files`.
/// Never runs git write commands or mutates index files.
pub fn snapshot_dirty_paths_readonly(
    worktree: &Path,
    max_files: usize,
) -> Result<Vec<String>, String> {
    if !worktree.is_dir() {
        return Ok(Vec::new());
    }
    let text = match crate::engine::gix_status::porcelain_v1_z(worktree, None) {
        Ok(crate::engine::gix_status::GixStatus::Porcelain(s)) => s,
        Ok(crate::engine::gix_status::GixStatus::Fallback(_)) | Err(_) => {
            crate::engine::git_cli::git_text_shared(worktree, crate::engine::git_cli::STATUS_ARGV)
                .map_err(|err| err.into_message())?
        }
    };
    Ok(parse_porcelain_z_paths(&text, max_files))
}

#[derive(Default)]
struct RepoObserverState {
    last_scan_ms: HashMap<PathBuf, u64>,
    last_dirty: HashMap<PathBuf, HashSet<String>>,
    alerted_contentions: HashSet<(String, String, String, String)>,
}

/// Stateful, bounded passive worktree observer across repositories.
pub struct WorktreeObserver {
    interval_ms: u64,
    max_files_per_worktree: usize,
    active_repos: HashMap<PathBuf, RepoObserverState>,
}

impl Default for WorktreeObserver {
    fn default() -> Self {
        Self::new(DEFAULT_OBSERVER_INTERVAL, MAX_OBSERVER_FILES_PER_WORKTREE)
    }
}

impl WorktreeObserver {
    pub fn new(interval: Duration, max_files_per_worktree: usize) -> Self {
        let interval_ms = u64::try_from(interval.as_millis()).unwrap_or(u64::MAX);
        Self {
            interval_ms,
            max_files_per_worktree: max_files_per_worktree.max(1),
            active_repos: HashMap::new(),
        }
    }

    /// Returns true if the passive observer is currently active for `repo_root`.
    pub fn is_repo_active(&self, repo_root: &Path) -> bool {
        self.active_repos.contains_key(&canonical_key(repo_root))
    }

    /// Runs one bounded observer pass over `repo_root` using `worktrees` from
    /// [`super::live_sessions::attribute`] and the default read-only Git status
    /// reader.
    pub fn observe_repo_at(
        &mut self,
        repo_root: &Path,
        worktrees: &[LiveWorktree],
        now_ms: u64,
        alert_sink: &mut dyn ObserverAlertSink,
    ) -> Result<ObserverPassReport, String> {
        let max_files = self.max_files_per_worktree;
        self.observe_repo_with(repo_root, worktrees, now_ms, alert_sink, |wt| {
            snapshot_dirty_paths_readonly(wt, max_files)
        })
    }

    /// [`Self::observe_repo_at`] with an injectable read-only status reader for
    /// deterministic unit tests.
    pub fn observe_repo_with<F>(
        &mut self,
        repo_root: &Path,
        worktrees: &[LiveWorktree],
        now_ms: u64,
        alert_sink: &mut dyn ObserverAlertSink,
        mut read_dirty: F,
    ) -> Result<ObserverPassReport, String>
    where
        F: FnMut(&Path) -> Result<Vec<String>, String>,
    {
        let repo_key = canonical_key(repo_root);
        // Guardrail: never inspect or write claims for untrusted repositories.
        if !claims::admitted(repo_root)? {
            self.active_repos.remove(&repo_key);
            return Ok(ObserverPassReport {
                skipped_untrusted: true,
                ..ObserverPassReport::default()
            });
        }

        let unified = claims::read_unified(repo_root, now_ms)?;
        if unified.untrusted {
            self.active_repos.remove(&repo_key);
            return Ok(ObserverPassReport {
                skipped_untrusted: true,
                ..ObserverPassReport::default()
            });
        }

        let active_observed_sessions: HashSet<String> = unified
            .rows
            .iter()
            .filter(|c| c.source == ClaimSource::Observed)
            .filter_map(|c| c.session_id.as_deref())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .collect();

        // Collect worktrees that currently have at least one live hookless session.
        let mut targets: Vec<(PathBuf, String)> = Vec::new();
        for wt in worktrees {
            let wt_path = PathBuf::from(wt.path.trim());
            if wt.path.trim().is_empty() {
                continue;
            }
            let hookless: Vec<&LiveSession> = wt
                .sessions
                .iter()
                .filter(|s| is_hookless_session(s, &active_observed_sessions))
                .collect();
            if let Some(run_id) = inferred_run_id_for_worktree(&wt_path, &hookless) {
                targets.push((wt_path, run_id));
            }
        }

        // Auto-pause when no hookless sessions remain in this repository.
        if targets.is_empty() {
            let was_active = self.active_repos.remove(&repo_key).is_some();
            return Ok(ObserverPassReport {
                active: false,
                paused: was_active,
                ..ObserverPassReport::default()
            });
        }

        let state = self.active_repos.entry(repo_key).or_default();
        let mut report = ObserverPassReport {
            active: true,
            ..ObserverPassReport::default()
        };

        for (wt_path, run_id) in targets {
            let wt_key = canonical_key(&wt_path);
            if let Some(&prev_ms) = state.last_scan_ms.get(&wt_key) {
                if now_ms.saturating_sub(prev_ms) < self.interval_ms {
                    continue;
                }
            }
            state.last_scan_ms.insert(wt_key.clone(), now_ms);
            report.worktrees_scanned += 1;

            let mut dirty = read_dirty(&wt_path)?;
            dirty.truncate(self.max_files_per_worktree);

            let prev_dirty = state.last_dirty.entry(wt_key.clone()).or_default();
            let newly_dirty: Vec<String> = dirty
                .iter()
                .filter(|p| !prev_dirty.contains(*p))
                .cloned()
                .collect();

            // Write inferred claims for dirty paths not already covered by an
            // active hook-observed claim in this worktree.
            let written = claims::record_inferred_claims(&wt_path, &run_id, &dirty, now_ms)?;
            report.claims_written += written;

            // Emit non-blocking peer contention alerts whenever a hookless
            // session dirties a file actively claimed by another session.
            let candidates = if newly_dirty.is_empty() {
                &dirty
            } else {
                &newly_dirty
            };
            for path in candidates {
                for claim in active_peer_claims_for_path(&unified.rows, path) {
                    let Some(holder_sid) = claim
                        .session_id
                        .as_deref()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                    else {
                        continue;
                    };
                    let alert_key = (
                        holder_sid.to_owned(),
                        wt_path.display().to_string(),
                        path.clone(),
                        run_id.clone(),
                    );
                    if !state.alerted_contentions.insert(alert_key) {
                        continue;
                    }
                    let message = if run_id.starts_with(INFERRED_SHARED_PREFIX) {
                        format!(
                            "Contention alert: multiple hookless agents in {} modified `{path}`, which your session ({holder_sid}) actively claims ({run_id}).",
                            wt_path.display()
                        )
                    } else {
                        format!(
                            "Contention alert: hookless agent `{run_id}` in {} modified `{path}`, which your session ({holder_sid}) actively claims.",
                            wt_path.display()
                        )
                    };
                    let alert = PeerContentionAlert {
                        holder_session_id: holder_sid.to_owned(),
                        worktree: wt_path.display().to_string(),
                        path: path.clone(),
                        inferred_run_id: run_id.clone(),
                        message,
                    };
                    alert_sink.emit(&alert);
                    report.alerts_emitted += 1;
                }
            }

            *prev_dirty = dirty.into_iter().collect();
        }

        Ok(report)
    }
}

fn active_peer_claims_for_path<'a>(rows: &'a [FileClaim], path: &str) -> Vec<&'a FileClaim> {
    let mut out = Vec::new();
    let mut seen_sessions = HashSet::new();
    for claim in rows.iter().rev() {
        if claim.path != path {
            continue;
        }
        let is_exact_peer = claim.source == ClaimSource::Observed
            || claim
                .run_id
                .as_deref()
                .is_some_and(|r| r.starts_with("lane:"));
        if !is_exact_peer {
            continue;
        }
        if let Some(sid) = claim
            .session_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            if seen_sessions.insert(sid.to_owned()) {
                out.push(claim);
            }
        }
    }
    out
}

fn canonical_key(path: &Path) -> PathBuf {
    std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
}

fn sanitize_token(raw: &str, max_len: usize) -> String {
    raw.trim()
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c.to_ascii_lowercase()
            } else {
                '-'
            }
        })
        .take(max_len)
        .collect::<String>()
        .trim_matches('-')
        .to_owned()
}

fn contention_request_id(holder_sid: &str, worktree: &str, path: &str, run_id: &str) -> String {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for part in [holder_sid, worktree, path, run_id] {
        for b in part.bytes() {
            hash ^= u64::from(b);
            hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
        }
        hash ^= 0xff;
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    format!("observer-contention-{hash:016x}")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::git_in;
    use tempfile::TempDir;

    fn make_session(kind: &str, pid: u32, cwd: &Path, session_id: Option<&str>) -> LiveSession {
        LiveSession {
            kind: kind.to_owned(),
            pid,
            entrypoint: "cli".to_owned(),
            status: "busy".to_owned(),
            cwd: cwd.display().to_string(),
            tree: None,
            run_id: None,
            parent_pid: None,
            session_id: session_id.map(str::to_owned),
            proc_start: None,
            registry_cwd: None,
            start_us: None,
            is_caller: false,
            ide_hosted: false,
            terminal_session_id: None,
        }
    }

    fn init_repo(trusted: bool) -> (TempDir, PathBuf) {
        if trusted {
            let dir = crate::test_support::git_repo();
            let repo = dir.path().to_path_buf();
            std::fs::write(repo.join("a.rs"), "fn main() {}\n").unwrap();
            git_in(&repo, &["add", "."]);
            git_in(&repo, &["commit", "-m", "init"]);
            (dir, repo)
        } else {
            let dir = tempfile::tempdir().unwrap();
            let repo = dir.path().join("repo");
            std::fs::create_dir_all(&repo).unwrap();
            git_in(&repo, &["--no-pager", "init", "-b", "main"]);
            git_in(&repo, &["config", "user.email", "test@example.com"]);
            git_in(&repo, &["config", "user.name", "Test"]);
            std::fs::write(repo.join("a.rs"), "fn main() {}\n").unwrap();
            git_in(&repo, &["add", "."]);
            git_in(&repo, &["commit", "-m", "init"]);
            crate::test_support::name_a_program(&repo);
            (dir, repo)
        }
    }

    #[derive(Default)]
    struct RecordingSink {
        alerts: Vec<PeerContentionAlert>,
    }

    impl ObserverAlertSink for RecordingSink {
        fn emit(&mut self, alert: &PeerContentionAlert) {
            self.alerts.push(alert.clone());
        }
    }

    #[test]
    fn parse_porcelain_z_handles_modified_untracked_renames_and_cap() {
        let raw = " M src/lib.rs\0?? notes/new.md\0R  new_name.rs\0old_name.rs\0A  added.rs\0";
        let all = parse_porcelain_z_paths(raw, 10);
        assert_eq!(
            all,
            vec!["src/lib.rs", "notes/new.md", "new_name.rs", "added.rs"]
        );
        let capped = parse_porcelain_z_paths(raw, 2);
        assert_eq!(capped, vec!["src/lib.rs", "notes/new.md"]);
    }

    #[test]
    fn untrusted_repo_is_skipped_and_never_creates_claims() {
        let (_dir, repo) = init_repo(false);
        std::fs::write(repo.join("a.rs"), "fn main() { println!(\"dirty\"); }\n").unwrap();
        let worktrees = vec![LiveWorktree {
            path: repo.display().to_string(),
            sessions: vec![make_session("opencode", 4242, &repo, None)],
            children: Vec::new(),
            children_truncated: false,
        }];
        let mut observer = WorktreeObserver::new(Duration::from_secs(0), 256);
        let mut sink = RecordingSink::default();
        let report = observer
            .observe_repo_at(&repo, &worktrees, 1_000, &mut sink)
            .unwrap();
        assert!(report.skipped_untrusted);
        assert!(!report.active);
        assert_eq!(report.claims_written, 0);
        assert!(!observer.is_repo_active(&repo));
        let store = claims::store_path(&repo.join(".git"));
        assert!(
            !store.exists(),
            "untrusted repo must not create claims store"
        );
    }

    #[test]
    fn single_hookless_agent_writes_inferred_claim_and_pauses_when_stopped() {
        let (_dir, repo) = init_repo(true);
        std::fs::write(repo.join("a.rs"), "fn main() { println!(\"edited\"); }\n").unwrap();
        std::fs::write(repo.join("untracked.rs"), "pub fn x() {}\n").unwrap();

        let worktrees = vec![LiveWorktree {
            path: repo.display().to_string(),
            sessions: vec![make_session("codex", 7777, &repo, None)],
            children: Vec::new(),
            children_truncated: false,
        }];
        let mut observer = WorktreeObserver::new(Duration::from_secs(5), 256);
        let mut sink = RecordingSink::default();
        let now = claims::now_ms();
        let report = observer
            .observe_repo_at(&repo, &worktrees, now, &mut sink)
            .unwrap();
        assert!(report.active);
        assert_eq!(report.worktrees_scanned, 1);
        assert_eq!(report.claims_written, 2);
        assert!(observer.is_repo_active(&repo));

        let read = claims::read_unified(&repo, now).unwrap();
        assert_eq!(read.rows.len(), 2);
        for row in &read.rows {
            assert_eq!(row.source, ClaimSource::Declared);
            assert_eq!(row.run_id.as_deref(), Some("inferred:codex:7777"));
        }

        // Stopping all hookless agents pauses the observer for this repository.
        let paused_report = observer
            .observe_repo_at(&repo, &[], now + 6_000, &mut sink)
            .unwrap();
        assert!(!paused_report.active);
        assert!(paused_report.paused);
        assert!(!observer.is_repo_active(&repo));
    }

    #[test]
    fn multiple_hookless_agents_produce_shared_worktree_attribution() {
        let (_dir, repo) = init_repo(true);
        std::fs::write(repo.join("a.rs"), "fn main() { /* both */ }\n").unwrap();
        let worktrees = vec![LiveWorktree {
            path: repo.display().to_string(),
            sessions: vec![
                make_session("codex", 1001, &repo, None),
                make_session("opencode", 1002, &repo, None),
            ],
            children: Vec::new(),
            children_truncated: false,
        }];
        let mut observer = WorktreeObserver::new(Duration::from_secs(0), 256);
        let mut sink = RecordingSink::default();
        let now = claims::now_ms();
        let report = observer
            .observe_repo_at(&repo, &worktrees, now, &mut sink)
            .unwrap();
        assert_eq!(report.claims_written, 1);

        let read = claims::read_unified(&repo, now).unwrap();
        assert_eq!(read.rows.len(), 1);
        assert!(
            read.rows[0]
                .run_id
                .as_deref()
                .is_some_and(|r| r.starts_with(INFERRED_SHARED_PREFIX)),
            "{:?}",
            read.rows[0].run_id
        );
        assert!(claims::is_inferred_shared_claim(&read.rows[0]));
    }

    #[test]
    fn active_hook_claim_prevents_duplicate_observer_write_and_triggers_peer_alert() {
        let (_dir, repo) = init_repo(true);
        let now = claims::now_ms();
        // Hook-capable Claude session claims `a.rs`.
        claims::record_observed(
            &repo,
            "claude-sess-1",
            "a.rs",
            &repo.display().to_string(),
            now,
        )
        .unwrap();

        // Hookless OpenCode modifies `a.rs` in the same checkout.
        std::fs::write(repo.join("a.rs"), "fn main() { /* contention */ }\n").unwrap();
        let worktrees = vec![LiveWorktree {
            path: repo.display().to_string(),
            sessions: vec![
                make_session("claude", 2001, &repo, Some("claude-sess-1")),
                make_session("opencode", 2002, &repo, None),
            ],
            children: Vec::new(),
            children_truncated: false,
        }];
        let mut observer = WorktreeObserver::new(Duration::from_secs(0), 256);
        let mut sink = RecordingSink::default();
        let report = observer
            .observe_repo_at(&repo, &worktrees, now + 100, &mut sink)
            .unwrap();
        // No duplicate inferred claim written because `a.rs` is already covered
        // by an active Observed claim in this worktree.
        assert_eq!(report.claims_written, 0);
        // Non-blocking peer contention alert emitted for the claiming session.
        assert_eq!(report.alerts_emitted, 1);
        assert_eq!(sink.alerts.len(), 1);
        assert_eq!(sink.alerts[0].holder_session_id, "claude-sess-1");
        assert_eq!(sink.alerts[0].path, "a.rs");
        assert_eq!(sink.alerts[0].inferred_run_id, "inferred:opencode:2002");
    }
}
