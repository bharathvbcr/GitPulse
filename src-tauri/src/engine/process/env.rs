// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Subprocess environment pinning, scrubbing, allowlisting, and tool lookup.

use super::outside::{self, NotFound};
use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
#[cfg(unix)]
use std::sync::RwLock;
#[cfg(unix)]
use std::time::Duration;

/// Environment names git reads that can redirect it away from the repository
/// and settings the caller picked, or change what it prints. Every git child
/// has these removed ([`pin_git_environment`]), whichever builder spawned it.
///
/// - the repository pointers: where the index, objects, alternates, common dir,
///   namespace and shallow file live;
/// - the config channels, `GIT_CONFIG_PARAMETERS` being the shell-quoted one
///   (`'alias.st=!sh -c …'` outranks even repo-local config);
/// - transport and credential redirection: `GIT_SSH`, `GIT_SSH_COMMAND`,
///   `GIT_PROXY_COMMAND`, `GIT_ASKPASS` and friends;
/// - output and matching behaviour: `GIT_DIFF_OPTS` overrides `-U3`, and the
///   pathspec switches (`GIT_LITERAL_PATHSPECS`, `GIT_GLOB_PATHSPECS`,
///   `GIT_NOGLOB_PATHSPECS`, `GIT_ICASE_PATHSPECS`) retarget the `:(literal)`
///   pathspecs the writers rely on, so `stage f*.txt` could touch other files;
/// - `GIT_ATTR_SOURCE`, which swaps the attributes diffs and filters see.
pub(super) const STRIPPED_GIT_ENV: &[&str] = &[
    "GIT_DIR",
    "GIT_WORK_TREE",
    "GIT_INDEX_FILE",
    "GIT_OBJECT_DIRECTORY",
    "GIT_ALTERNATE_OBJECT_DIRECTORIES",
    "GIT_COMMON_DIR",
    "GIT_NAMESPACE",
    "GIT_SHALLOW_FILE",
    "GIT_ATTR_SOURCE",
    "GIT_CONFIG",
    "GIT_CONFIG_GLOBAL",
    "GIT_CONFIG_SYSTEM",
    "GIT_CONFIG_COUNT",
    "GIT_CONFIG_PARAMETERS",
    "GIT_EXTERNAL_DIFF",
    "GIT_SEQUENCE_EDITOR",
    "GIT_EXEC_PATH",
    "GIT_SSH",
    "GIT_SSH_COMMAND",
    "GIT_SSH_VARIANT",
    "GIT_PROXY_COMMAND",
    "GIT_ASKPASS",
    "GIT_DIFF_OPTS",
    "GIT_LITERAL_PATHSPECS",
    "GIT_GLOB_PATHSPECS",
    "GIT_NOGLOB_PATHSPECS",
    "GIT_ICASE_PATHSPECS",
];

/// Families of names removed by prefix: the numbered config channel, credential
/// helper overrides, and every tracing switch (`GIT_TRACE`, `GIT_TRACE2*`,
/// `GIT_TRACE_PACKET`, ...), whose output floods stderr and pushes the fatal
/// line out of the few bytes of it that are kept.
pub(super) const STRIPPED_GIT_ENV_PREFIXES: &[&str] = &[
    "GIT_CONFIG_KEY_",
    "GIT_CONFIG_VALUE_",
    "GIT_CREDHELPER",
    "GIT_TRACE",
];

/// True for inherited environment names [`pin_git_environment`] removes.
pub(crate) fn is_injected_git_env(name: &str) -> bool {
    let upper = name.to_ascii_uppercase();
    STRIPPED_GIT_ENV.contains(&upper.as_str())
        || STRIPPED_GIT_ENV_PREFIXES
            .iter()
            .any(|prefix| upper.starts_with(prefix))
}

/// The locale a git child runs under. Messages are pinned to English (the
/// parsers match git's words) through `LC_MESSAGES` and `LANGUAGE`, which
/// govern message catalogs and nothing else. `LC_ALL` is NOT set: it overrides
/// every other locale variable, so a hook, gpg or pinentry that git execs would
/// get the C locale (US-ASCII for Ruby) where the same command works from a
/// terminal. The inherited `LANG` and `LC_CTYPE` pass through; an inherited
/// `LC_ALL` is removed, and when it was the user's only encoding (neither `LANG`
/// nor `LC_CTYPE` set) its value moves into `LC_CTYPE` so the encoding survives.
/// Returns the `LC_CTYPE` to set, if any.
pub(crate) fn lc_ctype_from_inherited(
    lc_all: Option<&std::ffi::OsStr>,
    lang: Option<&std::ffi::OsStr>,
    lc_ctype: Option<&std::ffi::OsStr>,
) -> Option<std::ffi::OsString> {
    let present = |v: Option<&std::ffi::OsStr>| v.is_some_and(|v| !v.is_empty());
    match lc_all {
        Some(all) if present(lc_all) && !present(lang) && !present(lc_ctype) => {
            Some(all.to_os_string())
        }
        _ => None,
    }
}

/// The one place the environment of a git child is decided. Both spawn
/// builders ([`git_command_with_env`] for git itself and
/// [`build_capture_command_in`] for tools that shell out to git, such as `gh`)
/// call it, so they cannot drift apart: a setting added here reaches both.
///
/// Prompts and pagers are off, messages are English (the parsers match git's
/// words; see [`lc_ctype_from_inherited`] for why `LC_ALL` is not the
/// mechanism; one edge of that policy: a parent with `LC_ALL=C.UTF-8` and
/// `LANG=C` keeps `LANG=C` and loses the UTF-8 `LC_ALL`, because `LANG` counts
/// as the user's stated encoding), optional locks are skipped so a read never contends with a
/// writer, every name in [`STRIPPED_GIT_ENV`] and [`STRIPPED_GIT_ENV_PREFIXES`]
/// is removed, and the editors are pinned to `true`.
///
/// Editors are neutralized AFTER the strip, which would otherwise remove
/// `GIT_SEQUENCE_EDITOR` right back out again. Removal alone is not enough:
/// with none set, git falls back to `core.editor` and then to vi, and any
/// subcommand that wants a message (`rebase --continue`, `am --continue`,
/// `merge --continue`, a bare `commit`) launches it against a null stdin and
/// blocks until the command timeout — surfacing as "git timed out" rather than
/// a result. `true` exits 0 immediately, so git accepts the message it
/// prepared. Every message-bearing call here already passes `-m` or
/// `--no-edit`, so no existing caller's behaviour changes.
pub(crate) fn pin_git_environment(cmd: &mut Command) {
    cmd.env("GIT_TERMINAL_PROMPT", "0")
        .env("GCM_INTERACTIVE", "never")
        .env("GIT_OPTIONAL_LOCKS", "0")
        .env("LC_MESSAGES", "C")
        .env("LANGUAGE", "C");
    let inherited = |name: &str| std::env::var_os(name);
    if let Some(ctype) = lc_ctype_from_inherited(
        inherited("LC_ALL").as_deref(),
        inherited("LANG").as_deref(),
        inherited("LC_CTYPE").as_deref(),
    ) {
        cmd.env("LC_CTYPE", ctype);
    }
    cmd.env_remove("LC_ALL");
    strip_injected_git_env(cmd);
    cmd.env("GIT_EDITOR", "true")
        .env("GIT_SEQUENCE_EDITOR", "true");
}

/// Removes every name in [`STRIPPED_GIT_ENV`] and [`STRIPPED_GIT_ENV_PREFIXES`]
/// from the child's environment: the explicit names always (so a name set after
/// this call but before the spawn is still removed), and the prefix families by
/// scanning what the process holds now.
///
/// The one list of what must not reach a git child, shared by
/// [`pin_git_environment`] and the test fixtures' `test_support::pin_git`, which
/// strip more on top of it (identities, the ceiling, templates) rather than
/// keep a second copy of this one.
pub(crate) fn strip_injected_git_env(cmd: &mut Command) {
    for name in STRIPPED_GIT_ENV {
        cmd.env_remove(name);
    }
    for (name, _) in std::env::vars_os() {
        if is_injected_git_env(&name.to_string_lossy()) {
            cmd.env_remove(&name);
        }
    }
}

/// Fallback directories searched when a bare tool name is missing from the
/// inherited `PATH`, and appended to the child's PATH so nested lookups (a
/// shebang script's interpreter, `govulncheck` shelling out to `go`) resolve
/// the same way.
///
/// GUI launches on macOS (Finder, Dock, `open`) hand the app a minimal PATH
/// (`/usr/bin:/bin:/usr/sbin:/sbin`) that omits Homebrew and user-local bin
/// directories, so `Command::new("gh")` failed to resolve even though the CLI
/// was installed — every GitHub view then reported "`gh` is not installed".
/// Terminal launches never saw this. Superset of the convention mirrored from
/// [`crate::harness::sidecar::resolve_binary`] with Go and Rust toolchain
/// locations for scanners that spawn `go` or `cargo` themselves; nonexistent
/// entries are harmlessly skipped.
///
/// `CARGO_HOME` is deliberately not consulted for the Rust entry. A custom
/// value is set in a shell profile, and a GUI launch inherits no shell
/// profile — so in the launch this whole mechanism exists for, reading it
/// would find nothing. In the launches where it *is* set, PATH was inherited
/// too and resolution never reaches this list. `~/.cargo/bin` is rustup's
/// default and the only spelling reachable here.
#[cfg(any(windows, test))]
pub(super) fn windows_gui_launch_fallback_dirs(
    home: Option<&std::ffi::OsStr>,
    program_files: Option<&std::ffi::OsStr>,
    program_files_x86: Option<&std::ffi::OsStr>,
    local_app_data: Option<&std::ffi::OsStr>,
) -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    let mut push_unique = |path: PathBuf| {
        if !dirs.contains(&path) {
            dirs.push(path);
        }
    };

    let pf = program_files
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(r"C:\Program Files"));
    let pf_x86 = program_files_x86
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(r"C:\Program Files (x86)"));

    // Git for Windows (system-wide install).
    push_unique(pf.join("Git").join("cmd"));
    push_unique(pf.join("Git").join("usr").join("bin"));
    push_unique(pf_x86.join("Git").join("cmd"));

    // Go toolchain (MSI installer default and legacy C:\Go\bin).
    push_unique(pf.join("Go").join("bin"));
    push_unique(PathBuf::from(r"C:\Go\bin"));

    let local_app_data_dir = local_app_data
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .or_else(|| home.map(|h| PathBuf::from(h).join("AppData").join("Local")));
    if let Some(lad) = local_app_data_dir {
        // Winget portable links and per-user Git for Windows.
        push_unique(lad.join("Microsoft").join("WinGet").join("Links"));
        push_unique(lad.join("Programs").join("Git").join("cmd"));
    }

    if let Some(home) = home.filter(|v| !v.is_empty()) {
        let home_dir = PathBuf::from(home);
        // Scoop shims.
        push_unique(home_dir.join("scoop").join("shims"));
        // User local binaries (Agent Connect links, user CLIs).
        push_unique(home_dir.join(".local").join("bin"));
        push_unique(home_dir.join(".grok").join("bin"));
        // Standard GOPATH\bin and rustup/cargo bin.
        push_unique(home_dir.join("go").join("bin"));
        push_unique(home_dir.join(".cargo").join("bin"));
    }

    dirs
}

pub(super) fn gui_launch_fallback_dirs(home: Option<&std::ffi::OsStr>) -> Vec<PathBuf> {
    #[cfg(windows)]
    {
        let pf = std::env::var_os("ProgramFiles");
        let pf_x86 = std::env::var_os("ProgramFiles(x86)");
        let lad = std::env::var_os("LOCALAPPDATA");
        windows_gui_launch_fallback_dirs(home, pf.as_deref(), pf_x86.as_deref(), lad.as_deref())
    }
    #[cfg(not(windows))]
    {
        let mut dirs = vec![
            PathBuf::from("/opt/homebrew/bin"),
            PathBuf::from("/usr/local/bin"),
        ];
        if let Some(home) = home {
            dirs.push(PathBuf::from(home).join(".local/bin"));
            // Grok Build installs the real binary under `~/.grok/bin` and may
            // only symlink `grok` into `~/.local/bin`. A GUI PATH that sees
            // neither Homebrew nor that symlink still has to find it.
            dirs.push(PathBuf::from(home).join(".grok/bin"));
        }
        // Fixed system path, so it does not depend on knowing `home` — gating it
        // on that withheld a still-valid directory from launchd/daemon contexts,
        // which are exactly the ones with no inherited PATH. Kept in its original
        // position so no existing precedence between these dirs shifts.
        dirs.push(PathBuf::from("/usr/local/go/bin"));
        if let Some(home) = home {
            // Standard GOBIN/GOPATH install location (`go install ...` default).
            dirs.push(PathBuf::from(home).join("go/bin"));
            // rustup's install root: `cargo`, `rustc`, `rustup` and every
            // `cargo-*` subcommand binary (`cargo-audit`, `cargo-llvm-cov`) live
            // here and nowhere a GUI-launch PATH can see.
            dirs.push(PathBuf::from(home).join(".cargo/bin"));
            dirs.extend(version_manager_bin_dirs(Path::new(home)));
        }
        dirs
    }
}

/// How many nvm Node versions are searched, newest first.
#[cfg(not(windows))]
const MAX_NVM_VERSIONS: usize = 16;

/// The version-manager and JavaScript package-manager directories under
/// `home` that exist, where `npm i -g` and friends put agent CLIs.
///
/// Only existing ones, unlike the fixed list they follow: there are many of
/// them, most hosts have one or two, and every entry lengthens each child's
/// `PATH` and the "we looked in" messages.
#[cfg(not(windows))]
fn version_manager_bin_dirs(home: &Path) -> Vec<PathBuf> {
    let mut dirs: Vec<PathBuf> = [
        ".volta/bin",
        ".asdf/shims",
        ".local/share/mise/shims",
        ".local/share/fnm/aliases/default/bin",
        "Library/Application Support/fnm/aliases/default/bin",
        ".bun/bin",
        ".npm-global/bin",
        ".local/share/pnpm",
        "Library/pnpm",
    ]
    .iter()
    .map(|dir| home.join(dir))
    .collect();
    dirs.extend(nvm_bin_dirs(home));
    dirs.retain(|dir| dir.is_dir());
    dirs
}

/// `~/.nvm/versions/node/<version>/bin`, newest version first. nvm has no shim
/// directory, and its setup usually sits in `~/.zshrc` or `~/.bashrc`, which
/// the non-interactive [`probe_login_shell_path`] does not read.
#[cfg(not(windows))]
fn nvm_bin_dirs(home: &Path) -> Vec<PathBuf> {
    let Ok(entries) = std::fs::read_dir(home.join(".nvm/versions/node")) else {
        return Vec::new();
    };
    let mut versions: Vec<(Vec<u64>, PathBuf)> = entries
        .flatten()
        .filter_map(|entry| {
            let name = entry.file_name();
            let version = name
                .to_str()?
                .strip_prefix('v')?
                .split('.')
                .map(|part| part.parse().ok())
                .collect::<Option<Vec<u64>>>()?;
            Some((version, entry.path().join("bin")))
        })
        .collect();
    versions.sort_by(|a, b| b.cmp(a));
    versions.truncate(MAX_NVM_VERSIONS);
    versions.into_iter().map(|(_, bin)| bin).collect()
}

/// Shells that accept `-l` as "start as a login shell".
///
/// A closed set rather than "append `-l` to whatever `$SHELL` names": an
/// unknown shell handed an unknown flag fails to start at all, and a terminal
/// that will not open is strictly worse than one with a short `PATH`. The
/// login-shell `PATH` probe runs nothing outside it either.
pub(crate) const LOGIN_FLAG_SHELLS: &[&str] = &[
    "zsh", "bash", "sh", "dash", "ksh", "mksh", "fish", "tcsh", "csh",
];

/// Bound on the login-shell probe, so a hung profile holds its thread no
/// longer than this.
#[cfg(unix)]
const LOGIN_SHELL_PROBE_TIMEOUT: Duration = Duration::from_secs(3);

/// Stdout cap for the probe: far above any usable `PATH`, for noisy profiles.
#[cfg(unix)]
const LOGIN_SHELL_PROBE_MAX_STDOUT_BYTES: usize = 256 * 1024;

/// Markers around the probed `PATH`, so what a profile prints before it or a
/// logout script after it is not read as part of it.
#[cfg(unix)]
const LOGIN_SHELL_PATH_BEGIN: &str = "__WL_PATH_BEGIN__";
#[cfg(unix)]
const LOGIN_SHELL_PATH_END: &str = "__WL_PATH_END__";

/// The user's login-shell `PATH` directories, empty until the probe answers.
#[cfg(unix)]
static LOGIN_SHELL_PATH: RwLock<Vec<PathBuf>> = RwLock::new(Vec::new());

/// The command that prints `PATH` between the markers. In fish a quoted
/// `$PATH` joins with colons too, but only since 3.0; `string join` always has.
#[cfg(unix)]
fn login_shell_probe_script(shell_name: &str) -> String {
    let value = if shell_name == "fish" {
        "(string join : $PATH)"
    } else {
        "\"$PATH\""
    };
    format!("printf '\\n{LOGIN_SHELL_PATH_BEGIN}%s{LOGIN_SHELL_PATH_END}\\n' {value}")
}

/// The shell the probe runs: `$SHELL`, or the platform default when it is not
/// set. A `$SHELL` that is relative, not executable or not one of
/// [`LOGIN_FLAG_SHELLS`] is not run at all.
#[cfg(unix)]
fn login_probe_shell(shell_var: Option<&std::ffi::OsStr>) -> Option<PathBuf> {
    let shell = match shell_var.filter(|value| !value.is_empty()) {
        Some(value) => PathBuf::from(value),
        None if cfg!(target_os = "macos") => PathBuf::from("/bin/zsh"),
        None => PathBuf::from("/bin/sh"),
    };
    let known = shell
        .file_name()
        .and_then(|name| name.to_str())
        .is_some_and(|name| LOGIN_FLAG_SHELLS.contains(&name));
    (known && shell.is_absolute() && is_executable_file(&shell)).then_some(shell)
}

/// The absolute directories between the last pair of markers in `stdout`, in
/// order and without repeats.
#[cfg(unix)]
fn parse_login_shell_path(stdout: &str) -> Vec<PathBuf> {
    let Some((_, after)) = stdout.rsplit_once(LOGIN_SHELL_PATH_BEGIN) else {
        return Vec::new();
    };
    let Some((value, _)) = after.split_once(LOGIN_SHELL_PATH_END) else {
        return Vec::new();
    };
    // Half the inherited ceiling, so the two joined stay well inside what one
    // environment string may hold.
    if value.len() > MAX_INHERITED_PATH_BYTES / 2 {
        return Vec::new();
    }
    let mut dirs = Vec::new();
    for dir in std::env::split_paths(value) {
        if dir.is_absolute() && !dirs.contains(&dir) {
            dirs.push(dir);
        }
    }
    dirs
}

/// Runs `shell -l -c` once and reads back its `PATH`. Never interactive: an
/// interactive shell without a terminal can stop on a prompt or job control.
/// Empty when the shell fails, times out or answers in another form.
#[cfg(unix)]
fn probe_login_shell_path(shell: &Path, timeout: Duration) -> Vec<PathBuf> {
    let Some((program, name)) = shell
        .to_str()
        .zip(shell.file_name().and_then(|name| name.to_str()))
    else {
        return Vec::new();
    };
    let script = login_shell_probe_script(name);
    let path_var = std::env::var_os("PATH");
    // The inherited PATH as it is: extending it here would read our own
    // fallbacks back as if the user's profile had chosen them.
    let cmd = build_capture_command_in(
        program,
        &["-l", "-c", &script],
        Some(Path::new("/")),
        &[],
        path_var.as_deref(),
        None,
        PathSource::Explicit,
    );
    match super::runner::run_bounded_capped(
        cmd,
        "login shell PATH probe",
        timeout,
        None,
        LOGIN_SHELL_PROBE_MAX_STDOUT_BYTES,
    ) {
        Ok(out) if out.success => parse_login_shell_path(&String::from_utf8_lossy(&out.stdout)),
        Ok(_) => {
            log::warn!(target: "process", "login shell PATH probe failed; using the inherited PATH and the known directories");
            Vec::new()
        }
        Err(error) => {
            log::warn!(target: "process", "login shell PATH probe did not answer: {}", error.message());
            Vec::new()
        }
    }
}

/// Reads the user's login-shell `PATH` once, on a thread of its own: a profile
/// can take seconds, and neither the window nor a terminal may wait for it.
/// Until it answers, lookups use the inherited `PATH` and the fixed
/// directories.
///
/// Called by the app and by the terminal host, the two long-lived processes
/// that start agent CLIs. Hooks and command-line tools never run it.
///
/// Returns the thread, for work that may wait for the answer; `None` when it
/// did not start.
#[cfg(unix)]
pub(crate) fn start_login_shell_path_probe() -> Option<std::thread::JoinHandle<()>> {
    let started =
        crate::supervisor::spawn_once("login-shell-path", "login shell PATH probe", || {
            let Some(shell) = login_probe_shell(std::env::var_os("SHELL").as_deref()) else {
                return;
            };
            let dirs = probe_login_shell_path(&shell, LOGIN_SHELL_PROBE_TIMEOUT);
            if dirs.is_empty() {
                return;
            }
            *LOGIN_SHELL_PATH
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner) = dirs;
            // A tool looked for before this answer may be cached as absent.
            crate::tool_capability::invalidate_all();
        });
    started
        .inspect_err(|error| {
            log::warn!(target: "process", "login shell PATH probe did not start: {error}");
        })
        .ok()
}

#[cfg(all(test, unix))]
thread_local! {
    /// Stands in for [`LOGIN_SHELL_PATH`] on one test thread.
    static TEST_LOGIN_SHELL_PATH: std::cell::RefCell<Vec<PathBuf>> =
        const { std::cell::RefCell::new(Vec::new()) };
}

/// Runs `body` as if the login-shell probe had answered `dirs`, on this thread
/// only.
#[cfg(all(test, unix))]
pub(crate) fn with_login_shell_path_for_test<T>(dirs: Vec<PathBuf>, body: impl FnOnce() -> T) -> T {
    struct Restore(Vec<PathBuf>);
    impl Drop for Restore {
        fn drop(&mut self) {
            TEST_LOGIN_SHELL_PATH.set(std::mem::take(&mut self.0));
        }
    }
    let _restore = Restore(TEST_LOGIN_SHELL_PATH.replace(dirs));
    body()
}

/// What an inherited `PATH` is widened with, in order: the user's own
/// login-shell `PATH` when it is known, then the [`gui_launch_fallback_dirs`]
/// it does not already name.
fn inherited_path_extras(home: Option<&std::ffi::OsStr>) -> Vec<PathBuf> {
    #[cfg(all(unix, not(test)))]
    let mut dirs = LOGIN_SHELL_PATH
        .read()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone();
    #[cfg(all(unix, test))]
    let mut dirs = TEST_LOGIN_SHELL_PATH.with_borrow(Clone::clone);
    #[cfg(not(unix))]
    let mut dirs = Vec::new();
    for dir in gui_launch_fallback_dirs(home) {
        if !dirs.contains(&dir) {
            dirs.push(dir);
        }
    }
    dirs
}

/// Whose `PATH` a spawn was handed, which decides whether the
/// [`gui_launch_fallback_dirs`] may widen it.
///
/// The fallback dirs repair an *inherited* PATH that a GUI launch left
/// minimal. A PATH a caller chose on purpose — a test simulating a host with
/// a tool absent — is the whole answer, and widening it made the choice
/// meaningless: a scan told "cargo-deny is not on this PATH" still found
/// `/opt/homebrew/bin/cargo-deny` on any host that had one.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum PathSource {
    /// Read from the process environment: searched first, then the fallback
    /// dirs, and the child's PATH is extended the same way. Without what is
    /// inside the repository the child works in, for both.
    Inherited,
    /// As [`Self::Inherited`] for the program, but its children see all of the
    /// folders: an agent works with the tools a repository brings along.
    ForAgent,
    /// All of the folders for both: a local CI step, or a command a person has
    /// run in the repository, is meant to find what is in `node_modules/.bin`.
    /// Git comes from outside here as well.
    WithProject,
    /// Supplied by the caller: searched alone, and handed to the child as is.
    Explicit,
}

/// Directories a bare program name is searched in, in precedence order.
///
/// Single owner of that list for resolution ([`resolve_spawn_program_in`],
/// [`find_external_tool_with`]). Empty entries are dropped: POSIX reads one as
/// "the current directory".
fn tool_search_dirs(
    path_var: Option<&std::ffi::OsStr>,
    home: Option<&std::ffi::OsStr>,
    source: PathSource,
) -> Vec<PathBuf> {
    let mut dirs: Vec<PathBuf> = path_var
        .map(std::env::split_paths)
        .into_iter()
        .flatten()
        .filter(|entry| entry.is_absolute())
        .collect();
    if source != PathSource::Explicit {
        dirs.extend(inherited_path_extras(home));
    }
    dirs
}

/// First entry of `dirs` holding a spawnpable file named `program`.
///
/// Deliberately stricter than an `is_file()` scan so resolution matches what
/// the OS PATH walk would have done:
/// - relative directory entries are ignored. POSIX reads an empty entry as
///   "the current directory", and a relative candidate would be resolved by
///   the spawn against the child's post-`chdir` working directory (`cwd`
///   argument), silently searching the wrong tree;
/// - on Unix the candidate must carry an execute bit — `execvp` skips
///   non-executable matches rather than failing the whole lookup, and picking
///   one would turn "tool found" into a PermissionDenied spawn error;
/// - broken symlinks and directories named like the tool are skipped;
/// - on Windows the suffixed spellings are tried BEFORE the bare name, in the
///   order the OS itself uses, and a name that already carries one of those
///   suffixes is never double-suffixed.
pub(crate) fn find_in_dirs(program: &str, dirs: &[PathBuf]) -> Option<PathBuf> {
    let names = spawn_candidate_names(program);
    dirs.iter().filter(|dir| dir.is_absolute()).find_map(|dir| {
        names
            .iter()
            .map(|name| dir.join(name))
            .find(|candidate| is_executable_file(candidate))
    })
}

/// Apple's `/usr/bin/git` is not git. It is the `xcrun` shim, which works out
/// the active developer directory and then execs the real binary under it, on
/// every call. `benches/process_spawn.rs` times `git rev-parse HEAD` with the
/// child environment set here, interleaved: on an M-series host the shim's
/// p50 was 7.9 ms, Homebrew's git 4.2 ms (-47%) and the developer-tools
/// binary the shim execs 3.3 ms (-59%). Homebrew's is preferred anyway: it is
/// the git a user installed on purpose, and usually newer. Every git read
/// GitPulse makes is a spawn, so the shim roughly doubled the cost of each.
/// SIP keeps `/usr/bin` read-only, so this path is always the shim.
#[cfg(target_os = "macos")]
pub(crate) const XCRUN_GIT_SHIM: &str = "/usr/bin/git";

/// Package-manager directories whose `git` is preferred over the shim:
/// Homebrew on Apple silicon, then Homebrew on Intel and other `/usr/local`
/// installs. Deliberately not every GUI fallback directory — a stray `git` in
/// `~/.cargo/bin` or `~/go/bin` is not one the user chose as their git.
#[cfg(target_os = "macos")]
pub(crate) const REAL_GIT_DIRS: [&str; 2] = ["/opt/homebrew/bin", "/usr/local/bin"];

/// The developer directories `xcrun` itself would consult, most specific
/// first: `DEVELOPER_DIR`, then the `xcode-select` choice (a symlink, so no
/// spawn is needed to read it), then the Command Line Tools default.
#[cfg(target_os = "macos")]
pub(crate) fn developer_dirs() -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    if let Some(dir) = std::env::var_os("DEVELOPER_DIR").filter(|dir| !dir.is_empty()) {
        dirs.push(PathBuf::from(dir));
    }
    if let Ok(dir) = std::fs::read_link("/var/db/xcode_select_link") {
        dirs.push(dir);
    }
    dirs.push(PathBuf::from("/Library/Developer/CommandLineTools"));
    dirs
}

/// `resolved`, unless it is the `xcrun` shim and a real git is installed:
/// then a package-manager git from `real_git_dirs`, else the binary the shim
/// would have exec'd from the first of `developer_dirs` that holds one. A
/// git found earlier on `PATH` than `/usr/bin` is the user's choice and is
/// returned untouched; so is the shim when no real git exists, because then
/// the shim is what offers to install the developer tools.
#[cfg(target_os = "macos")]
pub(crate) fn past_xcrun_git_shim(
    resolved: PathBuf,
    real_git_dirs: &[PathBuf],
    developer_dirs: &[PathBuf],
) -> PathBuf {
    let shim = Path::new(XCRUN_GIT_SHIM);
    if resolved != shim {
        return resolved;
    }
    let packaged = real_git_dirs.iter().map(|dir| dir.join("git"));
    // `DEVELOPER_DIR` may name the `Xcode.app` bundle as well as its
    // `Contents/Developer`; `xcrun` accepts both, so both are tried.
    let developer = developer_dirs.iter().flat_map(|dir| {
        [
            dir.join("usr/bin/git"),
            dir.join("Contents/Developer/usr/bin/git"),
        ]
    });
    // A candidate that is a link back to the shim would cost exactly what the
    // shim does, so it is judged by where it leads, not by its own name.
    packaged
        .chain(developer)
        .filter(|candidate| candidate.is_absolute() && is_executable_file(candidate))
        .find(|candidate| std::fs::canonicalize(candidate).is_ok_and(|target| target != shim))
        .unwrap_or(resolved)
}

/// [`past_xcrun_git_shim`] with only the folders that are outside the repositories
/// `roots` are in: `DEVELOPER_DIR` is an environment variable like `PATH`.
#[cfg(target_os = "macos")]
pub(crate) fn past_xcrun_git_shim_outside(
    resolved: PathBuf,
    roots: &[PathBuf],
    home: Option<&OsStr>,
) -> PathBuf {
    if resolved != Path::new(XCRUN_GIT_SHIM) {
        return resolved;
    }
    let is_outside = |path: &PathBuf| outside::is_outside(path, roots, home);
    let mut packaged: Vec<PathBuf> = REAL_GIT_DIRS.map(PathBuf::from).into();
    packaged.retain(is_outside);
    let mut developer = developer_dirs();
    developer.retain(is_outside);
    let git = past_xcrun_git_shim(resolved.clone(), &packaged, &developer);
    if is_outside(&git) {
        git
    } else {
        resolved
    }
}

/// Executable suffixes tried on Windows, in the order `CreateProcess`'
/// own `PATHEXT` walk uses them.
///
/// A fixed list rather than the environment's `PATHEXT`: the default value of
/// that variable also carries `.VBS`, `.JS`, `.WSF` and friends, which are
/// Windows Script Host inputs. Resolving a tool name to one of those would
/// hand an interpreter a script this process never meant to run, and no tool
/// GitPulse spawns ships as one.
#[cfg(windows)]
const WINDOWS_EXECUTABLE_SUFFIXES: &[&str] = &[".com", ".exe", ".bat", ".cmd"];

/// Names to try for `program` in one directory, most specific first.
///
/// On Windows the bare name is tried LAST, not first. Node installs both
/// `npm.cmd` and an extension-less `npm` — a shell script for Git Bash — in
/// the same directory, and `is_executable_file` counts any regular file there.
/// Trying the bare name first therefore resolved the shell script and handed
/// it to `CreateProcess`, which fails with "%1 is not a valid Win32
/// application" (os error 193). The OS PATH walk would have found `npm.cmd`.
///
/// SECURITY: this makes `.bat`/`.cmd` resolvable, so a spawn can now reach a
/// batch file. It does not introduce shell interpretation: `std::process`
/// detects a batch target, routes it through `cmd.exe` itself, and quotes the
/// arguments with cmd's own rules — returning `InvalidInput` for an argument
/// it cannot safely escape rather than emitting a mis-quoted command line
/// (the CVE-2024-24576 fix, present since 1.77.2). Building a `cmd /c` line
/// here by hand is what would have added that surface.
pub(super) fn spawn_candidate_names(program: &str) -> Vec<String> {
    #[cfg(windows)]
    {
        let lower = program.to_ascii_lowercase();
        if WINDOWS_EXECUTABLE_SUFFIXES
            .iter()
            .any(|suffix| lower.ends_with(suffix))
        {
            return vec![program.to_string()];
        }
        let mut names: Vec<String> = WINDOWS_EXECUTABLE_SUFFIXES
            .iter()
            .map(|suffix| format!("{program}{suffix}"))
            .collect();
        names.push(program.to_string());
        names
    }
    #[cfg(not(windows))]
    {
        vec![program.to_string()]
    }
}

/// True when `path` is a regular, executable file (symlinks followed; broken
/// links, directories and non-executable files are false).
#[cfg(unix)]
pub(crate) fn is_executable_file(path: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    std::fs::metadata(path)
        .map(|meta| meta.is_file() && meta.permissions().mode() & 0o111 != 0)
        .unwrap_or(false)
}

/// Windows counterpart: any regular file counts (extension handling is the
/// caller's job via [`find_in_dirs`]' name list).
#[cfg(windows)]
pub(crate) fn is_executable_file(path: &Path) -> bool {
    std::fs::metadata(path)
        .map(|meta| meta.is_file())
        .unwrap_or(false)
}

/// Longest inherited `PATH` [`extended_child_path`] will still append to.
///
/// `argv` and `envp` share one buffer and `execve` fails the whole spawn with
/// `E2BIG` once it is full — 1 MiB on this project's macOS hosts, measured by
/// the test that pins this rather than taken from a manual. A PATH anywhere
/// near that is pathological, but appending to it is how a helpful change
/// becomes the reason a spawn that used to work stops working, and the failure
/// arrives as "Failed to spawn git: Argument list too long" with nothing
/// pointing back here. Below this ceiling the handful of short fallback dirs
/// cannot move the total meaningfully; at or above it the child keeps exactly
/// the environment it would have inherited without us.
pub(super) const MAX_INHERITED_PATH_BYTES: usize = 64 * 1024;

/// Child-side `PATH` value: inherited entries first (precedence preserved),
/// then the [`inherited_path_extras`] that are not already present.
///
/// Resolving the top-level program is not enough. Shebang scripts re-resolve
/// their interpreter through `env` against the CHILD's PATH, and tools such as
/// `npm` (`#!/usr/bin/env node`), `composer` (`php`) and `bundler-audit`
/// (`ruby`) live exactly where a GUI-minimal PATH cannot see. Without this,
/// resolving `/opt/homebrew/bin/npm` succeeds and the spawn still dies with
/// "env: node: No such file or directory" (exit 127) — which reads downstream
/// as "npm is not installed".
///
/// Returns `None` when the joined value cannot be built (an entry with a
/// disallowed character) or when the inherited value already sits at
/// [`MAX_INHERITED_PATH_BYTES`]; the caller then leaves the inherited PATH
/// untouched rather than degrading the child to an empty one — or to one the
/// kernel refuses to exec.
pub(crate) fn extended_child_path(
    path_var: Option<&std::ffi::OsStr>,
    home: Option<&std::ffi::OsStr>,
) -> Option<std::ffi::OsString> {
    if path_var.is_some_and(|value| value.len() >= MAX_INHERITED_PATH_BYTES) {
        return None;
    }
    std::env::join_paths(child_path_folders(path_var, home)).ok()
}

/// The folders of a child's `PATH`: the absolute ones that were inherited, then the
/// ones Waylode adds unless what was inherited is as long as [`MAX_INHERITED_PATH_BYTES`].
fn child_path_folders(path_var: Option<&OsStr>, home: Option<&OsStr>) -> Vec<PathBuf> {
    // Only absolute entries survive. An empty entry is POSIX for "the current
    // directory", and `.`, `bin` or `./node_modules/.bin` resolve against the
    // child's cwd, which for git helpers and sidecars is the repository the
    // user opened. Keeping any of them would let an untrusted clone put its
    // own `git-*`, `node` or `npm` ahead of the real ones.
    let mut entries: Vec<PathBuf> = path_var
        .map(std::env::split_paths)
        .into_iter()
        .flatten()
        .filter(|entry| entry.is_absolute())
        .collect();
    if path_var.is_none() && cfg!(unix) {
        // PATH entirely absent (daemon/launchd-style contexts): seed the Unix
        // default search set (confstr `_CS_PATH`) so appending fallbacks does
        // not leave children with nothing but Homebrew dirs.
        entries.push(PathBuf::from("/usr/bin"));
        entries.push(PathBuf::from("/bin"));
    }
    if path_var.is_some_and(|value| value.len() >= MAX_INHERITED_PATH_BYTES) {
        return entries;
    }
    if let Some(waylode_bin_dir) = crate::tool_install::companion::waylode_bin_dir() {
        if !entries.contains(&waylode_bin_dir) {
            entries.push(waylode_bin_dir);
        }
    }
    for dir in inherited_path_extras(home) {
        if !entries.contains(&dir) {
            entries.push(dir);
        }
    }
    entries
}

/// While this variable is there, Windows and `cmd.exe` look for a program named without a
/// folder on `PATH` alone, and not in the current folder first. Its value does not matter.
/// See `NeedCurrentDirectoryForExePathW` in Microsoft's documentation.
pub(crate) const NOT_IN_CURRENT_FOLDER: &str = "NoDefaultCurrentDirectoryInExePath";

/// Has `cmd`, and what it starts by name, look on `PATH` alone. Not for a terminal, a local
/// CI step or a command a person runs in a repository: `build.cmd` means the one there.
pub(crate) fn look_on_path_alone(cmd: &mut Command) {
    if cfg!(windows) {
        cmd.env(NOT_IN_CURRENT_FOLDER, "1");
    }
}

/// Which folders of `PATH` a child is given when some of them are inside the repository
/// it works on. The program Waylode starts comes from outside in either case.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum RepositoryFolders {
    /// None of them. What the program starts by name comes from outside as well.
    LeftOut,
    /// All of them, for a child that runs what the repository brings along, such as its
    /// hooks: those look in `node_modules/.bin`. Only where a person approved that.
    ForChildren,
}

/// Where no program is: the path a search answers with instead of a bare name, which the
/// system would look for on `PATH` once more. Only an administrator can put anything there.
const NOWHERE: &str = if cfg!(windows) {
    r"C:\Windows\System32\waylode-not-found"
} else {
    "/nonexistent/waylode-not-found"
};
/// The same for a program that is only inside. The folder it is in follows.
const ONLY_INSIDE: &str = if cfg!(windows) {
    r"C:\Windows\System32\waylode-only-inside\"
} else {
    "/nonexistent/waylode-only-inside"
};
/// The same when the repository could not be looked at.
const NOT_CHECKED: &str = if cfg!(windows) {
    r"C:\Windows\System32\waylode-not-checked"
} else {
    "/nonexistent/waylode-not-checked"
};

/// The path that stands for `program`, which was not found because of `why`.
fn refused_program(program: &str, why: &NotFound) -> PathBuf {
    match why {
        NotFound::Nowhere => Path::new(NOWHERE).join(program),
        NotFound::OnlyInside(folder) => {
            let mut path = OsString::from(ONLY_INSIDE);
            path.push(folder);
            PathBuf::from(path).join(program)
        }
        NotFound::Unreadable(error) => {
            crate::logging::record_in_file(&format!("looking for {program}: {error}"));
            Path::new(NOT_CHECKED).join(program)
        }
    }
}

/// Whether `program` stands for one that was looked for and is not there.
pub(super) fn is_nowhere(program: &OsStr) -> bool {
    Path::new(program).parent() == Some(Path::new(NOWHERE))
}

/// What to tell a person about `program`, a path of a command, when it stands for one that
/// is not started. `None` for a program that is somewhere, or simply not installed.
pub(super) fn refused_program_message(program: &OsStr) -> Option<String> {
    let path = Path::new(program);
    let name = path.file_name()?.to_string_lossy().into_owned();
    if path.parent() == Some(Path::new(NOT_CHECKED)) {
        let why = format!(
            "Waylode could not tell whether {name} belongs to this project, so it did not start \
             it. Check that the project's .git can be read and that PATH names its folders \
             without \"..\", then try again."
        );
        return Some(super::not_used::not_used(&name, why));
    }
    let folder = path.parent()?.to_string_lossy().into_owned();
    let folder = folder.strip_prefix(ONLY_INSIDE)?;
    let why = format!(
        "{name} was found only inside this project ({folder}), so Waylode doesn't use it. \
         Install {name} outside the project, then try again."
    );
    Some(super::not_used::not_used(&name, why))
}

/// The `PATH` made of `folders`. Never an empty one: to many programs that is the current
/// folder, which is the repository.
fn joined(folders: &[PathBuf]) -> OsString {
    let usable = folders
        .iter()
        .filter(|folder| std::env::join_paths([folder]).is_ok());
    match std::env::join_paths(usable) {
        Ok(path) if !path.is_empty() => path,
        _ => OsString::from(NOWHERE),
    }
}

/// The value for a child's `PATH` when only `folders` were let through, or `None` to let it
/// inherit. That is for Windows, where the inherited one stays unless a folder has to go.
/// Setting `PATH` there replaces a `Path`: std compares the names of variables without
/// regard to case (`EnvKey` in `library/std/src/sys/process/windows.rs`).
fn child_path_of(folders: &[PathBuf], path_var: Option<&OsStr>) -> Option<OsString> {
    if !cfg!(windows) {
        return Some(joined(folders));
    }
    let inherited: Vec<PathBuf> = std::env::split_paths(path_var?).collect();
    let kept: Vec<PathBuf> = inherited
        .iter()
        .filter(|folder| folders.contains(folder))
        .cloned()
        .collect();
    (kept.len() != inherited.len()).then(|| joined(&kept))
}

/// [`child_path_of`] for a command the runner starts. On Windows an unchanged `PATH` is
/// written down as well: the runner takes a missing one for one that nobody has judged
/// ([`default_child_path`]) and would walk every folder of it a second time.
fn judged_child_path(folders: &[PathBuf], path_var: Option<&OsStr>) -> Option<OsString> {
    child_path_of(folders, path_var).or_else(|| path_var.map(OsStr::to_os_string))
}

/// A program from outside the repositories a command is about.
#[derive(Debug)]
pub(crate) struct OutsideProgram {
    /// Its path, always absolute. When there is none, one where nothing is; starting that
    /// fails, and [`refused_program_message`] knows what to say.
    pub(crate) program: PathBuf,
    /// The `PATH` for what it starts, or `None` where there is none to pass on.
    pub(crate) child_path: Option<OsString>,
}

/// The `git` for a command about `roots`, from the folders its own `PATH` will have.
///
/// On Windows every folder is asked for `git.exe` first. Up to now std looked for `git`
/// there, which finds that one alone, in the folders of the parent's `PATH`, relative ones
/// included (`resolve_exe` and `search_paths` in `library/std/src/sys/process/windows.rs`).
/// A script named `git` is taken only when there is no program.
pub(crate) fn git_outside(
    path_var: Option<&OsStr>,
    home: Option<&OsStr>,
    roots: &[PathBuf],
) -> OutsideProgram {
    let rounds: &[&[&str]] = if cfg!(windows) {
        &[&["git.exe"], &["git.com", "git.bat", "git.cmd"]]
    } else {
        &[&["git"]]
    };
    let rounds: Vec<Vec<String>> = rounds
        .iter()
        .map(|names| names.iter().map(|name| (*name).to_string()).collect())
        .collect();
    let folders = child_path_folders(path_var, home);
    let (program, folders) = program_outside("git", &rounds, &folders, home, roots);
    #[cfg(target_os = "macos")]
    let program = past_xcrun_git_shim_outside(program, roots, home);
    OutsideProgram {
        program,
        child_path: judged_child_path(&folders, path_var),
    }
}

/// `program` from outside every repository this process works on, for one that answers for
/// all of them: one Manvi judges the commands of every repository that is open. In
/// `PATH` first, then in the [`gui_launch_fallback_dirs`].
pub(crate) fn find_companion(program: &str) -> Result<String, NotFound> {
    if program.is_empty() || program.contains('/') || program.contains('\\') {
        return Err(NotFound::Nowhere);
    }
    let path_var = std::env::var_os("PATH");
    let home = std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE"));
    let dirs = tool_search_dirs(path_var.as_deref(), home.as_deref(), PathSource::Inherited);
    find_outside_known(program, &dirs, home.as_deref())
        .map(|program| program.to_string_lossy().into_owned())
}

/// The first of `names` on `PATH` itself that is outside the repository `repo` is in.
pub(crate) fn find_on_path_outside(names: Vec<String>, repo: &Path) -> Option<PathBuf> {
    let path_var = std::env::var_os("PATH")?;
    let home = std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE"));
    let folders: Vec<PathBuf> = std::env::split_paths(&path_var).collect();
    let roots = outside::with_working_folder(vec![repo.to_path_buf()]);
    outside::search(
        &folders,
        &[names],
        &roots,
        home.as_deref(),
        is_executable_file,
    )
    .program
    .ok()
}

/// Whether every step of `path` is outside the repository `repo` is in.
pub(crate) fn is_outside_repository(path: &Path, repo: &Path) -> bool {
    let home = std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE"));
    let roots = outside::with_working_folder(vec![repo.to_path_buf()]);
    outside::is_outside(path, &roots, home.as_deref())
}

/// Whether `path`, found earlier, is outside every repository this process works on now.
pub(crate) fn is_outside_known_repositories(path: &Path) -> bool {
    let home = std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE"));
    outside::is_outside(path, &outside::known_repositories(), home.as_deref())
}

/// Whether every one of `paths` may still be on the `PATH` of a program that answers for
/// all repositories: judged as [`companion_child_path`] picks them, so a folder that is not
/// there is no reason against it.
pub(crate) fn none_is_inside_known_repositories<P: AsRef<Path>>(paths: &[P]) -> bool {
    let home = std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE"));
    outside::none_is_inside(paths, &outside::known_repositories(), home.as_deref())
}

/// The `PATH` for a child that works on every repository that is open, without the folders
/// inside any of them. `None` lets it inherit.
pub(crate) fn companion_child_path() -> Option<OsString> {
    let path_var = std::env::var_os("PATH");
    let home = std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE"));
    let roots = outside::known_repositories();
    child_path_outside(path_var.as_deref(), home.as_deref(), &roots)
}

/// [`extended_child_path`] without the folders inside the repositories `roots` are in.
fn child_path_outside(
    path_var: Option<&OsStr>,
    home: Option<&OsStr>,
    roots: &[PathBuf],
) -> Option<OsString> {
    let folders = child_path_folders(path_var, home);
    let found = outside::search(&folders, &[], roots, home, is_executable_file);
    child_path_of(&found.folders, path_var)
}

/// The first of `rounds` in `folders` that is outside the repositories `roots` are in, or
/// the path that stands for `name` when there is none, and the folders let through.
pub(super) fn program_outside(
    name: &str,
    rounds: &[Vec<String>],
    folders: &[PathBuf],
    home: Option<&OsStr>,
    roots: &[PathBuf],
) -> (PathBuf, Vec<PathBuf>) {
    let found = outside::search(folders, rounds, roots, home, is_executable_file);
    let program = found
        .program
        .unwrap_or_else(|why| refused_program(name, &why));
    (program, found.folders)
}

/// Give a hand-built child the same `PATH` [`build_capture_command`] gives its
/// own, unless the caller already chose one.
///
/// Resolving a tool and *running* it are two different PATH questions, and
/// until this existed only the first was answered. [`find_external_tool`]
/// searches the [`gui_launch_fallback_dirs`] on top of `PATH`, so a
/// GUI-launched GitPulse finds `~/.local/bin/devmap` and then spawns it with
/// launchd's `/usr/bin:/bin:/usr/sbin:/sbin` — a PATH that cannot see the
/// binary we just resolved out of it.
///
/// That is not a cosmetic difference for a tool whose job is to inspect the
/// machine. `devmap doctor` resolves the bare `devmap` command named by host
/// MCP configs against its own `PATH`; handed the minimal one it finds
/// nothing, records `exists: false`, and reports "host MCP config names a
/// devmap path that is not a file: devmap — this is not version skew".
/// GitPulse then renders that as an installation fault. It is not one: it is
/// the PATH we chose, described back to us as the user's broken install — a
/// check that could not run, naming a cause it did not have.
///
/// Two conditions keep this from changing anything else:
///
/// - **The caller wins.** A `PATH` already set on the command (the terminal's
///   own environment, [`build_capture_command`], the harness sidecar) is left
///   exactly as it is; this only fills an absent one.
/// - **The program must already be a path.** Rust falls back from
///   `posix_spawn` to `fork` when `PATH` is overridden for a *bare* program
///   name (`env_saw_path() && !program_is_path()` in `std`), and forking a
///   large GUI process is both slow and the shape behind the concurrent-spawn
///   descriptor races this module already guards. Every production spawn that
///   reaches here carries a resolved path; bare names arrive through
///   [`build_capture_command`] or [`git_command_with_env`], which resolve the
///   program *and* set `PATH` themselves, so the first condition already
///   excludes them.
///
/// The folders inside the repository the child works in are left out. On Windows
/// the inherited `PATH` stays unless one of them has to go (see
/// [`child_path_of`]).
pub(crate) fn default_child_path(cmd: &mut Command) {
    let path_var = std::env::var_os("PATH");
    let home = std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE"));
    default_child_path_with_env(cmd, path_var.as_deref(), home.as_deref());
}

/// [`default_child_path`] with the environment passed in, mirroring the
/// [`git_command`] / [`git_command_with_env`] split so the three guards can be
/// tested without writing to the process environment out from under every
/// other test in the binary.
pub(super) fn default_child_path_with_env(
    cmd: &mut Command,
    path_var: Option<&std::ffi::OsStr>,
    home: Option<&std::ffi::OsStr>,
) {
    // `components()` rather than a `/` scan: it is the same question `std`
    // asks (`program_is_path`), and it answers it identically for "./devmap"
    // and for a `Path`-typed program built without a literal separator.
    if Path::new(cmd.get_program()).components().count() <= 1 {
        return;
    }
    if cmd
        .get_envs()
        .any(|(key, _)| key == std::ffi::OsStr::new("PATH"))
    {
        return;
    }
    let roots = roots_of(cmd.get_current_dir());
    if let Some(child_path) = child_path_outside(path_var, home, &roots) {
        cmd.env("PATH", child_path);
    }
}

/// The repositories a program must stay outside of: the one `cwd` is in, or without a
/// folder every one this process works on.
fn roots_of(cwd: Option<&Path>) -> Vec<PathBuf> {
    match cwd {
        Some(dir) => outside::with_working_folder(vec![dir.to_path_buf()]),
        None => outside::known_repositories(),
    }
}

/// Resolves the `program` argument of [`capture_command`] to a spawner-ready
/// form.
///
/// A name containing a path separator is honored verbatim. A bare name is
/// searched in `path_var` first (preserving normal PATH precedence), then in
/// the [`gui_launch_fallback_dirs`]. Found anywhere, its path is returned;
/// found nowhere, or only inside a repository this process works on, the bare
/// name passes through unchanged. That is for a message or an `is_absolute`
/// check; what is started comes from [`program_to_start`].
///
/// Crate-visible so the dependency scanner can quote the resolved location of
/// a tool that exists but fails to run, under the same injectable seams its
/// spawns use.
pub(crate) fn resolve_spawn_program_with(
    program: &str,
    path_var: Option<&std::ffi::OsStr>,
    home: Option<&std::ffi::OsStr>,
) -> String {
    resolve_spawn_program_in(program, path_var, home, PathSource::Inherited)
}

/// [`resolve_spawn_program_with`] for a `path_var` of known [`PathSource`]:
/// an explicit one is searched alone.
pub(crate) fn resolve_spawn_program_in(
    program: &str,
    path_var: Option<&std::ffi::OsStr>,
    home: Option<&std::ffi::OsStr>,
    source: PathSource,
) -> String {
    if program.contains('/') || program.contains('\\') {
        return program.to_string();
    }
    let dirs = tool_search_dirs(path_var, home, source);
    let found = match source {
        PathSource::Explicit | PathSource::WithProject => find_in_dirs(program, &dirs),
        PathSource::Inherited | PathSource::ForAgent => {
            find_outside_known(program, &dirs, home).ok()
        }
    };
    found.map_or_else(
        || program.to_string(),
        |path| path.to_string_lossy().into_owned(),
    )
}

/// `program` in the first of `dirs` that is outside every repository this process works on.
fn find_outside_known(
    program: &str,
    dirs: &[PathBuf],
    home: Option<&OsStr>,
) -> Result<PathBuf, NotFound> {
    let rounds = [spawn_candidate_names(program)];
    let roots = outside::known_repositories();
    outside::search(dirs, &rounds, &roots, home, is_executable_file).program
}

/// The path to start for `program`, for a child that works in `cwd`: always a path, never
/// a name the system would look for once more. With none to start, [`not_startable`] says
/// so for the path this answers with. A `program` that is a path is taken as it is.
pub(crate) fn program_to_start(
    program: &str,
    path_var: Option<&OsStr>,
    home: Option<&OsStr>,
    cwd: &Path,
) -> String {
    if program.contains('/') || program.contains('\\') {
        return program.to_string();
    }
    let dirs = tool_search_dirs(path_var, home, PathSource::ForAgent);
    let rounds = [spawn_candidate_names(program)];
    let (path, _) = program_outside(program, &rounds, &dirs, home, &roots_of(Some(cwd)));
    path.to_string_lossy().into_owned()
}

/// Why a program that was looked for here cannot be started, or `None` for one that is
/// there to try.
pub(crate) fn not_startable(program: &OsStr) -> Option<String> {
    refused_program_message(program).or_else(|| {
        is_nowhere(program).then(|| {
            let name = Path::new(program).file_name().unwrap_or_default();
            format!(
                "{} is not installed, or not on the PATH Waylode sees.",
                name.to_string_lossy()
            )
        })
    })
}

/// The non-`PATH` directories [`find_external_tool`] searches, for messages
/// that have to tell a user where a missing tool was looked for.
///
/// Derived from the list the lookup itself uses rather than spelled out at the
/// message site: a hand-written list silently goes stale the moment a
/// directory is added here, and a "we looked in X" that omits where we
/// actually looked is a wrong answer, not a terse one.
pub(crate) fn external_tool_fallback_dirs() -> Vec<PathBuf> {
    let home = std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE"));
    inherited_path_extras(home.as_deref())
}

/// Shared lookup for subsystems that need to *find* an external tool without
/// spawning it (the harness sidecar's `manvi`, presence checks that want the
/// resolved path). Single owner of PATH + GUI-fallback resolution semantics;
/// bare names only — anything with a separator is not searched.
pub(crate) fn find_external_tool(program: &str) -> Option<String> {
    let path_var = std::env::var_os("PATH");
    let home = std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE"));
    find_external_tool_with(program, path_var.as_deref(), home.as_deref())
}

/// [`find_external_tool`] with the environment passed in, so a caller can
/// reproduce a GUI launch's PATH without writing to the process environment.
pub fn find_external_tool_with(
    program: &str,
    path_var: Option<&std::ffi::OsStr>,
    home: Option<&std::ffi::OsStr>,
) -> Option<String> {
    if program.is_empty() || program.contains('/') || program.contains('\\') {
        return None;
    }
    let dirs = tool_search_dirs(path_var, home, PathSource::Inherited);
    find_outside_known(program, &dirs, home)
        .ok()
        .map(|p| p.to_string_lossy().into_owned())
}

/// Windows' legacy path limit. Beyond it a path needs the `\\?\` prefix to be
/// addressable at all, so a result that long keeps the prefix rather than
/// becoming a spelling Windows cannot open.
#[cfg(windows)]
const WINDOWS_LEGACY_PATH_LIMIT: usize = 260;

/// A `\\?\`-prefixed Windows path rewritten in ordinary form, or `None` when
/// the prefix has to stay.
///
/// Split out as string logic so the rules can be tested on any host: the
/// `Prefix` parse this mirrors only happens on Windows, and these are exactly
/// the cases that were wrong in production.
///
/// Compiled off Windows only for those tests: production has no use for it
/// there, and an ungated copy would be dead code under `-D warnings`.
#[cfg(any(windows, test))]
pub(crate) fn simplified_windows_path(path: &str) -> Option<String> {
    let rest = path.strip_prefix(r"\\?\")?;
    let simplified = if let Some(unc) = rest.strip_prefix(r"UNC\") {
        // \\?\UNC\server\share -> \\server\share
        format!(r"\\{unc}")
    } else {
        // \\?\C:\dir -> C:\dir. Anything that is not a drive-letter root
        // (a device path such as \\?\Volume{...}) has no ordinary spelling.
        let bytes = rest.as_bytes();
        let is_drive_root = bytes.first().is_some_and(u8::is_ascii_alphabetic)
            && bytes.get(1) == Some(&b':')
            && bytes.get(2) == Some(&b'\\');
        if !is_drive_root {
            return None;
        }
        rest.to_string()
    };
    #[cfg(windows)]
    if simplified.len() > WINDOWS_LEGACY_PATH_LIMIT {
        return None;
    }
    Some(simplified)
}

/// `std::fs::canonicalize` in a spelling external tools accept.
///
/// On Windows `canonicalize` always answers with a verbatim `\\?\` path -- it
/// asks the OS for the final name by handle -- and git refuses to use one as a
/// working tree:
///
///   fatal: could not create work tree dir '\\?\C:\...\healthy': Invalid argument
///
/// The prefix also leaks into user-facing text ("Already cloned at \\?\C:\..."),
/// so every caller that hands a resolved path to a child process or to a
/// message wants this rather than `canonicalize`.
///
/// SECURITY: this does not weaken any containment check built on it. The
/// symlink resolution has already happened inside `canonicalize`; removing the
/// prefix does not change which file the path denotes, and callers that
/// compare a child against a parent still compare two paths produced the same
/// way. What it gives up is the extended-length namespace, which is why a
/// result that no longer fits the legacy limit keeps its prefix instead of
/// becoming a path Windows would refuse to open.
///
/// On every other platform this is `canonicalize`, unchanged.
pub fn canonicalize_plain(path: &Path) -> std::io::Result<PathBuf> {
    let canonical = path.canonicalize()?;
    Ok(match canonical.to_str() {
        Some(text) => PathBuf::from(plain_path_text(text)),
        None => canonical,
    })
}

/// `path` in the spelling git takes as a command-line argument.
///
/// [`canonicalize_plain`] for a path that is already in hand as text: the
/// repository admission and trust identity spell every checkout `\\?\C:\...`
/// (the sandbox containment checks depend on that), and git refuses that form
/// as an argument -- `git worktree add '\\?\C:\...\wt'` dies with `could not
/// create leading directories ... Invalid argument`. A path with no ordinary
/// spelling (beyond the legacy limit, a device path) is returned unchanged.
///
/// The same string reaches the command gate and the spawn, so both judge one
/// spelling. Identity off Windows, where a backslash is a filename character.
pub(crate) fn plain_path_text(path: &str) -> String {
    #[cfg(windows)]
    if let Some(simplified) = simplified_windows_path(path) {
        return simplified;
    }
    path.to_owned()
}

/// Assembles the `capture_command` child with injectable `PATH`/home lookups,
/// mirroring the seam [`resolve_spawn_program_with`] gives the resolver.
///
/// Bare names are resolved up front: the child inherits our environment, but
/// `Command` performs its PATH walk with it, so a GUI-minimal PATH cannot be
/// patched from inside the child. The resolved script's own interpreter lookup
/// (`env node` inside npm) walks the same inherited PATH, so the fallback dirs
/// are appended to the child's PATH too (on Windows it stays as inherited).
///
/// `source` also says whether folders inside the repository at `cwd` take part.
/// The program is always a path: a name found nowhere becomes one where nothing
/// is, because the system would look for a bare one on `PATH` once more.
pub(crate) fn build_capture_command(
    program: &str,
    args: &[&str],
    cwd: Option<&Path>,
    extra_env: &[(&str, &str)],
    path_var: Option<&std::ffi::OsStr>,
    home: Option<&std::ffi::OsStr>,
) -> Command {
    build_capture_command_in(
        program,
        args,
        cwd,
        extra_env,
        path_var,
        home,
        PathSource::Inherited,
    )
}

/// What to start for `program` in a child that works in `cwd`, and the `PATH` it gets; see
/// [`PathSource`]. `None` leaves the child's `PATH` to the caller of this.
fn resolve_for_child(
    program: &str,
    cwd: Option<&Path>,
    path_var: Option<&OsStr>,
    home: Option<&OsStr>,
    source: PathSource,
) -> (PathBuf, Option<OsString>) {
    // A path is started as it is given. No name is looked for then, only the folders.
    let given = program.contains('/') || program.contains('\\');
    let dirs = match source {
        PathSource::Explicit => tool_search_dirs(path_var, home, source),
        _ => child_path_folders(path_var, home),
    };
    let git = matches!(program, "git" | "git.exe");
    let anywhere = source == PathSource::Explicit || (source == PathSource::WithProject && !git);
    let (found, folders) = if anywhere {
        let found = (!given).then(|| find_in_dirs(program, &dirs)).flatten();
        let found = found.unwrap_or_else(|| refused_program(program, &NotFound::Nowhere));
        (found, dirs)
    } else {
        let rounds = (!given).then(|| spawn_candidate_names(program));
        program_outside(program, rounds.as_slice(), &dirs, home, &roots_of(cwd))
    };
    let child_path = match source {
        // Left as it is on Windows, where the resolved program is enough.
        PathSource::Explicit if cfg!(windows) => None,
        PathSource::Explicit => path_var.map(|_| joined(&folders)),
        PathSource::Inherited => judged_child_path(&folders, path_var),
        PathSource::ForAgent | PathSource::WithProject if cfg!(windows) => {
            path_var.map(OsStr::to_os_string)
        }
        PathSource::ForAgent | PathSource::WithProject => extended_child_path(path_var, home),
    };
    let program = if given { PathBuf::from(program) } else { found };
    (program, child_path)
}

/// [`build_capture_command`] for a `path_var` of known [`PathSource`]. An
/// explicit PATH is both the resolution search path and, verbatim apart from
/// dropped empty and relative entries, the child's PATH — so nothing the child re-resolves
/// (a shebang interpreter, a nested tool) reaches past it either.
pub(crate) fn build_capture_command_in(
    program: &str,
    args: &[&str],
    cwd: Option<&Path>,
    extra_env: &[(&str, &str)],
    path_var: Option<&std::ffi::OsStr>,
    home: Option<&std::ffi::OsStr>,
    source: PathSource,
) -> Command {
    let (resolved, child_path) = resolve_for_child(program, cwd, path_var, home, source);
    let mut cmd = Command::new(&resolved);
    // The same environment [`git_command`] gives git ([`pin_git_environment`]):
    // captured tools shell out to git themselves (`gh pr checkout` fetches and
    // merges in the repo; npm/go/cargo read git config), and CI-style inherited
    // pointers (GIT_DIR, GIT_INDEX_FILE, GIT_CONFIG_PARAMETERS, ...) would
    // redirect them off the repository the caller picked, a localized message
    // would defeat the parsers, and a credential manager could prompt. Applied
    // before `extra_env`, so a caller that explicitly passes one of these
    // still wins.
    pin_git_environment(&mut cmd);
    cmd.env("GH_PROMPT_DISABLED", "1")
        // gh consults this before printing update notices; keep subprocess
        // output deterministic instead of interleaving a self-update banner.
        .env("GH_NO_UPDATE_NOTIFIER", "1")
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    if let Some(dir) = cwd {
        cmd.current_dir(dir);
    }
    // Applied before `extra_env` so an explicit caller-provided PATH wins.
    match child_path {
        Some(child_path) => {
            cmd.env("PATH", child_path);
        }
        // Never left to inherit: the process PATH is exactly what an
        // explicit one replaces.
        None if source == PathSource::Explicit && !cfg!(windows) => {
            cmd.env_remove("PATH");
        }
        None => {}
    }
    if source != PathSource::WithProject {
        look_on_path_alone(&mut cmd);
    }
    for (key, value) in extra_env {
        cmd.env(key, value);
    }
    cmd
}

/// Names a scrubbed child may inherit (compared upper-cased). An allowlist, not
/// a denylist: a token variable nobody has heard of yet is dropped by default.
/// Proxy and CA variables are the user's own transport settings, not
/// credentials a repository's config can ask npm to expand into a request.
const SCRUBBED_ENV_ALLOWLIST: &[&str] = &[
    "HOME",
    "USERPROFILE",
    "USER",
    "LOGNAME",
    "LANG",
    "LANGUAGE",
    "TMPDIR",
    "TMP",
    "TEMP",
    "XDG_CONFIG_HOME",
    "XDG_CACHE_HOME",
    "XDG_DATA_HOME",
    "BUN_INSTALL",
    "VOLTA_HOME",
    "ASDF_DIR",
    "ASDF_DATA_DIR",
    "NVM_DIR",
    "NVM_BIN",
    "FNM_DIR",
    "HTTP_PROXY",
    "HTTPS_PROXY",
    "NO_PROXY",
    "ALL_PROXY",
    "NODE_EXTRA_CA_CERTS",
    "SSL_CERT_FILE",
    "SSL_CERT_DIR",
    "SYSTEMROOT",
    "SYSTEMDRIVE",
    "WINDIR",
    "COMSPEC",
    "PATHEXT",
    "APPDATA",
    "LOCALAPPDATA",
    "PROGRAMFILES",
    "PROGRAMDATA",
    "HOMEDRIVE",
    "HOMEPATH",
];

/// Name endings that mark a compound variable as a secret on top of the
/// credential-name table the ledger's redactor owns
/// ([`crate::ledger::redact::is_secret_field_name`]). Those are the shapes the
/// table's own suffix list leaves out on purpose for diagnostics (a bare `key`
/// would swallow `public_key`), spelled here with the qualifier that makes
/// them secret in an environment variable: `SIGNING_SECRET_KEY`,
/// `DEPLOY_PRIVATE_KEY`, `S3_ACCESS_KEY`, `DB_PASS`.
const CREDENTIAL_ENV_NAME_SUFFIXES: &[&str] =
    &["_secret_key", "_private_key", "_access_key", "_pass"];

/// Whether an environment variable's *name* says its value is a credential
/// (`GH_TOKEN`, `AWS_SECRET_ACCESS_KEY`, `NPM_TOKEN`, `OPENAI_API_KEY`).
/// A name-shape classifier for a denylist: the inverse of
/// [`SCRUBBED_ENV_ALLOWLIST`], used where a terminal must keep most of its
/// inherited environment (`TERM`, `SHELL`, `EDITOR`, toolchain homes) but not
/// the ambient tokens.
pub(crate) fn is_credential_env_name(name: &str) -> bool {
    if crate::ledger::redact::is_secret_field_name(name) {
        return true;
    }
    let normalized = crate::ledger::redact::normalize_field_name(name);
    CREDENTIAL_ENV_NAME_SUFFIXES
        .iter()
        .any(|suffix| normalized.ends_with(suffix))
}

fn scrubbed_env_allows(name: &str) -> bool {
    let upper = name.to_ascii_uppercase();
    upper == "PATH" || upper.starts_with("LC_") || SCRUBBED_ENV_ALLOWLIST.contains(&upper.as_str())
}

/// The variable a child reads its home directory from: `USERPROFILE` on
/// Windows, `HOME` elsewhere.
pub(super) const HOME_ENV_VAR: &str = if cfg!(windows) { "USERPROFILE" } else { "HOME" };

/// Replaces `cmd`'s environment with the allowlisted part of `inherited` plus
/// everything the builder set explicitly (PATH, the git pins, `extra_env`).
/// A variable the builder explicitly removed stays removed. `also_allowed`
/// names further inherited variables to keep (the ones the user's own npm
/// config references). This form keeps only the fixed allowlist; production
/// goes through [`restrict_env_to_allowlist_plus`].
#[cfg(test)]
pub(super) fn restrict_env_to_allowlist<I>(
    cmd: &mut Command,
    inherited: I,
    home: Option<&std::ffi::OsStr>,
) where
    I: IntoIterator<Item = (std::ffi::OsString, std::ffi::OsString)>,
{
    restrict_env_to_allowlist_plus(cmd, inherited, home, &[]);
}

/// [`restrict_env_to_allowlist`] that also keeps the inherited variables named
/// in `also_allowed`.
pub(super) fn restrict_env_to_allowlist_plus<I>(
    cmd: &mut Command,
    inherited: I,
    home: Option<&std::ffi::OsStr>,
    also_allowed: &[String],
) where
    I: IntoIterator<Item = (std::ffi::OsString, std::ffi::OsString)>,
{
    let mut explicit = Vec::new();
    let mut removed = Vec::new();
    for (key, value) in cmd.get_envs() {
        match value {
            Some(value) => explicit.push((key.to_os_string(), value.to_os_string())),
            None => removed.push(key.to_os_string()),
        }
    }
    cmd.env_clear();
    for (key, value) in inherited {
        let allowed = key.to_str().is_some_and(|name| {
            scrubbed_env_allows(name) || also_allowed.iter().any(|n| n == name)
        });
        if allowed && !removed.contains(&key) {
            // An inherited `PATH` is one that nobody has judged. The runner knows a judged
            // one by the name in capitals, so on Windows this one keeps the system's.
            let raw_path = cfg!(windows) && key.eq_ignore_ascii_case("PATH");
            let key = if raw_path {
                OsString::from("Path")
            } else {
                key
            };
            cmd.env(key, value);
        }
    }
    if let Some(home) = home {
        cmd.env(HOME_ENV_VAR, home);
    }
    for (key, value) in explicit {
        // Windows knows a variable in any case and keeps the name it was first set by:
        // without this, the builder's `PATH` would be stored as the inherited `Path`.
        cmd.env_remove(&key);
        cmd.env(key, value);
    }
}

#[cfg(all(test, unix))]
mod login_shell_tests {
    use super::*;
    use std::ffi::OsStr;

    fn script(dir: &Path, name: &str, body: &str) -> PathBuf {
        use std::os::unix::fs::PermissionsExt;
        std::fs::create_dir_all(dir).unwrap();
        let path = dir.join(name);
        std::fs::write(&path, format!("#!/bin/sh\n{body}\n")).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        path
    }

    #[test]
    fn the_probed_path_is_read_between_the_last_markers_only() {
        let stdout = "banner__WL_PATH_BEGIN__/stale__WL_PATH_END__\n\
                      motd__WL_PATH_BEGIN__:/opt/a:rel/bin:.::/opt/b:/opt/a__WL_PATH_END__bye\n";
        assert_eq!(
            parse_login_shell_path(stdout),
            [PathBuf::from("/opt/a"), PathBuf::from("/opt/b")]
        );
        assert!(parse_login_shell_path("/usr/bin:/bin\n").is_empty());
        assert!(parse_login_shell_path("__WL_PATH_BEGIN__/unterminated\n").is_empty());
        let huge = "/a:".repeat(MAX_INHERITED_PATH_BYTES);
        let huge = format!("__WL_PATH_BEGIN__{huge}__WL_PATH_END__");
        assert!(parse_login_shell_path(&huge).is_empty());
    }

    #[test]
    fn only_a_known_absolute_executable_shell_is_probed() {
        let dir = tempfile::tempdir().unwrap();
        let zsh = script(dir.path(), "zsh", "exit 0");
        let nu = script(dir.path(), "nu", "exit 0");
        assert_eq!(login_probe_shell(Some(zsh.as_os_str())), Some(zsh));
        assert_eq!(login_probe_shell(Some(nu.as_os_str())), None);
        assert_eq!(login_probe_shell(Some(OsStr::new("bin/zsh"))), None);
        let missing = dir.path().join("missing/bash");
        assert_eq!(login_probe_shell(Some(missing.as_os_str())), None);
    }

    /// The real command line against a real shell, with a profile stood in for
    /// by a wrapper that prints a banner and exports a directory.
    #[test]
    fn the_probe_reads_what_the_login_shell_exports() {
        let dir = tempfile::tempdir().unwrap();
        let shell = script(
            dir.path(),
            "sh",
            "[ \"$1 $2\" = '-l -c' ] || exit 9\n\
             echo welcome\n\
             PATH=\"/opt/from-profile/bin:$PATH\"; export PATH\n\
             exec /bin/sh -c \"$3\"",
        );
        let dirs = probe_login_shell_path(&shell, Duration::from_secs(20));
        assert_eq!(dirs.first(), Some(&PathBuf::from("/opt/from-profile/bin")));
    }

    #[test]
    fn a_hung_or_failing_shell_answers_nothing_within_its_bound() {
        let dir = tempfile::tempdir().unwrap();
        let hung = script(&dir.path().join("hung"), "sh", "sleep 60");
        let started = std::time::Instant::now();
        assert!(probe_login_shell_path(&hung, Duration::from_millis(200)).is_empty());
        assert!(started.elapsed() < crate::test_support::coverage_relaxed(Duration::from_secs(30)));
        let failing = script(&dir.path().join("failing"), "sh", "exit 1");
        assert!(probe_login_shell_path(&failing, Duration::from_secs(20)).is_empty());
    }

    #[test]
    fn login_shell_directories_follow_an_inherited_path_and_never_an_explicit_one() {
        let dir = tempfile::tempdir().unwrap();
        let probed = dir.path().join("probed");
        let tool = script(&probed, "waylode-login-path-tool", "exit 0");
        let resolve = |source| {
            resolve_spawn_program_in(
                "waylode-login-path-tool",
                Some(OsStr::new("/usr/bin:/bin")),
                Some(dir.path().as_os_str()),
                source,
            )
        };
        with_login_shell_path_for_test(vec![probed.clone()], || {
            assert_eq!(resolve(PathSource::Inherited), tool.to_string_lossy());
            assert_eq!(resolve(PathSource::Explicit), "waylode-login-path-tool");
            let child = extended_child_path(
                Some(OsStr::new("/usr/bin:/bin")),
                Some(dir.path().as_os_str()),
            )
            .unwrap();
            let entries: Vec<PathBuf> = std::env::split_paths(&child).collect();
            assert_eq!(entries[..2], ["/usr/bin", "/bin"].map(PathBuf::from));
            let at = |wanted: &Path| entries.iter().position(|dir| dir == wanted).unwrap();
            assert!(at(&probed) < at(Path::new("/opt/homebrew/bin")));
            // The "we looked in" messages name them too.
            assert_eq!(external_tool_fallback_dirs().first(), Some(&probed));
        });
    }
}
