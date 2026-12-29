// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Keeps the usage the spend caps are judged on up to date while they stop
//! agents.
//!
//! [`super::spend::judge`] reads what is recorded in the ledger, and usage is
//! recorded only by a catch-up. The page's timers are throttled or stopped
//! while its window is hidden, and agents are not, so the app process asks:
//! once a minute, one thread, one repository after another. While the person
//! has not turned stopping on, a turn of the loop reads that one settings file
//! and nothing else.

use super::spend;
use crate::mavi::MaviState;
use crate::terminal::TerminalSessions;
use crate::watcher::WatcherState;
use crate::workbench::WorkbenchState;
use std::collections::HashSet;
use std::path::PathBuf;
use std::time::Duration;

const SERVICE: &str = "spend-refresh";

/// How often the usage is read. No shorter than the interval in which
/// `ingest::catch_up_coalesced` answers from its last pass.
const EVERY: Duration = Duration::from_secs(60);

/// Tells the page that usage was read, so what it shows of it is read again.
pub(crate) const USAGE_READ_EVENT: &str = "spend-usage-read";

/// What the loop asks of the app. Tests supply their own.
trait Host {
    /// Whether the caps stop agents now.
    fn enforced(&self) -> bool;
    /// Folders an agent may be spending in, and those open in the app.
    fn folders(&self) -> Vec<String>;
    /// Records the usage added in `repo`, and returns when that is done or cut
    /// short.
    fn catch_up(&self, repo: &str);
    fn announce(&self);
    /// The app is quitting.
    fn closed(&self) -> bool;
}

/// The trusted repositories `folders` are in, each once: a pass over one
/// checkout reads every worktree of its repository.
fn repositories(folders: &[String]) -> Vec<PathBuf> {
    let mut seen = HashSet::new();
    folders
        .iter()
        .filter_map(|folder| {
            let root = spend::resolve_git_root_from_path(folder)?;
            let repo = crate::engine::git_cli::validate_repo(&root).ok()?;
            let (_, common) = crate::repository_trust::git_directories(&repo).ok()?;
            seen.insert(common).then_some(repo)
        })
        .collect()
}

/// One turn of the loop.
fn tick(host: &impl Host) {
    if !host.enforced() {
        return;
    }
    let mut read = false;
    for repo in repositories(&host.folders()) {
        // A turn over many repositories can take minutes.
        if host.closed() || !host.enforced() {
            break;
        }
        host.catch_up(&repo.to_string_lossy());
        read = true;
    }
    if read {
        host.announce();
    }
}

/// Turns until the app quits. The next one starts `every` after the last ended,
/// so two never overlap.
fn run(host: &impl Host, every: Duration) {
    loop {
        std::thread::sleep(every);
        if host.closed() {
            return;
        }
        tick(host);
    }
}

struct AppHost {
    app: tauri::AppHandle,
    workbench: WorkbenchState,
    watcher: WatcherState,
    terminals: TerminalSessions,
    threads: MaviState,
}

impl Host for AppHost {
    fn enforced(&self) -> bool {
        matches!(
            spend::load_enforcement_in_dir(spend::effective_config_dir().as_deref()),
            Ok(Some(_))
        )
    }

    fn folders(&self) -> Vec<String> {
        let mut folders = self.watcher.watched_roots();
        folders.extend(self.threads.live_local_roots());
        // Asking a terminal host that is not connected would start one.
        if cfg!(not(unix)) || self.terminals.host_pid().is_some() {
            match crate::terminal::list_sessions(&self.terminals) {
                Ok(sessions) => folders.extend(sessions.into_iter().flat_map(|s| [s.repo, s.cwd])),
                Err(error) => {
                    log::debug!(target: "spend", "terminal sessions could not be listed: {error}");
                }
            }
        }
        // Agents seen by the host-load scan: background runs, and those started
        // outside the app, whose hooks ask about the caps too.
        if let Some(procs) = crate::sysload::status().procs {
            folders.extend(procs.sessions.into_iter().filter_map(|s| s.cwd));
        }
        folders
    }

    fn catch_up(&self, repo: &str) {
        // Bounded, and it leaves its outcome in the ledger. What was recorded
        // before a pass failed still counts.
        let _ = crate::ingest::catch_up_coalesced(repo);
    }

    fn announce(&self) {
        use tauri::Emitter as _;
        if let Err(error) = self.app.emit(USAGE_READ_EVENT, ()) {
            log::warn!(target: "spend", "{USAGE_READ_EVENT} emit failed: {error}");
        }
    }

    fn closed(&self) -> bool {
        self.workbench.check_open().is_err()
    }
}

/// Starts the loop. Called once, from the app's setup.
pub(crate) fn install(
    app: tauri::AppHandle,
    workbench: WorkbenchState,
    watcher: WatcherState,
    terminals: TerminalSessions,
    threads: MaviState,
) {
    let host = AppHost {
        app,
        workbench,
        watcher,
        terminals,
        threads,
    };
    if let Err(error) = crate::supervisor::spawn_service(SERVICE, move || run(&host, EVERY)) {
        log::warn!(target: "spend", "usage is not read in the background: {error}");
        crate::supervisor::note_degraded(SERVICE, &error.to_string());
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::{git_repo, name_a_program, repo_with_worktrees, trust_repo};
    use std::path::Path;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::sync::Mutex;

    #[derive(Default)]
    struct Fake {
        folders: Vec<String>,
        /// Passes after which the caps no longer stop agents.
        enforced_for: usize,
        /// Passes after which the app quits; never when `None`.
        closes_after: Option<usize>,
        listed: AtomicUsize,
        read: Mutex<Vec<PathBuf>>,
        told: AtomicUsize,
        busy: AtomicBool,
        overlapped: AtomicBool,
    }

    impl Fake {
        fn passes(&self) -> usize {
            self.read.lock().unwrap().len()
        }
    }

    impl Host for Fake {
        fn enforced(&self) -> bool {
            self.passes() < self.enforced_for
        }
        fn folders(&self) -> Vec<String> {
            if self.busy.load(Ordering::SeqCst) {
                self.overlapped.store(true, Ordering::SeqCst);
            }
            self.listed.fetch_add(1, Ordering::SeqCst);
            self.folders.clone()
        }
        fn catch_up(&self, repo: &str) {
            if self.busy.swap(true, Ordering::SeqCst) {
                self.overlapped.store(true, Ordering::SeqCst);
            }
            std::thread::yield_now();
            self.read.lock().unwrap().push(repo.into());
            self.busy.store(false, Ordering::SeqCst);
        }
        fn announce(&self) {
            self.told.fetch_add(1, Ordering::SeqCst);
        }
        fn closed(&self) -> bool {
            self.closes_after.is_some_and(|n| self.passes() >= n)
        }
    }

    fn text(path: &Path) -> String {
        path.to_string_lossy().into_owned()
    }

    #[test]
    fn nothing_is_listed_read_or_told_while_the_caps_do_not_stop_agents() {
        let repo = git_repo();
        let host = Fake {
            folders: vec![text(repo.path())],
            ..Fake::default()
        };
        tick(&host);
        assert_eq!(host.listed.load(Ordering::SeqCst), 0);
        assert_eq!(host.passes(), 0);
        assert_eq!(host.told.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn each_trusted_repository_is_read_once_and_the_page_is_told_once() {
        let (main, _parent, linked) = repo_with_worktrees(1);
        trust_repo(main.path());
        let inside = main.path().join("src");
        std::fs::create_dir(&inside).unwrap();
        let other = git_repo();
        let untrusted = tempfile::tempdir().unwrap();
        // `git_in` would trust what it creates.
        crate::test_support::git_stdout(untrusted.path(), &["init", "-q"]);
        name_a_program(untrusted.path());
        let plain = tempfile::tempdir().unwrap();
        let host = Fake {
            folders: vec![
                text(&inside),
                text(main.path()),
                text(&linked[0]),
                text(untrusted.path()),
                text(plain.path()),
                text(&plain.path().join("gone")),
                String::new(),
                text(other.path()),
            ],
            enforced_for: usize::MAX,
            ..Fake::default()
        };
        tick(&host);
        assert_eq!(
            *host.read.lock().unwrap(),
            [
                main.path().canonicalize().unwrap(),
                other.path().canonicalize().unwrap()
            ]
        );
        assert_eq!(host.told.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn with_no_repository_to_read_the_page_is_not_told() {
        let host = Fake {
            enforced_for: usize::MAX,
            ..Fake::default()
        };
        tick(&host);
        assert_eq!(host.listed.load(Ordering::SeqCst), 1);
        assert_eq!(host.told.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn a_turn_ends_early_when_stopping_is_turned_off_or_the_app_quits() {
        let (a, b) = (git_repo(), git_repo());
        let folders = vec![text(a.path()), text(b.path())];
        for (enforced_for, closes_after) in [(1, None), (usize::MAX, Some(1))] {
            let host = Fake {
                folders: folders.clone(),
                enforced_for,
                closes_after,
                ..Fake::default()
            };
            tick(&host);
            assert_eq!(host.passes(), 1);
            assert_eq!(host.told.load(Ordering::SeqCst), 1);
        }
    }

    #[test]
    fn turns_follow_one_another_and_end_when_the_app_quits() {
        let (a, b) = (git_repo(), git_repo());
        let host = Fake {
            folders: vec![text(a.path()), text(b.path())],
            enforced_for: usize::MAX,
            closes_after: Some(6),
            ..Fake::default()
        };
        run(&host, Duration::ZERO);
        assert_eq!(host.passes(), 6);
        assert_eq!(host.listed.load(Ordering::SeqCst), 3);
        assert_eq!(host.told.load(Ordering::SeqCst), 3);
        assert!(!host.overlapped.load(Ordering::SeqCst));
    }
}
