// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Process-global environment overrides that cannot outlive the test.
//!
//! # Why this exists
//!
//! An environment variable is one slot shared by every thread in the test
//! binary. Eighteen call sites used to install an override and undo it on the
//! last line of the test body:
//!
//! ```ignore
//! std::env::set_var("GITPULSE_MANVI_BIN", fake.display().to_string());
//! let msg = resolve_binary_absence();
//! std::env::remove_var("GITPULSE_MANVI_BIN");
//! assert!(msg.contains("not a file"));
//! ```
//!
//! which works exactly until the body fails before reaching the last line —
//! and the body is a test, so failing is the one thing it is built to do. The
//! panic skips the restore, unwinding drops whatever `TempDir` the override
//! pointed into, and the value stays installed for every later test in the
//! process. That is not a hypothetical: the sidecar's fake-binary override
//! leaked exactly this way, and one slow test became nineteen failures across
//! terminal, `tool_install`, workbench and firebase, each reading
//! `could not start …/profile-sidecar: No such file or directory` and each
//! passing when run on its own, which is what makes the class so expensive to
//! diagnose — the damage never surfaces where it is caused.
//!
//! [`bind_env`] is the fix in the shape this crate already uses for the two
//! binary overrides (`harness::sidecar::bind_test_binary` and
//! `devmap::cli::bind_test_binary`): undoing the override is a `Drop`,
//! so it runs on the failing path and the successful one alike, and there is no
//! last line to forget.
//!
//! # What it restores
//!
//! The *previous value*, not "nothing". The hand-rolled sites mostly ended in
//! `remove_var`, which is only accidentally correct: it is right when the
//! variable started out unset and silently destroys a real one otherwise. A
//! developer with `GITPULSE_DEVMAP_BIN` exported lost it for the rest of the
//! run. `Drop` here puts back exactly what was there, including absence.
//!
//! # Why a serial is required to get one (and why there is only one)
//!
//! Restoring reliably is only half the contract. Two tests that set the same
//! variable in parallel interleave regardless of how carefully each one cleans
//! up, and the loser reads the winner's value — or, worse, reads the
//! developer's real environment and asserts against whatever happens to be on
//! the machine. So the only way to obtain a binding is to hand it a serial
//! guard, which makes "I forgot to serialize" a compile error rather than a
//! race that shows up once a fortnight in CI. The binding borrows that guard,
//! so the guard cannot be released while the override is still installed.
//!
//! # Why this file is included twice
//!
//! `gitpulsed` is a separate bin crate and cannot see `waylode_lib`'s
//! `#[cfg(test)]` items, but it overrides `GITPULSE_TRANSCRIPT_ROOT` the same
//! way and leaks it the same way. It includes this file with `#[path]` — the
//! idiom `tests/common/process_trust.rs` already uses across two integration
//! tests — so the guarantee is one implementation rather than two that drift.

// Each including crate uses a subset of the API: `gitpulsed` only ever sets a
// variable, so `remove` and `invalidating` are dead code there. The alternative
// is a second, smaller copy of this file, which is the duplication this module
// exists to remove.
#![allow(dead_code)]

use std::ffi::{OsStr, OsString};

/// Proof that the holder owns the process's one environment lock.
///
/// Obtained only from [`env_serial`], and [`bind_env`] takes exactly this type,
/// so "I forgot to serialize" and "I serialized against a lock nothing else
/// takes" are both compile errors. This used to be a trait implemented for any
/// `MutexGuard<()>`, which let six unrelated locks (the sidecar serial, the
/// tool-config lock, lappi's, the hooks notify lock, ingest's and `gitpulsed`'s)
/// all count as "the" serial while serializing nothing against each other: a
/// reader holding one saw another test's `GITPULSE_TOOL_CONFIG` mid-flight.
///
/// Reentrant on the owning thread: a test that holds the lock across a call
/// that takes it again (every sidecar call does) must not deadlock against
/// itself. `std::sync::ReentrantLock` is unstable, so the depth count is the
/// reentrancy. Not `Send`: ownership is the thread's.
pub(crate) struct EnvGuard {
    _not_send: std::marker::PhantomData<*const ()>,
}

/// Who has the lock, and since when.
struct EnvOwner {
    thread: std::thread::Thread,
    depth: usize,
    since: std::time::Instant,
}

static ENV_OWNER: std::sync::Mutex<Option<EnvOwner>> = std::sync::Mutex::new(None);
static ENV_RELEASED: std::sync::Condvar = std::sync::Condvar::new();

/// How long a thread waits for one owner. A test that holds the lock while it waits
/// for a thread that needs it would otherwise block the whole run without a word.
const ENV_WAIT: std::time::Duration = std::time::Duration::from_secs(10 * 60);

fn env_owner() -> std::sync::MutexGuard<'static, Option<EnvOwner>> {
    ENV_OWNER
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// The one lock every test that reads or writes a process-global environment
/// variable takes. Poison-tolerant: a panicking test must not wedge every later
/// one, and what is behind the lock only says who has it.
pub(crate) fn env_serial() -> EnvGuard {
    env_serial_within(ENV_WAIT)
}

/// [`env_serial`], which panics when one owner keeps the lock for longer than `limit`
/// while this thread waits. The panic is on the thread the owner waits for, if there is
/// one, so the owner's test goes on and fails instead of hanging.
pub(crate) fn env_serial_within(limit: std::time::Duration) -> EnvGuard {
    let me = std::thread::current();
    let asked = std::time::Instant::now();
    let mut owner = env_owner();
    while let Some(held) = owner.as_mut() {
        if held.thread.id() == me.id() {
            held.depth += 1;
            return EnvGuard {
                _not_send: std::marker::PhantomData,
            };
        }
        let left = limit.saturating_sub(held.since.max(asked).elapsed());
        if left.is_zero() {
            let holder = held
                .thread
                .name()
                .unwrap_or("a thread without a name")
                .to_string();
            drop(owner);
            panic!(
                "'{holder}' has held the environment lock for more than {limit:?}. A test that \
                 holds it must not wait for another thread that needs it: see `lend_test_serial`"
            );
        }
        owner = ENV_RELEASED
            .wait_timeout(owner, left)
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .0;
    }
    *owner = Some(EnvOwner {
        thread: me,
        depth: 1,
        since: std::time::Instant::now(),
    });
    EnvGuard {
        _not_send: std::marker::PhantomData,
    }
}

impl Drop for EnvGuard {
    fn drop(&mut self) {
        let mut owner = env_owner();
        if let Some(held) = owner.as_mut() {
            held.depth -= 1;
            if held.depth == 0 {
                *owner = None;
                ENV_RELEASED.notify_one();
            }
        }
    }
}

/// Environment overrides installed for the whole process, undone on drop.
///
/// Obtained only from [`bind_env`]. The lifetime is the serial's: the borrow
/// keeps the guard alive for at least as long as the override it authorises.
pub(crate) struct EnvBinding<'serial> {
    /// Key and the value it had before this binding touched it, in the order
    /// they were touched. Restored in reverse, so a key overridden twice ends
    /// up back at the value it had before the *first* override.
    saved: Vec<(OsString, Option<OsString>)>,
    /// Caches to drop once the variables are back. Run on the way in as well,
    /// for the reason given on [`EnvBinding::invalidating`].
    invalidations: Vec<Box<dyn Fn()>>,
    _serial: std::marker::PhantomData<&'serial ()>,
    /// The guard, when the binding owns it ([`bind_env_owned`]). A field, so it
    /// is released after `Drop::drop` has restored the variables.
    _owned: Option<EnvGuard>,
}

/// Begin overriding the environment, serialized behind `serial`.
///
/// The returned binding starts out having changed nothing; [`EnvBinding::set`]
/// and [`EnvBinding::remove`] install the overrides.
pub(crate) fn bind_env(_serial: &EnvGuard) -> EnvBinding<'_> {
    EnvBinding {
        saved: Vec::new(),
        invalidations: Vec::new(),
        _serial: std::marker::PhantomData,
        _owned: None,
    }
}

/// [`bind_env`] for a fixture that outlives the function that built it: the
/// binding takes the guard, so it can sit in a struct beside the temp directory
/// it points into without borrowing from a local.
pub(crate) fn bind_env_owned(serial: EnvGuard) -> EnvBinding<'static> {
    EnvBinding {
        saved: Vec::new(),
        invalidations: Vec::new(),
        _serial: std::marker::PhantomData,
        _owned: Some(serial),
    }
}

/// The variables that say where the profile of someone whose home is `home` is,
/// on every system: for a child process that is to be that person.
pub(crate) fn profile_vars(home: &std::path::Path) -> [(&'static str, std::path::PathBuf); 4] {
    [
        ("HOME", home.to_path_buf()),
        ("APPDATA", home.join("AppData")),
        ("XDG_CONFIG_HOME", home.join(".config")),
        ("XDG_STATE_HOME", home.join(".local").join("state")),
    ]
}

/// What `ask` answers for the person of [`profile_vars`]. A test that needs a
/// folder of a child's profile asks the product's own function in here, so that
/// it looks where the child does and not where the folder once was.
pub(crate) fn in_profile<T>(home: &std::path::Path, ask: impl FnOnce() -> T) -> T {
    let serial = env_serial();
    let mut env = bind_env(&serial).remove("XDG_RUNTIME_DIR");
    for name in ["HOME", "CONFIG_DIR", "STATE_DIR", "RUNTIME_DIR"] {
        env = env.remove(format!("WAYLODE_{name}"));
    }
    for (name, value) in profile_vars(home) {
        env = env.set(name, value);
    }
    let answer = ask();
    drop(env);
    answer
}

impl EnvBinding<'_> {
    /// Set `key` to `value` until this binding is dropped.
    ///
    /// Setting `HOME` moves the whole home on Windows: the per-user config and
    /// cache directories there come from `USERPROFILE`, `APPDATA` and
    /// `LOCALAPPDATA`, not from `HOME`, so a test that bound only `HOME` kept
    /// writing GitPulse's state into the one directory every test shares. On
    /// Linux the state folder is `XDG_STATE_HOME` before it is under `HOME`, so
    /// that is unset, unless this binding has named one itself.
    pub(crate) fn set(self, key: impl AsRef<OsStr>, value: impl AsRef<OsStr>) -> Self {
        let (key, value) = (key.as_ref(), value.as_ref());
        let mut this = self.set_one(key, value);
        if !cfg!(windows)
            && key == "HOME"
            && !this.saved.iter().any(|(name, _)| name == "XDG_STATE_HOME")
        {
            this = this.remove("XDG_STATE_HOME");
        }
        if cfg!(windows) && key == "HOME" {
            let home = std::path::Path::new(value);
            this = this
                .set_one(OsStr::new("USERPROFILE"), home.as_os_str())
                .set_one(
                    OsStr::new("APPDATA"),
                    home.join("AppData").join("Roaming").as_os_str(),
                )
                .set_one(
                    OsStr::new("LOCALAPPDATA"),
                    home.join("AppData").join("Local").as_os_str(),
                );
        }
        this
    }

    fn set_one(mut self, key: &OsStr, value: &OsStr) -> Self {
        self.save(key);
        // SAFETY: serialized behind the guard `bind_env` required, and undone
        // by this binding's `Drop` on the unwinding path as well as the normal
        // one.
        unsafe { std::env::set_var(key, value) };
        self
    }

    /// Unset `key` until this binding is dropped.
    ///
    /// The mirror of [`set`](Self::set), and needed just as often: several
    /// tests here assert what happens with *no* override installed, which is a
    /// claim about the developer's environment unless the variable is cleared
    /// for the duration — and clearing it is the same process-global mutation,
    /// with the same obligation to put it back.
    pub(crate) fn remove(mut self, key: impl AsRef<OsStr>) -> Self {
        let key = key.as_ref();
        self.save(key);
        // SAFETY: as in `set`.
        unsafe { std::env::remove_var(key) };
        self
    }

    /// Run `invalidate` now and again once the variables are restored.
    ///
    /// Both ends, because a cached read is as process-global as the variable it
    /// came from: a value cached before the override answers from the old
    /// environment, and one cached during it answers the *next* test from an
    /// environment that no longer exists. `bind_test_binary` drops the sidecar
    /// slot on the way in for precisely this reason; this is the same rule for
    /// the caches that sit in front of these variables.
    ///
    /// Call it after the [`set`](Self::set) calls it belongs to — the builder
    /// runs in the order it is written.
    pub(crate) fn invalidating(mut self, invalidate: impl Fn() + 'static) -> Self {
        invalidate();
        self.invalidations.push(Box::new(invalidate));
        self
    }

    fn save(&mut self, key: &OsStr) {
        self.saved.push((key.to_os_string(), std::env::var_os(key)));
    }
}

impl Drop for EnvBinding<'_> {
    fn drop(&mut self) {
        for (key, value) in self.saved.drain(..).rev() {
            match value {
                // SAFETY: still serialized — the binding borrows the guard, so
                // the guard outlives this drop.
                Some(value) => unsafe { std::env::set_var(&key, value) },
                None => unsafe { std::env::remove_var(&key) },
            }
        }
        // After the restore, never before: an invalidation that ran first would
        // repopulate the cache from the environment this binding is about to
        // take away.
        for invalidate in &self.invalidations {
            invalidate();
        }
    }
}

/// Git settings every test-owned git config carries.
///
/// Git 2.54's `commit` runs `maintenance run --auto`, whose reflog-expire task
/// deletes reflog entries older than the expiry once 100 have aged out.
/// Fixtures date their commits at fixed epochs that age past it, so the same
/// test lost 200 of its 251 entries on the day the epoch turned 30 days old. A
/// test that points `GIT_CONFIG_GLOBAL` at a config of its own (an empty file,
/// `/dev/null`, a mailmap) drops the hermetic config and with it this pin, so
/// every such config is written through [`write_git_config`], or points at
/// [`hermetic::pinned_git_config`].
pub(crate) const GIT_MAINTENANCE_PIN: &str = "[maintenance]\n\tauto = false\n[gc]\n\tauto = 0\n\treflogExpire = never\n\treflogExpireUnreachable = never\n";

/// The identity the hermetic git configs give git, the one the fixtures
/// already commit as (`git_in` passes it with `-c`).
///
/// Without it, a commit the application makes itself (a rebase step, a merge,
/// a release tag) takes git's identity from the account it runs as. On a
/// developer's machine that has a full name; GitHub's Linux runner account has
/// none, so those commits fail there with `fatal: empty ident name`, and a
/// container that runs as root fails with "unable to auto-detect email
/// address". The suite then passes or fails on the machine, which is what the
/// hermetic environment exists to rule out. The address is a fixture one, so
/// this checkout's commit hooks refuse it if it ever leaks into a real commit.
pub(crate) const GIT_IDENTITY_PIN: &str =
    "[user]\n\tname = GitPulse\n\temail = gitpulse@test.local\n";

/// The names that point the tests at a Manvi build, in the order production
/// reads them (`harness::sidecar`): the new one wins.
pub(crate) const MANVI_UNDER_TEST_ENVS: [&str; 2] = ["WAYLODE_MANVI_BIN", "GITPULSE_MANVI_BIN"];

/// The Manvi build a developer named, and the variable that named it. Like
/// production, an empty value names nothing.
pub(crate) fn manvi_under_test() -> Option<(&'static str, String)> {
    MANVI_UNDER_TEST_ENVS.into_iter().find_map(|name| {
        let path = std::env::var(name).ok()?;
        (!path.is_empty()).then_some((name, path))
    })
}

/// Writes `path` as a git config holding [`GIT_MAINTENANCE_PIN`] followed by
/// `extra` (more git config text, or empty).
pub(crate) fn write_git_config(path: &std::path::Path, extra: &str) -> std::io::Result<()> {
    std::fs::write(path, format!("{GIT_MAINTENANCE_PIN}{extra}"))
}

/// `text` as one git config value: double-quoted, with `\` and `"` escaped.
///
/// A config value is not a raw string. Git reads a backslash as an escape and
/// accepts only `\\`, `\"`, `\n`, `\t` and `\b`, so `file = C:\Users\x` is
/// `fatal: bad config line N` on Windows, and a path containing `#` or `;`
/// would be cut at the comment. Every fixture that writes a path (or any text
/// it did not author) into config text goes through here.
pub(crate) fn git_config_value(text: &str) -> String {
    let mut quoted = String::with_capacity(text.len() + 2);
    quoted.push('"');
    for ch in text.chars() {
        match ch {
            '\\' => quoted.push_str("\\\\"),
            '"' => quoted.push_str("\\\""),
            '\n' => quoted.push_str("\\n"),
            '\t' => quoted.push_str("\\t"),
            other => quoted.push(other),
        }
    }
    quoted.push('"');
    quoted
}

/// Names the per-process root. Its presence means this process is already
/// hermetic: either a second `include!` of this file in the same crate ran the
/// constructor first, or this process was spawned by a hermetic test process
/// and inherited its environment, including any `HOME` the parent deliberately
/// pointed it at.
const ROOT_MARKER: &str = "GITPULSE_TEST_HERMETIC_ROOT";
/// The developer's real `HOME`, kept so a canary can prove nothing resolves
/// under it. The suite reads no state from it; only the opt-in live test
/// `harness::steward::live_key_tests` binds it, while it starts a Manvi worker
/// on the developer's own Anthropic account.
const REAL_HOME_MARKER: &str = "GITPULSE_TEST_REAL_HOME";
/// The pid whose constructor has already started the disk-write guard.
const GUARDED_MARKER: &str = "GITPULSE_TEST_GUARDED_PID";
/// Prefix of the markers that keep the inherited desktop session
/// ([`hermetic::DESKTOP_SESSION`]) aside after the constructor removes it:
/// `GITPULSE_TEST_DESKTOP_DISPLAY` holds what `DISPLAY` was, and so on. Only
/// [`hermetic::restore_desktop_session`] reads them.
const DESKTOP_MARKER_PREFIX: &str = "GITPULSE_TEST_DESKTOP_";
/// The process that created the root, and so the only one that removes it.
const OWNER_MARKER: &str = "GITPULSE_TEST_HERMETIC_OWNER";

/// One hermetic environment for every test process.
///
/// A test suite that reads the developer's machine passes or fails on facts
/// about that machine: a `core.hooksPath` or `init.defaultBranch` in their
/// `~/.gitconfig` applies inside every fixture repository, `~/.claude/sessions`
/// and the live process table decide what `insights` reports, the real
/// Application Support trust store answers `repository_trust`, and
/// `tools.json` decides which `devmap` and `manvi` get resolved. None of that
/// fails loudly. It makes the suite pass on one laptop and fail on another, or
/// — worse — grants a fixture repository a persistent trust record in the
/// developer's real store.
///
/// The environment is rewritten once, by a constructor that runs before
/// `main`, so it is single-threaded and so cannot race a reader: no test has to
/// remember to call anything, and a new suite that includes this file is
/// hermetic from its first test. Doing it per test would be a `set_var` on a
/// live multi-threaded process, which is the hazard [`bind_env`] exists to
/// contain.
///
/// Scoped overrides ([`bind_env`]) still work and restore to the hermetic
/// value, not to the developer's.
pub(crate) mod hermetic {
    use std::ffi::OsString;
    use std::path::{Path, PathBuf};

    /// The per-process root every resolver below is pointed under.
    pub(crate) fn root() -> PathBuf {
        PathBuf::from(
            std::env::var_os(super::ROOT_MARKER)
                .expect("the hermetic constructor did not run in this test process"),
        )
    }

    /// The pinned global git config the constructor wrote, by path under the
    /// root rather than by the live `GIT_CONFIG_GLOBAL`, which a scoped
    /// `bind_env` may be pointing elsewhere at that moment. A test that wants an
    /// identity-free, maintenance-free git config of its own passes this to
    /// `GIT_CONFIG_GLOBAL` instead of `/dev/null` or an empty file.
    pub(crate) fn pinned_git_config() -> PathBuf {
        root().join("gitconfig")
    }

    /// The hermetic `HOME`, by path under the root rather than by the live
    /// `HOME`, which a scoped `bind_env` may be pointing at a directory it is
    /// about to delete.
    pub(crate) fn home() -> PathBuf {
        root().join("home")
    }

    /// The `HOME` the developer's shell had before the constructor replaced it.
    pub(crate) fn real_home() -> Option<PathBuf> {
        std::env::var_os(super::REAL_HOME_MARKER)
            .filter(|home| !home.is_empty())
            .map(PathBuf::from)
    }

    /// Whether `path` reaches the developer's own home: under the real `HOME`
    /// and not under this process's root. "Under the real home" alone is not
    /// the leak: on Windows the root lives in `%TEMP%`, which is
    /// `%USERPROFILE%\AppData\Local\Temp`, so every hermetic path is under the
    /// real home there and none of them is the developer's state.
    pub(crate) fn reaches_real_home(path: &Path) -> bool {
        real_home().is_some_and(|real| path.starts_with(&real) && !path.starts_with(root()))
    }

    /// Variables that, set in the developer's shell or leaked by a git hook that
    /// launched the test run, redirect git or point GitPulse at their state.
    const SCRUBBED: &[&str] = &[
        "GIT_CONFIG_PARAMETERS",
        "GIT_CONFIG_COUNT",
        "GIT_CONFIG_SYSTEM",
        "GIT_DIR",
        "GIT_WORK_TREE",
        "GIT_INDEX_FILE",
        "GIT_COMMON_DIR",
        "GIT_OBJECT_DIRECTORY",
        "GIT_ALTERNATE_OBJECT_DIRECTORIES",
        "GIT_PREFIX",
        "GIT_NAMESPACE",
        "GITPULSE_TOOL_CONFIG",
        "GITPULSE_TRANSCRIPT_ROOT",
        "GITPULSE_CLAUDE_CONFIG_DIRS",
        "GITPULSE_CODEX_TRANSCRIPT_ROOT",
        "CODEX_HOME",
        "ANTIGRAVITY_HOME",
        "GITPULSE_BACKUPS_DIR",
        // Claude Code exports it into every session; steward's hygiene sweep
        // (`default_session_tmp_roots`) adds it as a root to clean, so an
        // inherited value would point a test at the developer's real tmp dir.
        "CLAUDE_CODE_TMPDIR",
        // The developer's desktop session: the Linux alert fallback reads them
        // to decide whether it can show a notification, so an inherited value
        // would put a test's alert on the developer's screen.
        "DISPLAY",
        "WAYLAND_DISPLAY",
        "DBUS_SESSION_BUS_ADDRESS",
        // A per-user state location (the SSH runner keeps its shared connection
        // socket under it); without it the runner falls back to the rewritten HOME.
        "XDG_RUNTIME_DIR",
        // The developer's own editor choice, which the desktop editor resolver
        // prefers: a test would otherwise resolve to whatever their shell names.
        "VISUAL",
        "EDITOR",
        "GIT_EDITOR",
        // Names an external verifier whose verdict is added to every companion
        // check, so a developer's own build could fail or stall those tests.
        "DC_COMPAT_BINARY",
        // The person's own compiler wrapper and shell folder: `waylode-rustc`
        // reads both to find a wrapper and then runs it, so an inherited value
        // would run the developer's program under a test or change its result.
        "CARGO_BUILD_RUSTC_WRAPPER",
        "PWD",
        // systemd supervision markers read by `daemon::is_systemd_supervised`:
        // scrubbing them keeps tests run inside a systemd unit or CI runner from
        // making `wayloded` take the supervised exit-75 path instead of self-exec.
        "INVOCATION_ID",
        "NOTIFY_SOCKET",
        "SYSTEMD_EXEC_PID",
    ];

    /// The desktop-session variables in `SCRUBBED`. Removing them keeps a test's
    /// alert off the developer's screen, but a test that drives a real toolkit
    /// needs the display CI started for it (Xvfb, a headless Weston, the
    /// session bus from `dbus-run-session`). The constructor keeps each value
    /// under `DESKTOP_MARKER_PREFIX`, and only such a test puts them back, by
    /// calling [`restore_desktop_session`]; every other test still sees none.
    pub(crate) const DESKTOP_SESSION: &[&str] = &[
        "DISPLAY",
        "WAYLAND_DISPLAY",
        "DBUS_SESSION_BUS_ADDRESS",
        "XDG_RUNTIME_DIR",
    ];

    /// Puts back the desktop session the constructor removed, for a test that
    /// needs a real display (`gtk_runtime`, `native_menu_main_thread`). It
    /// writes the process environment, so call it first in a `harness = false`
    /// `main`, before any thread starts. A variable that was not set when the
    /// process started stays unset.
    pub(crate) fn restore_desktop_session() {
        for key in DESKTOP_SESSION {
            if let Some(value) = std::env::var_os(format!("{}{key}", super::DESKTOP_MARKER_PREFIX))
            {
                // SAFETY: documented above: called before the test starts any
                // thread, so nothing reads the environment concurrently.
                unsafe { std::env::set_var(key, value) };
            }
        }
    }

    /// Name prefixes whose inherited values are removed: every variable a
    /// GitPulse, Manvi, lappi or portless process could export to override
    /// where this code reads state or whom it talks to. GitPulse itself injects
    /// several into every hosted terminal (`GITPULSE_SESSION_ID`,
    /// `GITPULSE_NOTIFY_SOCKET`, `GITPULSE_AGENT_KIND`, `LAPPI_SOCKET`), so a
    /// `cargo test` launched from one would otherwise read the host's values.
    /// A prefix rather than a list so a name added to production tomorrow is
    /// covered today; the `env_names_read_by_production` contract test in
    /// `tests/hermetic_contract.rs` pins the names that are *not* covered.
    const SCRUBBED_PREFIXES: &[&str] = &["WAYLODE_", "GITPULSE_", "MANVI_", "LAPPI_", "PORTLESS_"];

    /// Opt-in test drivers a developer exports on purpose (`GITPULSE_TEST_NPM=1`,
    /// `GITPULSE_LIVE_AI=1`, a benchmark's repository): they only ever switch a
    /// test on or point it at an input, and nothing in production reads them.
    /// Removing them would silently turn those suites off. The four hermetic
    /// markers are `GITPULSE_TEST_*` and are kept by the first entry. Each entry
    /// is a prefix and says why it is kept.
    const KEPT_PREFIXES: &[(&str, &str)] = &[
        (
            "WAYLODE_TEST_",
            "opt-in suite switches and test-only probes",
        ),
        (
            "WAYLODE_DEVMAP_BIN",
            "the devmap build under test (`cli_e2e` zero-copy tests); read by the test itself",
        ),
        (
            "WAYLODE_REQUIRE_PRIVATE_GROUP_TEST",
            "`linux-podman.mjs` sets it so the private-group check fails instead of skipping",
        ),
        (
            "WAYLODE_REQUIRE_LIVE_DCGREP",
            "makes the live dcgrep check fail instead of skipping",
        ),
        (
            "WAYLODE_LIVE_REQUIRE_BINARIES",
            "makes the live companion check fail instead of skipping",
        ),
        (
            "WAYLODE_LIVE_DC_COMPAT_BIN",
            "the dc-compat build the live companion check runs",
        ),
        (
            "WAYLODE_LIVE_DEVMAP_BIN",
            "the devmap build the live companion checks run",
        ),
        (
            "WAYLODE_LIVE_DCSTORE_BIN",
            "the dcstore build the live companion checks run",
        ),
        (
            "WAYLODE_LIVE_MANVI_BIN",
            "the manvi build the live companion check runs",
        ),
        (
            "WAYLODE_BENCH_100K_REPO",
            "the repository `real_repo_commit_graph` measures",
        ),
        (
            "WAYLODE_BENCH_FETCH_100K",
            "lets `real_repo_commit_graph` fetch that repository, or stops it",
        ),
        (
            "WAYLODE_BENCH_GITPULSE_REPO",
            "where `real_repo_commit_graph` keeps the pinned GitPulse history it walks",
        ),
        (
            "WAYLODE_SOAK_WINDOW_MS",
            "how long `idle_trim_soak` runs; `bench-idle-soak.mjs` sets it",
        ),
        (
            "WAYLODE_SOAK_EMIT_MARKERS",
            "makes `idle_trim_soak` print the markers `bench-idle-soak.mjs` reads",
        ),
        (
            "GITPULSE_TEST_",
            "opt-in suite switches and the hermetic markers",
        ),
        ("GITPULSE_BENCH_", "benchmark drivers"),
        ("GITPULSE_LIVE_", "live-service suites, opt-in"),
        ("GITPULSE_SMOKE_", "smoke-run inputs"),
        (
            "GITPULSE_REQUIRE_",
            "CI strictness switches that fail instead of skip",
        ),
        (
            "GITPULSE_HOST_LOAD_",
            "host-load bench and soak inputs: `_ONCE` picks the single sample a \
             sampler asks one bench process for, `_REPO` and `_SOAK_*` size the run",
        ),
        (
            "GITPULSE_RELAY_DIR",
            "the gitpulse-relay checkout a developer points `remote_relay_e2e` at; \
             read by the test itself, not state (it skips when the directory is absent)",
        ),
        (
            "WAYLODE_MANVI_BIN",
            "the manvi under test, by the name production prefers; without it a \
             developer who names a build silently tests the installed one",
        ),
        (
            "GITPULSE_MANVI_BIN",
            "the same under its older name; tests read both through `manvi_under_test`",
        ),
        (
            "GITPULSE_DEVMAP_BIN",
            "the devmap build under test (`devmap_embedding`, the `cli_e2e` \
             zero-copy tests, `worktree_create`); read by the test itself",
        ),
        ("GITPULSE_COW_MEASURE_", "measurement-run inputs"),
        ("GITPULSE_WALK_MEASURE_", "measurement-run inputs"),
        ("GITPULSE_DRIVER_MEASURE_", "measurement-run inputs"),
        ("GITPULSE_FSEVENTSD_", "measurement-run inputs"),
        ("GITPULSE_WATCH_TIMING_", "measurement-run inputs"),
        ("GITPULSE_LEDGER_RELIABILITY_", "reliability-run inputs"),
        ("GITPULSE_LEDGER_FRESHNESS_", "reliability-run inputs"),
        ("GITPULSE_LEAK_", "leak-corpus run inputs"),
        ("GITPULSE_AVATAR_LIVE_", "live-repository suite inputs"),
        ("GITPULSE_ADV_SHAPE_", "adversarial-shape run output"),
        (
            "GITPULSE_BLESS_FIXTURES",
            "regenerates committed fixtures on request",
        ),
        ("GITPULSE_VERDICT_BENCH_STORE", "benchmark input"),
        ("GITPULSE_SCAN_REPO", "scan-benchmark input"),
        ("GITPULSE_CODEINTEL_TEST_REPO", "code-intel suite input"),
        ("GITPULSE_PULSE_REPO", "pulse suite input"),
        ("GITPULSE_HOOK_STRESS_GRANT_REPO", "hook stress suite input"),
        ("GITPULSE_MCP_BIN", "path of the binary an MCP suite drives"),
    ];

    /// What `sysload::free_bytes` reports in a test process and the debug
    /// binaries it starts, and the space every test may count on.
    pub(crate) const FREE_BYTES: &str = "WAYLODE_TEST_FREE_BYTES";
    pub(crate) const PLENTY_FREE: u64 = 100 << 30;

    /// Whether the constructor removes `name` from the test process. The
    /// canary and the env-name contract test ask the same question, so there is
    /// one answer.
    pub(crate) fn is_scrubbed(name: &str) -> bool {
        SCRUBBED.contains(&name)
            || (SCRUBBED_PREFIXES
                .iter()
                .any(|prefix| name.starts_with(prefix))
                && !is_kept_test_knob(name))
    }

    /// Whether `name` is a scoped-prefix name kept on purpose (a hermetic
    /// marker or an opt-in test driver).
    pub(crate) fn is_kept_test_knob(name: &str) -> bool {
        KEPT_PREFIXES
            .iter()
            .any(|(prefix, _)| name.starts_with(prefix))
    }

    /// Toolchain homes that default to a directory under `HOME`. The tests
    /// spawn `cargo`, `rustc` and `go` through rustup shims that find their
    /// toolchain there, so moving `HOME` must not move them.
    fn keep_toolchain_homes(real_home: &Path) {
        for (key, relative) in [("CARGO_HOME", ".cargo"), ("RUSTUP_HOME", ".rustup")] {
            if std::env::var_os(key).is_none() {
                // SAFETY: runs in the pre-`main` constructor, single-threaded.
                unsafe { std::env::set_var(key, real_home.join(relative)) };
            }
        }
    }

    /// `canonicalize` on Windows answers in the Win32 verbatim spelling
    /// (`\\?\C:\…`, `\\?\UNC\server\share\…`). Every path below the root
    /// reaches git as `GIT_CONFIG_GLOBAL`, `HOME` and `USERPROFILE`, and Git
    /// for Windows cannot read a config file named that way: every `git`
    /// a test ran failed with "unknown error occurred while reading the
    /// configuration files". The prefix is a spelling of the same directory,
    /// so dropping it changes nothing else; on other platforms it never occurs.
    pub(crate) fn plain_spelling(path: &Path) -> PathBuf {
        let text = path.to_string_lossy();
        let Some(rest) = text.strip_prefix(r"\\?\") else {
            return path.to_path_buf();
        };
        match rest.strip_prefix(r"UNC\") {
            Some(share) => PathBuf::from(format!(r"\\{share}")),
            None => PathBuf::from(rest),
        }
    }

    /// Where the per-process root lives. The root also becomes `temp_dir()`
    /// (`TMPDIR`), and a Unix socket path must fit in `sun_path` (104 bytes on
    /// macOS), which macOS's per-user temp dir (`/private/var/folders/xx/..`,
    /// ~50 bytes before the root's own name) does not leave room for: every
    /// socket fixture under `temp_dir()` failed. So Unix uses the short, fixed
    /// `/tmp` (`/private/tmp` on macOS), kept canonical so no path under it
    /// crosses a symlink (the storage cleaner refuses a symlinked root:
    /// "Symlink paths are not eligible"). Elsewhere, and where `/tmp` is not a
    /// directory, it is the canonical `temp_dir()`.
    fn root_base() -> PathBuf {
        let mut base = std::env::temp_dir();
        if cfg!(unix) && Path::new("/tmp").is_dir() {
            base = PathBuf::from("/tmp");
        }
        std::fs::canonicalize(&base).map_or(base, |canonical| plain_spelling(&canonical))
    }

    /// Creates the root itself, failing if it already exists. `/tmp` is shared
    /// and world-writable, so a pre-existing path is another party's, and on
    /// Unix the root is made `0700` and checked to be ours before anything
    /// (git config, `HOME`) is placed under it.
    fn create_private_root(root: &Path) {
        #[cfg(unix)]
        let builder = {
            let mut builder = std::fs::DirBuilder::new();
            std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
            builder
        };
        #[cfg(not(unix))]
        let builder = std::fs::DirBuilder::new();
        builder
            .create(root)
            .unwrap_or_else(|error| panic!("hermetic test root {}: {error}", root.display()));
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt as _;
            extern "C" {
                fn geteuid() -> u32;
            }
            let meta = std::fs::symlink_metadata(root)
                .unwrap_or_else(|error| panic!("hermetic test root {}: {error}", root.display()));
            // SAFETY: `geteuid` takes no arguments and cannot fail.
            let euid = unsafe { geteuid() };
            assert!(
                meta.is_dir() && meta.uid() == euid && meta.mode() & 0o077 == 0,
                "hermetic test root {} is not a private directory owned by this user",
                root.display()
            );
        }
    }

    pub(super) extern "C" fn install() {
        // Not `static`: a second include of this file in the same crate has its
        // own copy of every static, and the environment is the one thing both
        // copies share.
        let pid = std::process::id().to_string();
        if std::env::var_os(super::GUARDED_MARKER).is_none_or(|guarded| guarded != *pid) {
            // SAFETY: single-threaded pre-`main` constructor.
            unsafe { std::env::set_var(super::GUARDED_MARKER, &pid) };
            super::diskio::start_watchdog();
            // SAFETY: registers an `extern "C"` function with no captured state.
            unsafe { atexit(super::diskio::report_at_exit) };
        }
        if std::env::var_os(super::ROOT_MARKER).is_some() {
            return;
        }
        let root = root_base().join(format!(
            "gph-{}-{:08x}",
            std::process::id(),
            // The low 32 bits of the clock: the pid already separates live
            // processes, this separates a reused pid.
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |elapsed| elapsed.as_nanos() as u32)
        ));
        create_private_root(&root);
        let home = root.join("home");
        let dirs = [
            home.clone(),
            home.join(".config"),
            home.join(".cache"),
            home.join(".local").join("share"),
            home.join(".claude"),
            home.join("AppData").join("Roaming"),
            home.join("AppData").join("Local"),
        ];
        for dir in &dirs {
            // A root that cannot be created means the test process has no
            // hermetic home to run in. Running on regardless would read the
            // developer's, which is the thing this exists to prevent.
            std::fs::create_dir_all(dir)
                .unwrap_or_else(|error| panic!("hermetic test root {}: {error}", dir.display()));
        }
        let gitconfig = root.join("gitconfig");
        super::write_git_config(&gitconfig, super::GIT_IDENTITY_PIN)
            .unwrap_or_else(|error| panic!("hermetic gitconfig {}: {error}", gitconfig.display()));
        // The application's own git runs with `GIT_CONFIG_GLOBAL` stripped and
        // reads `$HOME/.gitconfig` instead, so the pins have to be there too.
        let home_config = home.join(".gitconfig");
        super::write_git_config(&home_config, super::GIT_IDENTITY_PIN).unwrap_or_else(|error| {
            panic!("hermetic gitconfig {}: {error}", home_config.display())
        });

        let real_home = std::env::var_os("HOME")
            .or_else(|| std::env::var_os("USERPROFILE"))
            .map(PathBuf::from);
        if let Some(real_home) = &real_home {
            keep_toolchain_homes(real_home);
            // SAFETY: single-threaded pre-`main` constructor, as above.
            unsafe { std::env::set_var(super::REAL_HOME_MARKER, real_home) };
        }

        let set = |key: &str, value: &Path| unsafe { std::env::set_var(key, value) };
        set("HOME", &home);
        set("USERPROFILE", &home);
        set("APPDATA", &home.join("AppData").join("Roaming"));
        set("LOCALAPPDATA", &home.join("AppData").join("Local"));
        set("XDG_CONFIG_HOME", &home.join(".config"));
        set("XDG_CACHE_HOME", &home.join(".cache"));
        set("XDG_DATA_HOME", &home.join(".local").join("share"));
        set("XDG_STATE_HOME", &home.join(".local").join("state"));
        set("CLAUDE_CONFIG_DIR", &home.join(".claude"));
        set("GIT_CONFIG_GLOBAL", &gitconfig);
        // SAFETY: as above.
        unsafe {
            std::env::set_var("GIT_CONFIG_NOSYSTEM", "1");
            for key in DESKTOP_SESSION {
                if let Some(value) = std::env::var_os(key) {
                    std::env::set_var(format!("{}{key}", super::DESKTOP_MARKER_PREFIX), value);
                }
            }
            for key in SCRUBBED {
                std::env::remove_var(key);
            }
            let inherited: Vec<String> = std::env::vars_os()
                .filter_map(|(name, _)| name.into_string().ok())
                .filter(|name| is_scrubbed(name))
                .collect();
            for name in inherited {
                std::env::remove_var(name);
            }
            // Point the temp directory inside the root too: `temp_dir()`
            // callers (hook markers, viz scratch, fixtures) must not write to
            // the developer's real one, and the root's own removal then
            // cleans what they leave.
            let tmp = root.join("tmp");
            std::fs::create_dir_all(&tmp)
                .unwrap_or_else(|error| panic!("hermetic tmp {}: {error}", tmp.display()));
            for key in ["TMPDIR", "TEMP", "TMP"] {
                std::env::set_var(key, &tmp);
            }
            // Free space is the machine's too. Below 10 GiB the caches a new
            // worktree gets are skipped, which failed 27 tests that copy a few
            // bytes. A test about low disk injects its own reader; exporting
            // the variable shows which tests depend on the reading.
            if std::env::var_os(FREE_BYTES).is_none() {
                std::env::set_var(FREE_BYTES, PLENTY_FREE.to_string());
            }
            std::env::set_var(super::OWNER_MARKER, std::process::id().to_string());
            std::env::set_var(super::ROOT_MARKER, &root);
            atexit(remove_root);
        }
    }

    extern "C" {
        fn atexit(callback: extern "C" fn()) -> i32;
    }

    /// Removes the root at process exit, from the process that made it only: a
    /// child that inherited the marker must not delete its parent's home.
    extern "C" fn remove_root() {
        let ours = std::env::var_os(super::OWNER_MARKER)
            .is_some_and(|owner| owner == OsString::from(std::process::id().to_string()));
        if let (true, Some(root)) = (ours, std::env::var_os(super::ROOT_MARKER)) {
            let _ = std::fs::remove_dir_all(root);
        }
    }
}

/// Wall-clock limits in tests go through this, and only this.
///
/// Two things make a limit that holds on a quiet laptop fail without the code
/// changing, and both scale it here. Coverage instrumentation makes sub-second
/// process and thread deadlines flake, so under `cargo llvm-cov` a limit is
/// multiplied (and floored at five seconds). A machine busier than it has cores
/// (a parallel suite on a small runner, a build beside the tests) stretches
/// every process start and fs call, so a limit is multiplied by how
/// oversubscribed the host is, up to [`MAX_LOAD_FACTOR`]. Production timeouts
/// stay unchanged; only tests call this. A raw `Duration::from_millis(400)` in
/// an assertion is a limit nobody scaled, which is how a suite that is green on
/// a quiet laptop goes red on an instrumented or loaded runner;
/// `tests/hermetic_contract.rs` refuses new ones.
pub(crate) fn coverage_relaxed(duration: std::time::Duration) -> std::time::Duration {
    relaxed_for(duration, instrumented(), host_load())
}

/// Waits for `done` to hold and says whether it did within `limit`, which is
/// scaled like every other wall-clock limit ([`coverage_relaxed`]).
///
/// A test that needs another thread, process or timer to have reached a state
/// waits on that state with this, not on a fixed sleep: a fixed sleep is a guess
/// about the host's speed, so it goes red when the host is slower than the
/// guess. `done` is checked once before any waiting and once more at the
/// deadline, so a state reached just in time is seen. The poll interval is the
/// only sleep here, and it never decides an outcome (`tests/hermetic_contract.rs`
/// lists it as a bounded poll).
pub(crate) fn wait_until(limit: std::time::Duration, mut done: impl FnMut() -> bool) -> bool {
    let deadline = std::time::Instant::now() + coverage_relaxed(limit);
    loop {
        if done() {
            return true;
        }
        if std::time::Instant::now() >= deadline {
            return done();
        }
        std::thread::sleep(std::time::Duration::from_millis(2));
    }
}

/// The most a limit is stretched for host load. Bounded so a limit that exists
/// to prove something did *not* wait (a deadline far shorter than the timeout
/// it is racing) still discriminates on a busy machine.
pub(crate) const MAX_LOAD_FACTOR: f64 = 4.0;

fn instrumented() -> bool {
    std::env::var_os("CARGO_LLVM_COV").is_some() || std::env::var_os("LLVM_PROFILE_FILE").is_some()
}

/// [`coverage_relaxed`] with its two inputs supplied, so the rule is testable
/// without instrumenting or loading the machine running the test.
pub(crate) fn relaxed_for(
    duration: std::time::Duration,
    instrumented: bool,
    load: Option<(f64, usize)>,
) -> std::time::Duration {
    let mut limit = duration;
    if instrumented {
        limit = limit
            .saturating_mul(8)
            .max(std::time::Duration::from_secs(5));
    }
    if let Some((one_minute, cpus)) = load {
        let factor = (one_minute / cpus.max(1) as f64).clamp(1.0, MAX_LOAD_FACTOR);
        if factor.is_finite() {
            limit = limit.mul_f64(factor);
        }
    }
    limit
}

/// The one-minute load average and the number of cores, where the OS reports
/// them. `None` is "unknown", which scales nothing.
pub(crate) fn host_load() -> Option<(f64, usize)> {
    #[cfg(unix)]
    {
        extern "C" {
            fn getloadavg(average: *mut f64, count: i32) -> i32;
        }
        let mut average = [0.0_f64; 1];
        // SAFETY: `average` has room for the one sample requested.
        let read = unsafe { getloadavg(average.as_mut_ptr(), 1) };
        let cpus = std::thread::available_parallelism().ok()?.get();
        (read == 1).then_some((average[0], cpus))
    }
    #[cfg(not(unix))]
    {
        None
    }
}

#[cfg(test)]
mod relaxed_tests {
    #[test]
    fn a_quiet_plain_run_is_unscaled() {
        let limit = std::time::Duration::from_millis(400);
        assert_eq!(super::relaxed_for(limit, false, None), limit);
        assert_eq!(super::relaxed_for(limit, false, Some((3.0, 8))), limit);
        // Fewer runnable tasks than cores is not "load".
        assert_eq!(super::relaxed_for(limit, false, Some((0.0, 8))), limit);
    }

    #[test]
    fn an_oversubscribed_host_stretches_the_limit_by_its_ratio_up_to_the_cap() {
        let limit = std::time::Duration::from_secs(2);
        assert_eq!(
            super::relaxed_for(limit, false, Some((16.0, 8))),
            std::time::Duration::from_secs(4)
        );
        assert_eq!(
            super::relaxed_for(limit, false, Some((800.0, 8))),
            limit.mul_f64(super::MAX_LOAD_FACTOR)
        );
        // Nonsense from the OS scales nothing.
        assert_eq!(super::relaxed_for(limit, false, Some((f64::NAN, 8))), limit);
        assert_eq!(
            super::relaxed_for(limit, false, Some((16.0, 0))),
            limit.mul_f64(super::MAX_LOAD_FACTOR)
        );
    }

    #[test]
    fn instrumentation_and_load_compose() {
        let limit = std::time::Duration::from_millis(100);
        assert_eq!(
            super::relaxed_for(limit, true, Some((16.0, 8))),
            std::time::Duration::from_secs(10)
        );
    }

    #[test]
    fn the_host_reports_a_load_the_scaling_can_use() {
        if let Some((load, cpus)) = super::host_load() {
            assert!(load >= 0.0 && cpus >= 1, "{load} on {cpus}");
        }
    }
}

/// What a test process has written to storage, from the operating system's own
/// counters, and the guard built on it.
///
/// A suite that writes 549.8 GiB in 90 minutes (a `.diag` disk-writes report for
/// a `waylode_lib` test binary, 101 MB/s) is burning SSD endurance the machine
/// does not get back, and nothing in a passing run says so. Wall-clock limits
/// do not catch it: the process is busy, not hung. So the process is held to a
/// byte budget instead:
///
/// * [`bytes_written`] reads the kernel's per-process counter
///   (`ri_diskio_byteswritten` from `proc_pid_rusage` on macOS, `ru_oublock`
///   from `getrusage(RUSAGE_SELF)` on Linux). It counts what reached the block
///   layer from this process and not its children, so a loop rewriting one
///   file counts every rewrite and a spawned `git` counts against its own
///   process, which runs no watchdog of its own; a re-executed test binary does.
/// * A watchdog thread samples it and, when the process averages more than
///   [`MAX_WRITE_RATE`] over [`RATE_WINDOW`] or has written more than
///   [`MAX_TOTAL_WRITES`] in all, prints the numbers and aborts the process:
///   the test run fails loudly and quickly instead of finishing green an hour
///   later. Both limits are far above any measured test (see
///   `scripts/test-disk-writes.mjs`, which attributes bytes to single tests).
/// * `GITPULSE_TEST_DISKIO_REPORT=<file>` appends one line per process at exit
///   (`<bytes>\t<argv>`), which is how that script measures one test per
///   process.
pub(crate) mod diskio {
    use std::time::{Duration, Instant};

    /// Sustained write rate that fails the process. The whole suite at eight
    /// test threads averaged up to 41 MiB/s over 30 s on fec1e008, so a 40
    /// MiB/s ceiling aborted healthy runs. It has since grown: the 8-thread
    /// Ubuntu lib suite averaged 84 MiB/s and the instrumented coverage suite
    /// 89 MiB/s (runs 40346884169 and 40346884031). Those are the suite, not
    /// one runaway. 160 MiB/s stays above that peak and still aborts a process
    /// writing about twice what the suite measured.
    pub(crate) const MAX_WRITE_RATE: u64 = 160 * 1024 * 1024;
    /// How long the rate is averaged over, so a legitimate burst (a fixture
    /// repository, a build of a cache) is not mistaken for a runaway.
    pub(crate) const RATE_WINDOW: Duration = Duration::from_secs(30);
    /// Bytes one test process may write in total. The process is the whole
    /// lib suite (one binary, every test, `--test-threads=1` in CI), so this
    /// bounds the suite, not one test. 8 GiB stopped holding on 2026-11-23:
    /// the Ubuntu lib suite aborted at 8196 MiB in `workbench::` (run
    /// 45266451066) and the coverage suite at 8193 and 8203 MiB in `mcp::` and
    /// `terminal::` (runs 45268885253, 45270424352), every one a healthy run
    /// stopped by the cap, never by the rate limit. Run whole as one process
    /// with this guard off, that suite wrote 9485 MiB, and its 8644 tests
    /// measured alone (`scripts/test-disk-writes.mjs`) sum to 9623 MiB. Scaled
    /// from where each run crossed 8 GiB, the coverage suite wrote about
    /// 10.2 GiB. 16 GiB is about 1.6x that, and still aborts long before a
    /// runaway like the 549.8 GiB one above.
    ///
    /// Part of that growth was waste, and it has since been cut: a model check
    /// replaced a small file with `fs::write` ~180 000 times (1.3 GiB);
    /// fixtures wrote 64-300 MiB to cross a limit a test seam can lower; and
    /// SQLite fixtures committed every row through the WAL with a sync. After
    /// those cuts the per-test sum was about 5.4 GiB and the instrumented
    /// coverage command, in one process, wrote 6904 MiB before the last cut
    /// (384 MiB of copy fixtures). So the budget now has headroom over the
    /// suite; it is not a target. Measure before raising it again.
    ///
    /// What the Linux counter (`ru_oublock`) charges, for whoever is next: a
    /// page is counted when it goes from clean to dirty. Rewriting a dirty page
    /// in place is free; truncating a file to zero and writing it again is a
    /// fresh 4 KiB block every time; an `fsync` cleans every page it flushes, so
    /// the next write to each is counted again; and a WAL commit appends new
    /// frames, which the checkpoint then writes a second time. Deleting a file
    /// afterwards takes nothing back.
    pub(crate) const MAX_TOTAL_WRITES: u64 = 16 * 1024 * 1024 * 1024;
    const SAMPLE_EVERY: Duration = Duration::from_millis(500);
    /// The watchdog prints the process's running total each time it passes
    /// another multiple of this. Under `--test-threads=1` each line lands
    /// beside the test that was running, so a whole-suite run that nears the
    /// budget shows which stretch of the suite wrote it; the per-test script
    /// cannot, since it runs each test in a process of its own.
    pub(crate) const MILESTONE_EVERY: u64 = 512 * 1024 * 1024;
    /// `0` disables the watchdog, for a run that is meant to write. Any other
    /// number replaces both limits with that many MiB (total) and MiB/s (rate),
    /// which is how the guard's own test gives a child a budget it can break in
    /// a second.
    pub(crate) const BUDGET_ENV: &str = "GITPULSE_TEST_WRITE_BUDGET";

    pub(crate) const REPORT_ENV: &str = "GITPULSE_TEST_DISKIO_REPORT";

    /// The limits in force, or `None` when the watchdog is off.
    #[derive(Debug, PartialEq, Eq)]
    pub(crate) struct Limits {
        /// Bytes per second, averaged over `window`.
        pub(crate) rate: u64,
        pub(crate) window: Duration,
        /// Bytes in all.
        pub(crate) total: u64,
    }

    pub(crate) fn limits(setting: Option<&str>) -> Option<Limits> {
        let default = Limits {
            rate: MAX_WRITE_RATE,
            window: RATE_WINDOW,
            total: MAX_TOTAL_WRITES,
        };
        match setting.map(str::trim) {
            None | Some("") => Some(default),
            Some(text) => match text.parse::<u64>() {
                Ok(0) => None,
                Ok(mib) => Some(Limits {
                    rate: mib << 20,
                    window: Duration::from_secs(1),
                    total: mib << 20,
                }),
                // An unparseable budget must not silently switch the guard off.
                Err(_) => Some(default),
            },
        }
    }

    /// Bytes this process has written to storage, or `None` where the platform
    /// offers no counter (the caller must treat that as "unmeasured", never as
    /// zero).
    #[cfg(target_os = "macos")]
    pub(crate) fn bytes_written() -> Option<u64> {
        // `struct rusage_info_v2` from `<sys/resource.h>`: a uuid, sixteen
        // 64-bit counters, then the two disk counters.
        #[repr(C)]
        struct RusageInfoV2 {
            uuid: [u8; 16],
            counters: [u64; 16],
            diskio_bytesread: u64,
            diskio_byteswritten: u64,
        }
        extern "C" {
            fn proc_pid_rusage(pid: i32, flavor: i32, buffer: *mut RusageInfoV2) -> i32;
        }
        const RUSAGE_INFO_V2: i32 = 2;
        let mut info = RusageInfoV2 {
            uuid: [0; 16],
            counters: [0; 16],
            diskio_bytesread: 0,
            diskio_byteswritten: 0,
        };
        // SAFETY: `info` is a correctly laid-out, writable `rusage_info_v2`
        // that outlives the call; the kernel fills it for our own pid.
        let status =
            unsafe { proc_pid_rusage(std::process::id() as i32, RUSAGE_INFO_V2, &mut info) };
        (status == 0).then_some(info.diskio_byteswritten)
    }

    /// `ru_oublock` is the kernel's `write_bytes` in 512-byte units, for this
    /// process alone: reaped children go to `RUSAGE_CHILDREN`. `/proc/self/io`
    /// adds them in, which charged a test for every `git` it ran.
    #[cfg(target_os = "linux")]
    pub(crate) fn bytes_written() -> Option<u64> {
        extern "C" {
            fn getrusage(who: i32, usage: *mut Rusage) -> i32;
        }
        const RUSAGE_SELF: i32 = 0;
        let mut usage = Rusage::default();
        // SAFETY: `usage` is a writable `rusage`; the kernel fills it for
        // this process and returns 0, or leaves it and returns -1.
        let status = unsafe { getrusage(RUSAGE_SELF, &mut usage) };
        (status == 0)
            .then(|| u64::try_from(usage.oublock).ok())
            .flatten()
            .map(|blocks| blocks * 512)
    }

    /// `struct rusage` from `<sys/resource.h>`, written out because crates
    /// without `libc` include this file too. `test_support` checks it against
    /// `libc`'s.
    #[cfg(target_os = "linux")]
    #[repr(C)]
    #[derive(Default)]
    pub(crate) struct Rusage {
        times: [std::ffi::c_long; 4],
        before_oublock: [std::ffi::c_long; 8],
        pub(crate) oublock: std::ffi::c_long,
        after_oublock: [std::ffi::c_long; 5],
        /// musl keeps room here; glibc writes nothing past `ru_nivcsw`.
        reserved: [std::ffi::c_long; 16],
    }

    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    pub(crate) fn bytes_written() -> Option<u64> {
        None
    }

    /// Whether a sample history breaks the budget, and why. Pure, so the
    /// policy is tested without writing a byte.
    pub(crate) fn verdict(samples: &[(Duration, u64)], limits: &Limits) -> Option<String> {
        let (max_rate, window, max_total) = (limits.rate, limits.window, limits.total);
        let (now, written) = *samples.last()?;
        if written > max_total {
            return Some(format!(
                "this test process has written {} MiB, over its {} MiB budget",
                written >> 20,
                max_total >> 20
            ));
        }
        // The oldest sample at least `window` old; none yet means the process
        // is too young to have a rate worth judging.
        let (then, before) = samples
            .iter()
            .rev()
            .find(|(at, _)| now.saturating_sub(*at) >= window)
            .copied()?;
        let seconds = now.saturating_sub(then).as_secs_f64();
        let rate = (written.saturating_sub(before)) as f64 / seconds;
        (rate > max_rate as f64).then(|| {
            format!(
                "this test process averaged {:.0} MiB/s of disk writes over {seconds:.0} s, over \
                 its {} MiB/s budget",
                rate / (1024.0 * 1024.0),
                max_rate >> 20
            )
        })
    }

    /// The milestone `now` has reached, when it is past the one `before`
    /// had reached (a multiple of [`MILESTONE_EVERY`]).
    pub(crate) fn milestone_passed(before: u64, now: u64) -> Option<u64> {
        let reached = now / MILESTONE_EVERY;
        (reached > before / MILESTONE_EVERY).then_some(reached * MILESTONE_EVERY)
    }

    fn append_report() {
        let (Some(path), Some(bytes)) = (std::env::var_os(REPORT_ENV), bytes_written()) else {
            return;
        };
        let argv: Vec<String> = std::env::args().skip(1).collect();
        if let Ok(mut file) = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(path)
        {
            use std::io::Write;
            // One `write` call: `writeln!` on an unbuffered file issues one per
            // piece, and concurrent test processes interleave those pieces.
            let line = format!("{bytes}\t{}\n", argv.join(" "));
            let _ = file.write_all(line.as_bytes());
        }
    }

    pub(super) extern "C" fn report_at_exit() {
        append_report();
    }

    /// Starts the watchdog. A thread that cannot be started leaves the process
    /// unguarded, which is said out loud rather than assumed fine.
    pub(super) fn start_watchdog() {
        let Some(limits) = limits(std::env::var(BUDGET_ENV).ok().as_deref()) else {
            return;
        };
        if bytes_written().is_none() {
            return;
        }
        let spawned = std::thread::Builder::new()
            .name("gitpulse-write-watchdog".into())
            .spawn(move || {
                let started = Instant::now();
                let mut samples: Vec<(Duration, u64)> = Vec::new();
                let mut last = 0;
                loop {
                    std::thread::sleep(SAMPLE_EVERY);
                    let Some(written) = bytes_written() else { return };
                    if let Some(mark) = milestone_passed(last, written) {
                        eprintln!(
                            "[gitpulse-write-watchdog] {} MiB written by this process after {} s \
                             (budget {} MiB)",
                            mark >> 20,
                            started.elapsed().as_secs(),
                            limits.total >> 20
                        );
                    }
                    last = written;
                    samples.push((started.elapsed(), written));
                    // Older than twice the window is never consulted.
                    let keep_from = samples
                        .iter()
                        .position(|(at, _)| {
                            started.elapsed().saturating_sub(*at) <= limits.window * 2
                        })
                        .unwrap_or(0);
                    samples.drain(..keep_from);
                    if let Some(why) = verdict(&samples, &limits) {
                        eprintln!(
                            "\nDISK WRITE BUDGET EXCEEDED: {why}. A test is writing far more than any \
                             measured test does; aborting the run. The \
                             [gitpulse-write-watchdog] lines above mark where the total grew; \
                             find single tests with `node scripts/test-disk-writes.mjs`; set \
                             {BUDGET_ENV}=0 to disable."
                        );
                        std::process::abort();
                    }
                }
            });
        if let Err(error) = spawned {
            eprintln!("warning: disk-write watchdog not started: {error}");
        }
    }
}

/// Runs [`hermetic::install`] before `main`, in the test binary that includes
/// this file.
#[used]
#[cfg_attr(
    any(target_os = "linux", target_os = "android", target_os = "freebsd"),
    link_section = ".init_array"
)]
#[cfg_attr(target_vendor = "apple", link_section = "__DATA,__mod_init_func")]
#[cfg_attr(windows, link_section = ".CRT$XCU")]
static HERMETIC_CONSTRUCTOR: extern "C" fn() = hermetic::install;

#[cfg(test)]
mod tests {
    // A crate with `harness = false` compiles this module without its `#[test]`
    // functions, which would leave these imports unused there.
    #![allow(unused_imports)]
    use super::*;

    use std::sync::atomic::{AtomicUsize, Ordering};

    const PROBE: &str = "GITPULSE_TEST_ENV_BINDING_PROBE";

    /// The verbatim prefix is dropped in both of its forms and nothing else
    /// is touched.
    #[test]
    fn the_hermetic_root_spelling_drops_only_the_win32_verbatim_prefix() {
        use std::path::Path;
        let plain = hermetic::plain_spelling;
        assert_eq!(
            plain(Path::new(r"\\?\C:\Users\r\Temp")),
            Path::new(r"C:\Users\r\Temp")
        );
        assert_eq!(
            plain(Path::new(r"\\?\UNC\srv\share\t")),
            Path::new(r"\\srv\share\t")
        );
        assert_eq!(
            plain(Path::new(r"C:\Users\r\Temp")),
            Path::new(r"C:\Users\r\Temp")
        );
        assert_eq!(
            plain(Path::new("/private/var/folders/x")),
            Path::new("/private/var/folders/x")
        );
    }

    /// Regression (Windows, every git fixture failed): the constructor built
    /// the root from `canonicalize(temp_dir())`, which on Windows is
    /// `\\?\C:\…`, and handed paths under it to git as `GIT_CONFIG_GLOBAL`
    /// and `HOME`. Git for Windows refuses that spelling, so `git init` in
    /// every fixture died with "unknown error occurred while reading the
    /// configuration files". Every path the constructor hands git must carry a
    /// spelling git can open.
    #[test]
    fn the_paths_the_hermetic_environment_gives_git_are_not_verbatim() {
        let mut keys = vec![super::ROOT_MARKER];
        keys.extend([
            "GIT_CONFIG_GLOBAL",
            "HOME",
            "USERPROFILE",
            "XDG_CONFIG_HOME",
        ]);
        for key in keys {
            let value = std::env::var_os(key).unwrap_or_else(|| panic!("{key} is not set"));
            assert!(
                !value.to_string_lossy().starts_with(r"\\?\"),
                "{key} is {value:?}: Git for Windows cannot read a config named in the verbatim spelling"
            );
        }
        for path in [hermetic::pinned_git_config(), hermetic::home()] {
            assert!(
                !path.to_string_lossy().starts_with(r"\\?\"),
                "{} is verbatim",
                path.display()
            );
        }
    }

    /// Regression (70 socket fixtures failed): `TMPDIR` points inside the
    /// hermetic root, and a Unix socket path must fit in `sun_path` (104 bytes
    /// on macOS, 108 on Linux). The deepest socket fixture under `temp_dir()`
    /// is a `tempfile` directory (prefix plus 6 random bytes, allowed 24) holding
    /// a nested profile directory (allowed 24) holding `instance.sock`; the
    /// temp dir must leave room for all of it.
    #[cfg(unix)]
    #[test]
    fn the_hermetic_temp_dir_leaves_room_for_the_deepest_socket_fixture() {
        const SUN_PATH_MIN: usize = 104;
        let temp = std::env::temp_dir();
        assert!(
            temp.starts_with(hermetic::root()),
            "{} is not under the hermetic root",
            temp.display()
        );
        let worst = temp.as_os_str().len() + 1 + 24 + 1 + 24 + 1 + "instance.sock".len();
        assert!(
            worst < SUN_PATH_MIN,
            "a socket fixture under {} can reach {worst} bytes; sun_path holds {SUN_PATH_MIN} including the NUL",
            temp.display()
        );
    }

    /// Regression (a panic leaks a process-global override): the whole point of
    /// the type. A test that fails while holding an override must leave the
    /// environment exactly as it found it, because the next test to read that
    /// variable has no way to tell an override from the truth — and will fail
    /// somewhere else entirely, looking like an unrelated flake.
    ///
    /// Asserted for both starting states, because "restore" means two different
    /// operations: putting a value back, and taking one away.
    #[test]
    fn a_failing_test_cannot_leave_its_env_override_installed() {
        let serial = env_serial();
        // SAFETY: serialized behind `serial`; both arms below restore it.
        unsafe { std::env::remove_var(PROBE) };

        let invalidated = std::sync::Arc::new(AtomicUsize::new(0));

        // Starting absent: the override must be gone afterwards, not empty.
        let counter = std::sync::Arc::clone(&invalidated);
        let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _env = bind_env(&serial)
                .set(PROBE, "installed")
                .invalidating(move || {
                    counter.fetch_add(1, Ordering::SeqCst);
                });
            assert_eq!(
                std::env::var(PROBE).as_deref(),
                Ok("installed"),
                "the fixture must install an override before it fails"
            );
            panic!("simulated failure while holding the environment override");
        }));
        assert!(outcome.is_err(), "the fixture must actually have failed");
        assert_eq!(
            std::env::var_os(PROBE),
            None,
            "the override outlived the test that installed it; every later test \
             reading this variable would answer from a value nobody meant it to see"
        );
        assert_eq!(
            invalidated.load(Ordering::SeqCst),
            2,
            "the cache must be dropped on the way in and again on the way out, \
             including when the way out is a panic"
        );

        // Starting present: restoring is putting the old value back, and a
        // binding that only knew how to `remove_var` would pass the case above
        // while destroying a real setting here.
        // SAFETY: serialized behind `serial`; removed at the end of the test.
        unsafe { std::env::set_var(PROBE, "pre-existing") };
        let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _env = bind_env(&serial).set(PROBE, "installed").remove(PROBE);
            assert_eq!(std::env::var_os(PROBE), None);
            panic!("simulated failure while holding the environment override");
        }));
        assert!(outcome.is_err(), "the fixture must actually have failed");
        assert_eq!(
            std::env::var(PROBE).as_deref(),
            Ok("pre-existing"),
            "restoring must put the previous value back, not unset the variable"
        );

        // SAFETY: serialized behind `serial`, which is still held here.
        unsafe { std::env::remove_var(PROBE) };
    }
}
