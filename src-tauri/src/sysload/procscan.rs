//! The process table, read once per tick: which agent sessions are running
//! and where, which processes GitPulse launched and what they cost, who else
//! is heavy, whether memguard is watching, and which foreign processes look
//! orphaned.
//!
//! # Sessions by executable, not by registry
//!
//! A Claude Code session is a process whose executable path is Claude's
//! (`…/claude`, the native installer's `…/claude/versions/<version>`, or a
//! Node process running `@anthropic-ai/claude-code`). Its short name is a
//! version string, so a name match would miss every one. The path comes from
//! `KERN_PROCARGS2`, which keeps the spelling the process was exec'd with — a
//! symlink named `claude` is `claude` there, where `proc_pidpath` would have
//! resolved it to its target. Codex is matched the same way (`…/codex`, or
//! Node running `@openai/codex`). A process whose direct parent is the same
//! kind is that parent's wrapper target, not a second session; one started in
//! a shell under another session is a session of its own.
//!
//! # What `observe_sessions` reads
//!
//! `gitpulse-hook` is a new process per call, so it cannot amortise a full
//! table read. `observe_sessions` lists pids and reads each process's short
//! name, parent and start time. It reads the argument block (`KERN_PROCARGS2`,
//! or `/proc/<pid>/cmdline` and `environ`) only when that name could be an
//! agent, or when the name is empty or a version string and the resolved
//! executable could. Footprints and disk writes stay unread: a session from
//! this path reports its footprint as unavailable, which is not zero. A table
//! that could not be listed is an error, never an empty session list. The
//! sampler's [`Scanner::scan`] still reads every identity, footprint and
//! write.
//!
//! # Launched trees
//!
//! A process GitPulse started in a terminal carries `GITPULSE_SESSION_ID`,
//! and a task attempt also `GITPULSE_RUN_ID`; every descendant inherits them.
//! A process belongs to the tree of the nearest ancestor-or-self that carries
//! one, so a child reparented to launchd stays attributed through its own
//! environment. The limit, recorded in `docs/LOAD_GOVERNOR.md`: macOS hides
//! the environment of Apple platform binaries (`/bin/sh`, `/usr/bin/grep`),
//! so one of those that is reparented is lost to its tree.
//!
//! # Never zero for "could not look"
//!
//! A footprint the OS refused is [`Why::Unreadable`] and counted as such;
//! another user's processes are counted as not inspected. Sums say how many
//! members they could not read.

// Where there is no process scan (neither macOS, Linux nor 64-bit Windows),
// the parsing and attribution helpers the readers feed have no caller outside
// the tests. The Windows reader does not use the Unix `/proc` and `sysctl`
// parsers either, so those stay allowed there too.
#![cfg_attr(not(any(target_os = "macos", target_os = "linux")), allow(dead_code))]

use super::sensor::{Reading, Why};
use super::winproc;
use super::{LEGACY_RUN_ID_ENV, RUN_ID_ENV};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

/// The environment variable every Waylode PTY child carries.
pub(crate) const SESSION_ENV: &str = crate::alerts::bridge::SESSION_ENV;
pub(crate) const LEGACY_SESSION_ENV: &str = crate::alerts::bridge::LEGACY_SESSION_ENV;

/// Upper bound on the processes one scan reads; past it the table is a scan
/// that could not finish, never a prefix judged as the whole.
pub(crate) const MAX_SCANNED_PROCESSES: usize = 65_536;
/// Ancestor hops one walk follows: deeper than any real tree, and a bound on
/// a corrupted or cyclic parent chain.
const MAX_DEPTH: usize = 128;
/// Sessions whose working directory one scan reads.
const MAX_SESSIONS: usize = 256;
/// Longest launch id taken from an environment.
const MAX_ID_CHARS: usize = 128;
/// How many of the heaviest foreign processes Health shows.
pub const FOREIGN_TOP: usize = 5;
/// An orphan must have run this long ...
pub const ORPHAN_MIN_AGE_US: u64 = 30 * 60 * 1_000_000;
/// ... spending at least this share of it on a CPU.
pub const ORPHAN_MIN_CPU_RATIO: f64 = 0.8;
/// Orphans one scan reports.
const MAX_ORPHANS: usize = 16;

/// An agent CLI GitPulse can recognise by its executable.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AgentKind {
    Claude,
    Codex,
    Antigravity,
    DevCouncil,
    Manvi,
    Cursor,
    Grok,
}

impl AgentKind {
    /// Whether this kind is an IDE's agent, which runs from the application's
    /// own directory (often `/`) and not from the repository it works on. For
    /// the CLI agents the process's cwd is where the agent works.
    pub(crate) fn is_ide_hosted(self) -> bool {
        matches!(self, Self::Antigravity | Self::Cursor)
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::Claude => "claude",
            Self::Codex => "codex",
            Self::Antigravity => "antigravity",
            Self::DevCouncil => "devcouncil",
            Self::Manvi => "manvi",
            Self::Cursor => "cursor",
            Self::Grok => "grok",
        }
    }
}

/// Recognises an agent CLI from the path it was exec'd with and its first
/// argument (the script, when the executable is a JavaScript runtime).
pub(crate) fn classify(exec: &str, arg1: Option<&str>) -> Option<AgentKind> {
    classify_as(exec, arg1, cfg!(windows))
}

/// The file name of `path` as the classifiers compare it. On Windows an
/// executable is `claude.exe`, and `claude` is what is being recognised.
fn exec_name(path: &Path, windows: bool) -> Option<&str> {
    let name = path.file_name().and_then(|n| n.to_str())?;
    Some(if windows {
        winproc::exe_stem(name)
    } else {
        name
    })
}

/// [`classify`] with the platform's naming rules chosen by the caller, so the
/// Windows spellings are tested wherever the tests run.
fn classify_as(exec: &str, arg1: Option<&str>, windows: bool) -> Option<AgentKind> {
    let path = Path::new(exec);
    fn name(p: Option<&Path>) -> Option<&str> {
        p.and_then(Path::file_name).and_then(|n| n.to_str())
    }
    let base = exec_name(path, windows)?;
    let parent = name(path.parent());
    let grandparent = name(path.parent().and_then(Path::parent));
    if base == "claude" || (parent == Some("versions") && grandparent == Some("claude")) {
        return Some(AgentKind::Claude);
    }
    if base == "codex" {
        return Some(AgentKind::Codex);
    }
    // The Grok CLI installs a native binary named `grok`.
    if base == "grok" {
        return Some(AgentKind::Grok);
    }
    // The app bundle's binary is `Antigravity` (capitalised); the CLI is `agy`
    // (or `antigravity`). Helpers (`Antigravity Helper`) are neither.
    if base == "agy"
        || base.eq_ignore_ascii_case("antigravity")
        || base
            .get(..12)
            .is_some_and(|head| head.eq_ignore_ascii_case("antigravity-"))
    {
        return Some(AgentKind::Antigravity);
    }
    // Not `dev`: that name is also Jarvis's CLI. DevCouncil's own binary is
    // `devcouncil` (`dev` is only a symlink or npm alias to it).
    if base == "devcouncil" {
        return Some(AgentKind::DevCouncil);
    }
    if base == "manvi" {
        return Some(AgentKind::Manvi);
    }
    // Cursor's app bundle binary is exactly `Cursor` (not its `Cursor Helper`
    // processes or the `CursorUIViewService` of macOS text input). The CLI
    // normally runs as `node` and is told apart by argv[0] in [`classify_argv`].
    if base == "Cursor" || base == "cursor-agent" {
        return Some(AgentKind::Cursor);
    }
    let runtime = base == "node" || base == "bun" || base.starts_with("node2");
    if runtime {
        // npm lays a Windows package out with backslashes.
        let script = arg1?;
        let script = if windows {
            script.replace('\\', "/")
        } else {
            script.to_string()
        };
        let script = script.as_str();
        if script.contains("/@anthropic-ai/claude-code/") {
            return Some(AgentKind::Claude);
        }
        if script.contains("/@openai/codex/") {
            return Some(AgentKind::Codex);
        }
        // DevCouncil's npm shim (`bin/devcouncil.js`) or a global-bin link to
        // it. A path merely under a devcouncil checkout (vite, vitest) is not.
        let script_name = Path::new(script).file_name().and_then(|n| n.to_str());
        if matches!(script_name, Some("devcouncil" | "devcouncil.js")) {
            return Some(AgentKind::DevCouncil);
        }
    }
    None
}

/// Longest argument list searched for an identifying flag.
const MAX_CLASSIFY_ARGS: usize = 256;

/// [`classify`] with the whole argument list, for the binaries that are only
/// identified by a flag: Antigravity's `language_server` runs as
/// `language_server --override_ide_name antigravity`, and the same generic
/// binary name is shipped by other IDEs (`--override_ide_name windsurf`),
/// which are not Antigravity.
pub(crate) fn classify_argv(exec: &str, argv: &[String]) -> Option<AgentKind> {
    if let Some(kind) = classify(exec, argv.get(1).map(String::as_str)) {
        return Some(kind);
    }
    // The `cursor-agent` launcher runs `exec -a "$0" node [flags] index.js`: the
    // executable is the bundled `node` and only argv[0] still names the CLI.
    if is_cursor_agent_launch(exec, argv) {
        return Some(AgentKind::Cursor);
    }
    let is_language_server =
        exec_name(Path::new(exec), cfg!(windows)).is_some_and(|n| n == "language_server");
    if !is_language_server {
        return None;
    }
    let mut args = argv.iter().take(MAX_CLASSIFY_ARGS).map(String::as_str);
    while let Some(arg) = args.next() {
        let value = if arg == "--override_ide_name" {
            args.next()
        } else {
            arg.strip_prefix("--override_ide_name=")
        };
        if let Some(value) = value {
            return value
                .eq_ignore_ascii_case("antigravity")
                .then_some(AgentKind::Antigravity);
        }
    }
    None
}

/// Whether `argv[0]` is `cursor-agent` and the executable is a JavaScript
/// runtime (the launcher's `exec -a` shape).
fn is_cursor_agent_launch(exec: &str, argv: &[String]) -> bool {
    let windows = cfg!(windows);
    let runtime = exec_name(Path::new(exec), windows)
        .is_some_and(|b| b == "node" || b == "bun" || b.starts_with("node2"));
    runtime
        && argv
            .first()
            .and_then(|a0| exec_name(Path::new(a0), windows))
            .is_some_and(|a0| a0 == "cursor-agent")
}

/// Whether the short process name is one whose arguments can name an agent.
///
/// Exact for `claude` and `codex`, so `Claude` and `codex-code-mode-host` are
/// not candidates. A prefix for `node`, whose versioned binaries are `node`,
/// `node2` and `nodejs`.
pub(crate) fn name_selects_procargs(name: &str) -> bool {
    name == "claude"
        || name == "codex"
        || name == "grok"
        || name == "agy"
        || name.eq_ignore_ascii_case("antigravity")
        || name == "language_server"
        || name == "devcouncil"
        || name == "manvi"
        || name == "Cursor"
        || name == "cursor-agent"
        || name == "bun"
        || name.starts_with("node")
}

/// Whether a classified process is an IDE-hosted agent rather than a CLI one.
///
/// Antigravity's `Antigravity` app bundle and `language_server` run from `/`
/// and infer their workspace from descendants, whereas the `agy` CLI runs in
/// the developer's working directory like `claude` and `codex`.
pub(crate) fn is_exec_ide_hosted(exec: &str, kind: AgentKind) -> bool {
    let name = exec_name(Path::new(exec), cfg!(windows));
    match kind {
        AgentKind::Antigravity => name != Some("agy"),
        // The CLI's executable is `node`; only the app bundle runs from `/`.
        AgentKind::Cursor => name == Some("Cursor"),
        _ => false,
    }
}

/// A name the kernel reports for a versioned installer binary: empty, or a
/// short string of digits, dots, dashes and underscores that starts with a
/// digit. `1Password` is a product name, not a version.
pub(crate) fn name_wants_resolved_path(name: &str) -> bool {
    let bytes = name.as_bytes();
    if bytes.is_empty() {
        return true;
    }
    if bytes.len() > 32 || !bytes[0].is_ascii_digit() {
        return false;
    }
    bytes[1..]
        .iter()
        .all(|b| b.is_ascii_digit() || matches!(*b, b'.' | b'-' | b'_'))
}

/// Whether a resolved executable is worth an argument read: it is an agent on
/// its own, or a JavaScript runtime whose script might be one.
pub(crate) fn path_selects_procargs(path: &str) -> bool {
    if classify(path, None).is_some() {
        return true;
    }
    let base = exec_name(Path::new(path), cfg!(windows)).unwrap_or("");
    base == "bun" || base == "language_server" || base.starts_with("node")
}

/// What the sessions scan still has to read for one process.
pub(crate) enum SessionProbe {
    /// The short name is a candidate. Arguments decide, and the resolved path
    /// is the fallback when they cannot be read.
    Args,
    /// The resolved path is a candidate. The string is that path.
    ArgsOf(String),
}

/// `None` when this process cannot be an agent, so its arguments stay unread.
pub(crate) fn session_probe(
    name: &str,
    resolve: impl FnOnce() -> Option<String>,
) -> Option<SessionProbe> {
    if name_selects_procargs(name) {
        return Some(SessionProbe::Args);
    }
    if !name_wants_resolved_path(name) {
        return None;
    }
    let path = resolve()?;
    path_selects_procargs(&path).then_some(SessionProbe::ArgsOf(path))
}

/// One process the sessions-only scan has already classified.
pub(crate) struct SessionRow {
    pub pid: i32,
    pub ppid: i32,
    pub start_us: u64,
    pub kind: AgentKind,
    pub ide_hosted: bool,
    pub launch: Option<LaunchKey>,
}

/// A process's parent and start, for every process the sessions-only scan
/// listed, not only the candidates. A session's ancestor is found by walking
/// these through the shells and runtimes between it and the agent above it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct ProcLink {
    pub ppid: i32,
    /// Microseconds since the Unix epoch; 0 when the OS would not say.
    pub start_us: u64,
}

/// What the sessions-only scan read: the classified rows, and the parent link
/// of every process it listed.
pub(crate) struct SessionTable {
    pub rows: Vec<SessionRow>,
    pub links: HashMap<i32, ProcLink>,
    /// The working directory already read for a row, so it is read once: the
    /// OS's, or for an IDE-hosted session outside every repository the primary
    /// repository its work descendants name. A row not in the map has its
    /// directory read when the sessions are assembled.
    pub cwds: HashMap<i32, Option<PathBuf>>,
    /// All distinct repository roots discovered for each IDE-hosted row (for
    /// multi-workspace Antigravity IDE windows).
    pub workspace_roots: HashMap<i32, Vec<PathBuf>>,
}

impl From<Vec<SessionRow>> for SessionTable {
    /// A table whose only known processes are its rows: an ancestor that is
    /// not itself a candidate is then not walked through.
    fn from(rows: Vec<SessionRow>) -> Self {
        let links = rows
            .iter()
            .map(|row| {
                (
                    row.pid,
                    ProcLink {
                        ppid: row.ppid,
                        start_us: row.start_us,
                    },
                )
            })
            .collect();
        Self {
            rows,
            links,
            cwds: HashMap::new(),
            workspace_roots: HashMap::new(),
        }
    }
}

/// Descendant depth, descendant count, arguments per descendant and bytes of
/// one argument that a repository hint reads. An argument over the byte bound
/// is read as an empty one, so the arguments around it keep their positions.
const MAX_HINT_DEPTH: usize = 6;
const MAX_HINT_DESCENDANTS: usize = 64;
const MAX_HINT_ARGS: usize = 64;
const MAX_HINT_ARG_BYTES: usize = 4096;
/// Flags whose value is a path inside the repository the process works on.
const HINT_FLAGS: [&str; 7] = [
    "--manifest-path",
    "--root",
    "--repo-path",
    "--repo_path",
    "--repo",
    "--workspace",
    "--cwd",
];

/// The checkout containing `path`, canonicalised: the nearest ancestor with a
/// `.git` entry (a directory, or the file a linked worktree has). `/` is never
/// one. A path that cannot be canonicalised (missing, a symlink loop) is no
/// evidence, so two spellings of one checkout are one root.
fn repo_root_of(path: &Path) -> Option<PathBuf> {
    if !path.is_absolute() {
        return None;
    }
    let real = std::fs::canonicalize(path).ok()?;
    real.ancestors()
        .take(MAX_DEPTH)
        .filter(|dir| dir.parent().is_some())
        .find(|dir| std::fs::symlink_metadata(dir.join(".git")).is_ok())
        .map(Path::to_path_buf)
}

/// The values of `argv` that follow one of [`HINT_FLAGS`], as `--flag value`
/// or `--flag=value`, paired by position over the first [`MAX_HINT_ARGS`]
/// arguments; a value over [`MAX_HINT_ARG_BYTES`] or empty is then dropped.
fn hint_paths(argv: &[String]) -> Vec<PathBuf> {
    let mut paths = Vec::new();
    let mut args = argv.iter().take(MAX_HINT_ARGS).map(String::as_str);
    while let Some(arg) = args.next() {
        let value = match arg.split_once('=') {
            Some((flag, value)) if HINT_FLAGS.contains(&flag) => Some(value),
            _ if HINT_FLAGS.contains(&arg) => args.next(),
            _ => None,
        };
        if let Some(value) = value.filter(|v| !v.is_empty() && v.len() <= MAX_HINT_ARG_BYTES) {
            paths.push(PathBuf::from(value));
        }
    }
    paths
}

/// Whether a command line is a tool server and not work: its executable or
/// any argument that is not a [`HINT_FLAGS`] value has `mcp` as a word
/// (`devmap ... mcp`, `devcouncil mcp-server`, `gitpulse-mcp`,
/// `node mcp/dist/index.js`, `npx chrome-devtools-mcp@latest`). A server is
/// ambient: it runs in whatever repository its host was opened on, so where it
/// points says nothing about where the agent works.
fn is_tool_server(argv: &[String]) -> bool {
    let word = |text: &str| {
        text.split(|c: char| !c.is_ascii_alphanumeric())
            .any(|w| w.eq_ignore_ascii_case("mcp"))
    };
    let mut args = argv.iter().take(MAX_HINT_ARGS).map(String::as_str);
    let program = args.next().unwrap_or("");
    if word(
        Path::new(program)
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or(program),
    ) {
        return true;
    }
    while let Some(arg) = args.next() {
        if arg.len() > MAX_HINT_ARG_BYTES {
            continue;
        }
        if HINT_FLAGS.contains(&arg) {
            args.next();
        } else if !arg
            .split_once('=')
            .is_some_and(|(flag, _)| HINT_FLAGS.contains(&flag))
            && word(arg)
        {
            return true;
        }
    }
    false
}

/// Whether `argv[0]` looks like a Cargo unit/integration test binary under a
/// `deps` directory (`.../deps/<stem>-<16-ascii-hex>[.exe]`).
fn is_cargo_test_binary(argv: &[String]) -> bool {
    let Some(program) = argv.first() else {
        return false;
    };
    if !program.contains("/deps/") && !program.contains("\\deps\\") {
        return false;
    }
    let file_name = program.rsplit(['/', '\\']).next().unwrap_or(program);
    let stem = winproc::exe_stem(file_name);
    let Some((prefix, hash)) = stem.rsplit_once('-') else {
        return false;
    };
    !prefix.is_empty() && hash.len() == 16 && hash.bytes().all(|b| b.is_ascii_hexdigit())
}

/// Whether `argv` invokes a test runner whose descendants may run inside
/// temporary fixture repositories (`cargo test`, `cargo nextest`, `go test`,
/// `pytest`, `vitest`, `bun test`, `npm test`, `pnpm test`).
///
/// The runner's own flags and working directory still identify the project
/// being tested, so it is counted itself, while its subtree is not expanded.
fn is_test_runner_command(argv: &[String]) -> bool {
    let mut args = argv.iter().take(MAX_HINT_ARGS).map(String::as_str);
    let Some(program) = args.next() else {
        return false;
    };
    let file_name = program.rsplit(['/', '\\']).next().unwrap_or(program);
    let bin = winproc::exe_stem(file_name);
    if matches!(bin, "pytest" | "py.test" | "vitest") {
        return true;
    }
    let mut subcmd: Option<&str> = None;
    let mut prev_took_value = false;
    for arg in args {
        if arg == "--" {
            break;
        }
        if prev_took_value {
            prev_took_value = false;
            continue;
        }
        if HINT_FLAGS.contains(&arg) {
            prev_took_value = true;
            continue;
        }
        if arg.starts_with('-') || (bin == "cargo" && arg.starts_with('+')) {
            continue;
        }
        subcmd = Some(arg);
        break;
    }
    match bin {
        "cargo" => matches!(subcmd, Some("test" | "nextest")),
        "go" | "bun" | "npm" | "pnpm" => subcmd == Some("test"),
        _ => false,
    }
}

/// Descendants of `root` in breadth-first order, to [`MAX_HINT_DEPTH`] levels
/// and [`MAX_HINT_DESCENDANTS`] processes.
#[cfg(test)]
fn descendants_of(root: i32, children: &HashMap<i32, Vec<i32>>) -> Vec<i32> {
    let mut found: Vec<i32> = Vec::new();
    let mut seen = std::collections::HashSet::from([root]);
    let mut level = vec![root];
    for _ in 0..MAX_HINT_DEPTH {
        let mut next = Vec::new();
        for pid in &level {
            for child in children.get(pid).into_iter().flatten() {
                if found.len() >= MAX_HINT_DESCENDANTS {
                    return found;
                }
                if seen.insert(*child) {
                    found.push(*child);
                    next.push(*child);
                }
            }
        }
        level = next;
    }
    found
}

/// All distinct repositories named by the work descendants of `pid`, ranked
/// deterministically (highest descendant vote count first, then earliest BFS
/// appearance, then canonical path).
///
/// Walks descendants in breadth-first order up to [`MAX_HINT_DEPTH`] levels and
/// [`MAX_HINT_DESCENDANTS`] visited processes, skipping any PID in `stop_pids`,
/// skipping [`is_tool_server`] and [`is_cargo_test_binary`] subtrees without
/// counting or expanding them, and counting [`is_test_runner_command`] processes
/// without expanding their children.
trait CwdAndHintArgv {
    fn cwd(&self, pid: i32) -> Option<PathBuf>;
    fn hint_argv(&mut self, pid: i32) -> Option<Vec<String>>;
}

struct FnCwdAndHintArgv<'a> {
    cwd_of: &'a dyn Fn(i32) -> Option<PathBuf>,
    argv_of: &'a mut dyn FnMut(i32) -> Option<Vec<String>>,
}

impl CwdAndHintArgv for FnCwdAndHintArgv<'_> {
    fn cwd(&self, pid: i32) -> Option<PathBuf> {
        (self.cwd_of)(pid)
    }

    fn hint_argv(&mut self, pid: i32) -> Option<Vec<String>> {
        (self.argv_of)(pid)
    }
}

struct SourceCwdAndHintArgv<'a>(&'a mut dyn ProcSource);

impl CwdAndHintArgv for SourceCwdAndHintArgv<'_> {
    fn cwd(&self, pid: i32) -> Option<PathBuf> {
        self.0.cwd(pid)
    }

    fn hint_argv(&mut self, pid: i32) -> Option<Vec<String>> {
        self.0.hint_argv(pid)
    }
}

fn work_repos_of_with(
    pid: i32,
    children: &HashMap<i32, Vec<i32>>,
    stop_pids: &std::collections::HashSet<i32>,
    reader: &mut dyn CwdAndHintArgv,
) -> Vec<PathBuf> {
    let mut stats: HashMap<PathBuf, (usize, usize)> = HashMap::new();
    let mut order = 0usize;
    let mut visited = 0usize;
    let mut seen = std::collections::HashSet::from([pid]);
    let mut level = vec![pid];
    for _ in 0..MAX_HINT_DEPTH {
        if level.is_empty() || visited >= MAX_HINT_DESCENDANTS {
            break;
        }
        let mut next = Vec::new();
        for parent in &level {
            for &child in children.get(parent).into_iter().flatten() {
                if visited >= MAX_HINT_DESCENDANTS {
                    break;
                }
                if !seen.insert(child) || stop_pids.contains(&child) {
                    continue;
                }
                visited += 1;
                let Some(argv) = reader.hint_argv(child) else {
                    next.push(child);
                    continue;
                };
                if is_tool_server(&argv) || is_cargo_test_binary(&argv) {
                    continue;
                }
                let mut child_roots: std::collections::BTreeSet<PathBuf> =
                    std::collections::BTreeSet::new();
                child_roots.extend(
                    hint_paths(&argv)
                        .into_iter()
                        .chain(reader.cwd(child))
                        .filter_map(|path| repo_root_of(&path)),
                );
                for root in child_roots {
                    stats
                        .entry(root)
                        .and_modify(|(count, _)| *count += 1)
                        .or_insert_with(|| {
                            let seen = order;
                            order += 1;
                            (1, seen)
                        });
                }
                if !is_test_runner_command(&argv) {
                    next.push(child);
                }
            }
        }
        level = next;
    }
    let mut ranked: Vec<(PathBuf, usize, usize)> = stats
        .into_iter()
        .map(|(path, (count, seen))| (path, count, seen))
        .collect();
    ranked.sort_by(|a, b| {
        b.1.cmp(&a.1)
            .then_with(|| a.2.cmp(&b.2))
            .then_with(|| a.0.cmp(&b.0))
    });
    ranked.into_iter().map(|(path, _, _)| path).collect()
}

fn work_repos_of(
    pid: i32,
    children: &HashMap<i32, Vec<i32>>,
    stop_pids: &std::collections::HashSet<i32>,
    cwd_of: &dyn Fn(i32) -> Option<PathBuf>,
    argv_of: &mut dyn FnMut(i32) -> Option<Vec<String>>,
) -> Vec<PathBuf> {
    let mut reader = FnCwdAndHintArgv { cwd_of, argv_of };
    work_repos_of_with(pid, children, stop_pids, &mut reader)
}

/// The primary repository the work descendants of `pid` name, or `None` when
/// no descendant yields repository evidence.
#[allow(dead_code)]
fn work_repo_of(
    pid: i32,
    children: &HashMap<i32, Vec<i32>>,
    stop_pids: &std::collections::HashSet<i32>,
    cwd_of: &dyn Fn(i32) -> Option<PathBuf>,
    argv_of: &mut dyn FnMut(i32) -> Option<Vec<String>>,
) -> Option<PathBuf> {
    work_repos_of(pid, children, stop_pids, cwd_of, argv_of)
        .into_iter()
        .next()
}

/// The working directory and all discovered repository roots of each row, read
/// once. The working directory is the OS's, except for an IDE-hosted session
/// whose own directory is in no repository, which takes [`work_repo_of`] (and
/// records every workspace root in `workspace_roots`). Reads arguments only,
/// spawns nothing.
fn session_cwds_and_roots_with(
    rows: &[SessionRow],
    links: &HashMap<i32, ProcLink>,
    exclude_pid: Option<i32>,
    reader: &mut dyn CwdAndHintArgv,
) -> (HashMap<i32, Option<PathBuf>>, HashMap<i32, Vec<PathBuf>>) {
    let mut stop_pids: std::collections::HashSet<i32> = rows
        .iter()
        .filter(|r| !(r.kind == AgentKind::Antigravity && r.ide_hosted))
        .map(|r| r.pid)
        .collect();
    if let Some(pid) = exclude_pid {
        stop_pids.insert(pid);
    }
    let mut children: HashMap<i32, Vec<i32>> = HashMap::new();
    let mut cwds = HashMap::new();
    let mut workspace_roots = HashMap::new();
    for row in rows.iter().take(MAX_SESSIONS) {
        let own = reader.cwd(row.pid);
        let own_repo = own.as_deref().and_then(repo_root_of);
        let hinted = if row.ide_hosted && own_repo.is_none() {
            if children.is_empty() {
                for (pid, link) in links {
                    if *pid != link.ppid {
                        children.entry(link.ppid).or_default().push(*pid);
                    }
                }
                for list in children.values_mut() {
                    list.sort_unstable();
                }
            }
            let roots = work_repos_of_with(row.pid, &children, &stop_pids, reader);
            let primary = roots.first().cloned();
            if !roots.is_empty() {
                workspace_roots.insert(row.pid, roots);
            }
            primary
        } else {
            if let Some(root) = own_repo {
                workspace_roots.insert(row.pid, vec![root]);
            }
            None
        };
        cwds.insert(row.pid, hinted.or(own));
    }
    (cwds, workspace_roots)
}

#[cfg_attr(not(test), allow(dead_code))]
fn session_cwds_and_roots(
    rows: &[SessionRow],
    links: &HashMap<i32, ProcLink>,
    exclude_pid: Option<i32>,
    cwd_of: &dyn Fn(i32) -> Option<PathBuf>,
    argv_of: &mut dyn FnMut(i32) -> Option<Vec<String>>,
) -> (HashMap<i32, Option<PathBuf>>, HashMap<i32, Vec<PathBuf>>) {
    let mut reader = FnCwdAndHintArgv { cwd_of, argv_of };
    session_cwds_and_roots_with(rows, links, exclude_pid, &mut reader)
}

/// The nearest agent session above the process `pid` (parent `ppid`, started
/// `start_us`), found by walking parents through whatever stands between, or
/// `None` when no session is above it or the chain cannot be trusted.
///
/// The walk stops, with no ancestor, at a parent that is missing from the
/// table, at a cycle or a chain longer than [`MAX_DEPTH`], and at a parent that
/// started *after* its child: a pid the kernel handed to a newer process since
/// the child's real parent exited. `link` reads the table; `is_session` says
/// whether a pid is one of the sessions being reported, so a wrapper target
/// (which is not) is walked through to the session it belongs to.
fn nearest_agent_ancestor(
    pid: i32,
    ppid: i32,
    start_us: u64,
    link: impl Fn(i32) -> Option<ProcLink>,
    is_session: impl Fn(i32) -> bool,
) -> Option<i32> {
    walk_up_to_agent(pid, ProcLink { ppid, start_us }, MAX_DEPTH, |at| {
        link(at).map(|l| (l, is_session(at).then_some(())))
    })
    .map(|hit| hit.pid)
}

/// What [`walk_up_to_agent`] stopped at: the agent `pid` with its table entry and
/// classification, how many parents the walk went through, and every pid it saw.
struct AncestorHit<C> {
    pid: i32,
    link: ProcLink,
    class: C,
    hops: usize,
    visited: std::collections::HashSet<i32>,
}

/// The one walk up a process's parents to the nearest agent, for every caller (the session
/// scan's `parent_pid`, the hooks' recorded agent pid, a lease's session, the caller identity of
/// an MCP server). `start` is the walking process's own table entry; `step_of(pid)` reads one
/// parent and, when it is an agent, classifies it (`None` means walk on). The walk gives up,
/// returning `None`, at a parent the table lacks, at pid 1 or below, at a pid it has already
/// seen (a cycle), after `max_hops` parents, and at a parent that started *after* its child:
/// a pid the kernel handed to a newer process since the child's real parent exited.
fn walk_up_to_agent<C>(
    start_pid: i32,
    start: ProcLink,
    max_hops: usize,
    mut step_of: impl FnMut(i32) -> Option<(ProcLink, Option<C>)>,
) -> Option<AncestorHit<C>> {
    let mut visited = std::collections::HashSet::from([start_pid]);
    let mut child_start = start.start_us;
    let mut at = start.ppid;
    let mut hops = 0usize;
    while hops < max_hops {
        if at <= 1 || !visited.insert(at) {
            return None;
        }
        let (parent_link, classified) = step_of(at)?;
        if parent_link.start_us != 0 && child_start != 0 && parent_link.start_us > child_start {
            return None;
        }
        hops += 1;
        if let Some(class) = classified {
            return Some(AncestorHit {
                pid: at,
                link: parent_link,
                class,
                hops,
                visited,
            });
        }
        child_start = parent_link.start_us;
        at = parent_link.ppid;
    }
    None
}

/// Arguments that were read, or `None` when the read failed. A readable
/// argument list that is not an agent is not rescued by the resolved path.
pub(crate) fn session_row(
    pid: i32,
    ppid: i32,
    start_us: u64,
    probe: SessionProbe,
    args: Option<(String, Vec<String>, Option<LaunchKey>)>,
    resolve: impl FnOnce() -> Option<String>,
) -> Option<SessionRow> {
    if let Some((exec, argv, launch)) = args {
        let kind = classify_argv(&exec, &argv)?;
        let ide_hosted = is_exec_ide_hosted(&exec, kind);
        return Some(SessionRow {
            pid,
            ppid,
            start_us,
            kind,
            ide_hosted,
            launch,
        });
    }
    let path = match probe {
        SessionProbe::ArgsOf(path) => path,
        SessionProbe::Args => resolve()?,
    };
    let kind = classify(&path, None)?;
    let ide_hosted = is_exec_ide_hosted(&path, kind);
    Some(SessionRow {
        pid,
        ppid,
        start_us,
        kind,
        ide_hosted,
        launch: None,
    })
}

/// Which GitPulse launch a process belongs to, from its own environment.
#[derive(Debug, Clone, Default, PartialEq, Eq, Hash)]
pub(crate) struct LaunchKey {
    pub run_id: Option<String>,
    pub session_id: Option<String>,
}

impl LaunchKey {
    /// The tree this key names: the task run when there is one, else the
    /// terminal session.
    fn tree(&self) -> Option<String> {
        self.run_id
            .as_ref()
            .map(|id| format!("run:{id}"))
            .or_else(|| self.session_id.as_ref().map(|id| format!("session:{id}")))
    }

    /// Picks `WAYLODE_RUN_ID` / `WAYLODE_SESSION_ID` (with `GITPULSE_*` fallback)
    /// out of `NAME=value` strings. An empty, oversized or non-printable value is ignored.
    pub(crate) fn from_env<'a>(vars: impl IntoIterator<Item = &'a str>) -> Option<Self> {
        let clean = |v: &str| {
            (!v.is_empty()
                && v.chars().count() <= MAX_ID_CHARS
                && v.chars().all(|c| c.is_ascii_graphic()))
            .then(|| v.to_string())
        };
        let mut primary_run_id = None;
        let mut legacy_run_id = None;
        let mut primary_session_id = None;
        let mut legacy_session_id = None;
        for var in vars {
            if let Some(v) = var
                .strip_prefix(RUN_ID_ENV)
                .and_then(|r| r.strip_prefix('='))
            {
                primary_run_id = clean(v);
            } else if let Some(v) = var
                .strip_prefix(LEGACY_RUN_ID_ENV)
                .and_then(|r| r.strip_prefix('='))
            {
                legacy_run_id = clean(v);
            } else if let Some(v) = var
                .strip_prefix(SESSION_ENV)
                .and_then(|r| r.strip_prefix('='))
            {
                primary_session_id = clean(v);
            } else if let Some(v) = var
                .strip_prefix(LEGACY_SESSION_ENV)
                .and_then(|r| r.strip_prefix('='))
            {
                legacy_session_id = clean(v);
            }
        }
        let key = Self {
            run_id: primary_run_id.or(legacy_run_id),
            session_id: primary_session_id.or(legacy_session_id),
        };
        (key.run_id.is_some() || key.session_id.is_some()).then_some(key)
    }
}

/// What does not change for the life of one process, read once per
/// (pid, start) and shared across ticks.
#[derive(Debug, Default)]
pub(crate) struct Identity {
    pub name: String,
    /// The path it was exec'd with; `None` when the OS would not say.
    pub exec: Option<String>,
    /// Every argument, kept only for memguard, whose flags Health shows.
    pub argv: Vec<String>,
    pub kind: Option<AgentKind>,
    pub ide_hosted: bool,
    pub launch: Option<LaunchKey>,
    pub memguard: bool,
}

impl Identity {
    pub(crate) fn new(
        name: String,
        exec: Option<String>,
        argv: Vec<String>,
        launch: Option<LaunchKey>,
    ) -> Self {
        let kind = exec.as_deref().and_then(|e| classify_argv(e, &argv));
        let ide_hosted = match (exec.as_deref(), kind) {
            (Some(e), Some(k)) => is_exec_ide_hosted(e, k),
            (_, Some(k)) => k.is_ide_hosted(),
            _ => false,
        };
        let memguard = name == "memguard"
            || exec
                .as_deref()
                .and_then(|e| exec_name(Path::new(e), cfg!(windows)))
                .is_some_and(|n| n == "memguard");
        Self {
            name,
            exec,
            argv: if memguard { argv } else { Vec::new() },
            kind,
            ide_hosted,
            launch,
            memguard,
        }
    }
}

/// One process as one tick saw it.
#[derive(Debug, Clone)]
pub(crate) struct ProcFacts {
    pub pid: i32,
    pub ppid: i32,
    pub uid: u32,
    /// Microseconds since the Unix epoch.
    pub start_us: u64,
    pub ident: Arc<Identity>,
    pub footprint: Reading<u64>,
    /// Cumulative bytes written to storage.
    pub written: Reading<u64>,
    /// Cumulative CPU time.
    pub cpu_ns: Reading<u64>,
}

/// Where process facts come from: the OS, or a fixture.
pub(crate) trait ProcSource: Send {
    /// Fills `out` with every process. `Err` when the table itself could not
    /// be read — never "no processes".
    fn read(&mut self, out: &mut Vec<ProcFacts>) -> Result<(), String>;
    fn cwd(&self, pid: i32) -> Option<PathBuf>;
    /// The path behind descriptor `fd` of `pid`.
    fn fd_path(&self, pid: i32, fd: i32) -> Reading<String>;
    /// The user this process runs as.
    fn me_uid(&self) -> u32;
    /// A process's real, effective and saved uids, for the signal table. The
    /// default is "not reported": the scan's one uid stands for all three.
    fn creds(&self, _pid: i32) -> Option<Creds> {
        None
    }
    /// The executable the kernel runs a process from, for the signal table.
    /// Unlike the exec spelling a scan carries (on Linux `argv[0]` when it is
    /// a path), a process cannot choose it. The default is "not reported": the
    /// OS's exec path is already the kernel's.
    fn real_exe(&self, _pid: i32) -> Option<String> {
        None
    }
    /// Whether [`ProcSource::real_exe`] is how this OS says what a process
    /// runs, so that a process it cannot read is one whose identity is not
    /// known. False where the exec path a scan carries is already the kernel's.
    fn reports_real_exe(&self) -> bool {
        false
    }
    /// Bounded argv for repository-root hinting of IDE-hosted session
    /// descendants. Default returns `None` (no hint arguments).
    fn hint_argv(&mut self, _pid: i32) -> Option<Vec<String>> {
        None
    }
    /// Fallback `(ppid, start_us)` for a process absent from the latest table
    /// (for caller-ancestor resolution).
    fn pid_ppid_start(&self, _pid: i32) -> Option<(i32, u64)> {
        None
    }
    /// Whether the sender can signal every process, and so whether the signal
    /// table must read the arguments of every process, not only its own.
    fn is_root(&self) -> bool {
        self.me_uid() == 0
    }
}

/// Launched and observed sessions of one kind.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionCount {
    /// Started by GitPulse (the process carries a GitPulse launch id).
    pub launched: u32,
    /// Running without one: started in another terminal or host.
    pub observed: u32,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct AgentSession {
    pub kind: AgentKind,
    pub pid: i32,
    pub start_us: u64,
    pub cwd: Option<String>,
    /// The launched tree this session is in, when GitPulse started it.
    pub tree: Option<String>,
    pub run_id: Option<String>,
    /// The pid of the nearest agent session above this one, found by walking
    /// parents through any shells and runtimes between them. `None` is "no
    /// session above it that the scan could see", not "launched by a person":
    /// a parent that exited, a reused pid and a chain past the walk bound all
    /// read the same. A direct same-kind parent is a wrapper (this process
    /// would not be a session), so it is never reported here.
    pub parent_pid: Option<i32>,
    /// CPU time the session and its descendants used per second since the
    /// previous tick, in nanoseconds (a full core is 1,000,000,000). Not a
    /// rate on the first tick, and unreadable when any member's CPU time was.
    pub cpu_rate: Reading<u64>,
    /// The session's own process plus every descendant still attached.
    pub footprint: Reading<u64>,
    /// Bytes per second the session's own process and its attached
    /// descendants wrote since the previous tick: the same members as
    /// `footprint`, each process counted in exactly one session. A floor,
    /// never the whole: a process that started and exited between two ticks is
    /// never read, a process that exited since the last tick takes its latest
    /// bytes with it, and a process whose counter cannot be read adds nothing.
    /// It says which processes wrote, not to which folder.
    pub write_rate: Reading<u64>,
    pub members: u32,
    pub unreadable_members: u32,
    #[serde(skip)]
    pub(crate) ide_hosted: bool,
    #[serde(skip)]
    pub(crate) terminal_session_id: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct LaunchedTree {
    pub tree: String,
    pub run_id: Option<String>,
    pub session_id: Option<String>,
    pub members: u32,
    pub unreadable_members: u32,
    pub footprint: Reading<u64>,
    /// Bytes per second written since the previous tick.
    pub write_rate: Reading<u64>,
    /// CPU nanoseconds per second used since the previous tick (see
    /// [`AgentSession::cpu_rate`]).
    pub cpu_rate: Reading<u64>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ForeignProcess {
    pub pid: i32,
    pub name: String,
    pub footprint: u64,
    /// When this is an agent session GitPulse did not launch.
    pub session: Option<AgentKind>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Orphan {
    pub pid: i32,
    pub start_us: u64,
    pub name: String,
    pub exec: Option<String>,
    pub cwd: String,
    /// The git checkout its directory is in.
    pub checkout: String,
    pub age_s: u64,
    pub cpu_ratio: f64,
    pub footprint: Reading<u64>,
}

/// memguard as the process table shows it. GitPulse reports on it and never
/// starts, restarts or signals it.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct MemguardHealth {
    pub present: bool,
    pub pid: Option<i32>,
    pub start_us: Option<u64>,
    pub exec: Option<String>,
    pub flags: Vec<String>,
    /// Where its stdout goes, which is where it logs.
    pub log_path: Reading<String>,
    /// Seconds since the log was last written.
    pub heartbeat_age_s: Reading<u64>,
    /// Its `-heartbeat` interval, when it was given one.
    pub heartbeat_interval_s: Option<u64>,
    pub warn: bool,
    pub warnings: Vec<String>,
}

impl MemguardHealth {
    fn absent(governed: bool) -> Self {
        Self {
            present: false,
            pid: None,
            start_us: None,
            exec: None,
            flags: Vec::new(),
            log_path: Reading::Unavailable(Why::Unsupported),
            heartbeat_age_s: Reading::Unavailable(Why::Unsupported),
            heartbeat_interval_s: None,
            warn: governed,
            warnings: if governed {
                vec!["memguard is not running: no process over 32 GiB will be stopped".into()]
            } else {
                Vec::new()
            },
        }
    }
}

/// One scan's answer.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ProcView {
    /// Whether the process table could be read at all.
    pub ok: bool,
    pub error: Option<String>,
    pub processes: u32,
    /// Other users' processes: counted, not inspected.
    pub other_users: u32,
    /// This user's processes whose footprint the OS refused.
    pub unreadable: u32,
    pub claude: SessionCount,
    pub codex: SessionCount,
    /// Sessions of every other kind (Antigravity, DevCouncil, Manvi), so
    /// the per-kind counts add up to the sessions the scan found.
    pub other: SessionCount,
    pub sessions: Vec<AgentSession>,
    /// More sessions ran than one scan describes.
    pub sessions_truncated: bool,
    pub trees: Vec<LaunchedTree>,
    pub launched_footprint: Reading<u64>,
    pub observed_footprint: Reading<u64>,
    pub foreign_top: Vec<ForeignProcess>,
    pub largest_foreign: Reading<u64>,
    pub launched_write_rate: Reading<u64>,
    pub max_tree_write_rate: Reading<u64>,
    pub memguard: MemguardHealth,
    pub orphans: Vec<Orphan>,
}

impl ProcView {
    fn failed(error: String, governed: bool) -> Self {
        let why = Reading::Unavailable(Why::Failed);
        Self {
            ok: false,
            error: Some(error),
            processes: 0,
            other_users: 0,
            unreadable: 0,
            claude: SessionCount::default(),
            codex: SessionCount::default(),
            other: SessionCount::default(),
            sessions: Vec::new(),
            sessions_truncated: false,
            trees: Vec::new(),
            launched_footprint: why,
            observed_footprint: why,
            foreign_top: Vec::new(),
            largest_foreign: why,
            launched_write_rate: why,
            max_tree_write_rate: why,
            memguard: MemguardHealth {
                warnings: vec!["the process table could not be read".into()],
                warn: governed,
                ..MemguardHealth::absent(false)
            },
            orphans: Vec::new(),
        }
    }
}

/// What a scan needs to know about the process doing it.
#[derive(Debug, Clone)]
pub struct ScanContext {
    pub me_pid: i32,
    pub now_us: u64,
    /// `$HOME`, for the memguard log-location check.
    pub home: Option<PathBuf>,
    /// Whether this platform is governed (memguard warnings apply).
    pub governed: bool,
}

impl ScanContext {
    /// The context of the calling process, now.
    pub fn here() -> Self {
        Self {
            me_pid: i32::try_from(std::process::id()).unwrap_or(-1),
            now_us: now_us(),
            home: std::env::var_os("HOME").map(PathBuf::from),
            governed: super::Platform::current() == super::Platform::Governed,
        }
    }
}

pub(crate) fn now_us() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| u64::try_from(d.as_micros()).unwrap_or(u64::MAX))
        .unwrap_or(0)
}

/// A scan that remembers what it saw, for disk-write rates and to read each
/// process's identity once.
pub struct Scanner {
    source: Box<dyn ProcSource>,
    facts: Vec<ProcFacts>,
    index: HashMap<i32, usize>,
    tree_of: Vec<Option<u32>>,
    session_of: Vec<Option<u32>>,
    /// Each session's root, by the number `session_of` carries: the last
    /// attribution's, for [`Scanner::relief_table`].
    sessions_at: Vec<usize>,
    tree_names: Vec<String>,
    written_before: HashMap<(i32, u64), u64>,
    written_now: HashMap<(i32, u64), u64>,
    cpu_before: HashMap<(i32, u64), u64>,
    cpu_now: HashMap<(i32, u64), u64>,
    previous_us: Option<u64>,
    /// Live-session scan with workspace roots derived from the same `facts`
    /// table as the latest [`Scanner::scan`] pass.
    last_session_scan: Option<Result<SessionScanWithRoots, String>>,
}

const UNSEEN: Option<u32> = None;

impl Scanner {
    pub(crate) fn new(source: Box<dyn ProcSource>) -> Self {
        Self {
            source,
            facts: Vec::with_capacity(4096),
            index: HashMap::with_capacity(4096),
            tree_of: Vec::with_capacity(4096),
            session_of: Vec::with_capacity(4096),
            sessions_at: Vec::new(),
            tree_names: Vec::new(),
            written_before: HashMap::with_capacity(4096),
            written_now: HashMap::with_capacity(4096),
            cpu_before: HashMap::with_capacity(4096),
            cpu_now: HashMap::with_capacity(4096),
            previous_us: None,
            last_session_scan: None,
        }
    }

    /// The scanner over this operating system's process table.
    pub fn os() -> Self {
        Self::new(Box::new(os::OsSource::new()))
    }

    /// Reads the whole table once and attributes it, also deriving the latest
    /// [`SessionScanWithRoots`] from the same `facts` table.
    pub fn scan(&mut self, ctx: &ScanContext) -> ProcView {
        if let Err(error) = self.source.read(&mut self.facts) {
            self.previous_us = None;
            self.last_session_scan = Some(Err(error.clone()));
            return ProcView::failed(error, ctx.governed);
        }
        let me_uid = self.source.me_uid();
        self.index.clear();
        for (i, f) in self.facts.iter().enumerate() {
            self.index.insert(f.pid, i);
        }
        self.assign_trees();
        let sessions_at = self.assign_sessions(me_uid);
        let view = self.summarise(ctx, me_uid, &sessions_at);
        self.last_session_scan = Some(self.derive_session_scan(ctx, me_uid));
        self.previous_us = Some(ctx.now_us);
        std::mem::swap(&mut self.written_before, &mut self.written_now);
        std::mem::swap(&mut self.cpu_before, &mut self.cpu_now);
        view
    }

    /// Takes the [`SessionScanWithRoots`] produced by the latest
    /// [`Scanner::scan`] pass.
    pub(crate) fn take_session_scan(&mut self) -> Option<Result<SessionScanWithRoots, String>> {
        self.last_session_scan.take()
    }

    /// Reads the process table once through `self.source` (reusing its PID
    /// buffers and identity cache) and derives [`SessionScanWithRoots`]
    /// without computing host-load metrics.
    pub(crate) fn scan_sessions_with_roots(
        &mut self,
        ctx: &ScanContext,
    ) -> Result<SessionScanWithRoots, String> {
        self.source.read(&mut self.facts)?;
        let me_uid = self.source.me_uid();
        let result = self.derive_session_scan(ctx, me_uid);
        self.last_session_scan = Some(result.clone());
        result
    }

    /// Derives [`SessionScanWithRoots`] from `self.facts`, querying `cwd` and
    /// bounded descendant `hint_argv` only for classified agent PIDs.
    fn derive_session_scan(
        &mut self,
        ctx: &ScanContext,
        me_uid: u32,
    ) -> Result<SessionScanWithRoots, String> {
        let mut rows = Vec::new();
        let mut links = HashMap::with_capacity(self.facts.len());
        for f in &self.facts {
            links.insert(
                f.pid,
                ProcLink {
                    ppid: f.ppid,
                    start_us: f.start_us,
                },
            );
            if f.uid != me_uid {
                continue;
            }
            if let Some(kind) = f.ident.kind {
                rows.push(SessionRow {
                    pid: f.pid,
                    ppid: f.ppid,
                    start_us: f.start_us,
                    kind,
                    ide_hosted: f.ident.ide_hosted,
                    launch: f.ident.launch.clone(),
                });
            }
        }
        let exclude_pid = (ctx.me_pid > 0).then_some(ctx.me_pid);
        let mut reader = SourceCwdAndHintArgv(&mut *self.source);
        let (cwds, workspace_roots) =
            session_cwds_and_roots_with(&rows, &links, exclude_pid, &mut reader);
        let fallback = if ctx.me_pid > 0 && !links.contains_key(&ctx.me_pid) {
            self.source.pid_ppid_start(ctx.me_pid)
        } else {
            None
        };
        let source = &*self.source;
        assemble_scan_with_roots(
            SessionTable {
                rows,
                links,
                cwds,
                workspace_roots,
            },
            |pid| source.cwd(pid),
            (ctx.me_pid > 0).then_some((ctx.me_pid, fallback)),
        )
    }

    fn parent_of(&self, i: usize) -> Option<usize> {
        let f = &self.facts[i];
        if f.ppid <= 0 || f.ppid == f.pid {
            return None;
        }
        self.index.get(&f.ppid).copied()
    }

    /// Each process's launched tree: the nearest ancestor-or-self carrying a
    /// launch key. Memoised, so the whole table is one pass.
    fn assign_trees(&mut self) {
        self.tree_names.clear();
        let mut names: HashMap<String, u32> = HashMap::new();
        self.tree_of.clear();
        self.tree_of.resize(self.facts.len(), UNSEEN);
        let mut resolved = vec![false; self.facts.len()];
        let mut path = Vec::with_capacity(MAX_DEPTH);
        for start in 0..self.facts.len() {
            path.clear();
            let mut at = Some(start);
            let mut found = None;
            while let Some(i) = at {
                if resolved[i] {
                    found = self.tree_of[i];
                    break;
                }
                if let Some(tree) = self.facts[i]
                    .ident
                    .launch
                    .as_ref()
                    .and_then(LaunchKey::tree)
                {
                    let next = names.len() as u32;
                    let id = *names.entry(tree.clone()).or_insert_with(|| {
                        self.tree_names.push(tree);
                        next
                    });
                    self.tree_of[i] = Some(id);
                    resolved[i] = true;
                    found = Some(id);
                    break;
                }
                path.push(i);
                if path.len() >= MAX_DEPTH {
                    // A walk cut off by the bound proved nothing about the
                    // nodes it passed; leave them for a walk that ends.
                    path.clear();
                    break;
                }
                at = self.parent_of(i);
            }
            for &i in &path {
                self.tree_of[i] = found;
                resolved[i] = true;
            }
        }
    }

    /// Whether an IDE-hosted Antigravity ancestor (`Antigravity` app bundle or
    /// `language_server`) sits above process `i` through any intermediate
    /// helpers (`Antigravity Helper`), respecting PID-reuse start-time order.
    fn has_ide_antigravity_ancestor(&self, i: usize, me_uid: u32) -> bool {
        let mut child_start = self.facts[i].start_us;
        let mut at = self.parent_of(i);
        for _ in 0..MAX_DEPTH {
            let Some(p) = at else { return false };
            let parent = &self.facts[p];
            if parent.start_us != 0 && child_start != 0 && parent.start_us > child_start {
                return false;
            }
            if parent.uid == me_uid
                && parent.ident.ide_hosted
                && parent.ident.kind == Some(AgentKind::Antigravity)
            {
                return true;
            }
            child_start = parent.start_us;
            at = self.parent_of(p);
        }
        false
    }

    /// The topmost agent sessions, and for each process the session whose
    /// subtree it is in.
    fn assign_sessions(&mut self, me_uid: u32) -> Vec<usize> {
        let mut sessions = Vec::new();
        for i in 0..self.facts.len() {
            let f = &self.facts[i];
            let Some(kind) = f.ident.kind else { continue };
            if f.uid != me_uid {
                continue;
            }
            // A wrapper whose own child is the real binary (Codex's npm shim
            // starting the native `codex`) is one session. An IDE-hosted
            // Antigravity process (`language_server`) under `Antigravity` via
            // `Antigravity Helper` is the same IDE session. A Claude or `agy`
            // CLI started in a shell somewhere under another session is a
            // session of its own.
            let wrapped = self
                .parent_of(i)
                .is_some_and(|p| self.facts[p].ident.kind == Some(kind))
                || (kind == AgentKind::Antigravity
                    && f.ident.ide_hosted
                    && self.has_ide_antigravity_ancestor(i, me_uid));
            if !wrapped {
                sessions.push(i);
            }
        }
        self.session_of.clear();
        self.session_of.resize(self.facts.len(), UNSEEN);
        let mut is_session = vec![None; self.facts.len()];
        for (n, &i) in sessions.iter().enumerate() {
            is_session[i] = Some(n as u32);
        }
        let mut resolved = vec![false; self.facts.len()];
        let mut path = Vec::with_capacity(MAX_DEPTH);
        for start in 0..self.facts.len() {
            path.clear();
            let mut at = Some(start);
            let mut found = None;
            while let Some(i) = at {
                if resolved[i] {
                    found = self.session_of[i];
                    break;
                }
                if let Some(n) = is_session[i] {
                    self.session_of[i] = Some(n);
                    resolved[i] = true;
                    found = Some(n);
                    break;
                }
                path.push(i);
                if path.len() >= MAX_DEPTH {
                    path.clear();
                    break;
                }
                at = self.parent_of(i);
            }
            for &i in &path {
                self.session_of[i] = found;
                resolved[i] = true;
            }
        }
        self.sessions_at.clone_from(&sessions);
        sessions
    }

    /// Whether `i` is this process or one of its descendants.
    fn is_mine(&self, i: usize, me_pid: i32) -> bool {
        let mut at = Some(i);
        for _ in 0..MAX_DEPTH {
            let Some(p) = at else { return false };
            if self.facts[p].pid == me_pid {
                return true;
            }
            at = self.parent_of(p);
        }
        false
    }

    fn summarise(&mut self, ctx: &ScanContext, me_uid: u32, sessions_at: &[usize]) -> ProcView {
        #[derive(Default, Clone, Copy)]
        struct Sum {
            bytes: u64,
            readable: u32,
            unreadable: u32,
            written: u64,
            /// CPU nanoseconds since the previous tick.
            cpu: u64,
            /// A member's CPU time could not be read, so the sum is not one.
            cpu_unread: bool,
        }
        impl Sum {
            fn add(&mut self, footprint: Reading<u64>) {
                match footprint {
                    Reading::Value(v) => {
                        self.bytes = self.bytes.saturating_add(v);
                        self.readable += 1;
                    }
                    Reading::Unavailable(_) => self.unreadable += 1,
                }
            }
            fn reading(&self) -> Reading<u64> {
                if self.readable == 0 && self.unreadable > 0 {
                    Reading::Unavailable(Why::Unreadable)
                } else {
                    Reading::Value(self.bytes)
                }
            }
        }

        let dt_us = self
            .previous_us
            .and_then(|before| ctx.now_us.checked_sub(before))
            .filter(|dt| *dt > 0);
        let mut trees = vec![Sum::default(); self.tree_names.len()];
        let mut per_session = vec![Sum::default(); sessions_at.len()];
        let (mut launched, mut observed) = (Sum::default(), Sum::default());
        let (mut other_users, mut unreadable) = (0u32, 0u32);
        let mut foreign: Vec<ForeignProcess> = Vec::new();
        let mut orphan_candidates = Vec::new();
        let mut memguard: Option<usize> = None;
        self.written_now.clear();
        self.cpu_now.clear();

        for i in 0..self.facts.len() {
            let f = &self.facts[i];
            if f.uid != me_uid {
                other_users += 1;
            } else if matches!(f.footprint, Reading::Unavailable(Why::Unreadable)) {
                unreadable += 1;
            }
            // Bytes this process wrote since the previous tick: its delta when
            // it was seen then, everything when it started since, nothing when
            // it predates the baseline.
            let mut written_delta = 0u64;
            if let Reading::Value(now) = f.written {
                let id = (f.pid, f.start_us);
                self.written_now.insert(id, now);
                written_delta = match (self.written_before.get(&id), self.previous_us) {
                    (Some(before), _) => now.saturating_sub(*before),
                    (None, Some(prev)) if f.start_us > prev => now,
                    _ => 0,
                };
            }
            // The same for CPU time, with one difference: a reading that could
            // not be taken makes the sum of the tree it is in unreadable
            // instead of counting as zero.
            let (mut cpu_delta, mut cpu_unread) = (0u64, false);
            match f.cpu_ns {
                Reading::Value(now) => {
                    let id = (f.pid, f.start_us);
                    self.cpu_now.insert(id, now);
                    cpu_delta = match (self.cpu_before.get(&id), self.previous_us) {
                        (Some(before), _) => now.saturating_sub(*before),
                        (None, Some(prev)) if f.start_us > prev => now,
                        _ => 0,
                    };
                }
                Reading::Unavailable(_) => cpu_unread = true,
            }
            match self.tree_of[i] {
                Some(t) => {
                    let sum = &mut trees[t as usize];
                    sum.add(f.footprint);
                    sum.written = sum.written.saturating_add(written_delta);
                    sum.cpu = sum.cpu.saturating_add(cpu_delta);
                    sum.cpu_unread |= cpu_unread;
                    launched.add(f.footprint);
                }
                None if self.session_of[i].is_some() => observed.add(f.footprint),
                None => {}
            }
            if let Some(s) = self.session_of[i] {
                let sum = &mut per_session[s as usize];
                sum.add(f.footprint);
                sum.written = sum.written.saturating_add(written_delta);
                sum.cpu = sum.cpu.saturating_add(cpu_delta);
                sum.cpu_unread |= cpu_unread;
            }
            if f.ident.memguard
                && memguard.is_none_or(|m| {
                    let current = &self.facts[m];
                    (current.uid != me_uid && f.uid == me_uid) || f.start_us < current.start_us
                })
            {
                memguard = Some(i);
            }
            let foreign_candidate = f.pid != ctx.me_pid && self.tree_of[i].is_none();
            if foreign_candidate {
                if let Reading::Value(bytes) = f.footprint {
                    let heavy_enough =
                        foreign.len() < FOREIGN_TOP || foreign.iter().any(|p| p.footprint < bytes);
                    if heavy_enough && !self.is_mine(i, ctx.me_pid) {
                        let f = &self.facts[i];
                        foreign.push(ForeignProcess {
                            pid: f.pid,
                            name: f.ident.name.clone(),
                            footprint: bytes,
                            session: self.session_of[i]
                                .filter(|s| sessions_at[*s as usize] == i)
                                .and(f.ident.kind),
                        });
                        foreign.sort_by_key(|p| std::cmp::Reverse(p.footprint));
                        foreign.truncate(FOREIGN_TOP);
                    }
                }
            }
            let f = &self.facts[i];
            if f.ppid == 1
                && f.uid == me_uid
                && f.pid != ctx.me_pid
                && f.ident.kind.is_none()
                && !f.ident.memguard
                && self.tree_of[i].is_none()
                && self.session_of[i].is_none()
            {
                orphan_candidates.push(i);
            }
        }

        let rate = |written: u64| match dt_us {
            Some(dt) => Reading::Value(
                u64::try_from(u128::from(written) * 1_000_000 / u128::from(dt)).unwrap_or(u64::MAX),
            ),
            None => Reading::Unavailable(Why::NotYet),
        };
        // CPU nanoseconds per second: the delta over the tick's microseconds.
        let cpu_rate = |sum: &Sum| match dt_us {
            _ if sum.cpu_unread => Reading::Unavailable(Why::Unreadable),
            Some(dt) => Reading::Value(
                u64::try_from(u128::from(sum.cpu) * 1_000_000 / u128::from(dt)).unwrap_or(u64::MAX),
            ),
            None => Reading::Unavailable(Why::NotYet),
        };
        let mut launched_written = 0u64;
        let mut max_tree: Reading<u64> = if dt_us.is_some() {
            Reading::Value(0)
        } else {
            Reading::Unavailable(Why::NotYet)
        };
        let mut tree_rows = Vec::with_capacity(trees.len());
        for (t, sum) in trees.iter().enumerate() {
            launched_written = launched_written.saturating_add(sum.written);
            let write_rate = rate(sum.written);
            if let (Reading::Value(r), Reading::Value(m)) = (write_rate, max_tree) {
                max_tree = Reading::Value(r.max(m));
            }
            let name = &self.tree_names[t];
            let (run_id, session_id) = match name.split_once(':') {
                Some(("run", id)) => (Some(id.to_string()), None),
                Some(("session", id)) => (None, Some(id.to_string())),
                _ => (None, None),
            };
            tree_rows.push(LaunchedTree {
                tree: name.clone(),
                run_id,
                session_id,
                members: sum.readable + sum.unreadable,
                unreadable_members: sum.unreadable,
                footprint: sum.reading(),
                write_rate,
                cpu_rate: cpu_rate(sum),
            });
        }
        tree_rows.sort_by(|a, b| a.tree.cmp(&b.tree));

        let (mut claude, mut codex, mut other) = (
            SessionCount::default(),
            SessionCount::default(),
            SessionCount::default(),
        );
        let mut sessions = Vec::with_capacity(sessions_at.len().min(MAX_SESSIONS));
        let session_pids: std::collections::HashSet<i32> =
            sessions_at.iter().map(|&i| self.facts[i].pid).collect();
        for (n, &i) in sessions_at.iter().enumerate() {
            let f = &self.facts[i];
            let kind = f.ident.kind.unwrap_or(AgentKind::Claude);
            let tree = self.tree_of[i].map(|t| self.tree_names[t as usize].clone());
            let count: &mut SessionCount = match kind {
                AgentKind::Claude => &mut claude,
                AgentKind::Codex => &mut codex,
                AgentKind::Antigravity
                | AgentKind::DevCouncil
                | AgentKind::Manvi
                | AgentKind::Cursor
                | AgentKind::Grok => &mut other,
            };
            if tree.is_some() {
                count.launched += 1;
            } else {
                count.observed += 1;
            }
            if sessions.len() >= MAX_SESSIONS {
                continue;
            }
            let sum = per_session[n];
            sessions.push(AgentSession {
                kind,
                pid: f.pid,
                start_us: f.start_us,
                cwd: self
                    .source
                    .cwd(f.pid)
                    .map(|p| p.to_string_lossy().into_owned()),
                run_id: f.ident.launch.as_ref().and_then(|k| k.run_id.clone()),
                tree,
                parent_pid: nearest_agent_ancestor(
                    f.pid,
                    f.ppid,
                    f.start_us,
                    |pid| {
                        self.index.get(&pid).map(|&at| ProcLink {
                            ppid: self.facts[at].ppid,
                            start_us: self.facts[at].start_us,
                        })
                    },
                    |pid| session_pids.contains(&pid),
                ),
                cpu_rate: cpu_rate(&sum),
                footprint: sum.reading(),
                write_rate: rate(sum.written),
                members: sum.readable + sum.unreadable,
                unreadable_members: sum.unreadable,
                ide_hosted: f.ident.ide_hosted,
                terminal_session_id: f.ident.launch.as_ref().and_then(|k| k.session_id.clone()),
            });
        }
        sessions.sort_by_key(|s| s.pid);

        let mut orphans = Vec::new();
        for i in orphan_candidates {
            if orphans.len() >= MAX_ORPHANS {
                break;
            }
            let source = &*self.source;
            if let Some(orphan) = orphan_of(&self.facts[i], ctx.now_us, &|pid| source.cwd(pid)) {
                orphans.push(orphan);
            }
        }

        ProcView {
            ok: true,
            error: None,
            processes: u32::try_from(self.facts.len()).unwrap_or(u32::MAX),
            other_users,
            unreadable,
            claude,
            codex,
            other,
            sessions_truncated: sessions_at.len() > MAX_SESSIONS,
            sessions,
            trees: tree_rows,
            launched_footprint: launched.reading(),
            observed_footprint: observed.reading(),
            largest_foreign: foreign
                .first()
                .map_or(Reading::Value(0), |p| Reading::Value(p.footprint)),
            foreign_top: foreign,
            launched_write_rate: rate(launched_written),
            max_tree_write_rate: max_tree,
            memguard: match memguard {
                Some(i) => memguard_of(&self.facts[i], ctx, &*self.source),
                None => MemguardHealth::absent(ctx.governed),
            },
            orphans,
        }
    }
}

/// Whether `f` is a foreign orphan worth showing: started by nobody still
/// alive (its parent is launchd), working in a git checkout, and spinning —
/// at least [`ORPHAN_MIN_CPU_RATIO`] of its life on a CPU, for longer than
/// [`ORPHAN_MIN_AGE_US`]. The 19-hour `/usr/bin/grep` at 21 GiB was this.
fn orphan_of(f: &ProcFacts, now_us: u64, cwd: &dyn Fn(i32) -> Option<PathBuf>) -> Option<Orphan> {
    let age_us = now_us.checked_sub(f.start_us)?;
    if age_us < ORPHAN_MIN_AGE_US {
        return None;
    }
    let cpu_ratio = f.cpu_ns.value()? as f64 / (age_us as f64 * 1000.0);
    if cpu_ratio < ORPHAN_MIN_CPU_RATIO {
        return None;
    }
    let cwd = cwd(f.pid)?;
    let checkout = git_checkout_of(&cwd)?;
    Some(Orphan {
        pid: f.pid,
        start_us: f.start_us,
        name: f.ident.name.clone(),
        exec: f.ident.exec.clone(),
        cwd: cwd.to_string_lossy().into_owned(),
        checkout: checkout.to_string_lossy().into_owned(),
        age_s: age_us / 1_000_000,
        cpu_ratio,
        footprint: f.footprint,
    })
}

/// The git checkout `dir` is in, by the nearest `.git` above it.
fn git_checkout_of(dir: &Path) -> Option<PathBuf> {
    dir.ancestors()
        .take(MAX_DEPTH)
        .find(|a| a.join(".git").exists())
        .map(Path::to_path_buf)
}

/// Parses a Go duration flag value such as `1h`, `90s`, `2m30s`.
fn go_duration_s(text: &str) -> Option<u64> {
    let mut total = 0u64;
    let mut digits = String::new();
    for c in text.chars() {
        if c.is_ascii_digit() {
            digits.push(c);
            continue;
        }
        let n: u64 = digits.parse().ok()?;
        digits.clear();
        total += n * match c {
            'h' => 3600,
            'm' => 60,
            's' => 1,
            _ => return None,
        };
    }
    digits.is_empty().then_some(total).filter(|t| *t > 0)
}

fn memguard_of(f: &ProcFacts, ctx: &ScanContext, source: &dyn ProcSource) -> MemguardHealth {
    let flags: Vec<String> = f.ident.argv.iter().skip(1).cloned().collect();
    let heartbeat_interval_s = flags
        .iter()
        .position(|a| a == "-heartbeat" || a == "--heartbeat")
        .and_then(|at| flags.get(at + 1))
        .and_then(|v| go_duration_s(v))
        .or_else(|| {
            flags.iter().find_map(|a| {
                a.strip_prefix("-heartbeat=")
                    .or_else(|| a.strip_prefix("--heartbeat="))
                    .and_then(go_duration_s)
            })
        });
    let log_path = match source.fd_path(f.pid, 1) {
        Reading::Value(p) => Reading::Value(p),
        Reading::Unavailable(_) => source.fd_path(f.pid, 2),
    };
    let heartbeat_age_s = match &log_path {
        Reading::Value(path) => match std::fs::metadata(path).and_then(|m| m.modified()) {
            Ok(modified) => {
                let modified_us = modified
                    .duration_since(std::time::UNIX_EPOCH)
                    .map(|d| u64::try_from(d.as_micros()).unwrap_or(u64::MAX))
                    .unwrap_or(0);
                Reading::Value(ctx.now_us.saturating_sub(modified_us) / 1_000_000)
            }
            Err(e) => Reading::Unavailable(Why::of_errno(e.raw_os_error())),
        },
        Reading::Unavailable(why) => Reading::Unavailable(*why),
    };
    let mut warnings = Vec::new();
    if ctx.governed {
        let logs = ctx.home.as_ref().map(|h| h.join("Library").join("Logs"));
        match (&log_path, &logs) {
            (Reading::Value(path), Some(logs)) if !Path::new(path).starts_with(logs) => warnings
                .push(format!(
                    "memguard logs to {path}, outside ~/Library/Logs: its record is easy to lose"
                )),
            (Reading::Unavailable(_), _) => {
                warnings.push("memguard's log path could not be read".into())
            }
            _ => {}
        }
        if let (Reading::Value(age), Some(interval)) = (heartbeat_age_s, heartbeat_interval_s) {
            if age > interval.saturating_mul(2) {
                warnings.push(format!(
                    "memguard has not logged for {age}s against a {interval}s heartbeat"
                ));
            }
        }
    }
    MemguardHealth {
        present: true,
        pid: Some(f.pid),
        start_us: Some(f.start_us),
        exec: f.ident.exec.clone(),
        flags,
        log_path,
        heartbeat_age_s,
        heartbeat_interval_s,
        warn: !warnings.is_empty(),
        warnings,
    }
}

/// Each process's identity, read once per (pid, start time) and reused while
/// that same process lives.
type IdentityCache = HashMap<i32, (u64, Arc<Identity>)>;

/// The cached identity of `pid` when the cache holds this very process, or a
/// fresh one from `read`. A pid now held by a process that started at a
/// different time is a reuse, and inherits nothing — a recycled pid must never
/// keep a dead Claude's "session" label or a dead run's launch id. A start
/// time of 0 (another user's process, whose start the OS would not give) can
/// tell no two processes apart, so it is never reused.
#[cfg_attr(not(any(target_os = "macos", target_os = "linux")), allow(dead_code))]
fn cached_identity(
    cache: &mut IdentityCache,
    pid: i32,
    start_us: u64,
    name: &str,
    read: impl FnOnce() -> (Identity, bool),
) -> Arc<Identity> {
    if let Some((start, ident)) = cache.get(&pid) {
        if *start == start_us && start_us != 0 && ident.name == name {
            return ident.clone();
        }
    }
    let (raw, complete) = read();
    let ident = Arc::new(raw);
    if complete {
        cache.insert(pid, (start_us, ident.clone()));
    } else {
        cache.remove(&pid);
    }
    ident
}

/// One process's live facts, for a decision that must re-check them
/// (the orphan Terminate).
pub(crate) fn probe_one(pid: i32) -> Option<ProcFacts> {
    os::probe_one(pid)
}

/// Sends SIGTERM to a foreign orphan Health showed, after a person clicked
/// Terminate on it.
///
/// Everything that made it an orphan is checked again now, on the live
/// process, because the row the person clicked is up to a tick old: the pid
/// must still be the same process (pid and start time), this user's, parented
/// by launchd, no agent session, in no GitPulse launch (those are the
/// supervisor's, card 4), not memguard, and still spinning in a checkout.
/// Anything else refuses and signals nothing. SIGTERM, never SIGKILL: the
/// process may still clean up.
///
/// Security: this signals only a process the current user already owns and
/// could `kill` from a shell. The Terminate button is DOM, so any script that
/// reaches the IPC bridge could call the command behind it; `confirm` is the
/// native dialog ([`crate::desktop::confirm::native`]) that page script cannot
/// answer, so nothing is signalled without the person's own Yes. The process
/// is re-checked after the dialog closes, since it can take any amount of
/// time to answer.
pub fn terminate_orphan(
    pid: i32,
    start_us: u64,
    confirm: &dyn Fn(&str, &str) -> bool,
) -> Result<String, String> {
    terminate_confirmed(
        || still_orphaned(pid, start_us),
        confirm,
        || signal_term(pid, start_us),
    )
}

/// The decision behind [`terminate_orphan`], separated from the OS so it is
/// tested with closures: check, ask, check again, then signal — and on any
/// refusal or decline, signal nothing.
fn terminate_confirmed(
    check: impl Fn() -> Result<Orphan, String>,
    confirm: &dyn Fn(&str, &str) -> bool,
    signal: impl FnOnce() -> Result<(), String>,
) -> Result<String, String> {
    let seen = check()?;
    let body = format!(
        "Send SIGTERM to {} (pid {})?\n\nIt has run {} min with no parent in {}.",
        seen.name,
        seen.pid,
        seen.age_s / 60,
        seen.checkout
    );
    if !confirm("Terminate orphaned process", &body) {
        return Err("termination was not confirmed; nothing was signalled".into());
    }
    let orphan = check()?;
    signal()?;
    Ok(format!(
        "Sent SIGTERM to {} ({}), which had run {} min in {}",
        orphan.name,
        orphan.pid,
        orphan.age_s / 60,
        orphan.checkout
    ))
}

/// Everything that made `pid` an orphan, checked again on the live process.
fn still_orphaned(pid: i32, start_us: u64) -> Result<Orphan, String> {
    if pid <= 1 || start_us == 0 || i32::try_from(std::process::id()).ok() == Some(pid) {
        return Err("that process is not one Waylode will terminate".into());
    }
    let f = probe_one(pid).ok_or("the process is no longer running; nothing was signalled")?;
    if f.start_us != start_us {
        return Err("that pid now belongs to a different process; nothing was signalled".into());
    }
    #[cfg(unix)]
    // SAFETY: getuid has no preconditions and cannot fail.
    let me = unsafe { libc::getuid() };
    #[cfg(not(unix))]
    let me = u32::MAX;
    if f.uid != me {
        return Err("the process belongs to another user; nothing was signalled".into());
    }
    if f.ident.memguard {
        return Err("Waylode never terminates memguard".into());
    }
    if f.ident.launch.is_some() {
        return Err("the process belongs to a Waylode launch; the supervisor owns it".into());
    }
    if f.ident.kind.is_some() {
        return Err("the process is an agent session; nothing was signalled".into());
    }
    if f.ppid != 1 {
        return Err("the process has a parent again; it is no longer orphaned".into());
    }
    orphan_of(&f, now_us(), &|pid| os::cwd(pid))
        .ok_or_else(|| "the process no longer looks orphaned; nothing was signalled".into())
}

/// The SIGTERM itself, through the one guarded primitive: it refuses an id that
/// is not an ordinary pid and re-reads the process's start time at the moment of
/// the signal, so a pid recycled since [`still_orphaned`] ran is not signalled.
#[cfg(unix)]
fn signal_term(pid: i32, start_us: u64) -> Result<(), String> {
    crate::procguard::signal::signal_process(
        pid,
        start_us,
        &|pid| probe_one(pid).map(|facts| facts.start_us),
        libc::SIGTERM,
        "Health orphan terminate",
    )
    .map_err(|error| format!("could not signal {pid}: {error}"))
}

#[cfg(not(unix))]
fn signal_term(_pid: i32, _start_us: u64) -> Result<(), String> {
    Err("terminating a process is not supported on this platform".into())
}

/// One live process inside an agent session tree eligible for background
/// scheduler/I/O throttling while the host is at critical pressure.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct AgentThrottleCandidate {
    pub pid: i32,
    pub start_us: u64,
    pub name: String,
    pub session_pid: i32,
    pub session_kind: AgentKind,
    pub session_cwd: Option<String>,
    pub is_session_root: bool,
    /// Working directories of this process's ancestors, nearest first, up to
    /// and including the session root (`/` and unreadable ones left out). A
    /// build script or a dependency's `rustc` runs in the package's own
    /// directory under the Cargo registry, outside every repository; the
    /// `cargo` that started it is where the work belongs.
    pub lineage_cwds: Vec<String>,
    /// Process ids of this process's ancestors, nearest first, up to and
    /// including the session root (at most `MAX_ANCESTOR_PIDS`). The steward
    /// uses them to tell a child that inherited background priority from a
    /// process it throttled apart from one someone else backgrounded.
    pub ancestor_pids: Vec<i32>,
}

/// One process of an agent session as the pressure relief sees it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ReliefProc {
    pub pid: i32,
    pub ppid: i32,
    pub start_us: u64,
    pub name: String,
    /// `None` when the OS refused the reading: unknown, never zero.
    pub footprint: Option<u64>,
    /// Spared by the shared exemption list ([`Scanner::throttle_exempt`]).
    pub exempt: bool,
}

/// One agent session: its root and every other process of its tree.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ReliefSession {
    pub root: ReliefProc,
    pub kind: AgentKind,
    /// Started by GitPulse (the root or an ancestor carries a launch id).
    pub launched: bool,
    pub terminal_session_id: Option<String>,
    pub run_id: Option<String>,
    pub members: Vec<ReliefProc>,
}

/// The agent sessions of one scan, for [`Scanner::relief_table`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct ReliefTable {
    pub sessions: Vec<ReliefSession>,
}

/// Most ancestor working directories one candidate carries.
const MAX_LINEAGE_CWDS: usize = 8;

/// Most ancestor process ids one candidate carries.
const MAX_ANCESTOR_PIDS: usize = 8;

/// Returns live current-user worker processes belonging to active agent session
/// trees (`Claude`, `Codex`, `Antigravity`, `DevCouncil`), excluding GitPulse
/// itself, `memguard`, `Manvi` workers, helper binaries (`devmap`, `ptyd`,
/// `gitpulse-*`), and session root processes (interactive CLI TUIs and IDE
/// hosts, whose responsiveness and `fork()` priority inheritance must stay clean).
pub(crate) fn agent_throttle_candidates() -> Result<Vec<AgentThrottleCandidate>, String> {
    // Throttling needs `set_background_throttle`, which only macOS and Linux
    // have: candidates it could not act on are not listed.
    if !os::SUPPORTED || cfg!(windows) {
        return Err("process scanning is not supported on this platform".into());
    }
    let mut scanner = Scanner::os();
    scanner.collect_throttle_candidates(i32::try_from(std::process::id()).unwrap_or(-1))
}

impl Scanner {
    pub(crate) fn collect_throttle_candidates(
        &mut self,
        me_pid: i32,
    ) -> Result<Vec<AgentThrottleCandidate>, String> {
        self.source.read(&mut self.facts)?;
        let me_uid = self.source.me_uid();
        self.index.clear();
        for (i, f) in self.facts.iter().enumerate() {
            self.index.insert(f.pid, i);
        }
        let sessions_at = self.assign_sessions(me_uid);
        let mut session_cwds: Vec<Option<String>> = Vec::with_capacity(sessions_at.len());
        for &si in &sessions_at {
            let pid = self.facts[si].pid;
            session_cwds.push(
                self.source
                    .cwd(pid)
                    .map(|p| p.to_string_lossy().into_owned()),
            );
        }
        let mut out = Vec::new();
        let mut ancestor_cwds: HashMap<i32, Option<String>> = HashMap::new();
        for (i, f) in self.facts.iter().enumerate() {
            let Some(s_idx) = self.session_of[i].map(|n| n as usize) else {
                continue;
            };
            let Some(&root_i) = sessions_at.get(s_idx) else {
                continue;
            };
            let root = &self.facts[root_i];
            let Some(session_kind) = root.ident.kind else {
                continue;
            };
            if self.throttle_exempt(i, root_i, me_pid, me_uid) {
                continue;
            }
            let own_cwd = self
                .source
                .cwd(f.pid)
                .filter(|p| p != std::path::Path::new("/"))
                .map(|p| p.to_string_lossy().into_owned());
            let effective_cwd = own_cwd.or_else(|| session_cwds.get(s_idx).cloned().flatten());
            let lineage_cwds = self.lineage_cwds(i, root_i, &mut ancestor_cwds);
            let ancestor_pids = self.ancestor_pids(i, root_i);
            out.push(AgentThrottleCandidate {
                pid: f.pid,
                start_us: f.start_us,
                name: f.ident.name.clone(),
                session_pid: root.pid,
                session_kind,
                session_cwd: effective_cwd,
                is_session_root: false,
                lineage_cwds,
                ancestor_pids,
            });
        }
        Ok(out)
    }

    /// Whether process `i`, in the session rooted at `root_i`, is never slowed
    /// or frozen. The one exemption list: the steward's slowdown
    /// ([`Scanner::collect_throttle_candidates`]) and the pressure relief
    /// (`sysload::relief`, rung A and rung B) all ask it.
    ///
    /// Exempt are: any Manvi worker tree; a process this scan cannot name, or
    /// that is another user's, this process, or pid 1 or below; `memguard`; the
    /// session root itself (keeping it at normal priority preserves Ctrl+C and
    /// hook responsiveness, and keeps XNU's `fork()` from handing
    /// `PRIO_DARWIN_BG` to newly spawned long-lived helpers, and a stopped root
    /// would be a hung agent); an IDE host's own processes beside its agent
    /// server (the editor parents the integrated-terminal shells and everything
    /// the person types there); and GitPulse's, Manvi's, ptyd's and devmap's own
    /// binaries.
    fn throttle_exempt(&self, i: usize, root_i: usize, me_pid: i32, me_uid: u32) -> bool {
        let f = &self.facts[i];
        let root = &self.facts[root_i];
        if root.ident.kind == Some(AgentKind::Manvi) {
            return true;
        }
        if f.pid <= 1 || f.start_us == 0 || f.pid == me_pid || f.uid != me_uid {
            return true;
        }
        if f.ident.memguard || f.pid == root.pid {
            return true;
        }
        if root.ident.ide_hosted
            && !is_ide_agent_server(root)
            && !self.descends_from_agent_server(i, root_i)
        {
            return true;
        }
        matches!(
            f.ident.name.to_ascii_lowercase().as_str(),
            "waylode"
                | "wayloded"
                | "waylode-mcp"
                | "waylode-hook"
                | "waylode-ptyd"
                | "gitpulse"
                | "gitpulsed"
                | "gitpulse-mcp"
                | "gitpulse-hook"
                | "manvi"
                | "ptyd"
                | "devmap"
        )
    }

    /// The sessions of the last [`Scanner::scan`] as the pressure relief reads
    /// them: each session's root and every other member of its tree, with its
    /// footprint and whether [`Scanner::throttle_exempt`] spares it. It reads
    /// the state that scan left (no second read of the process table, no
    /// per-process syscall), so it is meaningful only straight after a scan.
    /// A Manvi worker tree is left out whole.
    pub(crate) fn relief_table(&self, me_pid: i32) -> ReliefTable {
        let me_uid = self.source.me_uid();
        let proc_of = |i: usize, exempt: bool| {
            let f = &self.facts[i];
            ReliefProc {
                pid: f.pid,
                ppid: f.ppid,
                start_us: f.start_us,
                name: f.ident.name.clone(),
                footprint: f.footprint.value(),
                exempt,
            }
        };
        let mut sessions: Vec<ReliefSession> = Vec::new();
        let mut at_of: HashMap<u32, usize> = HashMap::new();
        for (n, &root_i) in self.sessions_at.iter().enumerate() {
            let root = &self.facts[root_i];
            let Some(kind) = root.ident.kind else {
                continue;
            };
            if kind == AgentKind::Manvi || root.uid != me_uid {
                continue;
            }
            at_of.insert(n as u32, sessions.len());
            sessions.push(ReliefSession {
                root: proc_of(root_i, true),
                kind,
                launched: self.tree_of.get(root_i).copied().flatten().is_some(),
                terminal_session_id: root
                    .ident
                    .launch
                    .as_ref()
                    .and_then(|k| k.session_id.clone()),
                run_id: root.ident.launch.as_ref().and_then(|k| k.run_id.clone()),
                members: Vec::new(),
            });
        }
        for i in 0..self.facts.len() {
            let Some(n) = self.session_of.get(i).copied().flatten() else {
                continue;
            };
            let (Some(&at), Some(&root_i)) = (at_of.get(&n), self.sessions_at.get(n as usize))
            else {
                continue;
            };
            if i == root_i {
                continue;
            }
            let exempt = self.throttle_exempt(i, root_i, me_pid, me_uid);
            sessions[at].members.push(proc_of(i, exempt));
        }
        ReliefTable { sessions }
    }

    /// Working directories of `i`'s ancestors, nearest first, through the
    /// session root `root_i`, each read once per scan through `cache`.
    fn lineage_cwds(
        &self,
        i: usize,
        root_i: usize,
        cache: &mut HashMap<i32, Option<String>>,
    ) -> Vec<String> {
        let mut out: Vec<String> = Vec::new();
        let mut at = self.parent_of(i);
        for _ in 0..MAX_DEPTH {
            let Some(p) = at else { break };
            let pid = self.facts[p].pid;
            let cwd = cache
                .entry(pid)
                .or_insert_with(|| {
                    self.source
                        .cwd(pid)
                        .filter(|c| c != Path::new("/"))
                        .map(|c| c.to_string_lossy().into_owned())
                })
                .clone();
            if let Some(cwd) = cwd {
                if out.last() != Some(&cwd) {
                    out.push(cwd);
                    if out.len() >= MAX_LINEAGE_CWDS {
                        break;
                    }
                }
            }
            if p == root_i {
                break;
            }
            at = self.parent_of(p);
        }
        out
    }

    /// Process ids of `i`'s ancestors, nearest first, through the session
    /// root `root_i`, bounded by `MAX_ANCESTOR_PIDS`.
    fn ancestor_pids(&self, i: usize, root_i: usize) -> Vec<i32> {
        let mut out = Vec::new();
        let mut at = self.parent_of(i);
        for _ in 0..MAX_DEPTH.min(MAX_ANCESTOR_PIDS) {
            let Some(p) = at else { break };
            out.push(self.facts[p].pid);
            if p == root_i {
                break;
            }
            at = self.parent_of(p);
        }
        out
    }

    /// Whether an IDE's agent server lies strictly between process `i` and
    /// its session root `root_i`.
    fn descends_from_agent_server(&self, i: usize, root_i: usize) -> bool {
        let mut at = self.parent_of(i);
        for _ in 0..MAX_DEPTH {
            let Some(p) = at else { return false };
            if p == root_i {
                return false;
            }
            if is_ide_agent_server(&self.facts[p]) {
                return true;
            }
            at = self.parent_of(p);
        }
        false
    }
}

/// Antigravity's `language_server`: the process inside the IDE that runs the
/// agent, as opposed to the editor windows, helpers and terminal host.
fn is_ide_agent_server(f: &ProcFacts) -> bool {
    f.ident.kind == Some(AgentKind::Antigravity) && f.ident.name == "language_server"
}

#[cfg(target_os = "macos")]
const PRIO_DARWIN_PROCESS_WHICH: libc::c_int = 4;
#[cfg(target_os = "macos")]
const PRIO_DARWIN_BG_FLAG: libc::c_int = 0x1000;
/// Darwin XNU `MAXPRI_THROTTLE`: task priority assigned when a process is
/// placed in `PRIO_DARWIN_BG` (`BASEPRI_DEFAULT` is `31`).
#[cfg(target_os = "macos")]
const DARWIN_MAXPRI_THROTTLE: i32 = 4;

/// Reads XNU `proc_taskinfo::pti_priority` for `pid` on macOS, since
/// `getpriority(PRIO_DARWIN_PROCESS, pid)` only queries the calling task (`who == 0`)
/// whereas `setpriority(PRIO_DARWIN_PROCESS, pid, ...)` updates any same-UID `pid`.
#[cfg(target_os = "macos")]
pub(crate) fn darwin_task_priority(pid: i32) -> Result<i32, String> {
    let size = std::mem::size_of::<libc::proc_taskinfo>();
    let mut info = std::mem::MaybeUninit::<libc::proc_taskinfo>::zeroed();
    // SAFETY: `info` matches `proc_taskinfo` layout and is read only after the
    // kernel reports writing all `size` bytes.
    let written = unsafe {
        libc::proc_pidinfo(
            pid,
            libc::PROC_PIDTASKINFO,
            0,
            info.as_mut_ptr().cast(),
            size as i32,
        )
    };
    if usize::try_from(written).ok() != Some(size) {
        return Err(format!(
            "proc_pidinfo(PROC_PIDTASKINFO) failed: {}",
            std::io::Error::last_os_error()
        ));
    }
    // SAFETY: fully initialized by `proc_pidinfo`.
    Ok(unsafe { info.assume_init() }.pti_priority)
}

/// The nice value a slowed Linux process is given.
#[cfg(any(target_os = "linux", test))]
const LINUX_SLOW_NICE: i32 = 10;

/// Whether a Linux process at nice `current` may be slowed. Raising nice is
/// always allowed, but lowering it again needs the target's `RLIMIT_NICE` to
/// cover the old value (`20 - nice <= limit`) or a privileged caller, and the
/// usual limit is 0. A process that could not be put back is not slowed.
#[cfg(any(target_os = "linux", test))]
fn linux_may_slow(current: i32, rlimit_nice: u64, privileged: bool) -> Result<bool, String> {
    if current >= LINUX_SLOW_NICE {
        return Ok(false);
    }
    let needed = u64::try_from(20 - current).unwrap_or(u64::MAX);
    if privileged || needed <= rlimit_nice {
        return Ok(true);
    }
    Err(format!(
        "Linux would not let Waylode put its priority back (its RLIMIT_NICE is {rlimit_nice}, nice {current} needs {needed}), so it was left at normal priority"
    ))
}

/// The nice value to restore a slowed Linux process to: the one it had before,
/// when this process slowed it. After a restart that record is gone, and 0, the
/// default, is used. A process whose nice someone else changed since is left.
#[cfg(any(target_os = "linux", test))]
fn linux_restore_nice(recorded: Option<i32>, current: i32) -> Option<i32> {
    (current == LINUX_SLOW_NICE).then(|| recorded.unwrap_or(0))
}

/// Nice values of the Linux processes this process slowed, by `(pid,
/// start_us)`, so each is restored to what it had. Bounded: past the cap no
/// further process is slowed rather than one that cannot be put back exactly.
#[cfg(target_os = "linux")]
static LINUX_SLOWED_FROM: std::sync::Mutex<std::collections::BTreeMap<(i32, u64), i32>> =
    std::sync::Mutex::new(std::collections::BTreeMap::new());
#[cfg(target_os = "linux")]
const MAX_LINUX_SLOWED: usize = 4096;

/// What a priority change checks about a process: who it is, not what it
/// uses. [`probe_one`] also reads the footprint, the I/O counters and a
/// 1 MiB-bounded argument block, per process, for a decision that touches
/// thousands.
#[derive(Debug, Clone, Copy)]
pub(super) struct PriorityFacts {
    pub start_us: u64,
    pub uid: u32,
    pub memguard: bool,
}

/// Whether `pid` (still the process that started at `start_us`) reads back as
/// in the background; `None` when that cannot be read (gone, recycled, not
/// ours, or a platform that cannot say).
pub(crate) fn is_background(pid: i32, start_us: u64) -> Option<bool> {
    if pid <= 1 {
        return None;
    }
    let facts = os::priority_facts(pid)?;
    if facts.start_us != start_us {
        return None;
    }
    #[cfg(target_os = "macos")]
    {
        darwin_task_priority(pid)
            .ok()
            .map(|pri| pri <= DARWIN_MAXPRI_THROTTLE)
    }
    #[cfg(target_os = "linux")]
    {
        // SAFETY: `__errno_location` is thread-local; `getpriority` takes plain integers.
        let nice = unsafe {
            *libc::__errno_location() = 0;
            let nice = libc::getpriority(libc::PRIO_PROCESS, pid as libc::id_t);
            if nice == -1 && *libc::__errno_location() != 0 {
                return None;
            }
            nice
        };
        Some(nice >= LINUX_SLOW_NICE)
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    {
        let _ = facts;
        None
    }
}

/// The arguments `pid` was started with, `None` when the OS will not say.
pub(crate) fn argv_of_pid(pid: i32) -> Option<Vec<String>> {
    os::argv_sized(pid)
}

/// Whether `pid` (still the process that started at `start_us`) is stopped by
/// a signal now (`SSTOP` on macOS, state `T` on Linux). `Err` carries "no
/// longer running" or "recycled" for a process that ended or is another one
/// now, and any other reason it could not be read: a caller that is about to
/// signal a process must not take an unreadable state for a running one.
pub(crate) fn is_stopped(pid: i32, start_us: u64) -> Result<bool, String> {
    if pid <= 1 {
        return Err("refused to read the state of a reserved process".into());
    }
    let (started, stopped) = os::state(pid)?;
    if started != start_us {
        return Err("pid was recycled by a newer process".into());
    }
    Ok(stopped)
}

/// One process's `(ppid, start_us)`, or `None` when it is gone or unreadable.
pub(crate) fn parent_of(pid: i32) -> Option<(i32, u64)> {
    os::pid_ppid_start(pid)
}

/// Whether `pid` is an agent session (Claude Code, Antigravity, Codex...), judged from its own
/// executable and arguments, so a hook can walk up its parents without a scan of the whole table.
pub(crate) fn is_agent_process(pid: i32) -> bool {
    let (Some(exec), Some(argv)) = (exec_path_of(pid), argv_of_pid(pid)) else {
        return false;
    };
    classify_argv(&exec, &argv).is_some()
}

/// The nearest agent session above a process (`pid`, parent `ppid`, started `start_us`), walking
/// parents with `parent_of` and judging each with `is_agent`. The same walk, with the same
/// reused-pid and depth guards, as the session scan's `parent_pid`.
pub(crate) fn agent_ancestor_of(
    pid: i32,
    ppid: i32,
    start_us: u64,
    parent_of: &dyn Fn(i32) -> Option<(i32, u64)>,
    is_agent: &dyn Fn(i32) -> bool,
) -> Option<i32> {
    nearest_agent_ancestor(
        pid,
        ppid,
        start_us,
        |at| parent_of(at).map(|(ppid, start_us)| ProcLink { ppid, start_us }),
        is_agent,
    )
}

/// Every process as `(pid, ppid, start_us)`, at most `limit` of them, for a
/// caller that walks descendants once (a shutdown that looks for what
/// inherited a background priority). Empty when the platform cannot list.
pub(crate) fn process_table(limit: usize) -> Vec<(i32, i32, u64)> {
    let mut pids = Vec::new();
    if os::list_pids(&mut pids).is_err() {
        return Vec::new();
    }
    pids.into_iter()
        .filter(|&pid| pid > 1)
        .take(limit)
        .filter_map(|pid| os::pid_ppid_start(pid).map(|(ppid, start_us)| (pid, ppid, start_us)))
        .collect()
}

/// Places (`enable = true`) or restores (`enable = false`) a live current-user
/// process in OS background scheduler / I/O throttle after re-verifying both
/// `pid` and `start_us` against the live process table.
///
/// Returns `Ok(true)` when the process's scheduling state was changed by this
/// call, `Ok(false)` when it was already in the target state, or `Err` when
/// refused or unsupported.
pub(crate) fn set_background_throttle(
    pid: i32,
    start_us: u64,
    enable: bool,
) -> Result<bool, String> {
    if pid <= 1 || start_us == 0 || i32::try_from(std::process::id()).ok() == Some(pid) {
        return Err("refused to change priority of reserved or current process".into());
    }
    let Some(facts) = os::priority_facts(pid) else {
        return Err("process is no longer running".into());
    };
    if facts.start_us != start_us {
        return Err("pid was recycled by a newer process".into());
    }
    #[cfg(unix)]
    // SAFETY: getuid has no preconditions and cannot fail.
    let me = unsafe { libc::getuid() };
    #[cfg(not(unix))]
    let me = u32::MAX;
    if facts.uid != me {
        return Err("process belongs to another user".into());
    }
    if facts.memguard {
        return Err("Waylode never modifies memguard scheduling".into());
    }

    #[cfg(target_os = "macos")]
    {
        let pri = darwin_task_priority(pid)?;
        let already_throttled = pri <= DARWIN_MAXPRI_THROTTLE;
        let target = pid as libc::id_t;
        // SAFETY: `setpriority` takes plain integer identifiers with no pointers.
        unsafe {
            if enable {
                if already_throttled {
                    return Ok(false);
                }
                if libc::setpriority(PRIO_DARWIN_PROCESS_WHICH, target, PRIO_DARWIN_BG_FLAG) != 0 {
                    return Err(format!(
                        "setpriority(PRIO_DARWIN_BG) failed: {}",
                        std::io::Error::last_os_error()
                    ));
                }
                Ok(true)
            } else {
                if !already_throttled {
                    return Ok(false);
                }
                if libc::setpriority(PRIO_DARWIN_PROCESS_WHICH, target, 0) != 0 {
                    return Err(format!(
                        "setpriority(restore) failed: {}",
                        std::io::Error::last_os_error()
                    ));
                }
                Ok(true)
            }
        }
    }

    #[cfg(target_os = "linux")]
    {
        let target = pid as libc::id_t;
        // SAFETY: `__errno_location` is thread-local; `getpriority` takes plain integers.
        let current = unsafe {
            *libc::__errno_location() = 0;
            let current = libc::getpriority(libc::PRIO_PROCESS, target);
            let err = *libc::__errno_location();
            if current == -1 && err != 0 {
                return Err(format!(
                    "getpriority failed: {}",
                    std::io::Error::from_raw_os_error(err)
                ));
            }
            current
        };
        let set_nice = |nice: i32| -> Result<(), String> {
            // SAFETY: `setpriority` takes plain integers.
            if unsafe { libc::setpriority(libc::PRIO_PROCESS, target, nice) } != 0 {
                return Err(format!(
                    "setpriority(nice {nice}) failed: {}",
                    std::io::Error::last_os_error()
                ));
            }
            Ok(())
        };
        if enable {
            let mut limit = libc::rlimit {
                rlim_cur: 0,
                rlim_max: 0,
            };
            // SAFETY: reads `pid`'s limit into a local; a null new limit sets nothing.
            if unsafe { libc::prlimit(pid, libc::RLIMIT_NICE, std::ptr::null(), &mut limit) } != 0 {
                return Err(format!(
                    "could not read its RLIMIT_NICE: {}",
                    std::io::Error::last_os_error()
                ));
            }
            // SAFETY: `geteuid` has no preconditions.
            let privileged = unsafe { libc::geteuid() } == 0;
            if !linux_may_slow(current, limit.rlim_cur, privileged)? {
                return Ok(false);
            }
            let mut slowed = crate::supervisor::lock_or_recover(&LINUX_SLOWED_FROM);
            if slowed.len() >= MAX_LINUX_SLOWED {
                // Processes that exited while slowed need no restore.
                slowed.retain(|&(p, s), _| probe_one(p).is_some_and(|f| f.start_us == s));
            }
            if slowed.len() >= MAX_LINUX_SLOWED && !slowed.contains_key(&(pid, start_us)) {
                return Err(
                    "Waylode already holds as many slowed processes as it can put back".into(),
                );
            }
            set_nice(LINUX_SLOW_NICE)?;
            slowed.insert((pid, start_us), current);
            Ok(true)
        } else {
            let mut slowed = crate::supervisor::lock_or_recover(&LINUX_SLOWED_FROM);
            let recorded = slowed.get(&(pid, start_us)).copied();
            let Some(to) = linux_restore_nice(recorded, current) else {
                slowed.remove(&(pid, start_us));
                return Ok(false);
            };
            set_nice(to)?;
            slowed.remove(&(pid, start_us));
            Ok(true)
        }
    }

    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    {
        let _ = enable;
        Err("process background throttling is not supported on this platform".into())
    }
}

/// Whether this platform has a process scan at all.
pub(crate) const SCAN_SUPPORTED: bool = os::SUPPORTED;

/// Identity of the agent session that spawned the current server process,
/// resolved by walking parents using both pid and start timestamp.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CallerIdentity {
    pub pid: i32,
    pub start_us: u64,
}

/// One sessions-only process scan paired with the caller's own owning
/// session (when an agent session sits above this process in the table).
#[derive(Debug, Clone, Default)]
pub struct SessionScan {
    pub sessions: Vec<AgentSession>,
    pub caller: Option<CallerIdentity>,
}

/// Start time in microseconds since the Unix epoch of a live process,
/// or `None` when the process is gone or this platform cannot report it.
///
/// On Windows this is the creation time `GetProcessTimes` reports, converted
/// by the same function that records `proc_start_ns` for peers
/// (`winproc::unix_nanos`), so a start time read here and one recorded there
/// are the same number. A process that has exited, or one whose creation time
/// cannot be read, stays `None` rather than a guessed value.
pub fn process_start_us(pid: u32) -> Option<u64> {
    // Read directly, not through a process snapshot: the steward and the alerts
    // treat `None` as "the writer is gone", so a failed snapshot (or a 32-bit
    // build, which has no scan) must not turn a live process into that.
    // `os::pid_ppid_start` reads the same way, so the two agree.
    if cfg!(windows) {
        return crate::workbench::process_birth::started_unix_nanos(pid)
            .map(|nanos| nanos / 1_000)
            .filter(|&start_us| start_us > 0);
    }
    if !os::SUPPORTED {
        return None;
    }
    let pid = i32::try_from(pid).ok().filter(|&p| p > 0)?;
    let (_, start_us) = os::pid_ppid_start(pid)?;
    (start_us > 0).then_some(start_us)
}

/// Maximum ancestor hops walked when resolving the calling agent process
/// identity (past `/bin/sh`, `zsh`, `bash`, `env`, `Antigravity Helper`, etc.).
pub(crate) const MAX_ANCESTOR_AGENT_HOPS: usize = 6;

/// One sessions-only process scan paired with the caller's own owning
/// session and all discovered workspace roots per kept IDE-hosted PID.
#[derive(Debug, Clone, Default)]
pub(crate) struct SessionScanWithRoots {
    pub scan: SessionScan,
    pub workspace_roots: HashMap<i32, Vec<PathBuf>>,
}

/// Pure ancestor-PID walk (up to [`MAX_ANCESTOR_AGENT_HOPS`] hops) that skips
/// intermediate wrappers/shells (`/bin/sh`, `zsh`, `bash`, `env`,
/// `Antigravity Helper`) and guards against recycled PIDs.
pub(crate) fn ancestor_agent_identity_from<FStep, FBirth>(
    start_pid: i32,
    mut step_of: FStep,
    mut birth_ns_of: FBirth,
) -> Option<(u32, Option<u64>, AgentKind)>
where
    FStep: FnMut(i32) -> Option<(ProcLink, Option<(AgentKind, bool)>)>,
    FBirth: FnMut(u32) -> Option<u64>,
{
    if start_pid <= 0 {
        return None;
    }
    let (start_link, _) = step_of(start_pid)?;
    let hit = walk_up_to_agent(start_pid, start_link, MAX_ANCESTOR_AGENT_HOPS, &mut step_of)?;
    let (kind, ide_hosted) = hit.class;
    let parent_link = hit.link;
    let at = hit.pid;
    let mut hop = hit.hops;
    let mut visited = hit.visited;
    {
        let mut best_pid = at;
        let mut best_start_us = parent_link.start_us;
        let mut cur_child_start = parent_link.start_us;
        let mut cur_at = parent_link.ppid;

        // Match `assemble_scan` deduplication:
        // - For IDE-hosted Antigravity (`language_server`), walk through
        //   intermediate `Antigravity Helper` processes to the root
        //   `Antigravity` process if within the remaining hop budget.
        // - For CLI agents (`claude`, `codex`, `agy`), step only past a
        //   direct same-kind wrapper parent (never across a shell).
        while hop < MAX_ANCESTOR_AGENT_HOPS {
            if cur_at <= 1 || !visited.insert(cur_at) {
                break;
            }
            let Some((anc_link, anc_class)) = step_of(cur_at) else {
                break;
            };
            if anc_link.start_us != 0 && cur_child_start != 0 && anc_link.start_us > cur_child_start
            {
                break;
            }
            hop += 1;
            if ide_hosted && kind == AgentKind::Antigravity {
                if anc_class == Some((AgentKind::Antigravity, true)) {
                    best_pid = cur_at;
                    best_start_us = anc_link.start_us;
                } else if anc_class.is_some() {
                    break;
                }
                cur_child_start = anc_link.start_us;
                cur_at = anc_link.ppid;
            } else if anc_class == Some((kind, ide_hosted)) {
                best_pid = cur_at;
                best_start_us = anc_link.start_us;
                cur_child_start = anc_link.start_us;
                cur_at = anc_link.ppid;
            } else {
                break;
            }
        }

        let pid_u32 = u32::try_from(best_pid).ok()?;
        let proc_start_ns = birth_ns_of(pid_u32)
            .or_else(|| (best_start_us > 0).then(|| best_start_us.saturating_mul(1_000)));
        Some((pid_u32, proc_start_ns, kind))
    }
}

/// Resolves the calling process's owning agent `(pid, proc_start_ns, kind)`
/// by walking up to [`MAX_ANCESTOR_AGENT_HOPS`] ancestor PIDs (skipping
/// `/bin/sh`, `zsh`, `bash`, `env`, `Antigravity Helper`, etc.).
#[allow(dead_code)]
pub fn ancestor_agent_process_identity() -> Option<(u32, Option<u64>, AgentKind)> {
    if !os::SUPPORTED {
        return None;
    }
    let self_pid = i32::try_from(std::process::id()).ok().filter(|&p| p > 0)?;
    let mut ctx = os::AncestorCtx::new();
    ancestor_agent_identity_from(
        self_pid,
        |pid| os::ancestor_step(pid, &mut ctx),
        crate::workbench::process_birth::started_unix_nanos,
    )
}

/// Topmost `(AgentKind::Antigravity, true)` ancestor above `pid` in `links`,
/// walking through intermediate `Antigravity Helper` processes with PID-reuse
/// protection.
fn ide_antigravity_root_ancestor(
    pid: i32,
    ppid: i32,
    start_us: u64,
    links: &HashMap<i32, ProcLink>,
    by_pid: &HashMap<i32, (AgentKind, bool)>,
) -> Option<i32> {
    let mut child_start = start_us;
    let mut at = ppid;
    let mut visited = std::collections::HashSet::from([pid]);
    let mut topmost = None;
    for _ in 0..MAX_DEPTH {
        if at <= 0 || !visited.insert(at) {
            break;
        }
        let Some(parent) = links.get(&at) else {
            break;
        };
        if parent.start_us != 0 && child_start != 0 && parent.start_us > child_start {
            break;
        }
        if by_pid.get(&at).copied() == Some((AgentKind::Antigravity, true)) {
            topmost = Some(at);
        }
        child_start = parent.start_us;
        at = parent.ppid;
    }
    topmost
}

/// Turns classified rows into sessions. A row whose parent row is the same
/// kind is that parent's wrapper target, not a second session. An IDE-hosted
/// Antigravity row (`language_server`) sitting under another IDE-hosted
/// Antigravity process (`Antigravity`) through intermediate helpers
/// (`Antigravity Helper`) is merged into that root IDE session rather than
/// double-counted. More than [`MAX_SESSIONS`] is a scan that could not finish.
fn assemble_scan_with_roots(
    table: SessionTable,
    mut cwd_of: impl FnMut(i32) -> Option<PathBuf>,
    caller: Option<(i32, Option<(i32, u64)>)>,
) -> Result<SessionScanWithRoots, String> {
    let SessionTable {
        rows,
        links,
        mut cwds,
        mut workspace_roots,
    } = table;
    let by_pid: HashMap<i32, (AgentKind, bool)> = rows
        .iter()
        .map(|row| (row.pid, (row.kind, row.ide_hosted)))
        .collect();
    let mut kept: Vec<&SessionRow> = Vec::with_capacity(rows.len());
    for row in &rows {
        if by_pid.get(&row.ppid).copied() == Some((row.kind, row.ide_hosted)) {
            if row.kind == AgentKind::Antigravity && row.ide_hosted {
                if let Some(anc_pid) =
                    ide_antigravity_root_ancestor(row.pid, row.ppid, row.start_us, &links, &by_pid)
                {
                    merge_child_roots(row.pid, anc_pid, &mut cwds, &mut workspace_roots);
                }
            }
            continue;
        }
        if row.kind == AgentKind::Antigravity && row.ide_hosted {
            if let Some(anc_pid) =
                ide_antigravity_root_ancestor(row.pid, row.ppid, row.start_us, &links, &by_pid)
            {
                merge_child_roots(row.pid, anc_pid, &mut cwds, &mut workspace_roots);
                continue;
            }
        }
        kept.push(row);
    }
    if kept.len() > MAX_SESSIONS {
        return Err(format!(
            "more than {MAX_SESSIONS} agent sessions are running; the scan does not describe them all"
        ));
    }
    let start_by_pid: HashMap<i32, u64> = kept.iter().map(|row| (row.pid, row.start_us)).collect();
    let sessions = kept
        .into_iter()
        .map(|row| AgentSession {
            kind: row.kind,
            pid: row.pid,
            start_us: row.start_us,
            cwd: cwds
                .remove(&row.pid)
                .unwrap_or_else(|| cwd_of(row.pid))
                .map(|path| path.to_string_lossy().into_owned()),
            tree: row.launch.as_ref().and_then(LaunchKey::tree),
            run_id: row.launch.as_ref().and_then(|key| key.run_id.clone()),
            parent_pid: nearest_agent_ancestor(
                row.pid,
                row.ppid,
                row.start_us,
                |pid| links.get(&pid).copied(),
                |pid| start_by_pid.contains_key(&pid),
            ),
            // This path reads neither footprints nor CPU time. Unavailable is
            // the not-measured signal; zero would say the session uses no
            // memory and is not running.
            cpu_rate: Reading::Unavailable(Why::Unsupported),
            footprint: Reading::Unavailable(Why::Unsupported),
            write_rate: Reading::Unavailable(Why::Unsupported),
            members: 1,
            unreadable_members: 0,
            ide_hosted: row.ide_hosted,
            terminal_session_id: row.launch.as_ref().and_then(|key| key.session_id.clone()),
        })
        .collect();
    let resolved_caller = caller.and_then(|(caller_pid, fallback_link)| {
        let link = links
            .get(&caller_pid)
            .copied()
            .or_else(|| fallback_link.map(|(ppid, start_us)| ProcLink { ppid, start_us }))?;
        let agent_pid = nearest_agent_ancestor(
            caller_pid,
            link.ppid,
            link.start_us,
            |pid| links.get(&pid).copied(),
            |pid| start_by_pid.contains_key(&pid),
        )?;
        let start_us = start_by_pid.get(&agent_pid).copied()?;
        Some(CallerIdentity {
            pid: agent_pid,
            start_us,
        })
    });
    workspace_roots.retain(|pid, _| start_by_pid.contains_key(pid));
    Ok(SessionScanWithRoots {
        scan: SessionScan {
            sessions,
            caller: resolved_caller,
        },
        workspace_roots,
    })
}

fn merge_child_roots(
    child_pid: i32,
    anc_pid: i32,
    cwds: &mut HashMap<i32, Option<PathBuf>>,
    workspace_roots: &mut HashMap<i32, Vec<PathBuf>>,
) {
    if let Some(child_roots) = workspace_roots.remove(&child_pid) {
        let entry = workspace_roots.entry(anc_pid).or_default();
        for root in child_roots {
            if !entry.contains(&root) {
                entry.push(root);
            }
        }
    }
    let anc_outside = cwds
        .get(&anc_pid)
        .and_then(|p| p.as_deref())
        .and_then(repo_root_of)
        .is_none();
    if anc_outside {
        if let Some(Some(child_cwd)) = cwds.remove(&child_pid) {
            if repo_root_of(&child_cwd).is_some() {
                cwds.insert(anc_pid, Some(child_cwd));
            }
        }
    }
}

#[cfg_attr(not(test), allow(dead_code))]
fn assemble_scan(
    table: SessionTable,
    cwd_of: impl FnMut(i32) -> Option<PathBuf>,
    caller: Option<(i32, Option<(i32, u64)>)>,
) -> Result<SessionScan, String> {
    Ok(assemble_scan_with_roots(table, cwd_of, caller)?.scan)
}

/// A failed table read stays an error. An empty `Ok` would mean no sessions.
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) fn sessions_from_read(
    read: Result<SessionTable, String>,
    cwd_of: impl FnMut(i32) -> Option<PathBuf>,
) -> Result<Vec<AgentSession>, String> {
    Ok(assemble_scan(read?, cwd_of, None)?.sessions)
}

#[cfg(test)]
pub(crate) fn scan_from_read(
    read: Result<SessionTable, String>,
    cwd_of: impl FnMut(i32) -> Option<PathBuf>,
    caller_pid: i32,
    caller_link: Option<(i32, u64)>,
) -> Result<SessionScan, String> {
    assemble_scan(read?, cwd_of, Some((caller_pid, caller_link)))
}

/// Shared on-demand scanner used when the desktop sampler is absent
/// (`Role::NotSampling`), disabled, in `Role::Reader`, hibernated past the
/// caller's `max_age`, or when a caller forces a fresh scan.
static FALLBACK_SCANNER: OnceLock<Mutex<Scanner>> = OnceLock::new();

/// Runs a fresh session scan using the persistent on-demand [`Scanner`],
/// reusing its PID/argument buffers and PID-identity cache across calls.
///
/// Uses `try_lock` so concurrent callers never block behind a slow or stuck
/// OS process-table read; if the shared fallback scanner is busy, this call
/// runs an independent one-off [`Scanner::os()`].
pub(crate) fn scan_sessions_with_roots_fresh() -> Result<SessionScanWithRoots, String> {
    if !os::SUPPORTED {
        return Err("this platform has no process scan".into());
    }
    let ctx = ScanContext::here();
    let scanner = FALLBACK_SCANNER.get_or_init(|| Mutex::new(Scanner::os()));
    match scanner.try_lock() {
        Ok(mut guard) => guard.scan_sessions_with_roots(&ctx),
        Err(std::sync::TryLockError::Poisoned(err)) => {
            err.into_inner().scan_sessions_with_roots(&ctx)
        }
        Err(std::sync::TryLockError::WouldBlock) => Scanner::os().scan_sessions_with_roots(&ctx),
    }
}

/// Returns the latest session scan with workspace roots and its capture
/// timestamp when reused from the desktop sampler.
///
/// When `max_age` is `Some(bound)` with `bound > Duration::ZERO` and the
/// running desktop sampler (`Role::Writer`, `enabled == true`) published a
/// scan within `bound`, that snapshot is reused without another OS process
/// scan and its original capture [`std::time::Instant`] is returned. Otherwise,
/// falls back to the persistent on-demand [`Scanner`] and returns `None` for
/// the cached capture timestamp.
pub(crate) fn observe_sessions_with_roots_within(
    max_age: Option<Duration>,
) -> (
    Result<SessionScanWithRoots, String>,
    Option<std::time::Instant>,
) {
    if !os::SUPPORTED {
        return (Err("this platform has no process scan".into()), None);
    }
    if let Some(bound) = max_age.filter(|d| !d.is_zero()) {
        if let Some((captured_at, result)) = super::sampler::latest_session_scan(bound) {
            return (result, Some(captured_at));
        }
    }
    (scan_sessions_with_roots_fresh(), None)
}

/// Every agent session running now, for callers outside the sampler (the
/// insights facet and `gitpulse-hook`).
///
/// Reuses the desktop sampler's latest session scan when active and fresh,
/// falling back to the persistent on-demand [`Scanner`] otherwise. `Err` when
/// the table could not be read or the session list is longer than
/// [`MAX_SESSIONS`] — never an empty `Ok` for a scan that did not run.
pub fn observe_sessions() -> Result<Vec<AgentSession>, String> {
    Ok(observe_sessions_with_roots()?.scan.sessions)
}

/// [`observe_sessions`] plus the nearest owning agent session above the
/// current process, verified by `(pid, start_us)`.
pub fn observe_sessions_with_caller() -> Result<SessionScan, String> {
    Ok(observe_sessions_with_roots()?.scan)
}

/// [`observe_sessions_with_caller`] plus all discovered workspace roots per
/// kept IDE-hosted PID (for multi-workspace Antigravity IDE attribution).
pub(crate) fn observe_sessions_with_roots() -> Result<SessionScanWithRoots, String> {
    observe_sessions_with_roots_within(Some(Duration::from_millis(super::CADENCE_MS + 500))).0
}

/// The processes whose working directory is `dir` or inside it, other than
/// this one. `Err` when the table could not be read.
///
/// This is the cwd-only question. A process that builds into `dir` from
/// somewhere else (`cargo --target-dir dir`, a test executable run from
/// `dir`) is invisible to it, so a caller that decides to delete `dir` asks
/// [`processes_using`] instead; this one remains for callers that want to
/// find processes to signal by where they are standing.
pub(crate) fn working_in(dir: &Path) -> Result<Vec<i32>, String> {
    let me = i32::try_from(std::process::id()).unwrap_or(-1);
    // Windows spells one directory several ways (`C:\x`, `c:\X`, `\\?\C:\x`);
    // the reader gives the canonical one, so the caller's is matched in its own
    // spelling and the canonical one.
    let spellings = if cfg!(windows) {
        dir_spellings(dir)
    } else {
        vec![dir.to_path_buf()]
    };
    let mut pids = Vec::new();
    os::list_pids(&mut pids)?;
    Ok(pids
        .into_iter()
        .filter(|pid| *pid > 0 && *pid != me)
        .filter(|pid| os::cwd(*pid).is_some_and(|cwd| spellings.iter().any(|d| cwd.starts_with(d))))
        .collect())
}

/// How a process was found to be using a directory.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
pub(crate) enum UseKind {
    /// Its current directory is the directory or inside it.
    WorkingDirectory,
    /// It is running an executable that lives inside the directory.
    Executable,
    /// An argument names the directory (`--target-dir dir`, `--manifest-path
    /// dir/Cargo.toml`, a bare path), as a path or inside a longer argument.
    Argument,
    /// A variable in its environment names the directory (`CARGO_TARGET_DIR`).
    Environment,
}

impl UseKind {
    pub(crate) fn describe(self) -> &'static str {
        match self {
            Self::WorkingDirectory => "its working directory is inside",
            Self::Executable => "it runs an executable from inside",
            Self::Argument => "an argument names",
            Self::Environment => "its environment names",
        }
    }
}

/// What the OS would say about one process, as far as the user is allowed to
/// read it. `None` is "could not be read", never "empty".
#[derive(Debug, Clone, Default)]
pub(crate) struct ProcessUse {
    pub pid: i32,
    /// The process belongs to the user running this program. Another user's
    /// process cannot be inspected without privilege and is only counted.
    pub mine: bool,
    pub cwd: Option<PathBuf>,
    pub exe: Option<String>,
    pub argv: Option<Vec<String>>,
    pub env: Option<Vec<String>>,
    /// What the process is and which reads failed, when one did ("1412
    /// systemd: environ EACCES, cwd"). Said in a refusal so a person can tell
    /// which process holds the directory. `None` where the OS reader does not
    /// say.
    pub detail: Option<String>,
}

impl ProcessUse {
    /// One of the user's own processes with a working directory, argument list
    /// or environment the OS would not show: it cannot be shown not to use a
    /// directory. Another user's process is never unproven, only counted.
    pub(crate) fn unproven(&self) -> bool {
        self.mine && (self.argv.is_none() || self.env.is_none() || self.cwd.is_none())
    }
}

/// Who is using a directory, and what could not be checked.
#[derive(Debug, Clone, Default, serde::Serialize)]
pub(crate) struct DirUse {
    pub users: Vec<(i32, UseKind)>,
    /// The user's own processes whose arguments or environment could not be
    /// read, so they cannot be shown not to use the directory.
    pub unreadable: Vec<i32>,
    /// For each of `unreadable`, in order, what was read of it: its pid, and
    /// its name and the reads that failed where the OS reader said.
    pub unreadable_notes: Vec<String>,
    /// Other users' processes, which are not inspected.
    pub other_users: usize,
}

impl DirUse {
    pub(crate) fn pids(&self) -> Vec<i32> {
        let mut pids: Vec<i32> = self.users.iter().map(|(pid, _)| *pid).collect();
        pids.dedup();
        pids
    }

    /// The directory is shown unused only when nobody is using it and every
    /// process of the user's could be read.
    pub(crate) fn provably_unused(&self) -> bool {
        self.users.is_empty() && self.unreadable.is_empty()
    }

    /// One sentence for a candidate that is kept because of this reading.
    pub(crate) fn why_kept(&self) -> Option<String> {
        if let Some((pid, kind)) = self.users.first() {
            return Some(format!(
                "process {pid}: {} it ({} process(es) in all)",
                kind.describe(),
                self.pids().len()
            ));
        }
        (!self.unreadable.is_empty()).then(|| {
            const NAMED: usize = 8;
            let shown: Vec<String> = self
                .unreadable
                .iter()
                .enumerate()
                .take(NAMED)
                .map(|(at, pid)| {
                    self.unreadable_notes
                        .get(at)
                        .cloned()
                        .unwrap_or_else(|| pid.to_string())
                })
                .collect();
            let more = self.unreadable.len().saturating_sub(NAMED);
            format!(
                "{} of your processes could not be read, so none of them can be shown not to use it (pids {}{})",
                self.unreadable.len(),
                shown.join(", "),
                if more > 0 { format!(" and {more} more") } else { String::new() }
            )
        })
    }
}

/// A `KERN_PROCARGS2` block: argc, the exec path, padding, `argc` arguments,
/// then the environment. `None` for a block too short to hold argc and a path.
#[cfg(any(target_os = "macos", test))]
pub(crate) fn parse_procargs2(data: &[u8]) -> Option<(String, Vec<String>, Vec<String>)> {
    let argc = i32::from_ne_bytes(data.get(..4)?.try_into().ok()?);
    let argc = usize::try_from(argc).ok()?.min(4096);
    let rest = &data[4..];
    let exec_end = rest.iter().position(|b| *b == 0)?;
    let exec = String::from_utf8_lossy(&rest[..exec_end]).into_owned();
    let mut items = rest[exec_end..]
        .split(|b| *b == 0)
        .filter(|s| !s.is_empty())
        .map(|s| String::from_utf8_lossy(s).into_owned());
    let argv: Vec<String> = items.by_ref().take(argc).collect();
    Some((exec, argv, items.collect()))
}

/// Whether `pid` is still a process. `EPERM` means it is, and is not ours.
#[cfg(target_os = "macos")]
fn process_exists(pid: i32) -> bool {
    // SAFETY: signal 0 only checks that the process exists and may be signalled.
    let rc = unsafe { libc::kill(pid, 0) };
    rc == 0 || std::io::Error::last_os_error().raw_os_error() != Some(libc::ESRCH)
}

/// The spellings of `dir` a process may use: as given, resolved, and with the
/// macOS `/private` alias added or removed (`/tmp` is `/private/tmp`).
fn dir_spellings(dir: &Path) -> Vec<PathBuf> {
    let mut all = vec![dir.to_path_buf()];
    if let Ok(real) = dir.canonicalize() {
        all.push(real);
    }
    let extra: Vec<PathBuf> = all
        .iter()
        .filter_map(|path| {
            if let Ok(rest) = path.strip_prefix("/private") {
                Some(Path::new("/").join(rest))
            } else if path.starts_with("/tmp")
                || path.starts_with("/var")
                || path.starts_with("/etc")
            {
                Some(Path::new("/private").join(path.strip_prefix("/").ok()?))
            } else {
                None
            }
        })
        .collect();
    all.extend(extra);
    // The verbatim `\\?\C:\x` a canonical path takes on Windows, also as the
    // `C:\x` an argument or a command line spells it.
    let plain: Vec<PathBuf> = all
        .iter()
        .filter_map(|path| {
            path.to_str()
                .and_then(|text| text.strip_prefix(r"\\?\"))
                .filter(|rest| !rest.starts_with("UNC\\"))
                .map(PathBuf::from)
        })
        .collect();
    all.extend(plain);
    all.sort();
    all.dedup();
    all
}

fn path_char(c: char) -> bool {
    c.is_alphanumeric() || matches!(c, '_' | '-' | '.' | '@' | '+' | '~')
}

/// `text` contains `needle` as a whole path: not the tail of a longer path
/// (`/other/dir`) and not the head of a longer name (`dir-two`).
fn mentions(text: &str, needle: &str) -> bool {
    text.match_indices(needle).any(|(at, _)| {
        let before = text[..at].chars().next_back();
        let after = text[at + needle.len()..].chars().next();
        before.is_none_or(|c| !path_char(c) && c != '/')
            && after.is_none_or(|c| c == '/' || !path_char(c))
    })
}

/// `cwd` joined with `token`, with `.` and `..` resolved as text.
fn lexical_join(cwd: &Path, token: &str) -> PathBuf {
    let mut out = PathBuf::new();
    for part in cwd.join(token).components() {
        match part {
            std::path::Component::ParentDir => {
                out.pop();
            }
            std::path::Component::CurDir => {}
            other => out.push(other),
        }
    }
    out
}

/// How `process` uses a directory spelled `spellings`, if it does.
fn classify_use(spellings: &[PathBuf], process: &ProcessUse) -> Option<UseKind> {
    let text: Vec<&str> = spellings.iter().filter_map(|p| p.to_str()).collect();
    let inside = |path: &Path| spellings.iter().any(|dir| path.starts_with(dir));
    // Windows paths are case-insensitive, so an argument that spells the
    // directory in another case still names it.
    let names = |value: &str| {
        if cfg!(windows) {
            let value = value.to_ascii_lowercase();
            text.iter()
                .any(|dir| mentions(&value, &dir.to_ascii_lowercase()))
        } else {
            text.iter().any(|dir| mentions(value, dir))
        }
    };
    if process.cwd.as_deref().is_some_and(inside) {
        return Some(UseKind::WorkingDirectory);
    }
    if process
        .exe
        .as_deref()
        .is_some_and(|exe| inside(Path::new(exe)))
    {
        return Some(UseKind::Executable);
    }
    if let Some(argv) = &process.argv {
        for (index, arg) in argv.iter().enumerate() {
            if names(arg) {
                return Some(UseKind::Argument);
            }
            // The program's own name is never a path argument, and a relative
            // argument means nothing without the directory it is relative to.
            // `--target-dir=rel` carries its path after the `=`.
            let relative = if arg.starts_with("--") {
                arg.split_once('=').map(|(_, value)| value)
            } else if arg.starts_with('-') {
                None
            } else {
                Some(arg.as_str())
            };
            if let (true, Some(relative), Some(cwd)) = (index > 0, relative, &process.cwd) {
                if !relative.is_empty()
                    && !relative.starts_with('/')
                    && inside(&lexical_join(cwd, relative))
                {
                    return Some(UseKind::Argument);
                }
            }
        }
    }
    if let Some(env) = &process.env {
        for entry in env {
            let Some((name, value)) = entry.split_once('=') else {
                continue;
            };
            if names(value) {
                return Some(UseKind::Environment);
            }
            // A relative build directory means the process's own working
            // directory, which may be somewhere else entirely.
            if matches!(name, "CARGO_TARGET_DIR" | "CARGO_BUILD_TARGET_DIR")
                && !value.is_empty()
                && !value.starts_with('/')
            {
                if let Some(cwd) = &process.cwd {
                    if inside(&lexical_join(cwd, value)) {
                        return Some(UseKind::Environment);
                    }
                }
            }
        }
    }
    None
}

/// The id a Claude CLI was started with, from `--session-id <id>` or
/// `--session-id=<id>`. Only that flag: `--resume <id>` may continue under a new
/// id, so it would name a session that is not the one running. The value must be
/// shaped like an id (letters, digits, `-` and `_`, 8 to 96 long).
pub(crate) fn claude_session_id_in(argv: &[String]) -> Option<String> {
    // The flag's spelling belongs to the file that builds it.
    let flag = crate::workbench::terminal_command::CLAUDE_SESSION_ID_FLAG;
    let mut iter = argv.iter().skip(1);
    while let Some(arg) = iter.next() {
        let value = if arg == flag {
            iter.next()?.as_str()
        } else if let Some(value) = arg
            .strip_prefix(flag)
            .and_then(|rest| rest.strip_prefix('='))
        {
            value
        } else {
            continue;
        };
        let plain = (8..=96).contains(&value.len())
            && value
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_');
        return plain.then(|| value.to_string());
    }
    None
}

/// Whether a process the scan files under the Claude executable is one of its
/// helper modes, not a session: the browser bridge (`--chrome-native-host`) and
/// the bundled ripgrep, which the binary runs as when `argv[0]` is `rg`.
pub(crate) fn is_claude_helper(argv: &[String]) -> bool {
    argv.first()
        .and_then(|a| Path::new(a).file_name())
        .is_some_and(|name| name == "rg")
        || argv.iter().skip(1).any(|a| a == "--chrome-native-host")
}

/// [`DirUse`] over an already-read process table, `me` excluded.
pub(crate) fn dir_use_in(dir: &Path, table: &[ProcessUse], me: i32) -> DirUse {
    let spellings = dir_spellings(dir);
    let mut out = DirUse::default();
    for process in table.iter().filter(|p| p.pid > 0 && p.pid != me) {
        if let Some(kind) = classify_use(&spellings, process) {
            out.users.push((process.pid, kind));
        } else if !process.mine {
            out.other_users += 1;
        } else if process.unproven() {
            // A working directory the OS would not show is as unproven as an
            // argument list it would not show, whatever the reason: no path is
            // not "inside nothing". (macOS keeps answering with the old path
            // for a directory removed under a process, so that case reads as a
            // user of that path; a failed lookup is what lands here.)
            out.unreadable.push(process.pid);
            out.unreadable_notes.push(
                process
                    .detail
                    .clone()
                    .unwrap_or_else(|| process.pid.to_string()),
            );
        }
    }
    out
}

/// How many times [`settle_unproven`] re-reads the rows still unproven.
const USE_SETTLE_ROUNDS: usize = 3;

/// The pause before each settle round. Worst case [`USE_SETTLE_ROUNDS`] x this
/// is 60 ms, and only when some row of the user's is unproven after the first
/// read; a table with no unproven row pays nothing.
const USE_SETTLE_PAUSE: std::time::Duration = std::time::Duration::from_millis(20);

/// Give a process caught mid-exit time to finish exiting. Each round, when any
/// row is unproven, `pause` runs once and every unproven pid is read again:
/// `None` (gone, or a zombie) removes the row, `Some` replaces it. After the
/// last round whatever is still unproven stays in the table, so a process that
/// is alive and really unreadable is still refused on, never dropped.
fn settle_unproven(
    mut rows: Vec<ProcessUse>,
    mut reread: impl FnMut(i32) -> Option<ProcessUse>,
    mut pause: impl FnMut(),
) -> Vec<ProcessUse> {
    for _ in 0..USE_SETTLE_ROUNDS {
        if !rows.iter().any(ProcessUse::unproven) {
            break;
        }
        pause();
        rows = rows
            .into_iter()
            .filter_map(|row| {
                if row.unproven() {
                    reread(row.pid)
                } else {
                    Some(row)
                }
            })
            .collect();
    }
    rows
}

/// Every process the OS lists, read for [`dir_use_in`]. A process that exits
/// while the table is read is dropped; a table that cannot be listed is an
/// `Err`. A row of the user's own still unreadable after the first pass is
/// read again, up to [`USE_SETTLE_ROUNDS`] times with [`USE_SETTLE_PAUSE`]
/// between, so a process in the middle of exiting is dropped rather than
/// reported as unreadable; one that stays unreadable is kept.
pub(crate) fn read_use_table() -> Result<Vec<ProcessUse>, String> {
    let mut pids = Vec::new();
    os::list_pids(&mut pids)?;
    let mut buf = Vec::new();
    let rows = pids
        .into_iter()
        .filter(|pid| *pid > 0)
        .filter_map(|pid| os::read_use(pid, &mut buf))
        .collect();
    Ok(settle_unproven(
        rows,
        |pid| os::read_use(pid, &mut buf),
        || std::thread::sleep(USE_SETTLE_PAUSE),
    ))
}

/// Who is using `dir` right now, read from the live process table.
pub(crate) fn dir_use(dir: &Path) -> Result<DirUse, String> {
    let me = i32::try_from(std::process::id()).unwrap_or(-1);
    Ok(dir_use_in(dir, &read_use_table()?, me))
}

/// The pids using `dir`, for a caller that is about to delete it or something
/// inside it: a working directory inside, an executable inside, an argument
/// or an environment value naming it. `Err` when the table could not be read,
/// and `Err` when nothing was found but some process of the user's could not
/// be read: unreadable is not unused.
pub(crate) fn processes_using(dir: &Path) -> Result<Vec<i32>, String> {
    let reading = dir_use(dir)?;
    if reading.users.is_empty() && !reading.unreadable.is_empty() {
        return Err(reading.why_kept().unwrap_or_default());
    }
    Ok(reading.pids())
}

/// Every pid in the process table, bounded by [`MAX_SCANNED_PROCESSES`].
/// `Err` when the table could not be read, or is larger than that bound.
#[cfg(any(target_os = "macos", target_os = "linux"))]
pub(crate) fn all_pids() -> Result<Vec<i32>, String> {
    let mut pids = Vec::new();
    os::list_pids(&mut pids)?;
    Ok(pids)
}

/// A process's executable path, when the OS will say: `proc_pidpath` on macOS,
/// the `/proc/<pid>/exe` link on Linux, and `None` elsewhere.
/// [`is_agent_process`] calls this on every platform, so it must exist on each.
#[cfg(target_os = "macos")]
pub(crate) fn exec_path_of(pid: i32) -> Option<String> {
    os::pidpath(pid)
}

/// See the macOS [`exec_path_of`]. A link to a deleted executable reads as
/// `<path> (deleted)`, which is still the path the process was started from.
#[cfg(target_os = "linux")]
pub(crate) fn exec_path_of(pid: i32) -> Option<String> {
    if pid <= 0 {
        return None;
    }
    std::fs::read_link(format!("/proc/{pid}/exe"))
        .ok()
        .and_then(|path| path.into_os_string().into_string().ok())
}

/// See the macOS [`exec_path_of`]. No executable path source on this platform.
#[cfg(not(any(target_os = "macos", target_os = "linux")))]
pub(crate) fn exec_path_of(_pid: i32) -> Option<String> {
    None
}

/// A process's phys footprint (bytes) and CPU time (ns). macOS only.
#[cfg(target_os = "macos")]
pub(crate) fn footprint_cpu_of(pid: i32) -> Option<(u64, u64)> {
    os::footprint_cpu(pid)
}

/// A process's working directory, when the OS will say.
pub(crate) fn cwd_of(pid: i32) -> Option<PathBuf> {
    os::cwd(pid)
}

/// A process's environment as `NAME=value` strings, when the OS will say.
/// macOS shows no environment for Apple platform binaries (`/bin/sh`,
/// `/usr/bin/git`): that reads as an empty list, so an environment marker is
/// found only on the programs that carry one (`cargo`, `rustc`, `node`...).
pub(crate) fn environment_of(pid: i32) -> Option<Vec<String>> {
    os::environment(pid)
}

/// One process as something about to signal it would see it: what `pkill`,
/// `pgrep` and `killall` match against, and whether GitPulse would call it
/// its own.
#[derive(Debug, Clone)]
pub struct TableRow {
    pub pid: i32,
    pub ppid: i32,
    /// The effective uid (what `pgrep -u` matches). Where the OS reports only
    /// one id, that one, and [`TableRow::ruid`] / [`TableRow::suid`] are `None`.
    pub uid: u32,
    /// The real uid, when the OS reported it (`Uid:` in `/proc/<pid>/status`).
    pub ruid: Option<u32>,
    /// The saved set-user-id, when the OS reported it.
    pub suid: Option<u32>,
    /// Microseconds since the Unix epoch; 0 when the OS would not say.
    pub start_us: u64,
    /// The process name the OS reports.
    pub name: String,
    /// The path it was exec'd with, when readable.
    pub exec: Option<String>,
    /// The executable the kernel runs it from (`/proc/<pid>/exe` on Linux),
    /// which `argv[0]` cannot change. `None` when the OS would not say, and on
    /// macOS, where [`TableRow::exec`] already is the kernel's.
    pub real_exe: Option<String>,
    /// The OS reports the executable the kernel runs (Linux) and this process's
    /// could not be read, or is the dynamic loader a program was run through
    /// (`ld.so PROGRAM`): what the process is cannot be told from its own
    /// spelling (`argv[0]`), which it chooses. Never set where the OS does not
    /// report it.
    pub exe_unknown: bool,
    /// Every argument, `argv[0]` first. `None` when the OS refused it: another
    /// user's process when the sender is not root, or one that exited while
    /// the table was being read. On Linux an empty argument between two others
    /// is kept (the tools show it as a double space) and a process that
    /// blanked its argument area has none.
    pub argv: Option<Vec<String>>,
    /// The agent CLI this is, by executable.
    pub agent: Option<AgentKind>,
    /// Inside a tree GitPulse launched: it, or an ancestor, carries a
    /// GitPulse launch id.
    pub hosted: bool,
}

impl TableRow {
    /// The real uid; the effective one when the OS did not report it.
    pub fn real_uid(&self) -> u32 {
        self.ruid.unwrap_or(self.uid)
    }

    /// The saved set-user-id; the effective uid when the OS did not report it.
    pub fn saved_uid(&self) -> u32 {
        self.suid.unwrap_or(self.uid)
    }
}

/// The three ids `kill(2)` and `pgrep` tell apart.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Creds {
    pub real: u32,
    pub effective: u32,
    pub saved: u32,
}

impl Creds {
    fn any_is(&self, uid: u32) -> bool {
        self.real == uid || self.effective == uid || self.saved == uid
    }
}

/// The `Uid:` line of `/proc/<pid>/status` (`real effective saved filesystem`),
/// which the kernel fills from the process's credentials. Unlike the owner of
/// `/proc/<pid>`, which the kernel makes root's for a process that is not
/// dumpable (`ssh-agent`, a set-uid program, `prctl(PR_SET_DUMPABLE, 0)`), it
/// is the user the process runs as. `None` when the line is absent or short.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub(crate) fn parse_status_uids(status: &str) -> Option<Creds> {
    let line = status.lines().find_map(|l| l.strip_prefix("Uid:"))?;
    let mut ids = line.split_whitespace().map(|v| v.parse::<u32>().ok());
    Some(Creds {
        real: ids.next()??,
        effective: ids.next()??,
        saved: ids.next()??,
    })
}

/// A capability set line of `/proc/<pid>/status` (`CapPrm:`, `CapEff:`), a
/// 64-bit hexadecimal mask. `None` when the line is absent or malformed.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub(crate) fn parse_status_caps(status: &str, field: &str) -> Option<u64> {
    let value = status.lines().find_map(|l| l.strip_prefix(field))?;
    u64::from_str_radix(value.trim(), 16).ok()
}

/// The four ids of a `Uid:` or `Gid:` line of `/proc/<pid>/status`: real,
/// effective, saved and filesystem. `None` when the line is absent or short.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub(crate) fn parse_status_ids(status: &str, field: &str) -> Option<[u32; 4]> {
    let line = status.lines().find_map(|l| l.strip_prefix(field))?;
    let mut ids = line.split_whitespace().map(|v| v.parse::<u32>().ok());
    Some([ids.next()??, ids.next()??, ids.next()??, ids.next()??])
}

/// Whether Linux's `__ptrace_may_access` lets a reader whose filesystem ids
/// are `reader_fsuid` / `reader_fsgid` inspect a process with these ids
/// without privilege: the reader's fsuid must equal the target's real,
/// effective and saved uid, and its fsgid the target's real, effective and
/// saved gid. A process that kept another id in any of those slots, such as
/// systemd's `(sd-pam)`, which holds on to root to close its PAM session, is
/// not the reader's to inspect, whatever user `/proc/<pid>` is owned by.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub(crate) fn ids_admit_reader(
    target_uids: [u32; 4],
    target_gids: [u32; 4],
    reader_fsuid: u32,
    reader_fsgid: u32,
) -> bool {
    target_uids[..3].iter().all(|id| *id == reader_fsuid)
        && target_gids[..3].iter().all(|id| *id == reader_fsgid)
}

/// Whether a process on the reader's own uid holds capabilities the reader
/// cannot use: its permitted set is not inside the reader's effective set.
/// Reads of `/proc/<pid>/environ` and `/proc/<pid>/cwd` are
/// `PTRACE_MODE_READ_FSCREDS` checks, for which Linux's
/// `cap_ptrace_access_check` compares against the caller's *effective* set,
/// and then keeps the process's memory and working directory from the reader
/// unless the reader has `CAP_SYS_PTRACE` in the process's user namespace.
/// Asked only after a read was refused, so a reader that had that privilege
/// would not be asking: the process cannot be inspected without privilege, as
/// another user's cannot.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub(crate) fn outranks_reader(target_permitted: u64, own_effective: u64) -> bool {
    target_permitted & !own_effective != 0
}

/// `PF_KTHREAD` in the flags field of `/proc/<pid>/stat`: a kernel thread,
/// which has no user memory, arguments or environment of its own.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub(crate) const PF_KTHREAD: u64 = 0x0020_0000;

/// Whether `path` is a dynamic loader (`ld-linux-aarch64.so.1`, `ld.so`,
/// `ld-2.31.so`): a program run as `ld.so PROGRAM` has the loader as its
/// executable and its own path only as an argument.
pub(crate) fn is_dynamic_loader(path: &str) -> bool {
    let name = path.rsplit('/').next().unwrap_or(path);
    name.starts_with("ld-linux")
        || name.starts_with("ld.so")
        || (name.starts_with("ld-") && name.contains(".so"))
}

/// The arguments in a `/proc/<pid>/cmdline`: NUL-terminated, an empty one
/// between two others kept, trailing empty ones dropped. The procps tools join
/// them with a space, so `a`, ``, `b` is `a  b` to a `-f` pattern, and a
/// process that zeroed its argument area (all NULs) has none.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub(crate) fn split_cmdline(raw: &[u8]) -> Vec<String> {
    split_cmdline_within(raw, None)
}

/// [`split_cmdline`] with `limits` as (arguments, bytes per argument) when only
/// a bounded look is wanted: arguments past the count are not read, and one
/// over the byte bound is read as an empty one so the others keep their place.
pub(crate) fn split_cmdline_within(raw: &[u8], limits: Option<(usize, usize)>) -> Vec<String> {
    let mut items: Vec<&[u8]> = raw.split(|b| *b == 0).collect();
    while items.last().is_some_and(|s| s.is_empty()) {
        items.pop();
    }
    let (max_args, max_bytes) = limits.unwrap_or((usize::MAX, usize::MAX));
    items
        .into_iter()
        .take(max_args)
        .map(|s| {
            if s.len() > max_bytes {
                String::new()
            } else {
                String::from_utf8_lossy(s).into_owned()
            }
        })
        .collect()
}

/// The whole table, with the user it was read as.
#[derive(Debug, Clone)]
pub struct Table {
    pub rows: Vec<TableRow>,
    pub me_uid: u32,
}

/// Argument bytes the signal table reads from processes that are not the
/// sender's, which only a root sender does. Past it the rest stay unread, and
/// the guard asks about them: a bounded read that fails closed, not a sample
/// reported as the whole table.
const FOREIGN_ARGV_BUDGET: usize = 64 << 20;

impl Scanner {
    /// Reads the whole table once as [`TableRow`]s. The arguments are not part
    /// of a scan's identities (only memguard's are kept), so `argv_of` supplies
    /// them, for this user's processes only: the processes the sender can
    /// signal are the ones whose command line a `-f` pattern is tested
    /// against, which for a root sender is every process. Where the OS reports
    /// a process's real, effective and saved uids they replace the single uid
    /// a scan carries, which on Linux is the owner of `/proc/<pid>`.
    pub(crate) fn table(
        &mut self,
        argv_of: impl FnMut(i32) -> Option<Vec<String>>,
    ) -> Result<Table, String> {
        self.table_within(argv_of, FOREIGN_ARGV_BUDGET)
    }

    /// [`Scanner::table`] with the bytes of other processes' arguments it may
    /// read named.
    fn table_within(
        &mut self,
        mut argv_of: impl FnMut(i32) -> Option<Vec<String>>,
        foreign_budget: usize,
    ) -> Result<Table, String> {
        self.source.read(&mut self.facts)?;
        let me_uid = self.source.me_uid();
        let root = self.source.is_root();
        self.index.clear();
        for (i, f) in self.facts.iter().enumerate() {
            self.index.insert(f.pid, i);
        }
        self.assign_trees();
        let mut foreign_bytes = 0usize;
        let rows = self
            .facts
            .iter()
            .enumerate()
            .map(|(i, f)| {
                let creds = self.source.creds(f.pid);
                let mine = f.uid == me_uid || creds.is_some_and(|c| c.any_is(me_uid));
                let readable = mine || (root && foreign_bytes < foreign_budget);
                let argv = if readable { argv_of(f.pid) } else { None };
                if !mine {
                    foreign_bytes += argv
                        .as_ref()
                        .map_or(0, |a| a.iter().map(|s| s.len() + 1).sum());
                }
                // A binary replaced since the process started reads
                // `/path/claude (deleted)`: it is still that program.
                let real_exe = if readable {
                    self.source.real_exe(f.pid).map(|exe| {
                        exe.strip_suffix(" (deleted)")
                            .map_or_else(|| exe.clone(), str::to_string)
                    })
                } else {
                    None
                };
                let exe_unknown = readable
                    && self.source.reports_real_exe()
                    && real_exe.as_deref().is_none_or(is_dynamic_loader);
                // A process that is run from a GitPulse or agent executable
                // under another `argv[0]` is still that: the kernel's path is
                // the one it cannot change.
                let agent = f.ident.kind.or_else(|| {
                    real_exe
                        .as_deref()
                        .and_then(|exe| classify_argv(exe, argv.as_deref().unwrap_or(&[])))
                });
                TableRow {
                    pid: f.pid,
                    ppid: f.ppid,
                    uid: creds.map_or(f.uid, |c| c.effective),
                    ruid: creds.map(|c| c.real),
                    suid: creds.map(|c| c.saved),
                    start_us: f.start_us,
                    name: f.ident.name.clone(),
                    exec: f.ident.exec.clone(),
                    real_exe,
                    exe_unknown,
                    argv,
                    agent,
                    hosted: self.tree_of.get(i).copied().flatten().is_some(),
                }
            })
            .collect();
        Ok(Table { rows, me_uid })
    }
}

/// The process table with every argument list, for the signal guard. `Err`
/// when the table could not be read.
pub(crate) fn signal_table() -> Result<Table, String> {
    // The table answers `kill`, `pkill` and `pgrep`, whose pids and uids are
    // POSIX's. Windows has a scan but no such signals, and its uids are
    // stand-ins, so the guard keeps failing closed there as it did before.
    if !os::SUPPORTED || cfg!(windows) {
        return Err("this platform has no process scan".into());
    }
    let mut buf = Vec::new();
    Scanner::os().table(|pid| os::argv_of(pid, &mut buf))
}

#[cfg(target_os = "macos")]
mod os {
    use super::{Identity, LaunchKey, ProcFacts, ProcSource, MAX_SCANNED_PROCESSES};
    use crate::sysload::sensor::{Reading, Why};
    use std::collections::HashMap;
    use std::path::PathBuf;
    use std::sync::Arc;

    pub(super) const SUPPORTED: bool = true;

    fn errno() -> Option<i32> {
        std::io::Error::last_os_error().raw_os_error()
    }

    pub(crate) fn list_pids(pids: &mut Vec<i32>) -> Result<(), String> {
        // Asked twice: once for the count, once with room to spare, because
        // the table can grow between the calls.
        // SAFETY: a null buffer asks only for the number of pids.
        let count = unsafe { libc::proc_listallpids(std::ptr::null_mut(), 0) };
        let count = usize::try_from(count)
            .map_err(|_| "the process table could not be read".to_string())?;
        if count > MAX_SCANNED_PROCESSES {
            return Err(format!(
                "{count} processes are running, more than the {MAX_SCANNED_PROCESSES} this scan reads"
            ));
        }
        pids.clear();
        pids.resize(count + 64, 0);
        let bytes = i32::try_from(pids.len() * std::mem::size_of::<i32>())
            .map_err(|_| "the process table is too large to read".to_string())?;
        // SAFETY: `bytes` is the buffer's own size in bytes.
        let written = unsafe { libc::proc_listallpids(pids.as_mut_ptr().cast(), bytes) };
        let written = usize::try_from(written)
            .map_err(|_| "the process table could not be read".to_string())?;
        if written >= pids.len() {
            return Err("the process table grew while it was being read".into());
        }
        pids.truncate(written);
        Ok(())
    }

    /// The `NAME=value` strings of `pid`'s environment from
    /// `KERN_PROCARGS2`, `None` when the kernel refuses it. An Apple platform
    /// binary reads back with an empty environment, which this cannot tell
    /// from one that has none.
    pub(crate) fn environment(pid: i32) -> Option<Vec<String>> {
        sized_procargs(pid).map(|(_, _, env)| env)
    }

    /// The arguments of `pid`, `None` when the kernel refuses them.
    pub(crate) fn argv_sized(pid: i32) -> Option<Vec<String>> {
        sized_procargs(pid).map(|(_, argv, _)| argv)
    }

    /// The path `pid` was exec'd with.
    fn exec_sized(pid: i32) -> Option<String> {
        sized_procargs(pid).map(|(exec, _, _)| exec)
    }

    /// [`full_procargs`] in a buffer sized to what the kernel reports for this
    /// process (the size query is exact: 9 220 bytes for a 9 220-byte block)
    /// rather than `KERN_ARGMAX` (1 MiB). A block that grew past the slack
    /// between the two calls reads as `None`, never as a cut one.
    fn sized_procargs(pid: i32) -> Option<(String, Vec<String>, Vec<String>)> {
        let mut mib = [libc::CTL_KERN, libc::KERN_PROCARGS2, pid];
        let mut need = 0usize;
        // SAFETY: a null buffer asks only for the size, written to `need`.
        let rc = unsafe {
            libc::sysctl(
                mib.as_mut_ptr(),
                3,
                std::ptr::null_mut(),
                &mut need,
                std::ptr::null_mut(),
                0,
            )
        };
        if rc != 0 || need < 4 {
            return None;
        }
        let mut buf = vec![0u8; need.saturating_add(512).min(argmax())];
        full_procargs(pid, &mut buf)
    }

    /// What `setpriority` needs to know of a process, without the footprint,
    /// the I/O counters or an argument block.
    pub(super) fn priority_facts(pid: i32) -> Option<super::PriorityFacts> {
        let basic = basic(pid)?;
        if basic.zombie {
            return None;
        }
        let me = uid();
        let memguard = basic.name == "memguard"
            || (basic.uid == me
                && exec_sized(pid)
                    .as_deref()
                    .and_then(|e| std::path::Path::new(e).file_name())
                    .is_some_and(|n| n == "memguard"));
        Some(super::PriorityFacts {
            start_us: basic.start_us,
            uid: basic.uid,
            memguard,
        })
    }

    pub(crate) fn cwd(pid: i32) -> Option<PathBuf> {
        use std::ffi::CStr;
        use std::os::unix::ffi::OsStrExt;
        let size = std::mem::size_of::<libc::proc_vnodepathinfo>();
        let mut info = std::mem::MaybeUninit::<libc::proc_vnodepathinfo>::uninit();
        // SAFETY: the buffer is exactly one `proc_vnodepathinfo`, and it is
        // read only after the kernel reports that it filled every byte of it.
        let written = unsafe {
            libc::proc_pidinfo(
                pid,
                libc::PROC_PIDVNODEPATHINFO,
                0,
                info.as_mut_ptr().cast(),
                i32::try_from(size).ok()?,
            )
        };
        if usize::try_from(written).ok() != Some(size) {
            return None;
        }
        // SAFETY: fully initialised, established above.
        let info = unsafe { info.assume_init() };
        // `vip_path` is MAXPATHLEN bytes split into rows for old rustc; it is
        // one contiguous NUL-terminated C string.
        let raw: &[libc::c_char] = info.pvi_cdir.vip_path.as_flattened();
        // SAFETY: c_char and u8 share size and alignment.
        let bytes: &[u8] = unsafe { std::slice::from_raw_parts(raw.as_ptr().cast(), raw.len()) };
        let path = CStr::from_bytes_until_nul(bytes).ok()?.to_bytes();
        if path.first() != Some(&b'/') {
            return None;
        }
        Some(PathBuf::from(std::ffi::OsStr::from_bytes(path)))
    }

    /// `struct proc_fileinfo` from <sys/proc_info.h>.
    #[repr(C)]
    struct ProcFileInfo {
        fi_openflags: u32,
        fi_status: u32,
        fi_offset: i64,
        fi_type: i32,
        fi_guardflags: u32,
    }

    /// `struct vnode_fdinfowithpath`. Its size is checked against what the
    /// kernel writes, which is what guards this hand-written layout.
    #[repr(C)]
    struct VnodeFdInfoWithPath {
        pfi: ProcFileInfo,
        pvip: libc::vnode_info_path,
    }

    /// `PROC_PIDFDVNODEPATHINFO`.
    const FD_VNODE_PATH: i32 = 2;

    pub(crate) fn fd_path(pid: i32, fd: i32) -> Reading<String> {
        use std::ffi::CStr;
        let size = std::mem::size_of::<VnodeFdInfoWithPath>();
        let mut info = std::mem::MaybeUninit::<VnodeFdInfoWithPath>::zeroed();
        let Ok(len) = i32::try_from(size) else {
            return Reading::Unavailable(Why::Failed);
        };
        // SAFETY: the buffer is one VnodeFdInfoWithPath of `len` bytes.
        let written =
            unsafe { libc::proc_pidfdinfo(pid, fd, FD_VNODE_PATH, info.as_mut_ptr().cast(), len) };
        if written <= 0 {
            return Reading::Unavailable(Why::of_errno(errno()));
        }
        if usize::try_from(written).ok() != Some(size) {
            return Reading::Unavailable(Why::Failed);
        }
        // SAFETY: zeroed, then filled entirely by the kernel.
        let info = unsafe { info.assume_init() };
        let raw: &[libc::c_char] = info.pvip.vip_path.as_flattened();
        // SAFETY: c_char and u8 share size and alignment.
        let bytes: &[u8] = unsafe { std::slice::from_raw_parts(raw.as_ptr().cast(), raw.len()) };
        match CStr::from_bytes_until_nul(bytes) {
            Ok(path) if path.to_bytes().first() == Some(&b'/') => {
                Reading::Value(path.to_string_lossy().into_owned())
            }
            _ => Reading::Unavailable(Why::Failed),
        }
    }

    fn bsdinfo(pid: i32) -> Result<libc::proc_bsdinfo, Option<i32>> {
        let size = std::mem::size_of::<libc::proc_bsdinfo>();
        let mut info = std::mem::MaybeUninit::<libc::proc_bsdinfo>::uninit();
        // SAFETY: the buffer matches the requested BSDINFO layout and is read
        // only after the kernel reports filling all of it.
        let written = unsafe {
            libc::proc_pidinfo(
                pid,
                libc::PROC_PIDTBSDINFO,
                0,
                info.as_mut_ptr().cast(),
                size as i32,
            )
        };
        if usize::try_from(written).ok() != Some(size) {
            return Err(errno());
        }
        // SAFETY: fully initialised, established above.
        Ok(unsafe { info.assume_init() })
    }

    /// `(start_us, stopped)` of `pid`, from `PROC_PIDTBSDINFO`'s status. A
    /// process that ended (or is a zombie) is "no longer running"; one the OS
    /// will not describe (another user's) is an error, never "running".
    pub(super) fn state(pid: i32) -> Result<(u64, bool), String> {
        match bsdinfo(pid) {
            Ok(info) if info.pbi_status == libc::SZOMB => {
                Err("process is no longer running".into())
            }
            Ok(info) => Ok((
                info.pbi_start_tvsec
                    .saturating_mul(1_000_000)
                    .saturating_add(info.pbi_start_tvusec),
                info.pbi_status == libc::SSTOP,
            )),
            Err(Some(libc::ESRCH)) => Err("process is no longer running".into()),
            Err(errno) => Err(format!(
                "the state of process {pid} could not be read (errno {errno:?})"
            )),
        }
    }

    fn c_name(raw: &[libc::c_char]) -> String {
        let bytes: Vec<u8> = raw
            .iter()
            .take_while(|c| **c != 0)
            .map(|c| *c as u8)
            .collect();
        String::from_utf8_lossy(&bytes).into_owned()
    }

    struct Usage {
        footprint: Reading<u64>,
        written: Reading<u64>,
        cpu_ns: Reading<u64>,
    }

    fn usage(pid: i32, timebase: (u32, u32)) -> Usage {
        let mut info = std::mem::MaybeUninit::<libc::rusage_info_v4>::zeroed();
        // SAFETY: the buffer is one rusage_info_v4, as RUSAGE_INFO_V4 asks.
        let rc =
            unsafe { libc::proc_pid_rusage(pid, libc::RUSAGE_INFO_V4, info.as_mut_ptr().cast()) };
        if rc != 0 {
            let why = Reading::Unavailable(Why::of_errno(errno()));
            return Usage {
                footprint: why,
                written: why,
                cpu_ns: why,
            };
        }
        // SAFETY: zeroed, then filled by the kernel.
        let info = unsafe { info.assume_init() };
        // CPU times are in Mach absolute-time units (ticks of 125/3 ns on
        // Apple silicon, 1 ns on Intel).
        let ticks = u128::from(info.ri_user_time) + u128::from(info.ri_system_time);
        let ns = ticks * u128::from(timebase.0) / u128::from(timebase.1.max(1));
        Usage {
            footprint: Reading::Value(info.ri_phys_footprint),
            written: Reading::Value(info.ri_diskio_byteswritten),
            cpu_ns: Reading::Value(u64::try_from(ns).unwrap_or(u64::MAX)),
        }
    }

    // Deprecated in `libc` in favour of the `mach2` crate, which this build
    // does not depend on; the call and its layout are stable.
    #[allow(deprecated)]
    fn timebase() -> (u32, u32) {
        let mut tb = libc::mach_timebase_info { numer: 0, denom: 0 };
        // SAFETY: a live mach_timebase_info.
        if unsafe { libc::mach_timebase_info(&mut tb) } != 0 || tb.denom == 0 {
            return (1, 1);
        }
        (tb.numer, tb.denom)
    }

    /// The path, arguments and launch environment of `pid`, from
    /// `KERN_PROCARGS2`: argc, the exec path, padding, argv, then the
    /// environment. Apple platform binaries show no environment.
    fn procargs(pid: i32, buf: &mut Vec<u8>) -> Option<(String, Vec<String>, Option<LaunchKey>)> {
        procargs_within(pid, buf, None)
    }

    /// [`procargs`], with `limits` as (arguments, bytes per argument) when
    /// only a bounded look is wanted: an argument over the byte bound is read
    /// as an empty one, and the environment is not read.
    fn procargs_within(
        pid: i32,
        buf: &mut Vec<u8>,
        limits: Option<(usize, usize)>,
    ) -> Option<(String, Vec<String>, Option<LaunchKey>)> {
        let mut mib = [libc::CTL_KERN, libc::KERN_PROCARGS2, pid];
        let mut size = buf.len();
        // SAFETY: `buf` is a live buffer of `size` bytes.
        let rc = unsafe {
            libc::sysctl(
                mib.as_mut_ptr(),
                3,
                buf.as_mut_ptr().cast(),
                &mut size,
                std::ptr::null_mut(),
                0,
            )
        };
        if rc != 0 || size < 4 || size > buf.len() {
            return None;
        }
        let data = &buf[..size];
        let argc = i32::from_ne_bytes([data[0], data[1], data[2], data[3]]);
        let argc = usize::try_from(argc).ok()?.min(4096);
        let rest = &data[4..];
        let exec_end = rest.iter().position(|b| *b == 0)?;
        let exec = String::from_utf8_lossy(&rest[..exec_end]).into_owned();
        let mut items = rest[exec_end..]
            .split(|b| *b == 0)
            .filter(|s| !s.is_empty());
        let (max_args, max_bytes) = limits.unwrap_or((usize::MAX, usize::MAX));
        let argv: Vec<String> = items
            .by_ref()
            .take(argc.min(max_args))
            .map(|s| {
                if s.len() > max_bytes {
                    String::new()
                } else {
                    String::from_utf8_lossy(s).into_owned()
                }
            })
            .collect();
        let launch = if limits.is_some() {
            None
        } else {
            LaunchKey::from_env(items.filter_map(|s| std::str::from_utf8(s).ok()))
        };
        Some((exec, argv, launch))
    }

    fn argmax() -> usize {
        let mut value: libc::c_int = 0;
        let mut size = std::mem::size_of::<libc::c_int>();
        let mut mib = [libc::CTL_KERN, libc::KERN_ARGMAX];
        // SAFETY: one int, sized in `size`.
        let rc = unsafe {
            libc::sysctl(
                mib.as_mut_ptr(),
                2,
                (&mut value as *mut libc::c_int).cast(),
                &mut size,
                std::ptr::null_mut(),
                0,
            )
        };
        if rc == 0 {
            usize::try_from(value)
                .unwrap_or(1 << 20)
                .clamp(4096, 4 << 20)
        } else {
            1 << 20
        }
    }

    fn uid() -> u32 {
        // SAFETY: getuid has no preconditions and cannot fail.
        unsafe { libc::getuid() }
    }

    /// What every process has, whoever owns it.
    struct Basic {
        ppid: i32,
        uid: u32,
        /// Microseconds since the epoch; 0 when the OS would not say.
        start_us: u64,
        zombie: bool,
        name: String,
    }

    /// The owner a process is filed under when the OS will not even say who
    /// owns it. It is never dropped. The process listing counts it with
    /// other users' processes (it is not one this user was shown to own), but
    /// the directory-use check files it as `mine` with no arguments or
    /// environment read, because it may be this user's: so it is unproven
    /// (unreadable), never taken for a process that uses nothing.
    pub(super) const UNKNOWN_OWNER: u32 = u32::MAX;

    /// `PROC_PIDTBSDINFO` describes only this user's processes; for anyone
    /// else's it is `EPERM` (232 of 943 on the host this was written on). The
    /// short form still gives the parent, owner and name, which is all a
    /// process this user cannot measure needs to be counted. `None` only when
    /// the process is gone.
    fn basic(pid: i32) -> Option<Basic> {
        match bsdinfo(pid) {
            Ok(info) => {
                let mut name = c_name(&info.pbi_name);
                if name.is_empty() {
                    name = c_name(&info.pbi_comm);
                }
                return Some(Basic {
                    ppid: i32::try_from(info.pbi_ppid).unwrap_or(0),
                    uid: info.pbi_uid,
                    start_us: info
                        .pbi_start_tvsec
                        .saturating_mul(1_000_000)
                        .saturating_add(info.pbi_start_tvusec),
                    zombie: info.pbi_status == libc::SZOMB,
                    name,
                });
            }
            Err(Some(libc::ESRCH)) => return None,
            Err(_) => {}
        }
        let size = std::mem::size_of::<libc::proc_bsdshortinfo>();
        let mut info = std::mem::MaybeUninit::<libc::proc_bsdshortinfo>::uninit();
        // SAFETY: the buffer matches the requested SHORTBSDINFO layout and is
        // read only after the kernel reports filling all of it.
        let written = unsafe {
            libc::proc_pidinfo(
                pid,
                libc::PROC_PIDT_SHORTBSDINFO,
                0,
                info.as_mut_ptr().cast(),
                size as i32,
            )
        };
        if usize::try_from(written).ok() == Some(size) {
            // SAFETY: fully initialised, established above.
            let info = unsafe { info.assume_init() };
            return Some(Basic {
                ppid: i32::try_from(info.pbsi_ppid).unwrap_or(0),
                uid: info.pbsi_uid,
                start_us: 0,
                zombie: info.pbsi_status == libc::SZOMB,
                name: c_name(&info.pbsi_comm),
            });
        }
        if errno() == Some(libc::ESRCH) {
            return None;
        }
        Some(Basic {
            ppid: 0,
            uid: UNKNOWN_OWNER,
            start_us: 0,
            zombie: false,
            name: String::new(),
        })
    }

    fn facts(
        pid: i32,
        me: u32,
        timebase: (u32, u32),
        ident: impl FnOnce(&Basic) -> Arc<Identity>,
    ) -> Option<ProcFacts> {
        let basic = basic(pid)?;
        // A zombie holds no memory and does no work; it is not a process
        // anyone should be told about.
        if basic.zombie {
            return None;
        }
        let (footprint, written, cpu_ns) = if basic.uid == me {
            let u = usage(pid, timebase);
            (u.footprint, u.written, u.cpu_ns)
        } else {
            let not_ours = Reading::Unavailable(Why::Unreadable);
            (not_ours, not_ours, not_ours)
        };
        Some(ProcFacts {
            pid,
            ppid: basic.ppid,
            uid: basic.uid,
            start_us: basic.start_us,
            ident: ident(&basic),
            footprint,
            written,
            cpu_ns,
        })
    }

    fn read_identity(pid: i32, basic: &Basic, me: u32, buf: &mut Vec<u8>) -> (Identity, bool) {
        if basic.uid != me {
            return (
                Identity::new(basic.name.clone(), None, Vec::new(), None),
                true,
            );
        }
        match procargs(pid, buf) {
            Some((exec, argv, launch)) => (
                Identity::new(basic.name.clone(), Some(exec), argv, launch),
                true,
            ),
            None => (
                Identity::new(basic.name.clone(), pidpath(pid), Vec::new(), None),
                false,
            ),
        }
    }

    /// Every argument of `pid`, from `KERN_PROCARGS2`. `buf` is scratch space
    /// the caller reuses across calls.
    pub(crate) fn argv_of(pid: i32, buf: &mut Vec<u8>) -> Option<Vec<String>> {
        if buf.is_empty() {
            buf.resize(argmax(), 0);
        }
        procargs(pid, buf).map(|(_, argv, _)| argv)
    }

    /// [`argv_of`], bounded for a repository hint: at most
    /// `MAX_HINT_ARGS` arguments, each read as empty when over
    /// `MAX_HINT_ARG_BYTES`.
    fn hint_argv_of(pid: i32, buf: &mut Vec<u8>) -> Option<Vec<String>> {
        if buf.is_empty() {
            buf.resize(argmax(), 0);
        }
        procargs_within(
            pid,
            buf,
            Some((super::MAX_HINT_ARGS, super::MAX_HINT_ARG_BYTES)),
        )
        .map(|(_, argv, _)| argv)
    }

    /// from `KERN_PROCARGS2`; `None` when the kernel refuses it or the block
    /// is larger than `buf`.
    fn full_procargs(pid: i32, buf: &mut [u8]) -> Option<(String, Vec<String>, Vec<String>)> {
        let mut mib = [libc::CTL_KERN, libc::KERN_PROCARGS2, pid];
        let mut size = buf.len();
        // SAFETY: `buf` is a live buffer of `size` bytes.
        let rc = unsafe {
            libc::sysctl(
                mib.as_mut_ptr(),
                3,
                buf.as_mut_ptr().cast(),
                &mut size,
                std::ptr::null_mut(),
                0,
            )
        };
        if rc != 0 || size > buf.len() {
            return None;
        }
        super::parse_procargs2(&buf[..size])
    }

    /// The directory-use row for a process whose arguments are not read: one
    /// of another user's (`mine: false`, nothing of it is inspected) or one
    /// whose owner the OS would not name ([`UNKNOWN_OWNER`]), which is filed as
    /// `mine` with no arguments or environment so it reads as unproven and is
    /// never taken for a process that uses nothing. `None` for this user's own
    /// process, whose arguments the caller reads.
    pub(super) fn use_without_arguments(
        pid: i32,
        owner: u32,
        me: u32,
        cwd: Option<std::path::PathBuf>,
    ) -> Option<super::ProcessUse> {
        let mine = if owner == UNKNOWN_OWNER {
            true
        } else if owner != me {
            false
        } else {
            return None;
        };
        Some(super::ProcessUse {
            pid,
            mine,
            cwd,
            ..Default::default()
        })
    }

    /// What `pid` shows of itself to this user, for the directory-use check.
    /// `None` when it is gone. A process of the user's whose argument block
    /// cannot be read is returned with `argv` and `env` empty of knowledge
    /// (`None`), so the caller cannot take it for one that uses nothing.
    pub(crate) fn read_use(pid: i32, buf: &mut Vec<u8>) -> Option<super::ProcessUse> {
        let first = basic(pid)?;
        if first.zombie {
            return None;
        }
        let cwd = cwd(pid);
        // The OS would not even say who owns it (a failed lookup that was not
        // "no such process"): it may be the user's, so it is unproven, never
        // counted as another user's and never dropped.
        if let Some(row) = use_without_arguments(pid, first.uid, uid(), cwd.clone()) {
            return Some(row);
        }
        if buf.is_empty() {
            buf.resize(argmax(), 0);
        }
        match full_procargs(pid, buf) {
            Some((exe, argv, env)) => Some(super::ProcessUse {
                pid,
                mine: true,
                cwd,
                exe: Some(exe),
                argv: Some(argv),
                env: Some(env),
                detail: None,
            }),
            // The kernel refused the argument block. A process that is
            // exiting refuses it too, so ask once more and look at the
            // process again: one that has gone or is a zombie holds no
            // arguments and needs none read; one that is alive and still
            // refuses is unreadable, and stays so in the table.
            None => match full_procargs(pid, buf) {
                Some((exe, argv, env)) => Some(super::ProcessUse {
                    pid,
                    mine: true,
                    cwd,
                    exe: Some(exe),
                    argv: Some(argv),
                    env: Some(env),
                    detail: None,
                }),
                None => basic(pid)
                    .is_some_and(|now| !now.zombie && super::process_exists(pid))
                    .then_some(super::ProcessUse {
                        pid,
                        mine: true,
                        cwd,
                        ..Default::default()
                    }),
            },
        }
    }

    pub(crate) fn probe_one(pid: i32) -> Option<ProcFacts> {
        let me = uid();
        let mut buf = vec![0u8; argmax()];
        facts(pid, me, timebase(), |basic| {
            Arc::new(read_identity(pid, basic, me, &mut buf).0)
        })
    }

    pub(super) fn pid_ppid_start(pid: i32) -> Option<(i32, u64)> {
        basic(pid).map(|info| (info.ppid, info.start_us))
    }

    pub(super) struct OsSource {
        pids: Vec<i32>,
        args: Vec<u8>,
        timebase: (u32, u32),
        me: u32,
        cache: super::IdentityCache,
        seen: Vec<i32>,
    }

    impl OsSource {
        pub(super) fn new() -> Self {
            Self {
                pids: Vec::with_capacity(4096),
                args: vec![0u8; argmax()],
                timebase: timebase(),
                me: uid(),
                cache: HashMap::with_capacity(4096),
                seen: Vec::with_capacity(4096),
            }
        }
    }

    impl ProcSource for OsSource {
        fn read(&mut self, out: &mut Vec<ProcFacts>) -> Result<(), String> {
            list_pids(&mut self.pids)?;
            out.clear();
            self.seen.clear();
            let (me, timebase) = (self.me, self.timebase);
            for &pid in &self.pids {
                if pid <= 0 {
                    continue;
                }
                let cache = &mut self.cache;
                let args = &mut self.args;
                let fact = facts(pid, me, timebase, |basic| {
                    super::cached_identity(cache, pid, basic.start_us, &basic.name, || {
                        read_identity(pid, basic, me, args)
                    })
                });
                if let Some(fact) = fact {
                    self.seen.push(pid);
                    out.push(fact);
                }
            }
            // Forget processes that are gone, so the cache is bounded by the
            // table rather than by everything that ever ran.
            if self.cache.len() > self.seen.len() * 2 + 64 {
                let live: std::collections::HashSet<i32> = self.seen.iter().copied().collect();
                self.cache.retain(|pid, _| live.contains(pid));
            }
            Ok(())
        }

        fn cwd(&self, pid: i32) -> Option<PathBuf> {
            cwd(pid)
        }

        fn fd_path(&self, pid: i32, fd: i32) -> Reading<String> {
            fd_path(pid, fd)
        }

        fn me_uid(&self) -> u32 {
            self.me
        }

        fn hint_argv(&mut self, pid: i32) -> Option<Vec<String>> {
            hint_argv_of(pid, &mut self.args)
        }

        fn pid_ppid_start(&self, pid: i32) -> Option<(i32, u64)> {
            pid_ppid_start(pid)
        }

        fn is_root(&self) -> bool {
            // SAFETY: `geteuid` has no preconditions and cannot fail.
            self.me == 0 || unsafe { libc::geteuid() } == 0
        }
    }

    /// Phys footprint (bytes) and CPU time (ns) of `pid` from
    /// `proc_pid_rusage`; `None` when the process is gone or unreadable.
    pub(crate) fn footprint_cpu(pid: i32) -> Option<(u64, u64)> {
        let usage = usage(pid, timebase());
        match (usage.footprint, usage.cpu_ns) {
            (Reading::Value(footprint), Reading::Value(cpu_ns)) => Some((footprint, cpu_ns)),
            _ => None,
        }
    }

    pub(crate) fn pidpath(pid: i32) -> Option<String> {
        let mut buf = vec![0u8; libc::PROC_PIDPATHINFO_MAXSIZE as usize];
        // SAFETY: `buf` is PROC_PIDPATHINFO_MAXSIZE bytes, which is what the
        // call writes into.
        let written = unsafe { libc::proc_pidpath(pid, buf.as_mut_ptr().cast(), buf.len() as u32) };
        if written <= 0 {
            return None;
        }
        let written = usize::try_from(written).ok()?.min(buf.len());
        let end = buf[..written]
            .iter()
            .position(|b| *b == 0)
            .unwrap_or(written);
        let path = String::from_utf8_lossy(&buf[..end]);
        path.starts_with('/').then(|| path.into_owned())
    }

    #[allow(dead_code)]
    pub(super) struct AncestorCtx {
        me: u32,
        args_buf: Vec<u8>,
    }

    #[allow(dead_code)]
    impl AncestorCtx {
        pub(super) fn new() -> Self {
            Self {
                me: uid(),
                args_buf: vec![0u8; argmax()],
            }
        }
    }

    #[allow(dead_code)]
    pub(super) fn ancestor_step(
        pid: i32,
        ctx: &mut AncestorCtx,
    ) -> Option<(super::ProcLink, Option<(super::AgentKind, bool)>)> {
        let info = basic(pid)?;
        let link = super::ProcLink {
            ppid: info.ppid,
            start_us: info.start_us,
        };
        if info.zombie || info.uid != ctx.me {
            return Some((link, None));
        }
        let Some(probe) = super::session_probe(&info.name, || pidpath(pid)) else {
            return Some((link, None));
        };
        let args = procargs(pid, &mut ctx.args_buf);
        let classified =
            super::session_row(pid, info.ppid, info.start_us, probe, args, || pidpath(pid))
                .map(|row| (row.kind, row.ide_hosted));
        Some((link, classified))
    }

    /// Classified agent processes only. `Err` when the pid list itself could
    /// not be read — never an empty list standing in for that failure.
    #[allow(dead_code)]
    pub(super) fn read_session_rows() -> Result<super::SessionTable, String> {
        let mut pids = Vec::new();
        list_pids(&mut pids)?;
        let me = uid();
        let mut args_buf = vec![0u8; argmax()];
        let mut rows = Vec::new();
        let mut links = std::collections::HashMap::with_capacity(pids.len());
        for pid in pids {
            if pid <= 0 {
                continue;
            }
            let Some(info) = basic(pid) else {
                continue;
            };
            // Every process, whoever owns it: a session's ancestor chain runs
            // through shells and runtimes that are not candidates.
            links.insert(
                pid,
                super::ProcLink {
                    ppid: info.ppid,
                    start_us: info.start_us,
                },
            );
            if info.zombie || info.uid != me {
                continue;
            }
            let Some(probe) = super::session_probe(&info.name, || pidpath(pid)) else {
                continue;
            };
            let args = procargs(pid, &mut args_buf);
            if let Some(row) =
                super::session_row(pid, info.ppid, info.start_us, probe, args, || pidpath(pid))
            {
                rows.push(row);
            }
        }
        let exclude_pid = i32::try_from(std::process::id()).ok().filter(|&p| p > 0);
        let (cwds, workspace_roots) =
            super::session_cwds_and_roots(&rows, &links, exclude_pid, &cwd, &mut |pid| {
                hint_argv_of(pid, &mut args_buf)
            });
        Ok(super::SessionTable {
            rows,
            links,
            cwds,
            workspace_roots,
        })
    }
}

#[cfg(any(target_os = "linux", all(unix, test)))]
fn parse_proc_cwd_link(path: PathBuf) -> Option<PathBuf> {
    if !path.is_absolute() {
        return None;
    }
    if path.exists() {
        return Some(path);
    }
    let clean = path
        .to_str()
        .and_then(|raw| raw.strip_suffix(" (deleted)"))
        .map(PathBuf::from)
        .unwrap_or(path);
    clean.is_absolute().then_some(clean)
}

#[cfg(target_os = "linux")]
mod os {
    use super::{Identity, LaunchKey, ProcFacts, ProcSource, MAX_SCANNED_PROCESSES};
    use crate::sysload::sensor::{Reading, Why};
    use std::collections::HashMap;
    use std::path::PathBuf;
    use std::sync::Arc;

    pub(super) const SUPPORTED: bool = true;

    /// `EACCES`, `EPERM`, `ESRCH`... for an I/O error from `/proc`, or its
    /// kind when it carries no errno.
    fn errno_name(error: &std::io::Error) -> String {
        match error.raw_os_error() {
            Some(libc::EACCES) => "EACCES".to_string(),
            Some(libc::EPERM) => "EPERM".to_string(),
            Some(libc::ESRCH) => "ESRCH".to_string(),
            Some(libc::ENOENT) => "ENOENT".to_string(),
            Some(code) => format!("errno {code}"),
            None => format!("{:?}", error.kind()),
        }
    }

    fn read_bounded(path: &str, limit: u64) -> std::io::Result<Vec<u8>> {
        use std::io::Read;
        let mut out = Vec::new();
        std::fs::File::open(path)?
            .take(limit)
            .read_to_end(&mut out)?;
        Ok(out)
    }

    pub(crate) fn list_pids(pids: &mut Vec<i32>) -> Result<(), String> {
        pids.clear();
        let entries = std::fs::read_dir("/proc")
            .map_err(|e| format!("the process table could not be read: {e}"))?;
        for entry in entries {
            let entry = entry.map_err(|e| format!("the process table could not be read: {e}"))?;
            if let Some(pid) = entry
                .file_name()
                .to_str()
                .and_then(|n| n.parse::<i32>().ok())
            {
                pids.push(pid);
                if pids.len() > MAX_SCANNED_PROCESSES {
                    return Err(format!(
                        "more than {MAX_SCANNED_PROCESSES} processes are running"
                    ));
                }
            }
        }
        Ok(())
    }

    /// The `NAME=value` strings of `pid`'s environment, `None` when it cannot
    /// be read (gone, or not this user's).
    pub(crate) fn environment(pid: i32) -> Option<Vec<String>> {
        let raw = read_bounded(&format!("/proc/{pid}/environ"), 1 << 20).ok()?;
        Some(
            raw.split(|byte| *byte == 0)
                .filter(|item| !item.is_empty())
                .map(|item| String::from_utf8_lossy(item).into_owned())
                .collect(),
        )
    }

    pub(crate) fn cwd(pid: i32) -> Option<PathBuf> {
        let path = std::fs::read_link(format!("/proc/{pid}/cwd")).ok()?;
        // A deleted directory reads back as "/old/path (deleted)", which is still
        // proof of this process's working directory rather than an unreadable process.
        super::parse_proc_cwd_link(path)
    }

    pub(crate) fn fd_path(pid: i32, fd: i32) -> Reading<String> {
        match std::fs::read_link(format!("/proc/{pid}/fd/{fd}")) {
            Ok(path) if path.is_absolute() => Reading::Value(path.to_string_lossy().into_owned()),
            Ok(_) => Reading::Unavailable(Why::Failed),
            Err(e) => Reading::Unavailable(Why::of_errno(e.raw_os_error())),
        }
    }

    fn uid() -> u32 {
        // SAFETY: getuid has no preconditions and cannot fail.
        unsafe { libc::getuid() }
    }

    fn clock_ticks() -> u64 {
        // SAFETY: sysconf has no memory preconditions.
        u64::try_from(unsafe { libc::sysconf(libc::_SC_CLK_TCK) })
            .ok()
            .filter(|t| *t > 0)
            .unwrap_or(100)
    }

    fn page_size() -> u64 {
        // SAFETY: sysconf has no memory preconditions.
        u64::try_from(unsafe { libc::sysconf(libc::_SC_PAGESIZE) }).unwrap_or(4096)
    }

    fn boot_us() -> u64 {
        static BOOT: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
        *BOOT.get_or_init(|| {
            read_bounded("/proc/stat", 1 << 20)
                .ok()
                .and_then(|b| {
                    String::from_utf8_lossy(&b)
                        .lines()
                        .find_map(|l| l.strip_prefix("btime ")?.trim().parse::<u64>().ok())
                })
                .map_or(0, |s| s.saturating_mul(1_000_000))
        })
    }

    struct Stat {
        name: String,
        ppid: i32,
        cpu_ticks: u64,
        start_ticks: u64,
        zombie: bool,
        /// Stopped by a signal (`T`) or by a tracer (`t`).
        stopped: bool,
        /// `PF_KTHREAD` is set: a kernel thread, not a user process.
        kernel_thread: bool,
    }

    fn stat(pid: i32) -> Option<Stat> {
        let raw = read_bounded(&format!("/proc/{pid}/stat"), 8192).ok()?;
        let text = String::from_utf8_lossy(&raw);
        let open = text.find('(')?;
        let close = text.rfind(')')?;
        let name = text.get(open + 1..close)?.to_string();
        let fields: Vec<&str> = text.get(close + 1..)?.split_whitespace().collect();
        let field = |i: usize| fields.get(i).and_then(|v| v.parse::<u64>().ok());
        Some(Stat {
            name,
            zombie: fields.first() == Some(&"Z"),
            stopped: matches!(fields.first(), Some(&"T") | Some(&"t")),
            kernel_thread: field(6).is_some_and(|flags| flags & super::PF_KTHREAD != 0),
            ppid: field(1).and_then(|v| i32::try_from(v).ok()).unwrap_or(0),
            cpu_ticks: field(11)?.saturating_add(field(12)?),
            start_ticks: field(19)?,
        })
    }

    fn written(pid: i32) -> Reading<u64> {
        match read_bounded(&format!("/proc/{pid}/io"), 4096) {
            Ok(raw) => String::from_utf8_lossy(&raw)
                .lines()
                .find_map(|l| l.strip_prefix("write_bytes:")?.trim().parse().ok())
                .map_or(Reading::Unavailable(Why::Failed), Reading::Value),
            Err(e) => Reading::Unavailable(Why::of_errno(e.raw_os_error())),
        }
    }

    fn resident(pid: i32, page: u64) -> Reading<u64> {
        match read_bounded(&format!("/proc/{pid}/statm"), 512) {
            Ok(raw) => String::from_utf8_lossy(&raw)
                .split_whitespace()
                .nth(1)
                .and_then(|v| v.parse::<u64>().ok())
                .map_or(Reading::Unavailable(Why::Failed), |pages| {
                    Reading::Value(pages.saturating_mul(page))
                }),
            Err(e) => Reading::Unavailable(Why::of_errno(e.raw_os_error())),
        }
    }

    fn owner(pid: i32) -> Option<u32> {
        use std::os::unix::fs::MetadataExt;
        std::fs::metadata(format!("/proc/{pid}"))
            .ok()
            .map(|m| m.uid())
    }

    /// `uid r/e/s/fs gid r/e/s/fs` of `pid`, from its status file.
    fn credentials_note(pid: i32) -> Option<String> {
        let raw = read_bounded(&format!("/proc/{pid}/status"), 8192).ok()?;
        let status = String::from_utf8_lossy(&raw);
        let join = |ids: [u32; 4]| ids.map(|id| id.to_string()).join("/");
        let uids = super::parse_status_ids(&status, "Uid:")?;
        let gids = super::parse_status_ids(&status, "Gid:")?;
        Some(format!("uid {} gid {}", join(uids), join(gids)))
    }

    /// Whether the kernel keeps `pid`'s memory and working directory from this
    /// process without privilege: its credentials are not all this process's
    /// ([`super::ids_admit_reader`]), or it holds capabilities this process
    /// lacks ([`super::outranks_reader`]). `false` when either status cannot
    /// be read: an unexplained refusal stays one.
    fn withheld_by_kernel(pid: i32) -> bool {
        let status = |path: &str| -> Option<String> {
            let raw = read_bounded(path, 8192).ok()?;
            Some(String::from_utf8_lossy(&raw).into_owned())
        };
        let (Some(target), Some(own)) = (
            status(&format!("/proc/{pid}/status")),
            status("/proc/self/status"),
        ) else {
            return false;
        };
        let ids = (
            super::parse_status_ids(&target, "Uid:"),
            super::parse_status_ids(&target, "Gid:"),
            super::parse_status_ids(&own, "Uid:"),
            super::parse_status_ids(&own, "Gid:"),
        );
        if let (Some(uids), Some(gids), Some(own_uids), Some(own_gids)) = ids {
            if !super::ids_admit_reader(uids, gids, own_uids[3], own_gids[3]) {
                return true;
            }
        }
        match (
            super::parse_status_caps(&target, "CapPrm:"),
            super::parse_status_caps(&own, "CapEff:"),
        ) {
            (Some(target_permitted), Some(own_effective)) => {
                super::outranks_reader(target_permitted, own_effective)
            }
            _ => false,
        }
    }

    /// Whether the kernel keeps `pid`'s memory and working directory from its
    /// own user because `pid` is not dumpable: it changed credentials without
    /// exec'ing (PAM's `(sd-pam)`, forked by systemd as root and dropped to
    /// the user), it marked itself so (`ssh-agent`, `gpg-agent`,
    /// `prctl(PR_SET_DUMPABLE, 0)`), or it runs a set-id program.
    ///
    /// The kernel says so in `/proc` itself: `task_dump_owner` gives such a
    /// process's files (`environ`, `status`, ...) to root while `/proc/<pid>`
    /// stays the user's. That is the case asked here: `/proc/<pid>` ours,
    /// `/proc/<pid>/environ` root's. A reader that is root learns nothing
    /// from it and never asks. A process in another user namespace has its
    /// files given to that namespace's root instead, which is not 0 here, so
    /// it is not explained by this and stays unproven.
    ///
    /// This is separate from [`withheld_by_kernel`]: a process whose ids are
    /// all the user's and that holds no capability the reader lacks is still
    /// withheld when it is not dumpable, which neither the id nor the
    /// capability rule sees.
    fn withheld_from_its_user(pid: i32) -> bool {
        use std::os::unix::fs::MetadataExt;
        let me = uid();
        if me == 0 {
            return false;
        }
        let (Ok(dir), Ok(environ)) = (
            std::fs::symlink_metadata(format!("/proc/{pid}")),
            std::fs::symlink_metadata(format!("/proc/{pid}/environ")),
        ) else {
            return false;
        };
        dir.uid() == me && environ.uid() == 0
    }

    fn read_identity(pid: i32, name: String, ours: bool) -> (Identity, bool) {
        if !ours {
            return (Identity::new(name, None, Vec::new(), None), true);
        }
        let exec = std::fs::read_link(format!("/proc/{pid}/exe"))
            .ok()
            .map(|p| p.to_string_lossy().into_owned());
        let cmdline = read_bounded(&format!("/proc/{pid}/cmdline"), 1 << 20);
        let complete = cmdline.is_ok();
        let argv: Vec<String> = cmdline
            .map(|raw| {
                raw.split(|b| *b == 0)
                    .filter(|s| !s.is_empty())
                    .map(|s| String::from_utf8_lossy(s).into_owned())
                    .collect()
            })
            .unwrap_or_default();
        let launch = read_bounded(&format!("/proc/{pid}/environ"), 1 << 20)
            .ok()
            .and_then(|raw| {
                LaunchKey::from_env(
                    raw.split(|b| *b == 0)
                        .filter_map(|s| std::str::from_utf8(s).ok())
                        .collect::<Vec<_>>(),
                )
            });
        // `/proc/<pid>/exe` is the resolved binary; the exec spelling a
        // symlink would keep is argv[0] when it is a path.
        let exec = match (&exec, argv.first()) {
            (_, Some(first)) if first.starts_with('/') => Some(first.clone()),
            _ => exec,
        };
        (Identity::new(name, exec, argv, launch), complete)
    }

    fn facts(
        pid: i32,
        me: u32,
        ticks: u64,
        page: u64,
        ident: impl FnOnce(String, bool, u64) -> Arc<Identity>,
    ) -> Option<ProcFacts> {
        let st = stat(pid)?;
        if st.zombie {
            return None;
        }
        let uid = owner(pid)?;
        let start_us = boot_us().saturating_add(st.start_ticks.saturating_mul(1_000_000) / ticks);
        let ours = uid == me;
        let (footprint, written, cpu_ns) = if ours {
            (
                resident(pid, page),
                written(pid),
                Reading::Value(st.cpu_ticks.saturating_mul(1_000_000_000) / ticks),
            )
        } else {
            let not_ours = Reading::Unavailable(Why::Unreadable);
            (not_ours, not_ours, not_ours)
        };
        Some(ProcFacts {
            pid,
            ppid: st.ppid,
            uid,
            start_us,
            ident: ident(st.name, ours, start_us),
            footprint,
            written,
            cpu_ns,
        })
    }

    /// Every argument of `pid`, from `/proc/<pid>/cmdline`, the way the
    /// procps tools show them: an empty argument between two others stays.
    /// A process that is gone by the time it is read has no arguments left to
    /// match and is not a read that failed.
    /// [`argv_of`], bounded for a repository hint: at most
    /// `MAX_HINT_ARGS` arguments, each read as empty when over
    /// `MAX_HINT_ARG_BYTES`. Unlike [`argv_of`] a process that is gone is not
    /// an empty list: it is no evidence.
    fn hint_argv_of(pid: i32) -> Option<Vec<String>> {
        let raw = read_bounded(
            &format!("/proc/{pid}/cmdline"),
            (super::MAX_HINT_ARGS * super::MAX_HINT_ARG_BYTES) as u64,
        )
        .ok()?;
        Some(super::split_cmdline_within(
            &raw,
            Some((super::MAX_HINT_ARGS, super::MAX_HINT_ARG_BYTES)),
        ))
    }

    /// The arguments of one process for a caller that must tell "not this
    /// kind" from "could not tell" (the relief's tool-shell mark): a process
    /// that is gone has no arguments to read and is `None`, as on macOS. Not
    /// [`argv_of`], which answers a scan's gone process with an empty list: the
    /// relief read that as "not a tool shell" on Linux.
    ///
    /// An empty block is `None` as well. The kernel answers an empty
    /// `cmdline` for a process that has exited and not been reaped, and for
    /// one between its `exec` and the loader writing the new argument block
    /// (`posix_spawn` returns to the parent before that). Neither is a
    /// process started with no arguments, and the relief keeps what it reads
    /// here for the life of the process: a shell read in that window was kept
    /// as "not a tool shell".
    pub(crate) fn argv_sized(pid: i32) -> Option<Vec<String>> {
        let raw = read_bounded(&format!("/proc/{pid}/cmdline"), 1 << 20).ok()?;
        (!raw.is_empty()).then(|| super::split_cmdline(&raw))
    }

    pub(super) fn priority_facts(pid: i32) -> Option<super::PriorityFacts> {
        probe_one(pid).map(|f| super::PriorityFacts {
            start_us: f.start_us,
            uid: f.uid,
            memguard: f.ident.memguard,
        })
    }

    pub(crate) fn argv_of(pid: i32, _buf: &mut Vec<u8>) -> Option<Vec<String>> {
        match read_bounded(&format!("/proc/{pid}/cmdline"), 1 << 20) {
            Ok(raw) => Some(super::split_cmdline(&raw)),
            // Gone means the directory is gone too; a read that fails with the
            // process still listed is one that could not be made.
            Err(_) if !std::path::Path::new(&format!("/proc/{pid}")).exists() => Some(Vec::new()),
            Err(_) => None,
        }
    }

    pub(crate) fn probe_one(pid: i32) -> Option<ProcFacts> {
        facts(pid, uid(), clock_ticks(), page_size(), |name, ours, _| {
            Arc::new(read_identity(pid, name, ours).0)
        })
    }

    pub(super) fn pid_ppid_start(pid: i32) -> Option<(i32, u64)> {
        let st = stat(pid)?;
        let ticks = clock_ticks().max(1);
        let boot = boot_us();
        let start_us = boot.saturating_add(st.start_ticks.saturating_mul(1_000_000) / ticks);
        Some((st.ppid, start_us))
    }

    /// `(start_us, stopped)` of `pid`; an error says whether it ended or its
    /// state could not be read.
    pub(super) fn state(pid: i32) -> Result<(u64, bool), String> {
        let Some(st) = stat(pid) else {
            return Err(if std::path::Path::new(&format!("/proc/{pid}")).exists() {
                format!("the state of process {pid} could not be read")
            } else {
                "process is no longer running".into()
            });
        };
        if st.zombie {
            return Err("process is no longer running".into());
        }
        let start_us = boot_us()
            .saturating_add(st.start_ticks.saturating_mul(1_000_000) / clock_ticks().max(1));
        Ok((start_us, st.stopped))
    }

    pub(super) struct OsSource {
        pids: Vec<i32>,
        me: u32,
        ticks: u64,
        page: u64,
        cache: super::IdentityCache,
    }

    impl OsSource {
        pub(super) fn new() -> Self {
            Self {
                pids: Vec::with_capacity(4096),
                me: uid(),
                ticks: clock_ticks(),
                page: page_size(),
                cache: HashMap::with_capacity(4096),
            }
        }
    }

    impl ProcSource for OsSource {
        fn read(&mut self, out: &mut Vec<ProcFacts>) -> Result<(), String> {
            list_pids(&mut self.pids)?;
            out.clear();
            let (me, ticks, page) = (self.me, self.ticks, self.page);
            for &pid in &self.pids {
                let cache = &mut self.cache;
                let fact = facts(pid, me, ticks, page, |name, ours, start_us| {
                    super::cached_identity(cache, pid, start_us, &name, || {
                        read_identity(pid, name.clone(), ours)
                    })
                });
                if let Some(fact) = fact {
                    out.push(fact);
                }
            }
            if self.cache.len() > out.len() * 2 + 64 {
                let live: std::collections::HashSet<i32> = out.iter().map(|f| f.pid).collect();
                self.cache.retain(|pid, _| live.contains(pid));
            }
            Ok(())
        }

        fn cwd(&self, pid: i32) -> Option<PathBuf> {
            cwd(pid)
        }

        fn fd_path(&self, pid: i32, fd: i32) -> Reading<String> {
            fd_path(pid, fd)
        }

        fn me_uid(&self) -> u32 {
            self.me
        }

        fn creds(&self, pid: i32) -> Option<super::Creds> {
            let raw = read_bounded(&format!("/proc/{pid}/status"), 8192).ok()?;
            super::parse_status_uids(&String::from_utf8_lossy(&raw))
        }

        fn real_exe(&self, pid: i32) -> Option<String> {
            exe_path(pid)
        }

        fn reports_real_exe(&self) -> bool {
            true
        }

        fn hint_argv(&mut self, pid: i32) -> Option<Vec<String>> {
            hint_argv_of(pid)
        }

        fn pid_ppid_start(&self, pid: i32) -> Option<(i32, u64)> {
            pid_ppid_start(pid)
        }

        fn is_root(&self) -> bool {
            // SAFETY: `geteuid` has no preconditions and cannot fail.
            self.me == 0 || unsafe { libc::geteuid() } == 0
        }
    }

    fn exe_path(pid: i32) -> Option<String> {
        let path = std::fs::read_link(format!("/proc/{pid}/exe")).ok()?;
        let text = path.to_string_lossy();
        text.starts_with('/').then(|| text.into_owned())
    }

    /// What `pid` shows of itself to this user, for the directory-use check.
    /// `None` when it is gone. Anything of the user's that cannot be read is
    /// `None` in the row, never an empty list.
    pub(crate) fn read_use(pid: i32, _buf: &mut Vec<u8>) -> Option<super::ProcessUse> {
        let info = stat(pid)?;
        // A kernel thread has no user memory, arguments or environment, and
        // stands in no directory a person made: it uses nothing. Read as one
        // of the user's own (running as root) its unreadable environment made
        // every teardown refuse.
        if info.zombie || info.kernel_thread {
            return None;
        }
        let cwd = cwd(pid);
        if owner(pid)? != uid() {
            return Some(super::ProcessUse {
                pid,
                mine: false,
                cwd,
                ..Default::default()
            });
        }
        let split = |raw: Vec<u8>| -> Vec<String> {
            raw.split(|byte| *byte == 0)
                .filter(|item| !item.is_empty())
                .map(|item| String::from_utf8_lossy(item).into_owned())
                .collect()
        };
        let argv_read = read_bounded(&format!("/proc/{pid}/cmdline"), 1 << 20);
        let env_read = read_bounded(&format!("/proc/{pid}/environ"), 1 << 20);
        let failed: Vec<String> = [("cmdline", &argv_read), ("environ", &env_read)]
            .into_iter()
            .filter_map(|(what, read)| {
                read.as_ref()
                    .err()
                    .map(|e| format!("{what} {}", errno_name(e)))
            })
            .chain(cwd.is_none().then(|| "cwd".to_string()))
            .collect();
        let argv = argv_read.ok().map(split);
        let env = env_read.ok().map(split);
        // A process that exited while it was read holds nothing to read.
        if (argv.is_none() || env.is_none()) && stat(pid).is_none_or(|now| now.zombie) {
            return None;
        }
        // On the user's own uid, a read the kernel refused because the process
        // is not wholly the user's (it kept root as its saved or real id, or
        // runs with another group), holds capabilities this one lacks (a
        // helper given file capabilities, an agent a supervisor started
        // privileged), or is not dumpable so the kernel has given its /proc
        // files to root (`(sd-pam)` after PAM drops it to the user,
        // `ssh-agent`, a set-id program) is not a failure to look: the process
        // cannot be inspected without privilege, as another user's cannot, and
        // is counted as one. A refusal with no such cause stays unproven.
        let refused = argv.is_none() || env.is_none() || cwd.is_none();
        let mine = !(refused && (withheld_by_kernel(pid) || withheld_from_its_user(pid)));
        let detail = refused.then(|| {
            let mut note = format!("{pid} {}: {}", info.name, failed.join(", "));
            // An unexplained refusal names the process's credentials, so the
            // next reader of the kept reason can see what the kernel compared.
            if mine {
                if let Some(ids) = credentials_note(pid) {
                    note.push_str(&format!(" ({ids})"));
                }
            }
            note
        });
        Some(super::ProcessUse {
            pid,
            mine,
            cwd,
            exe: exe_path(pid),
            argv,
            env,
            detail,
        })
    }

    /// The exec spelling, arguments and launch environment. `argv[0]` wins
    /// when it is a path, because `/proc/<pid>/exe` has already resolved a
    /// symlink. `None` when the argument list itself could not be read.
    fn procargs(pid: i32) -> Option<(String, Vec<String>, Option<LaunchKey>)> {
        let raw = read_bounded(&format!("/proc/{pid}/cmdline"), 1 << 20).ok()?;
        let argv: Vec<String> = raw
            .split(|byte| *byte == 0)
            .filter(|item| !item.is_empty())
            .map(|item| String::from_utf8_lossy(item).into_owned())
            .collect();
        let resolved = exe_path(pid);
        let exec = match argv.first() {
            Some(first) if first.starts_with('/') => first.clone(),
            _ => resolved?,
        };
        let launch = read_bounded(&format!("/proc/{pid}/environ"), 1 << 20)
            .ok()
            .and_then(|raw| {
                LaunchKey::from_env(
                    raw.split(|byte| *byte == 0)
                        .filter_map(|item| std::str::from_utf8(item).ok()),
                )
            });
        Some((exec, argv, launch))
    }

    pub(super) struct AncestorCtx {
        me: u32,
        ticks: u64,
        boot: u64,
    }

    impl AncestorCtx {
        pub(super) fn new() -> Self {
            Self {
                me: uid(),
                ticks: clock_ticks().max(1),
                boot: boot_us(),
            }
        }
    }

    pub(super) fn ancestor_step(
        pid: i32,
        ctx: &mut AncestorCtx,
    ) -> Option<(super::ProcLink, Option<(super::AgentKind, bool)>)> {
        let info = stat(pid)?;
        let start_us = ctx
            .boot
            .saturating_add(info.start_ticks.saturating_mul(1_000_000) / ctx.ticks);
        let link = super::ProcLink {
            ppid: info.ppid,
            start_us,
        };
        if info.zombie || owner(pid) != Some(ctx.me) {
            return Some((link, None));
        }
        let Some(probe) = super::session_probe(&info.name, || exe_path(pid)) else {
            return Some((link, None));
        };
        let args = procargs(pid);
        let classified =
            super::session_row(pid, info.ppid, start_us, probe, args, || exe_path(pid))
                .map(|row| (row.kind, row.ide_hosted));
        Some((link, classified))
    }

    /// Classified agent processes only. `Err` when the pid list itself could
    /// not be read — never an empty list standing in for that failure.
    #[allow(dead_code)]
    pub(super) fn read_session_rows() -> Result<super::SessionTable, String> {
        let mut pids = Vec::new();
        list_pids(&mut pids)?;
        let me = uid();
        let ticks = clock_ticks();
        let boot = boot_us();
        let mut rows = Vec::new();
        let mut links = std::collections::HashMap::with_capacity(pids.len());
        for pid in pids {
            if pid <= 0 {
                continue;
            }
            let Some(info) = stat(pid) else {
                continue;
            };
            let start_us = boot.saturating_add(info.start_ticks.saturating_mul(1_000_000) / ticks);
            // Every process, whoever owns it: a session's ancestor chain runs
            // through shells and runtimes that are not candidates.
            links.insert(
                pid,
                super::ProcLink {
                    ppid: info.ppid,
                    start_us,
                },
            );
            if info.zombie {
                continue;
            }
            let Some(owner_uid) = owner(pid) else {
                continue;
            };
            if owner_uid != me {
                continue;
            }
            let Some(probe) = super::session_probe(&info.name, || exe_path(pid)) else {
                continue;
            };
            let args = procargs(pid);
            if let Some(row) =
                super::session_row(pid, info.ppid, start_us, probe, args, || exe_path(pid))
            {
                rows.push(row);
            }
        }
        let exclude_pid = i32::try_from(std::process::id()).ok().filter(|&p| p > 0);
        let (cwds, workspace_roots) =
            super::session_cwds_and_roots(&rows, &links, exclude_pid, &cwd, &mut |pid| {
                hint_argv_of(pid)
            });
        Ok(super::SessionTable {
            rows,
            links,
            cwds,
            workspace_roots,
        })
    }
}

/// The Windows reader: processes from a Toolhelp snapshot, and the working
/// directory, command line and environment of a process from its PEB
/// ([`winproc`] documents the layout and where it was checked).
///
/// Who owns a process is its token's user SID against this process's. Where
/// that cannot be read the process is neither this user's nor another's
/// ([`Owner::Unknown`]), and what follows from that is the same as on macOS
/// (`UNKNOWN_OWNER`): the listing counts it with the other users', and the
/// directory-use check never takes it for one that uses nothing.
///
/// A process that refuses even a limited query outranks this one (a protected
/// or another user's, or `System`). That is an access-control refusal with a
/// known cause, as Linux's `withheld_by_kernel` is: it is counted, not
/// unproven. So is one that opens for a limited query but refuses memory reads
/// because it is a protected process (PP/PPL, such as Defender's
/// `DefenderSessionHelper` running as the user): the protection level
/// explains the refusal. A process that opened but whose parameter block could
/// not then be read (a block that is not normalised, a read that failed while
/// it is still running) is the user's own and unexplained, which leaves it
/// unproven. A 32-bit (WoW64) process is not among them: its parameters are
/// read through its 32-bit PEB (`winproc::Remote`).
#[cfg(all(windows, target_pointer_width = "64"))]
mod os {
    use super::{
        Identity, LaunchKey, ProcFacts, ProcLink, ProcSource, MAX_HINT_ARGS, MAX_HINT_ARG_BYTES,
        MAX_SCANNED_PROCESSES,
    };
    use crate::sysload::sensor::{Reading, Why};
    use crate::sysload::winproc::{self, sys, sys::Owner};
    use std::collections::HashMap;
    use std::path::PathBuf;
    use std::sync::Arc;

    pub(super) const SUPPORTED: bool = true;

    /// What [`ProcFacts::uid`] says on Windows, where there is no uid. Only
    /// equality with [`ProcSource::me_uid`] means anything; none is `0` (which
    /// would make the sender "root") or `u32::MAX` (which `still_orphaned`
    /// reads as this user off Unix).
    const UID_ME: u32 = 1;
    const UID_OTHER: u32 = 2;
    const UID_UNKNOWN: u32 = 3;

    /// What one look at a process found.
    enum Look {
        /// No process holds the pid, or it has exited.
        Gone,
        /// Not even a limited query is allowed: it outranks this process.
        Refused,
        /// Opened for neither reason; the error is the OS's.
        Failed(String),
        Live(Live),
    }

    struct Live {
        handle: sys::Handle,
        /// The handle can read the process's memory.
        readable: bool,
        owner: Owner,
        /// Microseconds since the Unix epoch; 0 when the OS would not say.
        start_us: u64,
        cpu_ns: u64,
    }

    fn look(pid: i32) -> Look {
        let Ok(id) = u32::try_from(pid) else {
            return Look::Gone;
        };
        let (handle, readable) = match sys::open(id, sys::QUERY_LIMITED | sys::VM_READ) {
            Ok(handle) => (handle, true),
            Err(sys::OpenFail::Gone) => return Look::Gone,
            Err(sys::OpenFail::Denied(_)) => match sys::open(id, sys::QUERY_LIMITED) {
                Ok(handle) => (handle, false),
                Err(sys::OpenFail::Gone) => return Look::Gone,
                Err(sys::OpenFail::Denied(_)) => return Look::Refused,
                Err(sys::OpenFail::Other(why)) => return Look::Failed(why),
            },
            Err(sys::OpenFail::Other(why)) => return Look::Failed(why),
        };
        let (start_us, cpu_ns) = match sys::times(&handle) {
            Ok(times) if times.exited => return Look::Gone,
            Ok(times) => (
                u64::try_from(winproc::unix_nanos(times.creation_ticks) / 1_000).unwrap_or(0),
                times.cpu_ticks.saturating_mul(100),
            ),
            Err(_) => (0, 0),
        };
        let owner = sys::owner_of(&handle);
        Look::Live(Live {
            handle,
            readable,
            owner,
            start_us,
            cpu_ns,
        })
    }

    /// Cap each process list at what the other readers do.
    fn snapshot() -> Result<Vec<sys::ProcEntry>, String> {
        sys::snapshot(MAX_SCANNED_PROCESSES)
    }

    fn pid_of(entry: &sys::ProcEntry) -> Option<i32> {
        i32::try_from(entry.pid).ok().filter(|pid| *pid > 0)
    }

    /// The name the classifiers compare: the image's file name without `.exe`.
    fn stem(name: &str) -> String {
        winproc::exe_stem(name).to_string()
    }

    /// A path in the repository's text spelling (`canonicalize_plain`: true
    /// case, no `\\?\` prefix) when it still exists, else as the loader has
    /// it. Callers compare it with canonical directories, so `C:\Work`,
    /// `c:\work` and `\\?\C:\Work` meet; `dir_spellings` and `working_in`
    /// hold both forms of the other side.
    fn canonical(path: PathBuf) -> PathBuf {
        crate::engine::process::canonicalize_plain(&path).unwrap_or(path)
    }

    pub(crate) fn list_pids(pids: &mut Vec<i32>) -> Result<(), String> {
        pids.clear();
        pids.extend(snapshot()?.iter().filter_map(pid_of));
        Ok(())
    }

    /// The parameter block of `pid`, when a handle to it can be had and read.
    fn remote_of<T>(
        pid: i32,
        read: impl FnOnce(&sys::Remote<'_>) -> Result<T, String>,
    ) -> Option<T> {
        let id = u32::try_from(pid).ok()?;
        let handle = sys::open(id, sys::QUERY_LIMITED | sys::VM_READ).ok()?;
        read(&sys::Remote::of(&handle).ok()?).ok()
    }

    pub(crate) fn cwd(pid: i32) -> Option<PathBuf> {
        remote_of(pid, |remote| remote.cwd()).map(canonical)
    }

    pub(crate) fn argv_of(pid: i32, _buf: &mut Vec<u8>) -> Option<Vec<String>> {
        remote_of(pid, |remote| remote.argv())
    }

    /// The arguments of `pid`, `None` when they cannot be read. The PEB read
    /// sizes itself, so this is [`argv_of`] with no caller buffer.
    pub(crate) fn argv_sized(pid: i32) -> Option<Vec<String>> {
        argv_of(pid, &mut Vec::new())
    }

    /// The environment of `pid` as `NAME=value` strings, read from its PEB;
    /// `None` when it cannot be read.
    pub(crate) fn environment(pid: i32) -> Option<Vec<String>> {
        remote_of(pid, |remote| remote.env())
    }

    /// What the priority checks need of `pid`: its start and whose it is.
    /// Windows has no background throttle here (`set_background_throttle`
    /// refuses it as unsupported, `is_background` answers `None`); this lets
    /// that refusal say so instead of reading as a process that has gone.
    /// `None` when the process is gone or cannot be looked at.
    pub(super) fn priority_facts(pid: i32) -> Option<super::PriorityFacts> {
        let Look::Live(live) = look(pid) else {
            return None;
        };
        Some(super::PriorityFacts {
            start_us: live.start_us,
            // `set_background_throttle` reads `u32::MAX` as this user off Unix.
            uid: if live.owner == Owner::Ours {
                u32::MAX
            } else {
                UID_OTHER
            },
            memguard: false,
        })
    }

    /// Whether `pid` is stopped by a signal: Windows has no such state, and
    /// an unreadable state must never pass for a running one.
    pub(super) fn state(_pid: i32) -> Result<(u64, bool), String> {
        Err("process state is not readable on this platform".into())
    }

    /// [`argv_of`], bounded for a repository hint: at most `MAX_HINT_ARGS`
    /// arguments, each read as empty when over `MAX_HINT_ARG_BYTES`.
    fn hint_argv_of(pid: i32) -> Option<Vec<String>> {
        let argv = argv_of(pid, &mut Vec::new())?;
        Some(
            argv.into_iter()
                .take(MAX_HINT_ARGS)
                .map(|arg| {
                    if arg.len() > MAX_HINT_ARG_BYTES {
                        String::new()
                    } else {
                        arg
                    }
                })
                .collect(),
        )
    }

    /// The image `pid` runs, as the kernel names it.
    fn exe_path(pid: i32) -> Option<String> {
        let handle = sys::open(u32::try_from(pid).ok()?, sys::QUERY_LIMITED).ok()?;
        sys::image_path(&handle)
    }

    fn launch_key(env: &[String]) -> Option<LaunchKey> {
        LaunchKey::from_env(env.iter().map(String::as_str))
    }

    /// What does not change for the life of a process, for one of this
    /// user's: the image path, command line and launch environment.
    fn read_identity(live: &Live, name: String) -> (Identity, bool) {
        let exec = sys::image_path(&live.handle);
        let (argv, launch, complete) = if live.readable {
            match sys::Remote::of(&live.handle) {
                Ok(remote) => {
                    let launch = remote.env().ok().and_then(|env| launch_key(&env));
                    match remote.argv() {
                        Ok(argv) => (argv, launch, true),
                        Err(_) => (Vec::new(), launch, false),
                    }
                }
                Err(_) => (Vec::new(), None, false),
            }
        } else {
            (Vec::new(), None, false)
        };
        (Identity::new(name, exec, argv, launch), complete)
    }

    fn facts(
        pid: i32,
        ppid: i32,
        name: &str,
        ident: impl FnOnce(&Live, String) -> Arc<Identity>,
    ) -> Option<ProcFacts> {
        let name = stem(name);
        let unreadable = Reading::Unavailable(Why::Unreadable);
        let live = match look(pid) {
            Look::Gone => return None,
            Look::Refused | Look::Failed(_) => {
                return Some(ProcFacts {
                    pid,
                    ppid,
                    uid: UID_UNKNOWN,
                    start_us: 0,
                    ident: Arc::new(Identity::new(name, None, Vec::new(), None)),
                    footprint: unreadable,
                    written: unreadable,
                    cpu_ns: unreadable,
                });
            }
            Look::Live(live) => live,
        };
        let ours = live.owner == Owner::Ours;
        let uid = match live.owner {
            Owner::Ours => UID_ME,
            Owner::Other => UID_OTHER,
            Owner::Unknown => UID_UNKNOWN,
        };
        // Memory and write counters are not measured here, which is not the
        // same as zero.
        let not_measured = Reading::Unavailable(Why::Unsupported);
        Some(ProcFacts {
            pid,
            ppid,
            uid,
            start_us: live.start_us,
            footprint: if ours { not_measured } else { unreadable },
            written: if ours { not_measured } else { unreadable },
            cpu_ns: if ours {
                Reading::Value(live.cpu_ns)
            } else {
                unreadable
            },
            ident: if ours {
                ident(&live, name)
            } else {
                Arc::new(Identity::new(name, None, Vec::new(), None))
            },
        })
    }

    pub(crate) fn probe_one(pid: i32) -> Option<ProcFacts> {
        let entry = snapshot()
            .ok()?
            .into_iter()
            .find(|entry| pid_of(entry) == Some(pid))?;
        facts(
            pid,
            i32::try_from(entry.parent).unwrap_or(0),
            &entry.name,
            |live, name| Arc::new(read_identity(live, name).0),
        )
    }

    /// The parent and start time of `pid`. The start comes from the reader
    /// `process_birth` records through, so it is the number a recorded
    /// `proc_start_ns` is compared with.
    pub(super) fn pid_ppid_start(pid: i32) -> Option<(i32, u64)> {
        let id = u32::try_from(pid).ok()?;
        let parent = snapshot()
            .ok()?
            .into_iter()
            .find(|entry| entry.pid == id)?
            .parent;
        let start_us = crate::workbench::process_birth::started_unix_nanos(id)? / 1_000;
        Some((i32::try_from(parent).unwrap_or(0), start_us))
    }

    /// What `pid` shows of itself to this user, for the directory-use check.
    /// `None` when it is gone.
    ///
    /// The rule, as on Linux: a refusal the access-control system explains is
    /// another user's or a more privileged process (`mine: false`, counted);
    /// one it does not explain is the user's own process whose directory,
    /// arguments or environment are unknown (`mine: true` with `None`), which
    /// can never be taken for one that uses nothing.
    pub(crate) fn read_use(pid: i32, _buf: &mut Vec<u8>) -> Option<super::ProcessUse> {
        if pid <= 0 {
            return None;
        }
        let elsewhere = || super::ProcessUse {
            pid,
            mine: false,
            ..Default::default()
        };
        let live = match look(pid) {
            Look::Gone => return None,
            // Not even a limited query: outranks this process.
            Look::Refused => return Some(elsewhere()),
            Look::Failed(why) => {
                return Some(super::ProcessUse {
                    pid,
                    mine: true,
                    detail: Some(format!("{pid}: {why}")),
                    ..Default::default()
                });
            }
            Look::Live(live) => live,
        };
        match live.owner {
            Owner::Other => return Some(elsewhere()),
            // A token it will not show and memory it will not let be read: it
            // outranks this process, as `Refused` does.
            Owner::Unknown if !live.readable => return Some(elsewhere()),
            Owner::Ours | Owner::Unknown => {}
        }
        // Memory closed to it because the process is protected (PP/PPL:
        // Defender's DefenderSessionHelper runs as the user and refuses
        // PROCESS_VM_READ). That refusal is the access-control system's own,
        // explained by the protection level: counted, as `Refused` is, not
        // the user's unexplained unknown. An unanswered level stays unproven.
        if !live.readable && sys::is_protected(&live.handle) == Some(true) {
            return Some(elsewhere());
        }
        let exe = sys::image_path(&live.handle).map(|path| {
            canonical(PathBuf::from(path))
                .to_string_lossy()
                .into_owned()
        });
        let name = exe
            .as_deref()
            .and_then(|path| std::path::Path::new(path).file_name())
            .and_then(|name| name.to_str())
            .map(stem)
            .unwrap_or_default();
        let remote = if live.readable {
            sys::Remote::of(&live.handle)
        } else {
            Err("the process does not allow its memory to be read".to_string())
        };
        let (cwd, argv, env) = match &remote {
            Ok(remote) => (remote.cwd(), remote.argv(), remote.env()),
            Err(why) => (Err(why.clone()), Err(why.clone()), Err(why.clone())),
        };
        let failed: Vec<String> = [
            ("cwd", cwd.as_ref().err()),
            ("cmdline", argv.as_ref().err()),
            ("environ", env.as_ref().err()),
        ]
        .into_iter()
        .filter_map(|(what, why)| why.map(|why| format!("{what} ({why})")))
        .collect();
        // It exited while it was read: nothing left to read, nothing held.
        if !failed.is_empty() && sys::times(&live.handle).map_or(true, |t| t.exited) {
            return None;
        }
        Some(super::ProcessUse {
            pid,
            mine: true,
            cwd: cwd.ok().map(canonical),
            exe,
            argv: argv.ok(),
            env: env.ok(),
            detail: (!failed.is_empty()).then(|| format!("{pid} {name}: {}", failed.join(", "))),
        })
    }

    pub(super) struct OsSource {
        cache: super::IdentityCache,
    }

    impl OsSource {
        pub(super) fn new() -> Self {
            Self {
                cache: HashMap::with_capacity(512),
            }
        }
    }

    impl ProcSource for OsSource {
        fn read(&mut self, out: &mut Vec<ProcFacts>) -> Result<(), String> {
            let entries = snapshot()?;
            out.clear();
            for entry in &entries {
                let Some(pid) = pid_of(entry) else {
                    continue;
                };
                let cache = &mut self.cache;
                let fact = facts(
                    pid,
                    i32::try_from(entry.parent).unwrap_or(0),
                    &entry.name,
                    |live, name| {
                        super::cached_identity(cache, pid, live.start_us, &name, || {
                            read_identity(live, name.clone())
                        })
                    },
                );
                if let Some(fact) = fact {
                    out.push(fact);
                }
            }
            if self.cache.len() > out.len() * 2 + 64 {
                let live: std::collections::HashSet<i32> = out.iter().map(|f| f.pid).collect();
                self.cache.retain(|pid, _| live.contains(pid));
            }
            Ok(())
        }

        fn cwd(&self, pid: i32) -> Option<PathBuf> {
            cwd(pid)
        }

        fn fd_path(&self, _pid: i32, _fd: i32) -> Reading<String> {
            Reading::Unavailable(Why::Unsupported)
        }

        fn me_uid(&self) -> u32 {
            UID_ME
        }

        fn hint_argv(&mut self, pid: i32) -> Option<Vec<String>> {
            hint_argv_of(pid)
        }

        fn pid_ppid_start(&self, pid: i32) -> Option<(i32, u64)> {
            pid_ppid_start(pid)
        }

        fn is_root(&self) -> bool {
            // An elevated process still reads no more of another user's than
            // `look` lets it: there is no root.
            false
        }
    }

    /// The exec path, arguments and launch environment of `pid`. `None` when
    /// its arguments cannot be read, so the image path decides instead.
    fn procargs(live: &Live) -> Option<(String, Vec<String>, Option<LaunchKey>)> {
        if !live.readable {
            return None;
        }
        let remote = sys::Remote::of(&live.handle).ok()?;
        let argv = remote.argv().ok()?;
        let exec = sys::image_path(&live.handle).or_else(|| argv.first().cloned())?;
        let launch = remote.env().ok().and_then(|env| launch_key(&env));
        Some((exec, argv, launch))
    }

    pub(super) struct AncestorCtx {
        by_pid: HashMap<i32, (i32, String)>,
    }

    impl AncestorCtx {
        pub(super) fn new() -> Self {
            let mut by_pid = HashMap::new();
            if let Ok(entries) = snapshot() {
                for entry in entries {
                    if let Some(pid) = pid_of(&entry) {
                        let ppid = i32::try_from(entry.parent).unwrap_or(0);
                        by_pid.insert(pid, (ppid, entry.name));
                    }
                }
            }
            Self { by_pid }
        }
    }

    pub(super) fn ancestor_step(
        pid: i32,
        ctx: &mut AncestorCtx,
    ) -> Option<(super::ProcLink, Option<(super::AgentKind, bool)>)> {
        let (ppid, raw_name) = ctx.by_pid.get(&pid)?.clone();
        let live = match look(pid) {
            Look::Gone => return None,
            Look::Refused | Look::Failed(_) => {
                return Some((ProcLink { ppid, start_us: 0 }, None));
            }
            Look::Live(live) => live,
        };
        let link = ProcLink {
            ppid,
            start_us: live.start_us,
        };
        if live.owner == Owner::Other {
            return Some((link, None));
        }
        let name = stem(&raw_name);
        let Some(probe) = super::session_probe(&name, || exe_path(pid)) else {
            return Some((link, None));
        };
        let args = procargs(&live);
        let classified =
            super::session_row(pid, ppid, live.start_us, probe, args, || exe_path(pid))
                .map(|row| (row.kind, row.ide_hosted));
        Some((link, classified))
    }

    /// Classified agent processes only. `Err` when the process table itself
    /// could not be read: never an empty list standing in for that failure.
    #[allow(dead_code)]
    pub(super) fn read_session_rows() -> Result<super::SessionTable, String> {
        let entries = snapshot()?;
        let mut rows = Vec::new();
        let mut links = HashMap::with_capacity(entries.len());
        for entry in &entries {
            let Some(pid) = pid_of(entry) else {
                continue;
            };
            let ppid = i32::try_from(entry.parent).unwrap_or(0);
            let live = match look(pid) {
                Look::Gone => continue,
                // Listed, but nothing of it can be read: its parent is the
                // snapshot's claim and its start is "the OS would not say".
                Look::Refused | Look::Failed(_) => {
                    links.insert(pid, ProcLink { ppid, start_us: 0 });
                    continue;
                }
                Look::Live(live) => live,
            };
            // Every process, whoever owns it: a session's ancestor chain runs
            // through shells and runtimes that are not candidates.
            links.insert(
                pid,
                ProcLink {
                    ppid,
                    start_us: live.start_us,
                },
            );
            // Another user's process is not this user's session. One whose
            // owner could not be read might be, so it stays a candidate.
            if live.owner == Owner::Other {
                continue;
            }
            let name = stem(&entry.name);
            let Some(probe) = super::session_probe(&name, || exe_path(pid)) else {
                continue;
            };
            let args = procargs(&live);
            if let Some(row) =
                super::session_row(pid, ppid, live.start_us, probe, args, || exe_path(pid))
            {
                rows.push(row);
            }
        }
        let exclude_pid = i32::try_from(std::process::id()).ok().filter(|&p| p > 0);
        let (cwds, workspace_roots) =
            super::session_cwds_and_roots(&rows, &links, exclude_pid, &cwd, &mut hint_argv_of);
        Ok(super::SessionTable {
            rows,
            links,
            cwds,
            workspace_roots,
        })
    }
}

#[cfg(not(any(
    target_os = "macos",
    target_os = "linux",
    all(windows, target_pointer_width = "64")
)))]
mod os {
    use super::{ProcFacts, ProcSource};
    use crate::sysload::sensor::{Reading, Why};
    use std::path::PathBuf;

    pub(super) const SUPPORTED: bool = false;

    pub(crate) fn list_pids(_pids: &mut Vec<i32>) -> Result<(), String> {
        Err("listing processes is not supported on this platform".into())
    }

    pub(crate) fn cwd(_pid: i32) -> Option<PathBuf> {
        None
    }

    pub(crate) fn environment(_pid: i32) -> Option<Vec<String>> {
        None
    }

    pub(crate) fn argv_of(_pid: i32, _buf: &mut Vec<u8>) -> Option<Vec<String>> {
        None
    }

    pub(crate) fn argv_sized(_pid: i32) -> Option<Vec<String>> {
        None
    }

    pub(super) fn priority_facts(_pid: i32) -> Option<super::PriorityFacts> {
        None
    }

    pub(crate) fn probe_one(_pid: i32) -> Option<ProcFacts> {
        None
    }

    pub(super) fn pid_ppid_start(_pid: i32) -> Option<(i32, u64)> {
        None
    }

    pub(super) fn state(_pid: i32) -> Result<(u64, bool), String> {
        Err("process state is not readable on this platform".into())
    }

    pub(crate) fn read_use(_pid: i32, _buf: &mut Vec<u8>) -> Option<super::ProcessUse> {
        None
    }

    pub(super) struct OsSource;

    impl OsSource {
        pub(super) fn new() -> Self {
            Self
        }
    }

    impl ProcSource for OsSource {
        fn read(&mut self, _out: &mut Vec<ProcFacts>) -> Result<(), String> {
            Err("this platform has no process scan".into())
        }

        fn cwd(&self, _pid: i32) -> Option<PathBuf> {
            None
        }

        fn fd_path(&self, _pid: i32, _fd: i32) -> Reading<String> {
            Reading::Unavailable(Why::Unsupported)
        }

        fn me_uid(&self) -> u32 {
            0
        }
    }

    pub(super) struct AncestorCtx;

    impl AncestorCtx {
        pub(super) fn new() -> Self {
            Self
        }
    }

    pub(super) fn ancestor_step(
        _pid: i32,
        _ctx: &mut AncestorCtx,
    ) -> Option<(super::ProcLink, Option<(super::AgentKind, bool)>)> {
        None
    }

    #[allow(dead_code)]
    pub(super) fn read_session_rows() -> Result<super::SessionTable, String> {
        Err("this platform has no process scan".into())
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::sync::Mutex;

    pub(crate) const ME: u32 = 501;

    /// A child that has exited and not been reaped still has a `/proc` entry,
    /// and its `cmdline` reads empty. That is "could not tell", not a process
    /// started with no arguments: the relief keeps the answer for the life of
    /// the process, and kept "not a tool shell" for a shell it read while the
    /// kernel had no argument block to show.
    #[cfg(target_os = "linux")]
    #[test]
    fn the_arguments_of_an_exited_unreaped_child_are_unreadable_not_empty() {
        use crate::procguard::LockedSpawn;
        let mut child = std::process::Command::new("/bin/sh")
            .args(["-c", "exit 0"])
            .spawn_locked()
            .expect("/bin/sh");
        let pid = i32::try_from(child.id()).expect("pid fits in i32");
        let stat = || std::fs::read_to_string(format!("/proc/{pid}/stat")).unwrap_or_default();
        // The state is the field after the parenthesised name.
        let exited = || {
            stat()
                .rsplit_once(") ")
                .is_some_and(|(_, rest)| rest.starts_with('Z'))
        };
        let seen = crate::test_support::wait_until(std::time::Duration::from_secs(10), exited);
        let argv = argv_of_pid(pid);
        let last = stat();
        let _ = child.wait();
        assert!(seen, "the child never showed as exited: {last:?}");
        assert_eq!(argv, None);
    }

    /// `is_agent_process` judges a parent by its executable, so on Linux the
    /// path has to come back from `/proc/<pid>/exe`, and a pid that names no
    /// process has to come back as `None`, never as a path.
    #[cfg(target_os = "linux")]
    #[test]
    fn exec_path_of_reads_this_process_executable_on_linux() {
        let me = i32::try_from(std::process::id()).expect("pid fits in i32");
        let expected = std::fs::canonicalize(std::env::current_exe().expect("current exe"))
            .expect("canonical current exe");
        let got = exec_path_of(me).expect("this process's own executable path");
        assert_eq!(std::path::Path::new(&got), expected.as_path());
        assert_eq!(exec_path_of(0), None);
        assert_eq!(exec_path_of(-1), None);
        assert_eq!(exec_path_of(i32::MAX), None);
    }

    fn spinning_orphan() -> Orphan {
        Orphan {
            pid: 4242,
            start_us: 7,
            name: "node".into(),
            exec: None,
            cwd: "/r/app".into(),
            checkout: "/r/app".into(),
            age_s: 1_800,
            cpu_ratio: 0.9,
            footprint: Reading::default(),
        }
    }

    /// The Terminate button is DOM; the native Yes is the boundary. A
    /// declined dialog signals nothing, and the dialog names the process.
    #[test]
    fn a_declined_confirmation_signals_nothing() {
        let shown = std::cell::RefCell::new(String::new());
        let signalled = std::cell::Cell::new(false);
        let refused = terminate_confirmed(
            || Ok(spinning_orphan()),
            &|_, body| {
                *shown.borrow_mut() = body.to_owned();
                false
            },
            || {
                signalled.set(true);
                Ok(())
            },
        )
        .expect_err("declined");
        assert!(refused.contains("not confirmed"), "{refused}");
        assert!(!signalled.get(), "a declined dialog sent a signal");
        assert!(
            shown.borrow().contains("4242") && shown.borrow().contains("node"),
            "{}",
            shown.borrow()
        );
    }

    /// The dialog can stay open for minutes; a process that stopped being an
    /// orphan meanwhile is refused after the Yes, not signalled on it.
    #[test]
    fn a_process_that_changed_while_the_dialog_was_open_is_not_signalled() {
        let checks = std::cell::Cell::new(0u32);
        let signalled = std::cell::Cell::new(false);
        let refused = terminate_confirmed(
            || {
                checks.set(checks.get() + 1);
                if checks.get() == 1 {
                    Ok(spinning_orphan())
                } else {
                    Err("the process has a parent again; it is no longer orphaned".into())
                }
            },
            &|_, _| true,
            || {
                signalled.set(true);
                Ok(())
            },
        )
        .expect_err("changed");
        assert!(refused.contains("parent again"), "{refused}");
        assert_eq!(checks.get(), 2, "re-checked after the dialog");
        assert!(!signalled.get());
    }

    #[test]
    fn a_confirmed_orphan_is_signalled_once() {
        let signals = std::cell::Cell::new(0u32);
        let sent = terminate_confirmed(
            || Ok(spinning_orphan()),
            &|_, _| true,
            || {
                signals.set(signals.get() + 1);
                Ok(())
            },
        )
        .expect("confirmed");
        assert_eq!(signals.get(), 1);
        assert!(sent.contains("4242") && sent.contains("30 min"), "{sent}");
    }

    /// The signal re-reads the start time itself: a pid that now belongs to a
    /// different process than the one the person was shown is never signalled,
    /// even when the checks before it passed. The stand-in for the reused pid is
    /// a live process asked about under a start time it does not have.
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    #[test]
    fn the_signal_itself_refuses_a_pid_whose_start_time_moved() {
        use crate::procguard::LockedSpawn;
        let mut child = std::process::Command::new("sleep")
            .arg("30")
            .stdin(std::process::Stdio::null())
            .spawn_locked()
            .expect("spawn");
        let pid = i32::try_from(child.id()).unwrap();
        let start = (0..100)
            .find_map(|_| {
                std::thread::sleep(std::time::Duration::from_millis(10));
                probe_one(pid).map(|f| f.start_us)
            })
            .expect("the fixture is visible to the scan");
        let refused = signal_term(pid, start + 1).expect_err("a moved start time");
        assert!(refused.contains("different process"), "{refused}");
        assert!(
            child.try_wait().unwrap().is_none(),
            "a pid whose start time moved was signalled"
        );
        for id in [0, 1, -1, i32::MIN] {
            assert!(signal_term(id, start).is_err(), "pid {id}");
        }
        signal_term(pid, start).expect("the process the start time names");
        let status = child.wait().unwrap();
        assert_eq!(
            std::os::unix::process::ExitStatusExt::signal(&status),
            Some(libc::SIGTERM)
        );
    }

    fn table_row(pid: i32, cwd: &str, exe: &str, argv: &[&str], env: &[&str]) -> ProcessUse {
        ProcessUse {
            pid,
            mine: true,
            cwd: Some(PathBuf::from(cwd)),
            exe: Some(exe.into()),
            argv: Some(argv.iter().map(|a| (*a).into()).collect()),
            env: Some(env.iter().map(|e| (*e).into()).collect()),
            detail: None,
        }
    }

    /// The cwd-only reading, over the same rows, for a before/after pair.
    fn cwd_only(dir: &Path, table: &[ProcessUse]) -> Vec<i32> {
        table
            .iter()
            .filter(|p| p.cwd.as_deref().is_some_and(|cwd| cwd.starts_with(dir)))
            .map(|p| p.pid)
            .collect()
    }

    /// Today's shape: the building process stands in another directory and the
    /// scratch directory appears only as `--target-dir` and in the paths of
    /// running test executables.
    #[test]
    fn a_directory_named_only_by_arguments_and_executables_is_in_use() {
        let dir = Path::new("/private/tmp/claude-501/proj/sess/scratchpad/cargo-target");
        let table = vec![
            table_row(
                10,
                "/Users/u/repo",
                "/Users/u/.cargo/bin/cargo",
                &[
                    "cargo",
                    "test",
                    "--target-dir",
                    "/private/tmp/claude-501/proj/sess/scratchpad/cargo-target",
                ],
                &["HOME=/Users/u"],
            ),
            table_row(
                11,
                "/Users/u/repo/src-tauri",
                "/private/tmp/claude-501/proj/sess/scratchpad/cargo-target/debug/deps/app-1a2b",
                &["app-1a2b"],
                &[],
            ),
            table_row(12, "/Users/u", "/bin/zsh", &["-zsh"], &[]),
        ];
        assert!(
            cwd_only(dir, &table).is_empty(),
            "the cwd-only reading calls today's directory unused"
        );
        let reading = dir_use_in(dir, &table, 1);
        assert_eq!(
            reading.users,
            vec![(10, UseKind::Argument), (11, UseKind::Executable)]
        );
        assert!(!reading.provably_unused());
    }

    #[test]
    fn every_way_of_naming_a_directory_is_found() {
        let dir = Path::new("/work/x-target");
        let by = |argv: &[&str], env: &[&str], cwd: &str| {
            classify_use(
                &dir_spellings(dir),
                &table_row(1, cwd, "/bin/tool", argv, env),
            )
        };
        assert_eq!(
            by(&["t"], &[], "/work/x-target/deep"),
            Some(UseKind::WorkingDirectory)
        );
        assert_eq!(
            by(&["t", "--target-dir=/work/x-target"], &[], "/"),
            Some(UseKind::Argument)
        );
        assert_eq!(
            by(
                &["rustc", "-Ldependency=/work/x-target/debug/deps"],
                &[],
                "/"
            ),
            Some(UseKind::Argument)
        );
        assert_eq!(
            by(
                &["cargo", "--manifest-path", "/work/x-target/Cargo.toml"],
                &[],
                "/"
            ),
            Some(UseKind::Argument)
        );
        // A relative spelling resolved against the process's own directory.
        assert_eq!(
            by(
                &["cargo", "build", "--target-dir", "x-target"],
                &[],
                "/work"
            ),
            Some(UseKind::Argument)
        );
        assert_eq!(
            by(
                &["cargo", "--target-dir", "../x-target"],
                &[],
                "/work/other"
            ),
            Some(UseKind::Argument)
        );
        assert_eq!(
            by(&["cargo"], &["CARGO_TARGET_DIR=/work/x-target"], "/"),
            Some(UseKind::Environment)
        );
    }

    /// Names that only look like the directory are not it, so a different
    /// session's longer id (or another prefix) never keeps this one alive.
    #[test]
    fn a_longer_name_or_a_longer_path_is_not_the_directory() {
        let dir = Path::new("/work/sess-1");
        let by = |argv: &[&str], env: &[&str]| {
            classify_use(
                &dir_spellings(dir),
                &table_row(1, "/", "/bin/tool", argv, env),
            )
        };
        assert_eq!(by(&["t", "/work/sess-10/target"], &[]), None);
        assert_eq!(by(&["t", "/work/sess-1-copy"], &[]), None);
        assert_eq!(by(&["t", "/elsewhere/work/sess-1/target"], &[]), None);
        assert_eq!(by(&["t"], &["X=/work/sess-1x"]), None);
        assert_eq!(by(&["t", "/work"], &[]), None);
        assert_eq!(
            by(&["t", "/work/sess-1/target"], &[]),
            Some(UseKind::Argument)
        );
    }

    #[test]
    fn the_macos_private_alias_is_the_same_directory() {
        let table = vec![table_row(
            1,
            "/",
            "/bin/tool",
            &["t", "--target-dir", "/tmp/a/b"],
            &[],
        )];
        assert_eq!(
            dir_use_in(Path::new("/private/tmp/a/b"), &table, 99).users,
            vec![(1, UseKind::Argument)]
        );
        let table = vec![table_row(1, "/private/tmp/a/b", "/bin/tool", &["t"], &[])];
        assert_eq!(
            dir_use_in(Path::new("/tmp/a/b"), &table, 99).users,
            vec![(1, UseKind::WorkingDirectory)]
        );
    }

    /// A process of the user's that cannot be read cannot be shown not to use
    /// the directory; another user's is counted and does not block.
    #[test]
    fn an_unreadable_process_is_unproven_not_unused() {
        let dir = Path::new("/work/x");
        let unreadable = ProcessUse {
            pid: 7,
            mine: true,
            ..Default::default()
        };
        let foreign = ProcessUse {
            pid: 8,
            mine: false,
            ..Default::default()
        };
        let reading = dir_use_in(dir, &[unreadable.clone(), foreign.clone()], 1);
        assert!(reading.users.is_empty());
        assert_eq!(reading.unreadable, vec![7]);
        assert_eq!(reading.other_users, 1);
        assert!(!reading.provably_unused());
        assert!(reading
            .why_kept()
            .is_some_and(|why| why.contains("could not be read")));
        let clear = dir_use_in(dir, &[foreign], 1);
        assert!(clear.provably_unused());
        // Only a read failure of the argument block or environment counts.
        let half = ProcessUse {
            argv: Some(vec!["x".into()]),
            ..unreadable
        };
        assert_eq!(dir_use_in(dir, &[half], 1).unreadable, vec![7]);
    }

    #[test]
    fn a_kept_directory_names_the_unreadable_pids() {
        let dir = Path::new("/work/x");
        let table: Vec<ProcessUse> = (10..22)
            .map(|pid| ProcessUse {
                pid,
                mine: true,
                ..Default::default()
            })
            .collect();
        let why = dir_use_in(dir, &table, 1).why_kept().expect("kept");
        assert!(
            why.starts_with("12 of your processes could not be read"),
            "{why}"
        );
        assert!(
            why.ends_with("(pids 10, 11, 12, 13, 14, 15, 16, 17 and 4 more)"),
            "{why}"
        );
        let one = dir_use_in(dir, &table[..1], 1).why_kept().expect("kept");
        assert!(one.ends_with("(pids 10)"), "{one}");
        // Where the OS reader said what it is and which reads failed, that is
        // what the refusal names.
        let described = ProcessUse {
            pid: 1412,
            mine: true,
            detail: Some("1412 systemd: environ EACCES, cwd".into()),
            ..Default::default()
        };
        let reading = dir_use_in(dir, &[described, table[0].clone()], 1);
        assert_eq!(reading.unreadable, vec![1412, 10]);
        let why = reading.why_kept().expect("kept");
        assert!(
            why.ends_with("(pids 1412 systemd: environ EACCES, cwd, 10)"),
            "{why}"
        );
    }

    #[test]
    fn status_capability_sets_parse_and_compare_as_the_kernel_does() {
        let status = "Name:\tx\nCapInh:\t0000000000000000\nCapPrm:\t000001ffffffffff\n\
                      CapEff:\t000001fffeffffff\n";
        assert_eq!(parse_status_caps(status, "CapPrm:"), Some(0x1ff_ffff_ffff));
        assert_eq!(parse_status_caps(status, "CapEff:"), Some(0x1ff_feff_ffff));
        assert_eq!(parse_status_caps(status, "CapBnd:"), None);
        assert_eq!(parse_status_caps("CapPrm:\tzz\n", "CapPrm:"), None);
        // A process with a capability the reader's effective set lacks
        // outranks it (measured: a container's init holding CAP_SYS_RESOURCE,
        // bit 24, which the reader had dropped). A capability the reader only
        // holds as permitted, not effective, does not count for the
        // FSCREDS reads of /proc.
        assert!(outranks_reader(0x1ff_ffff_ffff, 0x1ff_feff_ffff));
        assert!(outranks_reader(1 << 24, 0));
        assert!(!outranks_reader(1 << 24, 1 << 24));
        // No capabilities at all, the common case: nothing outranks anything.
        assert!(!outranks_reader(0, 0));
        assert!(!outranks_reader(0, 1 << 3));
    }

    #[test]
    fn a_process_that_kept_another_id_is_not_the_readers_to_inspect() {
        let status = "Name:\t(sd-pam)\nUid:\t1001\t1001\t0\t1001\nGid:\t1001\t1001\t1001\t1001\n";
        let uids = parse_status_ids(status, "Uid:").expect("uids");
        let gids = parse_status_ids(status, "Gid:").expect("gids");
        assert_eq!(uids, [1001, 1001, 0, 1001]);
        // A process that kept root as its saved uid (a set-id program midway
        // through dropping privilege). Linux requires each of real, effective
        // and saved to match the reader's filesystem id. (The runner's
        // `(sd-pam)` is not this case: CI printed its ids as all 1001; it is
        // refused because it is not dumpable, which `withheld_from_its_user`
        // reads off its /proc files' owner.)
        assert!(!ids_admit_reader(uids, gids, 1001, 1001));
        assert!(ids_admit_reader([1001; 4], [1001; 4], 1001, 1001));
        assert!(!ids_admit_reader(
            [1001; 4],
            [1001, 27, 1001, 1001],
            1001,
            1001
        ));
        // The filesystem id is the reader's, not the target's.
        assert!(ids_admit_reader([1001, 1001, 1001, 0], [5; 4], 1001, 5));
        assert_eq!(parse_status_ids("Uid:\t1\t2\n", "Uid:"), None);
    }

    /// A kernel thread is never a row of the use table: it has no user memory
    /// to read and stands in no directory. Read as the user's own (as root),
    /// it made every teardown refuse with "N of your processes could not be
    /// read". `kthreadd` is pid 2 wherever kernel threads are visible.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_kernel_thread_is_not_read_as_a_process_that_could_use_a_directory() {
        let flags = std::fs::read_to_string("/proc/2/stat").ok().and_then(|s| {
            let rest = s.get(s.rfind(')')? + 1..)?.to_string();
            rest.split_whitespace().nth(6)?.parse::<u64>().ok()
        });
        if !flags.is_some_and(|f| f & PF_KTHREAD != 0) {
            eprintln!("skipped: pid 2 is not a visible kernel thread here");
            return;
        }
        let mut buf = Vec::new();
        assert!(os::read_use(2, &mut buf).is_none());
        let table = read_use_table().expect("table");
        assert!(
            table.iter().all(|row| row.pid != 2),
            "kthreadd in the use table"
        );
    }

    fn unreadable_row(pid: i32) -> ProcessUse {
        ProcessUse {
            pid,
            mine: true,
            ..Default::default()
        }
    }

    fn complete_row(pid: i32, cwd: &str) -> ProcessUse {
        ProcessUse {
            pid,
            mine: true,
            cwd: Some(PathBuf::from(cwd)),
            exe: Some("/bin/tool".into()),
            argv: Some(vec!["tool".into()]),
            env: Some(Vec::new()),
            detail: None,
        }
    }

    /// A process caught mid-exit is unreadable on the first read and gone on
    /// the next: it is dropped, and the directory is then provably unused.
    #[test]
    fn a_row_that_is_gone_on_the_reread_is_dropped() {
        let dir = Path::new("/work/x");
        let (mut rereads, mut pauses) = (Vec::new(), 0usize);
        let table = settle_unproven(
            vec![unreadable_row(7), complete_row(9, "/elsewhere")],
            |pid| {
                rereads.push(pid);
                None
            },
            || pauses += 1,
        );
        assert_eq!(
            table.iter().map(|p| p.pid).collect::<Vec<_>>(),
            vec![9],
            "the exiting process must be dropped and the complete one kept"
        );
        assert_eq!(rereads, vec![7]);
        assert_eq!(pauses, 1);
        assert!(dir_use_in(dir, &table, 1).provably_unused());
    }

    /// The re-read row replaces the unproven one: its content is used, not
    /// only its absence.
    #[test]
    fn a_row_that_is_complete_on_the_reread_replaces_the_unproven_one() {
        let dir = Path::new("/work/x");
        let table = settle_unproven(
            vec![unreadable_row(7)],
            |pid| Some(complete_row(pid, "/work/x/sub")),
            || {},
        );
        let reading = dir_use_in(dir, &table, 1);
        assert!(reading.unreadable.is_empty(), "{reading:?}");
        assert_eq!(reading.users, vec![(7, UseKind::WorkingDirectory)]);
    }

    /// A process that is alive and really unreadable is still unproven after
    /// every round, and the settle pass is bounded.
    #[test]
    fn a_row_still_unproven_after_every_round_stays_and_the_pass_is_bounded() {
        let dir = Path::new("/work/x");
        let (mut rereads, mut pauses) = (0usize, 0usize);
        let table = settle_unproven(
            vec![unreadable_row(7)],
            |pid| {
                rereads += 1;
                Some(unreadable_row(pid))
            },
            || pauses += 1,
        );
        assert_eq!(dir_use_in(dir, &table, 1).unreadable, vec![7]);
        // Three rounds, stated outright: comparing with the constant alone
        // would pass a pass that does nothing at zero rounds.
        assert_eq!(rereads, 3, "one re-read per round, no more");
        assert_eq!(pauses, 3, "one pause per round, no more");
        assert_eq!(USE_SETTLE_ROUNDS, 3);
    }

    /// A table with nothing unproven costs nothing: no re-read, no pause.
    #[test]
    fn a_table_with_no_unproven_row_is_not_reread_or_paused() {
        let (mut rereads, mut pauses) = (0usize, 0usize);
        let table = settle_unproven(
            vec![complete_row(7, "/a"), complete_row(8, "/b")],
            |_| {
                rereads += 1;
                None
            },
            || pauses += 1,
        );
        assert_eq!(table.len(), 2);
        assert_eq!((rereads, pauses), (0, 0));
    }

    /// Another user's process cannot be inspected, so it is never re-read.
    #[test]
    fn another_users_row_is_never_reread() {
        let foreign = ProcessUse {
            pid: 8,
            mine: false,
            ..Default::default()
        };
        assert!(!foreign.unproven());
        let (mut rereads, mut pauses) = (0usize, 0usize);
        let table = settle_unproven(
            vec![foreign],
            |_| {
                rereads += 1;
                None
            },
            || pauses += 1,
        );
        assert_eq!(table.len(), 1);
        assert_eq!((rereads, pauses), (0, 0));
    }

    /// A relative build directory means the process's own working directory:
    /// `--target-dir rel`,`--target-dir=rel` and `CARGO_TARGET_DIR=rel` each
    /// name the directory from another cwd, and none of them from a cwd that
    /// resolves elsewhere or a value that names a longer sibling.
    #[test]
    fn a_relative_build_directory_is_resolved_against_the_processs_cwd() {
        let dir = Path::new("/work/repo/.gitpulse/scratch/target-a");
        let table = vec![
            table_row(
                1,
                "/work/repo",
                "/bin/tool",
                &[
                    "cargo",
                    "build",
                    "--target-dir",
                    ".gitpulse/scratch/target-a",
                ],
                &[],
            ),
            table_row(
                2,
                "/work/repo",
                "/bin/tool",
                &["cargo", "build", "--target-dir=.gitpulse/scratch/target-a"],
                &[],
            ),
            table_row(
                3,
                "/work/repo/src",
                "/bin/tool",
                &["cargo", "build"],
                &["CARGO_TARGET_DIR=../.gitpulse/scratch/target-a"],
            ),
            // The same words from a cwd that resolves somewhere else.
            table_row(
                4,
                "/elsewhere",
                "/bin/tool",
                &["cargo", "build", "--target-dir=.gitpulse/scratch/target-a"],
                &["CARGO_TARGET_DIR=.gitpulse/scratch/target-a"],
            ),
            // A longer sibling name is not the directory.
            table_row(
                5,
                "/work/repo",
                "/bin/tool",
                &["cargo", "build", "--target-dir=.gitpulse/scratch/target-ab"],
                &[],
            ),
        ];
        let reading = dir_use_in(dir, &table, 99);
        assert_eq!(
            reading.users,
            vec![
                (1, UseKind::Argument),
                (2, UseKind::Argument),
                (3, UseKind::Environment)
            ]
        );
    }

    /// A session started with an explicit id names it in its own arguments; a
    /// resume does not (it may continue under a new id), and a helper mode of the
    /// same executable is not a session at all.
    #[test]
    fn a_claude_cli_session_id_comes_from_session_id_only() {
        let args = |items: &[&str]| items.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        let id = "0123abcd-4567-89ef-0123-456789abcdef";
        assert_eq!(
            claude_session_id_in(&args(&["claude", "--model", "m", "--session-id", id])),
            Some(id.to_string())
        );
        assert_eq!(
            claude_session_id_in(&args(&["claude", &format!("--session-id={id}")])),
            Some(id.to_string())
        );
        assert_eq!(
            claude_session_id_in(&args(&["claude", "--resume", id])),
            None
        );
        assert_eq!(
            claude_session_id_in(&args(&["claude", "--session-id", "../../etc"])),
            None,
            "an id is a plain name, never a path"
        );
        assert_eq!(
            claude_session_id_in(&args(&["claude", "--session-id"])),
            None
        );
        assert!(is_claude_helper(&args(&["rg", "-G", "--hidden"])));
        assert!(is_claude_helper(&args(&[
            "/x/claude",
            "--chrome-native-host"
        ])));
        assert!(!is_claude_helper(&args(&["claude", "--session-id", id])));
    }

    /// A process of the user's whose working directory the OS would not show
    /// is unproven, like one whose arguments it would not show.
    #[test]
    fn an_unreadable_working_directory_is_unproven() {
        let dir = Path::new("/work/x");
        let hidden = ProcessUse {
            pid: 7,
            mine: true,
            cwd: None,
            exe: Some("/bin/tool".into()),
            argv: Some(vec!["t".into()]),
            env: Some(vec![]),
            detail: None,
        };
        let reading = dir_use_in(dir, std::slice::from_ref(&hidden), 1);
        assert_eq!(reading.unreadable, vec![7]);
        assert!(!reading.provably_unused());
        let seen = ProcessUse {
            cwd: Some("/elsewhere".into()),
            ..hidden
        };
        assert!(dir_use_in(dir, &[seen], 1).provably_unused());
    }

    /// What the kernel says about a process whose working directory was removed
    /// under it, read from a child this test owns: the old path, so the
    /// process still counts as a user of it. A failed lookup reads as no path,
    /// which is unproven.
    #[cfg(target_os = "macos")]
    #[test]
    fn a_removed_working_directory_still_reports_its_old_path_and_a_failed_lookup_is_unproven() {
        use crate::procguard::LockedSpawn;
        let temp = tempfile::tempdir().unwrap();
        let base = crate::engine::process::canonicalize_plain(temp.path()).unwrap();
        let dir = base.join("gone");
        std::fs::create_dir(&dir).unwrap();
        let mut child = std::process::Command::new("sleep")
            .arg("30")
            .current_dir(&dir)
            .stdin(std::process::Stdio::null())
            .spawn_locked()
            .expect("spawn");
        let pid = i32::try_from(child.id()).unwrap();
        let inside =
            crate::test_support::env::wait_until(std::time::Duration::from_secs(2), || {
                os::cwd(pid).as_deref() == Some(dir.as_path())
            });
        std::fs::remove_dir(&dir).unwrap();
        let removed = os::cwd(pid);
        let mut buf = Vec::new();
        let row = os::read_use(pid, &mut buf);
        child.kill().unwrap();
        child.wait().unwrap();
        assert!(inside, "the child never showed its directory");
        // Measured here (macOS, `proc_pidinfo(PROC_PIDVNODEPATHINFO)`): the
        // kernel keeps answering with the removed directory's old path, so the
        // process is still a user of that path.
        assert_eq!(removed.as_deref(), Some(dir.as_path()), "{removed:?}");
        let row = row.expect("alive when read");
        assert_eq!(row.cwd.as_deref(), Some(dir.as_path()), "{row:?}");
        let reading = dir_use_in(&base, std::slice::from_ref(&row), 1);
        assert!(reading.unreadable.is_empty(), "{reading:?}");
        assert_eq!(reading.users.len(), 1, "{reading:?}");
        // A lookup that failed (no such process) reads as no path at all.
        assert_eq!(os::cwd(i32::MAX - 7), None);
    }

    /// A process whose owner the OS would not name is filed as this user's
    /// with nothing read, so it is unproven in the directory-use check; one
    /// that is plainly another user's is not inspected and not unproven; this
    /// user's own is left for the caller to read.
    #[cfg(target_os = "macos")]
    #[test]
    fn an_unnamed_owner_is_unproven_and_another_users_process_is_not() {
        let dir = Path::new("/work/x");
        let me = 501;
        let unknown = os::use_without_arguments(9, os::UNKNOWN_OWNER, me, None)
            .expect("an unnamed owner has a row");
        assert!(unknown.mine && unknown.argv.is_none() && unknown.env.is_none());
        let reading = dir_use_in(dir, std::slice::from_ref(&unknown), 1);
        assert_eq!(reading.unreadable, vec![9], "{reading:?}");
        let other =
            os::use_without_arguments(10, 0, me, None).expect("another user's process has a row");
        assert!(!other.mine);
        assert!(dir_use_in(dir, std::slice::from_ref(&other), 1).provably_unused());
        assert!(os::use_without_arguments(11, me, me, None).is_none());
    }

    #[test]
    fn this_process_is_never_its_own_user() {
        let dir = Path::new("/work/x");
        let table = vec![table_row(5, "/work/x", "/bin/tool", &["t"], &[])];
        assert!(dir_use_in(dir, &table, 5).users.is_empty());
    }

    #[test]
    fn a_procargs2_block_yields_path_arguments_and_environment() {
        let mut block = 2i32.to_ne_bytes().to_vec();
        block.extend_from_slice(
            b"/bin/tool\0\0\0tool\0--target-dir\0/w/x\0HOME=/h\0CARGO_TARGET_DIR=/w/x\0",
        );
        let (exec, argv, env) = parse_procargs2(&block).expect("block");
        assert_eq!(exec, "/bin/tool");
        assert_eq!(argv, vec!["tool", "--target-dir"]);
        assert_eq!(env, vec!["/w/x", "HOME=/h", "CARGO_TARGET_DIR=/w/x"]);
        assert!(parse_procargs2(&[1, 0]).is_none());
    }

    /// The child the real-process test runs: this very test binary, asked to
    /// run only this test, which holds still until its stdin closes. A
    /// platform binary such as `/bin/sh` shows no environment to a scan and a
    /// copy of one is killed by the OS, so the test binary is the one program
    /// that is both ours to spawn and readable.
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    #[test]
    fn directory_use_child_holds_still_until_stdin_closes() {
        if std::env::var_os("GITPULSE_DIR_USE_CHILD").is_none() {
            return;
        }
        let mut sink = Vec::new();
        let _ = std::io::Read::read_to_end(&mut std::io::stdin(), &mut sink);
    }

    #[cfg(any(target_os = "macos", target_os = "linux"))]
    pub(crate) fn directory_use_child(
        scratch: &Path,
        elsewhere: &Path,
        name_in_argument: bool,
    ) -> std::process::Child {
        use crate::procguard::LockedSpawn;
        let mut command = std::process::Command::new(std::env::current_exe().unwrap());
        command
            .args([
                "--exact",
                "sysload::procscan::tests::directory_use_child_holds_still_until_stdin_closes",
                "--nocapture",
            ])
            .env("GITPULSE_DIR_USE_CHILD", "1")
            .current_dir(elsewhere)
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null());
        if name_in_argument {
            // Extra test filters are accepted and match nothing: the path
            // reaches the process's argument list and does nothing else.
            command.arg(scratch);
        } else {
            command.env("CARGO_TARGET_DIR", scratch);
        }
        command.spawn_locked().expect("spawn")
    }

    /// The child for the test below: marks itself not dumpable, as
    /// `ssh-agent` does and as `(sd-pam)` is after PAM drops it to the user,
    /// then holds still until its stdin closes. Only with
    /// `GITPULSE_NOT_DUMPABLE_CHILD` set; as an ordinary test it does nothing.
    #[cfg(target_os = "linux")]
    #[test]
    fn not_dumpable_child_holds_still_until_stdin_closes() {
        if std::env::var_os("GITPULSE_NOT_DUMPABLE_CHILD").is_none() {
            return;
        }
        // SAFETY: `prctl(PR_SET_DUMPABLE, 0)` takes no pointers and changes
        // only this process's dumpable flag.
        let rc = unsafe { libc::prctl(libc::PR_SET_DUMPABLE, 0, 0, 0, 0) };
        assert_eq!(rc, 0, "prctl(PR_SET_DUMPABLE, 0)");
        let mut sink = Vec::new();
        let _ = std::io::Read::read_to_end(&mut std::io::stdin(), &mut sink);
    }

    /// A process of the user's own uid that the kernel will not let its user
    /// inspect, because it is not dumpable, is counted like another user's
    /// process, not left unproven: on GitHub's ubuntu runner `(sd-pam)` is one,
    /// and it held every worktree teardown ("1 of your processes could not be
    /// read"). The same child left dumpable is still read in full.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_process_the_kernel_withholds_from_its_own_user_is_counted_not_unproven() {
        use crate::procguard::LockedSpawn;
        // SAFETY: `getuid` has no preconditions and cannot fail.
        if unsafe { libc::getuid() } == 0 {
            eprintln!("skipped: root can read a process that is not dumpable");
            return;
        }
        let spawn = |not_dumpable: bool| {
            let mut command = std::process::Command::new(std::env::current_exe().unwrap());
            command
                .args([
                    "--exact",
                    if not_dumpable {
                        "sysload::procscan::tests::not_dumpable_child_holds_still_until_stdin_closes"
                    } else {
                        "sysload::procscan::tests::directory_use_child_holds_still_until_stdin_closes"
                    },
                    "--nocapture",
                ])
                .env(
                    if not_dumpable { "GITPULSE_NOT_DUMPABLE_CHILD" } else { "GITPULSE_DIR_USE_CHILD" },
                    "1",
                )
                .stdin(std::process::Stdio::piped())
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null());
            command.spawn_locked().expect("spawn")
        };
        let mut withheld = spawn(true);
        let mut plain = spawn(false);
        let (withheld_pid, plain_pid) = (
            i32::try_from(withheld.id()).unwrap(),
            i32::try_from(plain.id()).unwrap(),
        );
        // The child is withheld once its own environment is closed to us.
        let closed =
            crate::test_support::env::wait_until(std::time::Duration::from_secs(20), || {
                std::fs::read(format!("/proc/{withheld_pid}/environ"))
                    .is_err_and(|e| e.kind() == std::io::ErrorKind::PermissionDenied)
            });
        let mut buf = Vec::new();
        let withheld_row = os::read_use(withheld_pid, &mut buf);
        let plain_row = os::read_use(plain_pid, &mut buf);
        let reading = dir_use(Path::new("/nonexistent-gitpulse-test-dir")).expect("scan");
        for child in [&mut withheld, &mut plain] {
            drop(child.stdin.take());
            let _ = child.kill();
            let _ = child.wait();
        }
        assert!(closed, "the child never became not dumpable");
        let withheld_row = withheld_row.expect("the not-dumpable child is a row");
        assert!(withheld_row.env.is_none(), "{withheld_row:?}");
        assert!(
            !withheld_row.mine && !withheld_row.unproven(),
            "counted like another user's process, not unproven: {withheld_row:?}"
        );
        assert!(
            !reading.unreadable.contains(&withheld_pid),
            "{:?}",
            reading.unreadable_notes
        );
        let plain_row = plain_row.expect("the plain child is a row");
        assert!(plain_row.mine && !plain_row.unproven(), "{plain_row:?}");
        assert!(
            plain_row.env.is_some(),
            "a dumpable child is still read in full"
        );
    }

    /// The same shape against real processes: neither child stands in the
    /// directory, so the cwd-only check finds nothing and the new one finds
    /// the child whose argument names it and the one whose environment does.
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    #[test]
    fn real_processes_naming_a_directory_are_found_where_cwd_is_blind() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        let scratch = root.join("scratch-target");
        let elsewhere = root.join("elsewhere");
        std::fs::create_dir_all(scratch.join("debug/deps")).unwrap();
        std::fs::create_dir_all(&elsewhere).unwrap();
        let mut by_argument = directory_use_child(&scratch, &elsewhere, true);
        let mut by_environment = directory_use_child(&scratch, &elsewhere, false);
        let (argument_pid, environment_pid) = (
            i32::try_from(by_argument.id()).unwrap(),
            i32::try_from(by_environment.id()).unwrap(),
        );
        let mut found = Vec::new();
        let seen = crate::test_support::env::wait_until(std::time::Duration::from_secs(20), || {
            found = processes_using(&scratch).unwrap_or_default();
            found.contains(&argument_pid) && found.contains(&environment_pid)
        });
        let blind = working_in(&scratch).expect("scan");
        let detail = dir_use(&scratch).expect("scan").users;
        for child in [&mut by_argument, &mut by_environment] {
            drop(child.stdin.take());
            let _ = child.kill();
            let _ = child.wait();
        }
        assert!(
            blind.is_empty(),
            "the cwd-only check sees no process: {blind:?}"
        );
        assert!(
            seen,
            "{argument_pid} (argument) and {environment_pid} (environment) not both in {found:?}"
        );
        assert!(
            detail.contains(&(argument_pid, UseKind::Argument)),
            "{detail:?}"
        );
        assert!(
            detail.contains(&(environment_pid, UseKind::Environment)),
            "{detail:?}"
        );
    }

    /// A refusal before the dialog never shows it.
    #[test]
    fn a_process_that_is_not_an_orphan_never_reaches_the_dialog() {
        let asked = std::cell::Cell::new(false);
        let refused = terminate_orphan(1, 7, &|_, _| {
            asked.set(true);
            true
        })
        .expect_err("pid 1");
        assert!(
            refused.contains("not one Waylode will terminate"),
            "{refused}"
        );
        assert!(!asked.get());
    }

    /// Set on a re-executed test binary to make it a fixture process instead
    /// of a test run: `sleep=<s>[,alloc_mib=<n>][,pidfile=<path>]`.
    pub(crate) const FIXTURE_ENV: &str = "GITPULSE_SYSLOAD_FIXTURE";
    const FIXTURE_TEST: &str = "sysload::procscan::tests::fixture_process";
    /// The ceiling the card sets for any real allocation in this series.
    const FIXTURE_MAX_ALLOC_MIB: u64 = 512;

    /// The fixture's own body. Under a normal test run (no [`FIXTURE_ENV`])
    /// it returns at once.
    #[test]
    fn fixture_process() {
        let Ok(spec) = std::env::var(FIXTURE_ENV) else {
            return;
        };
        let field = |name: &str| {
            spec.split(',')
                .find_map(|kv| kv.strip_prefix(name)?.strip_prefix('='))
                .map(str::to_owned)
        };
        let sleep_s: u64 = field("sleep")
            .and_then(|v| v.parse().ok())
            .unwrap_or(30)
            .min(120);
        let alloc_mib: u64 = field("alloc_mib")
            .and_then(|v| v.parse().ok())
            .unwrap_or(0)
            .min(FIXTURE_MAX_ALLOC_MIB);
        // Written, not just reserved: the footprint counts dirty pages.
        let held = vec![1u8; usize::try_from(alloc_mib << 20).unwrap_or(0)];
        if let Some(pidfile) = field("pidfile") {
            let tmp = format!("{pidfile}.tmp");
            std::fs::write(&tmp, std::process::id().to_string()).unwrap();
            std::fs::rename(&tmp, &pidfile).unwrap();
        }
        std::thread::sleep(std::time::Duration::from_secs(sleep_s));
        std::hint::black_box(&held);
    }

    /// The test binary and the arguments that make it run only
    /// [`fixture_process`].
    pub(crate) fn fixture_command() -> (PathBuf, Vec<String>) {
        (
            std::env::current_exe().unwrap(),
            [
                "--exact",
                FIXTURE_TEST,
                "--nocapture",
                "--test-threads=1",
                "-q",
            ]
            .map(String::from)
            .to_vec(),
        )
    }

    /// Waits for a fixture's pidfile and returns the pid in it.
    pub(crate) fn fixture_pid(pidfile: &Path) -> i32 {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
        while std::time::Instant::now() < deadline {
            if let Some(pid) = std::fs::read_to_string(pidfile)
                .ok()
                .and_then(|t| t.trim().parse().ok())
            {
                return pid;
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        panic!("the fixture never wrote {}", pidfile.display());
    }

    #[cfg(unix)]
    pub(crate) fn kill_fixture(pid: i32) {
        // 0, 1 and negatives address more than one process.
        assert!(pid > 1, "refusing to signal pid {pid}");
        // SAFETY: a pid this test started and recorded itself.
        unsafe {
            libc::kill(pid, libc::SIGKILL);
        }
    }

    /// A process table written out by hand.
    pub(crate) struct Fixture {
        pub facts: Arc<Mutex<Vec<ProcFacts>>>,
        pub cwds: HashMap<i32, PathBuf>,
        pub fds: HashMap<(i32, i32), String>,
        pub fail: Option<String>,
    }

    impl ProcSource for Fixture {
        fn read(&mut self, out: &mut Vec<ProcFacts>) -> Result<(), String> {
            if let Some(why) = &self.fail {
                return Err(why.clone());
            }
            out.clear();
            out.extend(self.facts.lock().unwrap().iter().cloned());
            Ok(())
        }
        fn cwd(&self, pid: i32) -> Option<PathBuf> {
            self.cwds.get(&pid).cloned()
        }
        fn fd_path(&self, pid: i32, fd: i32) -> Reading<String> {
            self.fds
                .get(&(pid, fd))
                .cloned()
                .map_or(Reading::Unavailable(Why::Unreadable), Reading::Value)
        }
        fn me_uid(&self) -> u32 {
            ME
        }
    }

    pub(crate) struct P {
        pub pid: i32,
        pub ppid: i32,
        pub uid: u32,
        pub exec: &'static str,
        pub env: &'static [&'static str],
        pub footprint: Reading<u64>,
        pub written: u64,
        pub start_us: u64,
        pub cpu_ns: u64,
    }

    pub(crate) fn p(pid: i32, ppid: i32, exec: &'static str) -> P {
        P {
            pid,
            ppid,
            uid: ME,
            exec,
            env: &[],
            footprint: Reading::Value(100),
            written: 0,
            start_us: 1_000,
            cpu_ns: 0,
        }
    }

    pub(crate) fn facts_of(rows: Vec<P>) -> Vec<ProcFacts> {
        rows.into_iter()
            .map(|r| {
                let name = Path::new(r.exec)
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_default();
                let readable = r.uid == ME;
                ProcFacts {
                    pid: r.pid,
                    ppid: r.ppid,
                    uid: r.uid,
                    start_us: r.start_us,
                    ident: Arc::new(Identity::new(
                        name,
                        readable.then(|| r.exec.to_string()),
                        vec![r.exec.to_string()],
                        LaunchKey::from_env(r.env.iter().copied()),
                    )),
                    footprint: r.footprint,
                    written: Reading::Value(r.written),
                    cpu_ns: Reading::Value(r.cpu_ns),
                }
            })
            .collect()
    }

    pub(crate) fn scanner(rows: Vec<P>) -> (Scanner, Arc<Mutex<Vec<ProcFacts>>>) {
        let facts = Arc::new(Mutex::new(facts_of(rows)));
        (
            Scanner::new(Box::new(Fixture {
                facts: facts.clone(),
                cwds: HashMap::new(),
                fds: HashMap::new(),
                fail: None,
            })),
            facts,
        )
    }

    pub(crate) fn ctx(now_us: u64) -> ScanContext {
        ScanContext {
            me_pid: 10,
            now_us,
            home: Some(PathBuf::from("/Users/me")),
            governed: true,
        }
    }

    const CLAUDE: &str = "/Users/me/.local/share/claude/versions/2.1.296";

    #[test]
    fn agent_executables_are_recognised_by_path_and_runtime_script() {
        for (exec, arg1, want) in [
            (CLAUDE, None, Some(AgentKind::Claude)),
            ("/Users/me/.local/bin/claude", None, Some(AgentKind::Claude)),
            (
                "/Users/me/Library/Application Support/Claude/claude-code/2.1.293/x/claude.app/Contents/MacOS/claude",
                None,
                Some(AgentKind::Claude),
            ),
            (
                "/opt/homebrew/bin/node",
                Some("/opt/homebrew/lib/node_modules/@anthropic-ai/claude-code/cli.js"),
                Some(AgentKind::Claude),
            ),
            (
                "/Users/me/.codex/packages/standalone/current/bin/codex",
                None,
                Some(AgentKind::Codex),
            ),
            (
                "/usr/local/bin/node",
                Some("/usr/local/lib/node_modules/@openai/codex/bin/codex.js"),
                Some(AgentKind::Codex),
            ),
            ("/usr/local/bin/antigravity", None, Some(AgentKind::Antigravity)),
            ("/usr/local/bin/devcouncil", None, Some(AgentKind::DevCouncil)),
            // `dev` is a generic name (Jarvis ships a `dev` CLI too); only
            // DevCouncil's own binary name or its npm shim script identify it.
            ("/usr/local/bin/dev", None, None),
            ("/Users/me/Code/Jarvis/build/dev", None, None),
            (
                "/opt/homebrew/bin/node",
                Some("/opt/homebrew/bin/devcouncil"),
                Some(AgentKind::DevCouncil),
            ),
            // Tooling run from inside a devcouncil checkout is not the agent.
            (
                "/opt/homebrew/bin/node",
                Some("/Users/me/Code/devcouncil/node_modules/vite/bin/vite.js"),
                None,
            ),
            (
                "/Users/me/.bun/bin/bun",
                Some("/Users/me/Code/DevCouncil/node_modules/.bin/vitest"),
                None,
            ),
            ("/usr/local/bin/manvi", None, Some(AgentKind::Manvi)),
            ("/Users/me/.grok/bin/grok", None, Some(AgentKind::Grok)),
            // Only the CLI's own binary name: a helper or a path under a grok directory is not it.
            ("/Users/me/.grok/bin/grok-helper", None, None),
            ("/usr/local/bin/groks", None, None),
            (
                "/opt/homebrew/bin/node",
                Some("/Users/me/Code/DevCouncil/bin/devcouncil.js"),
                Some(AgentKind::DevCouncil),
            ),
            // Not agents: the desktop app, a helper, a version directory that
            // is not Claude's, a node running something else.
            ("/Applications/Claude.app/Contents/MacOS/Claude", None, None),
            ("/Users/me/.codex/packages/standalone/current/bin/codex-code-mode-host", None, None),
            ("/opt/tool/versions/2.1.0", None, None),
            ("/opt/homebrew/bin/node", Some("/srv/app/server.js"), None),
            ("/bin/sleep", None, None),
        ] {
            assert_eq!(classify(exec, arg1), want, "{exec} {arg1:?}");
        }
    }

    const AG_APP: &str = "/Applications/Antigravity.app/Contents/MacOS/Antigravity";
    const AG_LS: &str = "/Applications/Antigravity.app/Contents/Resources/bin/language_server";

    fn args(list: &[&str]) -> Vec<String> {
        list.iter().map(|a| (*a).to_string()).collect()
    }

    /// Rows read from a live Antigravity (`ps -axo pid,ppid,comm,args`,
    /// 2026-11-06; the csrf token is dropped).
    fn ag_language_server_argv() -> Vec<String> {
        args(&[
            AG_LS,
            "--standalone",
            "--override_ide_name",
            "antigravity",
            "--subclient_type",
            "hub",
            "--override_ide_version",
            "2.29.0",
            "--override_user_agent_name",
            "antigravity",
            "--https_server_port",
            "0",
            "--app_data_dir",
            "antigravity",
            "--api_server_url",
            "https://generativelanguage.googleapis.com",
        ])
    }

    #[test]
    fn antigravity_app_and_its_language_server_are_recognised_without_false_positives() {
        let cases: Vec<(&str, Vec<String>, Option<AgentKind>)> = vec![
            (AG_APP, args(&[AG_APP]), Some(AgentKind::Antigravity)),
            (AG_LS, ag_language_server_argv(), Some(AgentKind::Antigravity)),
            (
                AG_LS,
                args(&[AG_LS, "--override_ide_name=Antigravity"]),
                Some(AgentKind::Antigravity),
            ),
            // Another IDE's language server, or one that does not say.
            (
                "/Applications/Windsurf.app/Contents/Resources/bin/language_server",
                args(&["language_server", "--override_ide_name", "windsurf"]),
                None,
            ),
            (AG_LS, args(&[AG_LS, "--standalone"]), None),
            (AG_LS, args(&[AG_LS, "--override_ide_name"]), None),
            (AG_LS, args(&[AG_LS, "--override_ide_name", "antigravity-not"]), None),
            // The Electron helper is not a session.
            (
                "/Applications/Antigravity.app/Contents/Frameworks/Antigravity Helper.app/Contents/MacOS/Antigravity Helper",
                args(&["Antigravity Helper", "--import=file:///x/register_loader.js"]),
                None,
            ),
        ];
        for (exec, argv, want) in cases {
            assert_eq!(classify_argv(exec, &argv), want, "{exec} {argv:?}");
        }
        assert!(name_selects_procargs("Antigravity"));
        assert!(name_selects_procargs("agy"));
        assert!(name_selects_procargs("language_server"));
        assert!(!name_selects_procargs("Antigravity Helper"));
        assert!(path_selects_procargs(AG_LS));
        assert!(path_selects_procargs("/Users/me/.local/bin/agy"));
        assert_eq!(
            classify("/Users/me/.local/bin/agy", None),
            Some(AgentKind::Antigravity)
        );
        assert!(is_exec_ide_hosted(AG_APP, AgentKind::Antigravity));
        assert!(is_exec_ide_hosted(AG_LS, AgentKind::Antigravity));
        assert!(!is_exec_ide_hosted(
            "/Users/me/.local/bin/agy",
            AgentKind::Antigravity
        ));
        // Without readable arguments the flag cannot be checked.
        let row = session_row(7, 1, 4, SessionProbe::ArgsOf(AG_LS.into()), None, || None);
        assert!(row.is_none());
    }

    #[test]
    fn agy_cli_session_keeps_its_own_working_directory_without_ide_descendant_reattribution() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("Code");
        std::fs::create_dir_all(&home).unwrap();
        let repo = checkout(tmp.path(), "OtherRepo");
        let agy_row = session_row(
            42,
            1,
            10,
            SessionProbe::Args,
            Some((
                "/Users/me/.local/bin/agy".into(),
                args(&["agy", "--resume", "conv-1"]),
                LaunchKey::from_env(["GITPULSE_SESSION_ID=term-agy"]),
            )),
            || None,
        )
        .expect("agy CLI classified");
        assert_eq!(agy_row.kind, AgentKind::Antigravity);
        assert!(!agy_row.ide_hosted);
        let mut table = SessionTable::from(vec![agy_row]);
        let mut fx = ProcFixture::default();
        fx.cwds.insert(42, home.clone());
        fx.add(
            &mut table,
            43,
            42,
            repo.to_str().unwrap(),
            &["git", "status"],
        );
        let sessions = sessions_for(table, &fx);
        assert_eq!(sessions.len(), 1);
        assert_eq!(sessions[0].kind, AgentKind::Antigravity);
        assert_eq!(sessions[0].kind.name(), "antigravity");
        assert_eq!(sessions[0].cwd.as_deref(), home.to_str());
        assert_eq!(sessions[0].tree.as_deref(), Some("session:term-agy"));
    }

    /// A checkout fixture: `<tmp>/<name>/.git`.
    fn checkout(parent: &Path, name: &str) -> PathBuf {
        let root = parent.join(name);
        std::fs::create_dir_all(root.join(".git")).unwrap();
        std::fs::create_dir_all(root.join("src-tauri")).unwrap();
        root
    }

    /// A process table fixture: the rows' working directories and arguments.
    #[derive(Default)]
    struct ProcFixture {
        cwds: HashMap<i32, PathBuf>,
        argvs: HashMap<i32, Vec<String>>,
        cwd_reads: std::cell::RefCell<HashMap<i32, u32>>,
    }

    impl ProcFixture {
        fn add(&mut self, table: &mut SessionTable, pid: i32, ppid: i32, cwd: &str, argv: &[&str]) {
            table.links.insert(
                pid,
                ProcLink {
                    ppid,
                    start_us: u64::try_from(pid).unwrap(),
                },
            );
            self.cwds.insert(pid, PathBuf::from(cwd));
            self.argvs.insert(pid, args(argv));
        }

        fn cwd(&self, pid: i32) -> Option<PathBuf> {
            *self.cwd_reads.borrow_mut().entry(pid).or_default() += 1;
            self.cwds.get(&pid).cloned()
        }
    }

    /// The sessions the scan reports for `table`, with each working directory
    /// read through `fixture`.
    fn sessions_for(mut table: SessionTable, fixture: &ProcFixture) -> Vec<AgentSession> {
        let (cwds, workspace_roots) = session_cwds_and_roots(
            &table.rows,
            &table.links,
            None,
            &|pid| fixture.cwd(pid),
            &mut |pid| fixture.argvs.get(&pid).cloned(),
        );
        table.cwds = cwds;
        table.workspace_roots = workspace_roots;
        sessions_from_read(Ok(table), |pid| fixture.cwd(pid)).unwrap()
    }

    fn scan_with_roots_for(
        mut table: SessionTable,
        fixture: &ProcFixture,
        caller: Option<(i32, Option<(i32, u64)>)>,
    ) -> SessionScanWithRoots {
        let (cwds, workspace_roots) = session_cwds_and_roots(
            &table.rows,
            &table.links,
            None,
            &|pid| fixture.cwd(pid),
            &mut |pid| fixture.argvs.get(&pid).cloned(),
        );
        table.cwds = cwds;
        table.workspace_roots = workspace_roots;
        assemble_scan_with_roots(table, |pid| fixture.cwd(pid), caller).unwrap()
    }

    fn canon(path: &Path) -> String {
        path.canonicalize().unwrap().to_string_lossy().into_owned()
    }

    /// The live Antigravity's table (`rows.txt`): the app and its language
    /// server run from `/`, over MCP servers and Electron helpers. `devmap` is
    /// pointed at DevCouncil, `devcouncil mcp-server` runs in DevCouncil, and
    /// `gitpulse-mcp` has no arguments.
    fn real_antigravity_table(tmp: &Path) -> (SessionTable, ProcFixture, PathBuf, PathBuf) {
        let repo = checkout(tmp, "GitPulse");
        let other = checkout(tmp, "DevCouncil");
        let other_root = other.to_string_lossy().into_owned();
        let mut table = SessionTable::from(vec![
            agent_row(60496, 1, 100, AgentKind::Antigravity),
            agent_row(60567, 60496, 101, AgentKind::Antigravity),
        ]);
        let mut fx = ProcFixture::default();
        fx.cwds.insert(60496, PathBuf::from("/"));
        fx.cwds.insert(60567, PathBuf::from("/"));
        let ide = "/Applications/Antigravity.app/Contents/Frameworks/Antigravity Helper.app/Contents/MacOS/Antigravity Helper";
        fx.add(
            &mut table,
            30881,
            60567,
            "/",
            &["devmap", "--root", &other_root, "mcp"],
        );
        fx.add(
            &mut table,
            30882,
            60567,
            &other_root,
            &["devcouncil", "mcp-server"],
        );
        fx.add(
            &mut table,
            60582,
            60567,
            "/",
            &["/Users/someone/.cargo/bin/gitpulse-mcp"],
        );
        fx.add(
            &mut table,
            60584,
            60567,
            "/",
            &["node", "mcp/dist/index.js", "--mode=notebook"],
        );
        fx.add(
            &mut table,
            60586,
            60567,
            "/",
            &["npm exec firebase-tools@latest mcp"],
        );
        fx.add(
            &mut table,
            60587,
            60567,
            "/",
            &["npm exec chrome-devtools-mcp@latest"],
        );
        fx.add(
            &mut table,
            60641,
            60567,
            "/",
            &[ide, "../launch.mjs", "compose-preview"],
        );
        (table, fx, repo, other)
    }

    #[test]
    fn ambient_tool_servers_do_not_attribute_a_session_to_their_repository() {
        let tmp = tempfile::tempdir().unwrap();
        let (table, fx, _repo, _other) = real_antigravity_table(tmp.path());
        let sessions = sessions_for(table, &fx);
        assert_eq!(sessions.len(), 1, "{sessions:?}");
        assert_eq!(sessions[0].cwd.as_deref(), Some("/"));
        // Still counted by the facet, with an unknown worktree.
        let kinds = crate::insights::live_sessions::from_scan(&sessions, &[]);
        let antigravity = kinds.iter().find(|k| k.kind == "antigravity").unwrap();
        assert_eq!(antigravity.live.len(), 1);
    }

    #[test]
    fn a_work_descendant_names_the_repository_among_ambient_tool_servers() {
        let tmp = tempfile::tempdir().unwrap();
        let (mut table, mut fx, repo, _other) = real_antigravity_table(tmp.path());
        let manifest = repo.join("src-tauri/Cargo.toml");
        std::fs::write(&manifest, "").unwrap();
        let manifest = manifest.to_string_lossy().into_owned();
        fx.add(
            &mut table,
            61000,
            60567,
            "/",
            &["cargo", "build", "--release", "--manifest-path", &manifest],
        );
        let sessions = sessions_for(table, &fx);
        assert_eq!(sessions.len(), 1, "{sessions:?}");
        assert_eq!(sessions[0].pid, 60496);
        assert_eq!(sessions[0].cwd.as_deref(), Some(canon(&repo).as_str()));
        let kinds = crate::insights::live_sessions::from_scan(&sessions, &[]);
        let antigravity = kinds.iter().find(|k| k.kind == "antigravity").unwrap();
        assert_eq!(antigravity.live.len(), 1);
    }

    #[test]
    fn work_descendants_in_two_repositories_pick_primary_and_keep_all_roots() {
        let tmp = tempfile::tempdir().unwrap();
        let (mut table, mut fx, repo, other) = real_antigravity_table(tmp.path());
        let manifest = repo.join("src-tauri/Cargo.toml");
        std::fs::write(&manifest, "").unwrap();
        let manifest = manifest.to_string_lossy().into_owned();
        fx.add(
            &mut table,
            61000,
            60567,
            "/",
            &["cargo", "build", "--manifest-path", &manifest],
        );
        fx.add(
            &mut table,
            61001,
            60567,
            other.to_str().unwrap(),
            &["git", "status"],
        );
        let result = scan_with_roots_for(table, &fx, None);
        assert_eq!(result.scan.sessions.len(), 1);
        assert_eq!(
            result.scan.sessions[0].cwd.as_deref(),
            Some(canon(&repo).as_str()),
            "primary root must be chosen deterministically instead of falling back to '/'"
        );
        let roots = result
            .workspace_roots
            .get(&60496)
            .expect("multi-workspace roots recorded for Antigravity IDE");
        assert_eq!(roots.len(), 2, "{roots:?}");
        assert!(roots.contains(&repo.canonicalize().unwrap()));
        assert!(roots.contains(&other.canonicalize().unwrap()));
    }

    #[test]
    fn antigravity_helper_and_language_server_deduplicate_into_ide_root_while_preserving_cli_children(
    ) {
        let tmp = tempfile::tempdir().unwrap();
        let repo_a = checkout(tmp.path(), "RepoA");
        let repo_b = checkout(tmp.path(), "RepoB");

        // Antigravity (60496) -> Antigravity Helper (60500, unclassified) -> language_server (60567)
        // Under language_server: work process in repo_b, AND integrated terminal zsh (60600) -> agy CLI (60601) in repo_a.
        let mut table = SessionTable::from(vec![
            agent_row(60496, 1, 60496, AgentKind::Antigravity),
            agent_row(60567, 60500, 60567, AgentKind::Antigravity),
            SessionRow {
                pid: 60601,
                ppid: 60600,
                start_us: 60601,
                kind: AgentKind::Antigravity,
                ide_hosted: false,
                launch: None,
            },
        ]);
        let mut fx = ProcFixture::default();
        fx.cwds.insert(60496, PathBuf::from("/"));
        fx.cwds.insert(60567, PathBuf::from("/"));
        fx.cwds.insert(60601, repo_a.clone());
        fx.add(
            &mut table,
            60500,
            60496,
            "/",
            &[
                "/Applications/Antigravity.app/Contents/Frameworks/Antigravity Helper.app/Contents/MacOS/Antigravity Helper",
            ],
        );
        fx.add(
            &mut table,
            60600,
            60567,
            repo_a.to_str().unwrap(),
            &["/bin/zsh", "-l"],
        );
        fx.add(
            &mut table,
            60610,
            60567,
            repo_b.to_str().unwrap(),
            &["git", "status"],
        );

        let result = scan_with_roots_for(table, &fx, None);
        assert_eq!(
            result.scan.sessions.len(),
            2,
            "Antigravity + Helper + language_server must deduplicate to 1 IDE session, keeping separate agy CLI child: {:?}",
            result.scan.sessions
        );
        let ide = result
            .scan
            .sessions
            .iter()
            .find(|s| s.pid == 60496)
            .expect("root Antigravity IDE session kept");
        assert!(ide.ide_hosted);
        assert_eq!(ide.cwd.as_deref(), Some(canon(&repo_a).as_str()));
        let roots = result
            .workspace_roots
            .get(&60496)
            .expect("merged workspace roots on IDE root");
        assert!(roots.contains(&repo_a.canonicalize().unwrap()));
        assert!(roots.contains(&repo_b.canonicalize().unwrap()));

        let cli = result
            .scan
            .sessions
            .iter()
            .find(|s| s.pid == 60601)
            .expect("agy CLI in integrated terminal must not be deduplicated");
        assert!(!cli.ide_hosted);
        assert_eq!(cli.parent_pid, Some(60496));

        // Scanner::scan must apply the same deduplication across Antigravity Helper.
        let mut scan_facts = facts_of(vec![
            P {
                start_us: 100,
                ..p(60496, 1, AG_APP)
            },
            P {
                start_us: 110,
                ..p(
                    60500,
                    60496,
                    "/Applications/Antigravity.app/Contents/Frameworks/Antigravity Helper.app/Contents/MacOS/Antigravity Helper",
                )
            },
        ]);
        scan_facts.push(ProcFacts {
            pid: 60567,
            ppid: 60500,
            uid: ME,
            start_us: 120,
            ident: Arc::new(Identity::new(
                "language_server".into(),
                Some(AG_LS.into()),
                args(&[AG_LS, "--override_ide_name", "antigravity"]),
                None,
            )),
            footprint: Reading::Value(100),
            written: Reading::Value(0),
            cpu_ns: Reading::Value(0),
        });
        let mut scan = Scanner::new(Box::new(Fixture {
            facts: Arc::new(Mutex::new(scan_facts)),
            cwds: HashMap::new(),
            fds: HashMap::new(),
            fail: None,
        }));
        let view = scan.scan(&ctx(1_000));
        assert_eq!(view.other.observed, 1, "{view:?}");
        assert_eq!(view.sessions.len(), 1, "{view:?}");
        assert_eq!(view.sessions[0].pid, 60496);
    }

    #[test]
    fn ancestor_agent_identity_walks_up_to_six_hops_past_shells_and_helpers() {
        use std::collections::HashMap;
        // Chain: Antigravity(10) -> Helper(20) -> language_server(30) -> zsh(40) -> sh(50) -> hook(60)
        // Hops from 60: 50(1), 40(2), 30(3, language_server), 20(4, Helper), 10(5, Antigravity).
        let mut tree: HashMap<i32, (ProcLink, Option<(AgentKind, bool)>)> = HashMap::from([
            (
                10,
                (
                    ProcLink {
                        ppid: 1,
                        start_us: 100,
                    },
                    Some((AgentKind::Antigravity, true)),
                ),
            ),
            (
                20,
                (
                    ProcLink {
                        ppid: 10,
                        start_us: 200,
                    },
                    None,
                ),
            ),
            (
                30,
                (
                    ProcLink {
                        ppid: 20,
                        start_us: 300,
                    },
                    Some((AgentKind::Antigravity, true)),
                ),
            ),
            (
                40,
                (
                    ProcLink {
                        ppid: 30,
                        start_us: 400,
                    },
                    None,
                ),
            ),
            (
                50,
                (
                    ProcLink {
                        ppid: 40,
                        start_us: 500,
                    },
                    None,
                ),
            ),
            (
                60,
                (
                    ProcLink {
                        ppid: 50,
                        start_us: 600,
                    },
                    None,
                ),
            ),
        ]);
        let birth = |pid: u32| Some(u64::from(pid) * 10_000);
        let found = ancestor_agent_identity_from(60, |pid| tree.get(&pid).cloned(), birth);
        assert_eq!(found, Some((10, Some(100_000), AgentKind::Antigravity)));

        // Claude subagent under outer Claude via zsh stops at inner Claude (does not jump across zsh).
        tree.insert(
            70,
            (
                ProcLink {
                    ppid: 1,
                    start_us: 100,
                },
                Some((AgentKind::Claude, false)),
            ),
        );
        tree.insert(
            71,
            (
                ProcLink {
                    ppid: 70,
                    start_us: 200,
                },
                None,
            ),
        );
        tree.insert(
            72,
            (
                ProcLink {
                    ppid: 71,
                    start_us: 300,
                },
                Some((AgentKind::Claude, false)),
            ),
        );
        tree.insert(
            73,
            (
                ProcLink {
                    ppid: 72,
                    start_us: 400,
                },
                None,
            ),
        );
        tree.insert(
            74,
            (
                ProcLink {
                    ppid: 73,
                    start_us: 500,
                },
                None,
            ),
        );
        let claude = ancestor_agent_identity_from(74, |pid| tree.get(&pid).cloned(), birth);
        assert_eq!(claude, Some((72, Some(720_000), AgentKind::Claude)));

        // PID reuse (parent started after child) cuts the chain.
        tree.insert(
            71,
            (
                ProcLink {
                    ppid: 70,
                    start_us: 999,
                },
                None,
            ),
        );
        tree.insert(
            75,
            (
                ProcLink {
                    ppid: 71,
                    start_us: 500,
                },
                None,
            ),
        );
        assert_eq!(
            ancestor_agent_identity_from(75, |pid| tree.get(&pid).cloned(), birth),
            None
        );

        // Deeper than MAX_ANCESTOR_AGENT_HOPS (6 hops of shells) returns None.
        let mut deep: HashMap<i32, (ProcLink, Option<(AgentKind, bool)>)> = HashMap::from([(
            100,
            (
                ProcLink {
                    ppid: 1,
                    start_us: 10,
                },
                Some((AgentKind::Claude, false)),
            ),
        )]);
        for pid in 101..=108 {
            deep.insert(
                pid,
                (
                    ProcLink {
                        ppid: pid - 1,
                        start_us: u64::from(pid as u32) * 10,
                    },
                    None,
                ),
            );
        }
        assert_eq!(
            ancestor_agent_identity_from(108, |pid| deep.get(&pid).cloned(), |_| None),
            None
        );
    }

    #[test]
    fn a_grok_ancestor_is_identity_evidence_like_any_other_agent() {
        // grok (pid 20) -> zsh (21) -> the caller (22).
        let tree: HashMap<i32, (ProcLink, Option<(AgentKind, bool)>)> = HashMap::from([
            (
                20,
                (
                    ProcLink {
                        ppid: 1,
                        start_us: 100,
                    },
                    Some((AgentKind::Grok, false)),
                ),
            ),
            (
                21,
                (
                    ProcLink {
                        ppid: 20,
                        start_us: 200,
                    },
                    None,
                ),
            ),
            (
                22,
                (
                    ProcLink {
                        ppid: 21,
                        start_us: 300,
                    },
                    None,
                ),
            ),
        ]);
        assert_eq!(
            ancestor_agent_identity_from(
                22,
                |pid| tree.get(&pid).cloned(),
                |pid| Some(u64::from(pid))
            ),
            Some((20, Some(20), AgentKind::Grok))
        );
        assert_eq!(AgentKind::Grok.name(), "grok");
        assert!(!AgentKind::Grok.is_ide_hosted());
    }

    #[test]
    fn a_descendant_whose_arguments_could_not_be_read_is_no_evidence() {
        let tmp = tempfile::tempdir().unwrap();
        let (mut table, mut fx, repo, _other) = real_antigravity_table(tmp.path());
        fx.add(&mut table, 61000, 60567, repo.to_str().unwrap(), &["git"]);
        fx.argvs.remove(&61000);
        assert_eq!(sessions_for(table, &fx)[0].cwd.as_deref(), Some("/"));
    }

    #[test]
    fn only_ide_hosted_kinds_are_attributed_from_their_descendants() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("Code");
        std::fs::create_dir_all(&home).unwrap();
        let repo = checkout(tmp.path(), "X");
        for kind in [
            AgentKind::Claude,
            AgentKind::Codex,
            AgentKind::DevCouncil,
            AgentKind::Manvi,
            AgentKind::Grok,
        ] {
            let mut table = SessionTable::from(vec![agent_row(10, 1, 1, kind)]);
            let mut fx = ProcFixture::default();
            fx.cwds.insert(10, home.clone());
            fx.add(
                &mut table,
                11,
                10,
                repo.to_str().unwrap(),
                &["git", "status"],
            );
            let sessions = sessions_for(table, &fx);
            assert_eq!(sessions[0].cwd.as_deref(), home.to_str(), "{kind:?}");
        }
    }

    // Creating the link needs a privilege on Windows.
    #[cfg(unix)]
    #[test]
    fn repository_roots_are_canonical_so_spellings_of_one_checkout_agree() {
        let tmp = tempfile::tempdir().unwrap();
        let repo = checkout(tmp.path(), "R1");
        let link = tmp.path().join("link");
        std::os::unix::fs::symlink(&repo, &link).unwrap();
        let mut table = SessionTable::from(vec![agent_row(5, 1, 1, AgentKind::Antigravity)]);
        let mut fx = ProcFixture::default();
        fx.cwds.insert(5, PathBuf::from("/"));
        let direct = repo.join("src-tauri/Cargo.toml");
        std::fs::write(&direct, "").unwrap();
        let via_link = link
            .join("src-tauri/Cargo.toml")
            .to_string_lossy()
            .into_owned();
        let dotdot = repo
            .join("src-tauri/../src-tauri/Cargo.toml")
            .to_string_lossy()
            .into_owned();
        fx.add(
            &mut table,
            6,
            5,
            "/",
            &["cargo", "build", "--manifest-path", &via_link],
        );
        fx.add(
            &mut table,
            7,
            5,
            "/",
            &["cargo", "check", "--manifest-path", &dotdot],
        );
        fx.add(
            &mut table,
            8,
            5,
            "/",
            &["cargo", "test", "--manifest-path", direct.to_str().unwrap()],
        );
        let sessions = sessions_for(table, &fx);
        assert_eq!(sessions[0].cwd.as_deref(), Some(canon(&repo).as_str()));
        // A path that does not exist cannot be canonicalised: no evidence.
        assert_eq!(repo_root_of(&repo.join("missing/file")), None);
    }

    #[test]
    fn a_session_with_no_repository_evidence_keeps_its_own_directory_and_is_never_dropped() {
        let table = SessionTable::from(vec![agent_row(5, 1, 1, AgentKind::Antigravity)]);
        let mut fx = ProcFixture::default();
        fx.cwds.insert(5, PathBuf::from("/"));
        let sessions = sessions_for(table, &fx);
        assert_eq!(sessions.len(), 1);
        assert_eq!(sessions[0].cwd.as_deref(), Some("/"));
    }

    #[test]
    fn a_session_already_in_a_repository_is_not_reattributed() {
        let tmp = tempfile::tempdir().unwrap();
        let own = checkout(tmp.path(), "own");
        let named = checkout(tmp.path(), "named");
        let mut table = SessionTable::from(vec![agent_row(5, 1, 1, AgentKind::Antigravity)]);
        let mut fx = ProcFixture::default();
        fx.cwds.insert(5, own.clone());
        fx.add(
            &mut table,
            6,
            5,
            named.to_str().unwrap(),
            &["git", "status"],
        );
        let sessions = sessions_for(table, &fx);
        assert_eq!(sessions[0].cwd.as_deref(), own.to_str());
    }

    #[test]
    fn each_session_directory_is_read_once() {
        let tmp = tempfile::tempdir().unwrap();
        let (mut table, mut fx, repo, _other) = real_antigravity_table(tmp.path());
        fx.add(
            &mut table,
            61000,
            60567,
            repo.to_str().unwrap(),
            &["git", "status"],
        );
        sessions_for(table, &fx);
        let reads = fx.cwd_reads.borrow();
        for pid in [60496, 60567] {
            assert_eq!(reads.get(&pid), Some(&1), "pid {pid}");
        }
    }

    #[test]
    fn repository_hints_are_bounded() {
        let mut children: HashMap<i32, Vec<i32>> = HashMap::new();
        // A chain deeper than the bound, and a fan-out wider than it.
        for pid in 1..40 {
            children.entry(pid).or_default().push(pid + 1);
        }
        assert_eq!(descendants_of(1, &children).len(), MAX_HINT_DEPTH);
        children.insert(1000, (2000..2500).collect());
        assert_eq!(descendants_of(1000, &children).len(), MAX_HINT_DESCENDANTS);
        // A cycle terminates.
        children.insert(7000, vec![7001]);
        children.insert(7001, vec![7000, 7001]);
        assert_eq!(descendants_of(7000, &children), [7001]);
        // Past the argument cap nothing is read.
        let mut many = vec!["x"; MAX_HINT_ARGS];
        many.extend(["--root", "/late"]);
        assert!(hint_paths(&args(&many)).is_empty());
        assert_eq!(
            hint_paths(&args(&[
                "--root=/a",
                "--manifest-path",
                "/b/Cargo.toml",
                "--root"
            ])),
            [PathBuf::from("/a"), PathBuf::from("/b/Cargo.toml")]
        );
    }

    #[test]
    fn an_oversized_argument_is_dropped_after_pairing_not_before() {
        let huge = "a".repeat(MAX_HINT_ARG_BYTES + 1);
        assert_eq!(
            hint_paths(&args(&["--root", &huge, "--repo", "/q"])),
            [PathBuf::from("/q")]
        );
        assert!(hint_paths(&args(&["--root", &huge])).is_empty());
    }

    #[test]
    fn argument_reads_are_capped_while_they_are_materialised() {
        let mut raw = Vec::new();
        for i in 0..(MAX_HINT_ARGS + 10) {
            raw.extend(format!("a{i}").as_bytes());
            raw.push(0);
        }
        raw.extend(vec![b'z'; MAX_HINT_ARG_BYTES + 1]);
        raw.push(0);
        let argv = split_cmdline_within(&raw, Some((MAX_HINT_ARGS, MAX_HINT_ARG_BYTES)));
        assert_eq!(argv.len(), MAX_HINT_ARGS);
        let big = [
            b"--root\0".as_slice(),
            &vec![b'z'; MAX_HINT_ARG_BYTES + 1],
            b"\0--repo\0/q\0",
        ]
        .concat();
        let argv = split_cmdline_within(&big, Some((MAX_HINT_ARGS, MAX_HINT_ARG_BYTES)));
        assert_eq!(argv, ["--root", "", "--repo", "/q"]);
        assert_eq!(split_cmdline_within(&big, None).len(), 4);
    }

    #[test]
    fn tool_servers_are_told_by_an_mcp_word_not_by_a_name_list() {
        let server = |a: &[&str]| is_tool_server(&args(a));
        assert!(server(&["devmap", "--root", "/r", "mcp"]));
        assert!(server(&["devcouncil", "mcp-server"]));
        assert!(server(&["/Users/x/.cargo/bin/gitpulse-mcp"]));
        assert!(server(&["node", "mcp/dist/index.js", "--mode=notebook"]));
        assert!(server(&["node", "/x/scholarlm-mcp.mjs"]));
        assert!(server(&["npm exec chrome-devtools-mcp@latest"]));
        assert!(!server(&[
            "cargo",
            "build",
            "--manifest-path",
            "/Users/x/mcp/Cargo.toml"
        ]));
        assert!(!server(&["git", "status"]));
        assert!(!server(&["/bin/zsh", "-l"]));
        assert!(!server(&["rustc", "--crate-name", "mcpish"]));
    }

    #[test]
    fn cargo_test_binaries_and_test_runners_are_identified_accurately() {
        assert!(is_cargo_test_binary(&args(&[
            "/repo/target/debug/deps/waylode_lib-1a2b3c4d5e6f7890",
            "--nocapture",
        ])));
        assert!(is_cargo_test_binary(&args(&[
            r"C:\repo\target\debug\deps\waylode_lib-1a2b3c4d5e6f7890.exe",
        ])));
        assert!(!is_cargo_test_binary(&args(&[
            "/repo/target/debug/waylode",
        ])));
        assert!(!is_cargo_test_binary(&args(&[
            "/repo/target/debug/deps/not_a_hash-1234",
        ])));
        assert!(!is_cargo_test_binary(&[]));

        for runner in [
            &["cargo", "test", "--manifest-path", "/r/Cargo.toml"][..],
            &["cargo", "+nightly", "test", "--lib"][..],
            &["cargo", "nextest", "run"][..],
            &["go", "test", "./..."][..],
            &["pytest", "-q"][..],
            &["vitest", "run"][..],
            &["bun", "test"][..],
            &["npm", "test"][..],
            &["pnpm", "test"][..],
        ] {
            assert!(is_test_runner_command(&args(runner)), "{runner:?}");
        }
        for non_runner in [
            &["cargo", "build", "--manifest-path", "/r/Cargo.toml"][..],
            &["cargo", "check", "--test", "foo"][..],
            &["git", "status"][..],
            &["/bin/zsh", "-l"][..],
        ] {
            assert!(!is_test_runner_command(&args(non_runner)), "{non_runner:?}");
        }
    }

    #[test]
    fn stop_pids_cargo_test_binaries_and_test_runners_bound_descendant_attribution() {
        let tmp = tempfile::tempdir().unwrap();
        let main_repo = checkout(tmp.path(), "MainRepo");
        let self_repo = checkout(tmp.path(), "SelfRepo");
        let agent_repo = checkout(tmp.path(), "AgentRepo");
        let sandbox_repo = checkout(tmp.path(), "SandboxRepo");
        let cargo_bin_repo = checkout(tmp.path(), "CargoBinRepo");
        let manifest = main_repo.join("Cargo.toml");
        std::fs::write(&manifest, "").unwrap();
        let manifest_str = manifest.to_string_lossy().into_owned();

        // IDE (60496) -> language_server (60567)
        //   -> 61000: `cargo test --manifest-path <main_repo>/Cargo.toml` (counted itself, NOT expanded)
        //        -> 61001: `git status` in <sandbox_repo> (must NOT be visited!)
        //   -> 62000: `/.../deps/waylode_lib-0123456789abcdef` in <cargo_bin_repo> (neither counted nor expanded)
        //        -> 62001: `git status` in <sandbox_repo> (must NOT be visited!)
        //   -> 63000: excluded self PID running in <self_repo> (neither counted nor expanded)
        //        -> 63001: `git status` in <sandbox_repo> (must NOT be visited!)
        //   -> 64000: non-IDE-hosted Claude row in `/` with child 64001 in <agent_repo> (must NOT leak into IDE)
        let mut table = SessionTable::from(vec![
            agent_row(60496, 1, 100, AgentKind::Antigravity),
            agent_row(60567, 60496, 101, AgentKind::Antigravity),
            SessionRow {
                pid: 64000,
                ppid: 60567,
                start_us: 102,
                kind: AgentKind::Claude,
                ide_hosted: false,
                launch: None,
            },
        ]);
        let mut fx = ProcFixture::default();
        fx.cwds.insert(60496, PathBuf::from("/"));
        fx.cwds.insert(60567, PathBuf::from("/"));
        fx.cwds.insert(64000, PathBuf::from("/"));

        fx.add(
            &mut table,
            61000,
            60567,
            "/",
            &["cargo", "test", "--manifest-path", &manifest_str],
        );
        fx.add(
            &mut table,
            61001,
            61000,
            sandbox_repo.to_str().unwrap(),
            &["git", "status"],
        );
        fx.add(
            &mut table,
            62000,
            60567,
            cargo_bin_repo.to_str().unwrap(),
            &["/repo/target/debug/deps/waylode_lib-0123456789abcdef"],
        );
        fx.add(
            &mut table,
            62001,
            62000,
            sandbox_repo.to_str().unwrap(),
            &["git", "status"],
        );
        fx.add(
            &mut table,
            63000,
            60567,
            self_repo.to_str().unwrap(),
            &["git", "status"],
        );
        fx.add(
            &mut table,
            63001,
            63000,
            sandbox_repo.to_str().unwrap(),
            &["git", "status"],
        );
        fx.add(
            &mut table,
            64001,
            64000,
            agent_repo.to_str().unwrap(),
            &["git", "status"],
        );

        let (cwds, workspace_roots) = session_cwds_and_roots(
            &table.rows,
            &table.links,
            Some(63000),
            &|pid| fx.cwd(pid),
            &mut |pid| fx.argvs.get(&pid).cloned(),
        );
        table.cwds = cwds;
        table.workspace_roots = workspace_roots;
        let result = assemble_scan_with_roots(table, |pid| fx.cwd(pid), None).unwrap();

        let ide = result
            .scan
            .sessions
            .iter()
            .find(|s| s.pid == 60496)
            .expect("IDE session");
        assert_eq!(ide.cwd.as_deref(), Some(canon(&main_repo).as_str()));
        let roots = result
            .workspace_roots
            .get(&60496)
            .expect("IDE workspace roots");
        assert_eq!(roots, &[main_repo.canonicalize().unwrap()]);
    }

    #[test]
    fn argument_reads_are_limited_to_names_and_paths_that_could_be_agents() {
        assert!(name_selects_procargs("claude"));
        assert!(name_selects_procargs("codex"));
        assert!(name_selects_procargs("grok"));
        assert!(!name_selects_procargs("grok-helper"));
        assert!(name_selects_procargs("node"));
        assert!(name_selects_procargs("node20"));
        assert!(name_selects_procargs("bun"));
        assert!(!name_selects_procargs("Claude"));
        assert!(!name_selects_procargs("codex-code-mode-host"));
        assert!(!name_selects_procargs("git"));
        assert!(name_wants_resolved_path(""));
        assert!(name_wants_resolved_path("2.1.296"));
        assert!(name_wants_resolved_path("2.1.296-1"));
        assert!(!name_wants_resolved_path("1Password"));
        assert!(!name_wants_resolved_path("claude"));
        assert!(!name_wants_resolved_path(&"1".repeat(33)));
        assert!(path_selects_procargs(CLAUDE));
        assert!(path_selects_procargs("/opt/homebrew/bin/node"));
        assert!(path_selects_procargs("/usr/local/bin/bun"));
        assert!(!path_selects_procargs("/usr/bin/git"));
        assert!(!path_selects_procargs(
            "/Applications/Claude.app/Contents/MacOS/Claude"
        ));
        assert!(!path_selects_procargs(
            "/Users/me/.codex/packages/standalone/current/bin/codex-code-mode-host"
        ));
        assert!(matches!(
            session_probe("node", || None),
            Some(SessionProbe::Args)
        ));
        assert!(matches!(
            session_probe("2.1.296", || Some(CLAUDE.into())),
            Some(SessionProbe::ArgsOf(_))
        ));
        assert!(session_probe("git", || Some("/usr/bin/git".into())).is_none());
        assert!(session_probe("Claude", || {
            Some("/Applications/Claude.app/Contents/MacOS/Claude".into())
        })
        .is_none());
        assert!(session_probe("2.1.0", || Some("/opt/tool/versions/2.1.0".into())).is_none());
    }

    /// A scan that could not read the table is an error, never "no sessions".
    #[test]
    fn a_session_scan_that_could_not_read_the_table_is_an_error() {
        let err = sessions_from_read(Err("denied".into()), |_| None).unwrap_err();
        assert!(err.contains("denied"), "{err}");
    }

    #[test]
    fn a_wrapper_target_is_not_a_second_session_and_the_launch_id_names_the_tree() {
        let rows = vec![
            SessionRow {
                pid: 10,
                ppid: 1,
                start_us: 5,
                kind: AgentKind::Claude,
                ide_hosted: false,
                launch: LaunchKey::from_env(["GITPULSE_SESSION_ID=term-9"]),
            },
            // The native binary a shim exec'd: same kind, direct child.
            SessionRow {
                pid: 11,
                ppid: 10,
                start_us: 6,
                kind: AgentKind::Claude,
                ide_hosted: false,
                launch: None,
            },
            // A shell is not a candidate, so this Claude is its own session.
            SessionRow {
                pid: 21,
                ppid: 20,
                start_us: 8,
                kind: AgentKind::Claude,
                ide_hosted: false,
                launch: None,
            },
            SessionRow {
                pid: 30,
                ppid: 1,
                start_us: 9,
                kind: AgentKind::Codex,
                ide_hosted: false,
                launch: LaunchKey::from_env(["GITPULSE_RUN_ID=run-3"]),
            },
        ];
        let sessions = sessions_from_read(Ok(rows.into()), |pid| {
            (pid == 10).then(|| std::path::PathBuf::from("/repo"))
        })
        .unwrap();
        let pids: Vec<i32> = sessions.iter().map(|session| session.pid).collect();
        assert_eq!(pids, [10, 21, 30]);
        let launched = sessions.iter().find(|session| session.pid == 10).unwrap();
        assert_eq!(launched.tree.as_deref(), Some("session:term-9"));
        assert_eq!(launched.cwd.as_deref(), Some("/repo"));
        assert_eq!(launched.members, 1);
        assert!(matches!(
            launched.footprint,
            Reading::Unavailable(Why::Unsupported)
        ));
        assert_eq!(
            sessions
                .iter()
                .find(|session| session.pid == 30)
                .unwrap()
                .tree
                .as_deref(),
            Some("run:run-3")
        );
        assert!(sessions
            .iter()
            .find(|session| session.pid == 21)
            .unwrap()
            .cwd
            .is_none());
    }

    #[test]
    fn more_sessions_than_the_scan_will_describe_is_an_error() {
        // Parents are not candidates, so none of these is a wrapper target.
        let rows: Vec<SessionRow> = (1..=i32::try_from(MAX_SESSIONS).unwrap() + 1)
            .map(|pid| SessionRow {
                pid,
                ppid: 0,
                start_us: 1,
                kind: AgentKind::Claude,
                ide_hosted: false,
                launch: None,
            })
            .collect();
        let err = sessions_from_read(Ok(rows.into()), |_| None).unwrap_err();
        assert!(err.contains("more than"), "{err}");
    }

    fn agent_row(pid: i32, ppid: i32, start_us: u64, kind: AgentKind) -> SessionRow {
        SessionRow {
            pid,
            ppid,
            start_us,
            kind,
            ide_hosted: kind.is_ide_hosted(),
            launch: None,
        }
    }

    /// A table with the rows and the non-candidate processes between them,
    /// as `(pid, ppid, start_us)`.
    fn table_with(rows: Vec<SessionRow>, others: &[(i32, i32, u64)]) -> SessionTable {
        let mut table = SessionTable::from(rows);
        for &(pid, ppid, start_us) in others {
            table.links.insert(pid, ProcLink { ppid, start_us });
        }
        table
    }

    fn parents_of(table: SessionTable) -> Vec<(i32, Option<i32>)> {
        sessions_from_read(Ok(table), |_| None)
            .unwrap()
            .iter()
            .map(|session| (session.pid, session.parent_pid))
            .collect()
    }

    /// The lineage a flat session list throws away: a Claude started by a tool
    /// call of another Claude sits under a shell, and the shell is not an
    /// agent, so the parent is found by walking through it.
    #[test]
    fn a_session_started_under_a_shell_names_the_session_above_it() {
        let table = table_with(
            vec![
                agent_row(80, 1, 100, AgentKind::Claude),
                agent_row(100, 90, 300, AgentKind::Claude),
            ],
            &[(1, 0, 1), (90, 85, 200), (85, 80, 150)],
        );
        assert_eq!(parents_of(table), [(80, None), (100, Some(80))]);
    }

    #[test]
    fn caller_identity_picks_nearest_agent_ancestor_and_rejects_pid_reuse() {
        // Coordinator (80) -> wrapper shell (85) -> subagent (100) -> shell (110) -> server (120)
        // Sibling (200) sits under init (1).
        let table = table_with(
            vec![
                agent_row(80, 1, 100, AgentKind::Claude),
                agent_row(100, 85, 300, AgentKind::Claude),
                agent_row(200, 1, 150, AgentKind::Codex),
            ],
            &[(1, 0, 1), (85, 80, 200), (110, 100, 400), (120, 110, 500)],
        );
        let scan = scan_from_read(Ok(table), |_| None, 120, None).unwrap();
        assert_eq!(
            scan.caller,
            Some(CallerIdentity {
                pid: 100,
                start_us: 300,
            })
        );

        // PID reuse: agent 80 started *after* shell 90 (start_us 900 > 200).
        let reused = table_with(
            vec![agent_row(80, 1, 900, AgentKind::Claude)],
            &[(1, 0, 1), (90, 80, 200), (120, 90, 500)],
        );
        let scan = scan_from_read(Ok(reused), |_| None, 120, None).unwrap();
        assert_eq!(scan.caller, None);

        // Direct agent parent via fallback link (caller not in table.links) and reparented-to-init.
        let direct = table_with(vec![agent_row(80, 1, 100, AgentKind::Claude)], &[(1, 0, 1)]);
        let scan = scan_from_read(Ok(direct), |_| None, 999, Some((80, 200))).unwrap();
        assert_eq!(
            scan.caller,
            Some(CallerIdentity {
                pid: 80,
                start_us: 100,
            })
        );

        let orphan = table_with(vec![agent_row(80, 1, 100, AgentKind::Claude)], &[(1, 0, 1)]);
        let scan = scan_from_read(Ok(orphan), |_| None, 999, Some((1, 200))).unwrap();
        assert_eq!(scan.caller, None);
    }

    /// A direct same-kind child is a wrapper target and still not a second
    /// session; sessions below it belong to the session it wraps.
    #[test]
    fn a_wrapper_target_is_walked_through_and_never_reported_as_a_parent() {
        let table = table_with(
            vec![
                agent_row(10, 1, 100, AgentKind::Codex),
                agent_row(11, 10, 110, AgentKind::Codex),
                agent_row(13, 12, 130, AgentKind::Claude),
            ],
            &[(12, 11, 120)],
        );
        assert_eq!(parents_of(table), [(10, None), (13, Some(10))]);
    }

    /// A different kind directly under an agent is a session of its own, and
    /// its parent is that agent.
    #[test]
    fn a_different_kind_directly_under_an_agent_is_a_child_session() {
        let table = table_with(
            vec![
                agent_row(10, 1, 100, AgentKind::Claude),
                agent_row(11, 10, 110, AgentKind::Codex),
            ],
            &[],
        );
        assert_eq!(parents_of(table), [(10, None), (11, Some(10))]);
    }

    /// A pid the kernel gave to a newer process is not the child's parent: the
    /// real one exited and the child was reparented. Reading the stranger as
    /// the parent would attach this session to someone else's tree.
    #[test]
    fn a_parent_that_started_after_its_child_is_a_reused_pid() {
        let table = table_with(
            vec![
                agent_row(80, 1, 900, AgentKind::Claude),
                agent_row(100, 90, 300, AgentKind::Claude),
            ],
            &[(90, 80, 200)],
        );
        // 90 is older than 100 and its own parent 80 started at 900, after 90.
        assert_eq!(parents_of(table), [(80, None), (100, None)]);
        let direct = table_with(
            vec![
                agent_row(80, 1, 900, AgentKind::Codex),
                agent_row(100, 80, 300, AgentKind::Claude),
            ],
            &[],
        );
        assert_eq!(parents_of(direct), [(80, None), (100, None)]);
    }

    /// An unread start time proves nothing either way, so the link stands.
    #[test]
    fn an_unread_start_time_does_not_cut_the_chain() {
        let table = table_with(
            vec![
                agent_row(80, 1, 0, AgentKind::Claude),
                agent_row(100, 90, 300, AgentKind::Claude),
            ],
            &[(90, 80, 0)],
        );
        assert_eq!(parents_of(table), [(80, None), (100, Some(80))]);
    }

    /// Missing parents, launchd and a parent cycle that never reaches a
    /// session all end the walk with no ancestor, in bounded time.
    #[test]
    fn a_missing_parent_or_a_cycle_ends_the_walk_with_no_ancestor() {
        let table = table_with(
            vec![
                agent_row(100, 999, 300, AgentKind::Claude),
                agent_row(101, 1, 300, AgentKind::Claude),
                agent_row(102, 50, 300, AgentKind::Claude),
                agent_row(103, 52, 300, AgentKind::Claude),
            ],
            &[(1, 0, 1), (50, 51, 100), (51, 50, 100), (52, 52, 100)],
        );
        assert_eq!(
            parents_of(table),
            [(100, None), (101, None), (102, None), (103, None)]
        );
    }

    /// The sampler's scan reads the same lineage from its own table.
    #[test]
    fn the_sampler_scan_names_a_sessions_agent_ancestor_too() {
        let (mut scan, _) = scanner(vec![
            P {
                start_us: 100,
                ..p(20, 1, CLAUDE)
            },
            P {
                start_us: 200,
                ..p(21, 20, "/bin/zsh")
            },
            P {
                start_us: 300,
                ..p(22, 21, CLAUDE)
            },
            // The wrapper target of 22 is not a session, so not a parent.
            P {
                start_us: 310,
                ..p(23, 22, CLAUDE)
            },
            P {
                start_us: 400,
                ..p(24, 23, "/bin/sh")
            },
            P {
                start_us: 500,
                ..p(25, 24, CLAUDE)
            },
        ]);
        let view = scan.scan(&ctx(5_000));
        let parents: Vec<(i32, Option<i32>)> = view
            .sessions
            .iter()
            .map(|session| (session.pid, session.parent_pid))
            .collect();
        assert_eq!(
            parents,
            [(20, None), (22, Some(20)), (25, Some(22))],
            "{view:?}"
        );
    }

    #[test]
    fn unreadable_arguments_still_count_a_resolved_agent_without_a_tree() {
        let row = session_row(7, 1, 4, SessionProbe::ArgsOf(CLAUDE.into()), None, || None).unwrap();
        let sessions = sessions_from_read(Ok(vec![row].into()), |_| {
            Some(std::path::PathBuf::from("/r"))
        })
        .unwrap();
        assert_eq!(sessions.len(), 1);
        assert!(sessions[0].tree.is_none());
        assert_eq!(sessions[0].kind, AgentKind::Claude);
        assert!(matches!(
            sessions[0].footprint,
            Reading::Unavailable(Why::Unsupported)
        ));
    }

    #[test]
    fn readable_arguments_that_are_not_an_agent_are_not_rescued_by_the_path() {
        let row = session_row(
            7,
            1,
            4,
            SessionProbe::ArgsOf("/opt/homebrew/bin/node".into()),
            Some((
                "/opt/homebrew/bin/node".into(),
                vec!["/opt/homebrew/bin/node".into(), "/srv/app/server.js".into()],
                None,
            )),
            || Some(CLAUDE.into()),
        );
        assert!(row.is_none());
    }

    #[test]
    fn launch_ids_come_from_the_environment_and_bad_ones_are_ignored() {
        let key = LaunchKey::from_env([
            "PATH=/bin",
            "GITPULSE_RUN_ID=run-7",
            "GITPULSE_SESSION_ID=term-1-2",
        ])
        .unwrap();
        assert_eq!(key.tree().as_deref(), Some("run:run-7"));
        let waylode_wins = LaunchKey::from_env([
            "GITPULSE_RUN_ID=old-run",
            "WAYLODE_RUN_ID=new-run",
            "GITPULSE_SESSION_ID=old-term",
            "WAYLODE_SESSION_ID=new-term",
        ])
        .unwrap();
        assert_eq!(waylode_wins.tree().as_deref(), Some("run:new-run"));
        let waylode_session = LaunchKey::from_env(["WAYLODE_SESSION_ID=wterm-1"]).unwrap();
        assert_eq!(waylode_session.tree().as_deref(), Some("session:wterm-1"));
        let session = LaunchKey::from_env(["GITPULSE_SESSION_ID=term-1-2"]).unwrap();
        assert_eq!(session.tree().as_deref(), Some("session:term-1-2"));
        let long = format!("GITPULSE_RUN_ID={}", "x".repeat(MAX_ID_CHARS + 1));
        for bad in [
            "GITPULSE_RUN_ID=",
            "GITPULSE_RUN_ID=a b",
            long.as_str(),
            "GITPULSE_RUN_IDX=1",
        ] {
            assert_eq!(LaunchKey::from_env([bad]), None, "{bad}");
        }
    }

    /// The defect this card fixes: sessions counted by executable, launched
    /// and observed apart, one session per topmost process.
    #[test]
    fn sessions_are_counted_by_executable_launched_and_observed_apart() {
        let (mut scan, _) = scanner(vec![
            p(10, 1, "/Applications/GitPulse.app/Contents/MacOS/gitpulse"),
            // A GitPulse terminal running claude, with its MCP child.
            P {
                env: &["GITPULSE_SESSION_ID=term-10-1"],
                ..p(20, 10, "/bin/zsh")
            },
            P {
                env: &["GITPULSE_SESSION_ID=term-10-1"],
                ..p(21, 20, CLAUDE)
            },
            P {
                env: &["GITPULSE_SESSION_ID=term-10-1"],
                ..p(22, 21, "/Users/me/.cargo/bin/gitpulse-mcp")
            },
            // A task attempt.
            P {
                env: &["GITPULSE_SESSION_ID=term-10-2", "GITPULSE_RUN_ID=run-9"],
                ..p(30, 10, CLAUDE)
            },
            // A claude in some other terminal, and the binary its shim
            // exec'd as a child: one session.
            p(40, 1, "/Applications/iTerm.app/Contents/MacOS/iTerm2"),
            p(41, 40, CLAUDE),
            p(42, 41, "/Users/me/.local/bin/claude"),
            // A claude run from a shell inside that session: its own session.
            p(43, 41, "/bin/zsh"),
            p(44, 43, CLAUDE),
            // Codex outside GitPulse.
            p(
                50,
                1,
                "/Users/me/.codex/packages/standalone/current/bin/codex",
            ),
            // Another user's claude is not this user's session.
            P {
                uid: 0,
                ..p(60, 1, CLAUDE)
            },
        ]);
        let view = scan.scan(&ctx(5_000));
        assert!(view.ok);
        assert_eq!(
            view.claude,
            SessionCount {
                launched: 2,
                observed: 2
            }
        );
        assert_eq!(
            view.codex,
            SessionCount {
                launched: 0,
                observed: 1
            }
        );
        let pids: Vec<i32> = view.sessions.iter().map(|s| s.pid).collect();
        assert_eq!(pids, [21, 30, 41, 44, 50]);
        let task = view.sessions.iter().find(|s| s.pid == 30).unwrap();
        assert_eq!(task.run_id.as_deref(), Some("run-9"));
        assert_eq!(task.tree.as_deref(), Some("run:run-9"));
        // 41's subtree is itself, 42 and the shell 43; 44 is its own.
        let observed = view.sessions.iter().find(|s| s.pid == 41).unwrap();
        assert_eq!(observed.members, 3);
        assert_eq!(observed.footprint, Reading::Value(300));
    }

    /// Agents that have no per-kind field still count somewhere, so the
    /// counts add up to every session the scan found.
    #[test]
    fn sessions_of_other_kinds_are_counted_in_other() {
        let (mut scan, _) = scanner(vec![
            p(10, 1, CLAUDE),
            p(20, 1, "/usr/local/bin/manvi"),
            p(30, 1, "/usr/local/bin/antigravity"),
            p(40, 1, "/usr/local/bin/devcouncil"),
        ]);
        let view = scan.scan(&ctx(5_000));
        let total = |c: SessionCount| c.launched + c.observed;
        assert_eq!(
            total(view.claude) + total(view.codex) + total(view.other),
            u32::try_from(view.sessions.len()).unwrap()
        );
        assert_eq!(
            view.other,
            SessionCount {
                launched: 0,
                observed: 3
            }
        );
    }

    /// A launched tree keeps a child that was reparented to launchd, through
    /// the launch id in that child's own environment.
    #[test]
    fn a_reparented_child_stays_in_its_launched_tree() {
        let (mut scan, _) = scanner(vec![
            p(10, 1, "/Applications/GitPulse.app/Contents/MacOS/gitpulse"),
            P {
                env: &["GITPULSE_RUN_ID=run-1"],
                footprint: Reading::Value(1_000),
                ..p(20, 10, CLAUDE)
            },
            // Was 20's grandchild; its parent exited and launchd adopted it.
            P {
                env: &["GITPULSE_RUN_ID=run-1"],
                footprint: Reading::Value(70_000),
                ..p(25, 1, "/opt/homebrew/bin/go")
            },
            // An attached platform binary with no visible environment: the
            // ppid walk still finds the tree.
            P {
                footprint: Reading::Value(5),
                ..p(21, 20, "/bin/sh")
            },
            // A detached one is lost to it, as documented.
            P {
                footprint: Reading::Value(7),
                ..p(26, 1, "/usr/bin/grep")
            },
        ]);
        let view = scan.scan(&ctx(5_000));
        let tree = view.trees.iter().find(|t| t.tree == "run:run-1").unwrap();
        assert_eq!(tree.members, 3, "{tree:?}");
        assert_eq!(tree.footprint, Reading::Value(71_005));
        assert_eq!(view.launched_footprint, Reading::Value(71_005));
    }

    #[test]
    fn an_unreadable_footprint_is_counted_unreadable_never_zero() {
        let (mut scan, _) = scanner(vec![
            P {
                env: &["GITPULSE_RUN_ID=r"],
                footprint: Reading::Unavailable(Why::Unreadable),
                ..p(20, 1, CLAUDE)
            },
            P {
                env: &["GITPULSE_RUN_ID=s"],
                footprint: Reading::Unavailable(Why::Unreadable),
                ..p(30, 1, CLAUDE)
            },
            P {
                env: &["GITPULSE_RUN_ID=s"],
                footprint: Reading::Value(9),
                ..p(31, 30, "/bin/x")
            },
        ]);
        let view = scan.scan(&ctx(5_000));
        assert_eq!(view.unreadable, 2);
        let r = view.trees.iter().find(|t| t.tree == "run:r").unwrap();
        assert_eq!(r.footprint, Reading::Unavailable(Why::Unreadable));
        let s = view.trees.iter().find(|t| t.tree == "run:s").unwrap();
        assert_eq!((s.footprint, s.unreadable_members), (Reading::Value(9), 1));
    }

    #[test]
    fn disk_write_rates_need_a_baseline_and_count_only_new_bytes() {
        let (mut scan, facts) = scanner(vec![P {
            env: &["GITPULSE_RUN_ID=w"],
            written: 1_000_000,
            ..p(20, 1, CLAUDE)
        }]);
        let first = scan.scan(&ctx(10_000_000));
        // Bytes written before the sampler started are not a rate.
        assert_eq!(first.launched_write_rate, Reading::Unavailable(Why::NotYet));
        {
            let mut f = facts.lock().unwrap();
            f[0].written = Reading::Value(1_000_000 + 100_000_000);
            // A child born after the first tick: all its bytes are new.
            f.extend(facts_of(vec![P {
                env: &["GITPULSE_RUN_ID=w"],
                written: 20_000_000,
                start_us: 11_000_000,
                ..p(21, 20, "/bin/dd")
            }]));
        }
        let second = scan.scan(&ctx(12_000_000));
        // 120 MB over 2 s.
        assert_eq!(second.launched_write_rate, Reading::Value(60_000_000));
        assert_eq!(second.max_tree_write_rate, Reading::Value(60_000_000));
        // A process gone between ticks takes its bytes with it; a counter
        // that went down never produces a negative rate.
        facts.lock().unwrap().truncate(1);
        facts.lock().unwrap()[0].written = Reading::Value(5);
        let third = scan.scan(&ctx(14_000_000));
        assert_eq!(third.launched_write_rate, Reading::Value(0));
    }

    /// The session's write rate is the same sum its footprint is: its own
    /// process and what is attached below it, each process in one session.
    #[test]
    fn a_sessions_write_rate_counts_its_descendants_once_where_its_footprint_lands() {
        let (mut scan, facts) = scanner(vec![
            // An observed session with a shell and a build under it.
            p(20, 1, CLAUDE),
            p(21, 20, "/bin/sh"),
            p(22, 21, "/usr/bin/rustc"),
            // A Claude started in that shell is a session of its own.
            p(30, 21, CLAUDE),
            p(31, 30, "/bin/dd"),
            // A launched session: its tree and its session are the same set.
            P {
                env: &["GITPULSE_RUN_ID=w"],
                ..p(40, 1, CLAUDE)
            },
            P {
                env: &["GITPULSE_RUN_ID=w"],
                ..p(41, 40, "/bin/dd")
            },
        ]);
        let rate_of = |view: &ProcView, pid: i32| {
            view.sessions
                .iter()
                .find(|s| s.pid == pid)
                .unwrap_or_else(|| panic!("no session {pid}: {:?}", view.sessions))
                .write_rate
        };
        let first = scan.scan(&ctx(10_000_000));
        for pid in [20, 30, 40] {
            assert_eq!(rate_of(&first, pid), Reading::Unavailable(Why::NotYet));
        }
        {
            let mut f = facts.lock().unwrap();
            for (pid, bytes) in [
                (20, 10_000_000),
                (21, 20_000_000),
                (22, 30_000_000),
                (30, 40_000_000),
                (31, 50_000_000),
                (40, 8_000_000),
                (41, 12_000_000),
            ] {
                f.iter_mut().find(|r| r.pid == pid).unwrap().written = Reading::Value(bytes);
            }
            // Born after the first tick: all its bytes are new, and they are
            // the outer session's.
            f.extend(facts_of(vec![P {
                written: 4_000_000,
                start_us: 11_000_000,
                ..p(23, 20, "/usr/bin/cc")
            }]));
        }
        let second = scan.scan(&ctx(12_000_000));
        // 10 + 20 + 30 + 4 MB over 2 s; the nested session's bytes are its own.
        assert_eq!(rate_of(&second, 20), Reading::Value(32_000_000));
        assert_eq!(rate_of(&second, 30), Reading::Value(45_000_000));
        let launched = rate_of(&second, 40);
        assert_eq!(launched, Reading::Value(10_000_000));
        let tree = second.trees.iter().find(|t| t.tree == "run:w").unwrap();
        assert_eq!(tree.write_rate, launched);
        // Every written byte is in exactly one session.
        let total: u64 = second
            .sessions
            .iter()
            .map(|s| s.write_rate.value().unwrap())
            .sum();
        assert_eq!(total, 87_000_000);
        // A member gone between ticks takes its bytes with it.
        facts.lock().unwrap().retain(|r| r.pid != 22);
        let third = scan.scan(&ctx(14_000_000));
        assert_eq!(rate_of(&third, 20), Reading::Value(0));
    }

    #[test]
    fn tree_cpu_rate_is_a_delta_and_unreadable_on_first_tick() {
        let (mut scan, facts) = scanner(vec![P {
            env: &["GITPULSE_RUN_ID=c"],
            cpu_ns: 5_000_000_000,
            ..p(20, 1, CLAUDE)
        }]);
        let first = scan.scan(&ctx(10_000_000));
        // CPU used before the sampler started is not a rate.
        let tree = |view: &ProcView| {
            view.trees
                .iter()
                .find(|t| t.tree == "run:c")
                .unwrap()
                .cpu_rate
        };
        assert_eq!(tree(&first), Reading::Unavailable(Why::NotYet));
        assert_eq!(
            first.sessions[0].cpu_rate,
            Reading::Unavailable(Why::NotYet)
        );
        {
            let mut f = facts.lock().unwrap();
            f[0].cpu_ns = Reading::Value(6_000_000_000);
            // A child born after the first tick: all its CPU is new.
            f.extend(facts_of(vec![P {
                env: &["GITPULSE_RUN_ID=c"],
                cpu_ns: 500_000_000,
                start_us: 11_000_000,
                ..p(21, 20, "/usr/bin/cc")
            }]));
        }
        let second = scan.scan(&ctx(12_000_000));
        // 1.5 s of CPU over 2 s: three quarters of a core.
        assert_eq!(tree(&second), Reading::Value(750_000_000));
        assert_eq!(second.sessions[0].cpu_rate, Reading::Value(750_000_000));
        // A counter that went down is never a negative rate, and a member
        // whose CPU time cannot be read makes the sum unreadable, not zero.
        facts.lock().unwrap()[0].cpu_ns = Reading::Value(1);
        let third = scan.scan(&ctx(14_000_000));
        assert_eq!(tree(&third), Reading::Value(0));
        facts.lock().unwrap()[1].cpu_ns = Reading::Unavailable(Why::Unreadable);
        let fourth = scan.scan(&ctx(16_000_000));
        assert_eq!(tree(&fourth), Reading::Unavailable(Why::Unreadable));
        assert_eq!(
            fourth.sessions[0].cpu_rate,
            Reading::Unavailable(Why::Unreadable)
        );
    }

    #[test]
    fn foreign_top_excludes_gitpulse_and_its_trees_and_keeps_the_heaviest_five() {
        let mut rows = vec![
            P {
                footprint: Reading::Value(1 << 40),
                ..p(10, 1, "/Applications/GitPulse.app/Contents/MacOS/gitpulse")
            },
            P {
                footprint: Reading::Value(1 << 39),
                ..p(11, 10, "/usr/bin/git")
            },
            P {
                env: &["GITPULSE_RUN_ID=r"],
                footprint: Reading::Value(1 << 38),
                ..p(20, 1, CLAUDE)
            },
            P {
                footprint: Reading::Value(18 << 30),
                ..p(41, 1, CLAUDE)
            },
            P {
                uid: 0,
                footprint: Reading::Unavailable(Why::Unreadable),
                ..p(5, 1, "/kernel")
            },
        ];
        for (n, gib) in [
            (100, 1u64),
            (101, 12),
            (102, 6),
            (103, 3),
            (104, 9),
            (105, 2),
        ] {
            rows.push(P {
                footprint: Reading::Value(gib << 30),
                ..p(n, 1, "/Applications/Chrome")
            });
        }
        let (mut scan, _) = scanner(rows);
        let view = scan.scan(&ctx(5_000));
        let top: Vec<(i32, u64)> = view
            .foreign_top
            .iter()
            .map(|f| (f.pid, f.footprint >> 30))
            .collect();
        assert_eq!(top, [(41, 18), (101, 12), (104, 9), (102, 6), (103, 3)]);
        assert_eq!(view.foreign_top[0].session, Some(AgentKind::Claude));
        assert_eq!(view.largest_foreign, Reading::Value(18 << 30));
        assert_eq!(view.other_users, 1);
    }

    #[test]
    fn an_orphan_is_launchd_parented_spinning_long_in_a_checkout_and_nobodys() {
        let repo = tempfile::tempdir().unwrap();
        std::fs::create_dir(repo.path().join(".git")).unwrap();
        let inside = repo.path().join("src");
        std::fs::create_dir(&inside).unwrap();
        let elsewhere = tempfile::tempdir().unwrap();
        let hour = 3_600 * 1_000_000u64;
        let now = 100 * hour;
        let spinning = |pid| P {
            start_us: now - hour,
            cpu_ns: hour * 1000 * 9 / 10,
            ..p(pid, 1, "/usr/bin/grep")
        };
        let facts = Arc::new(Mutex::new(facts_of(vec![
            spinning(70),
            // Too young.
            P {
                start_us: now - hour / 4,
                ..spinning(71)
            },
            // Idle.
            P {
                cpu_ns: hour * 1000 / 10,
                ..spinning(72)
            },
            // Not in a checkout.
            spinning(73),
            // Still has a parent.
            P {
                ppid: 40,
                ..spinning(74)
            },
            // In a launched tree: card 4's, not this one's.
            P {
                env: &["GITPULSE_RUN_ID=r"],
                ..spinning(75)
            },
            // memguard is never an orphan to terminate.
            P {
                exec: "/Users/me/.local/bin/memguard",
                ..spinning(76)
            },
        ])));
        let mut cwds = HashMap::new();
        for pid in [70, 71, 72, 74, 75, 76] {
            cwds.insert(pid, inside.clone());
        }
        cwds.insert(73, elsewhere.path().to_path_buf());
        let mut scan = Scanner::new(Box::new(Fixture {
            facts,
            cwds,
            fds: HashMap::new(),
            fail: None,
        }));
        let view = scan.scan(&ctx(now));
        let pids: Vec<i32> = view.orphans.iter().map(|o| o.pid).collect();
        assert_eq!(pids, [70], "{:?}", view.orphans);
        let o = &view.orphans[0];
        assert_eq!(o.age_s, 3_600);
        assert!((o.cpu_ratio - 0.9).abs() < 1e-9);
        assert_eq!(Path::new(&o.checkout), repo.path());
    }

    #[test]
    fn memguard_health_warns_on_a_log_outside_library_logs_or_its_absence() {
        let log_dir = tempfile::tempdir().unwrap();
        let log = log_dir.path().join("memguard.log");
        std::fs::write(&log, "{}\n").unwrap();
        let facts = Arc::new(Mutex::new(vec![ProcFacts {
            pid: 68214,
            ppid: 1,
            uid: ME,
            start_us: 1,
            ident: Arc::new(Identity::new(
                "memguard".into(),
                Some("/Users/me/.local/bin/memguard".into()),
                [
                    "/Users/me/.local/bin/memguard",
                    "-cap-gib",
                    "32",
                    "-heartbeat",
                    "1h",
                ]
                .map(String::from)
                .to_vec(),
                None,
            )),
            footprint: Reading::Value(1),
            written: Reading::Value(0),
            cpu_ns: Reading::Value(0),
        }]));
        let mut fds = HashMap::new();
        fds.insert((68214, 1), log.to_string_lossy().into_owned());
        let mut scan = Scanner::new(Box::new(Fixture {
            facts: facts.clone(),
            cwds: HashMap::new(),
            fds,
            fail: None,
        }));
        let now = now_us();
        let health = scan.scan(&ctx(now)).memguard;
        assert!(health.present && health.warn, "{health:?}");
        assert_eq!(health.flags, ["-cap-gib", "32", "-heartbeat", "1h"]);
        assert_eq!(health.heartbeat_interval_s, Some(3_600));
        assert!(matches!(health.heartbeat_age_s, Reading::Value(age) if age < 60));
        assert!(
            health.warnings[0].contains("outside ~/Library/Logs"),
            "{health:?}"
        );

        // Its log under ~/Library/Logs: green.
        let home = log_dir.path().to_path_buf();
        std::fs::create_dir_all(home.join("Library/Logs/memguard")).unwrap();
        let good = home.join("Library/Logs/memguard/memguard.log");
        std::fs::write(&good, "{}\n").unwrap();
        let mut fds = HashMap::new();
        fds.insert((68214, 1), good.to_string_lossy().into_owned());
        let mut scan = Scanner::new(Box::new(Fixture {
            facts: facts.clone(),
            cwds: HashMap::new(),
            fds,
            fail: None,
        }));
        let health = scan
            .scan(&ScanContext {
                home: Some(home),
                ..ctx(now)
            })
            .memguard;
        assert!(!health.warn, "{health:?}");

        // Gone: a warning, on a governed platform only.
        facts.lock().unwrap().clear();
        let mut gone = Scanner::new(Box::new(Fixture {
            facts,
            cwds: HashMap::new(),
            fds: HashMap::new(),
            fail: None,
        }));
        let absent = gone.scan(&ctx(now)).memguard;
        assert!(!absent.present && absent.warn);
        assert!(absent.warnings[0].contains("not running"));
        let ungoverned = gone
            .scan(&ScanContext {
                governed: false,
                ..ctx(now)
            })
            .memguard;
        assert!(!ungoverned.warn);
    }

    #[test]
    fn an_unreadable_table_is_a_failed_scan_not_an_empty_one() {
        let mut scan = Scanner::new(Box::new(Fixture {
            facts: Arc::new(Mutex::new(Vec::new())),
            cwds: HashMap::new(),
            fds: HashMap::new(),
            fail: Some("proc_listallpids: Operation not permitted".into()),
        }));
        let view = scan.scan(&ctx(1));
        assert!(!view.ok);
        assert_eq!(view.launched_footprint, Reading::Unavailable(Why::Failed));
        assert!(view.error.unwrap().contains("not permitted"));
    }

    #[test]
    fn a_parent_cycle_or_a_deep_chain_terminates() {
        let mut rows = vec![p(2, 3, "/bin/a"), p(3, 2, "/bin/b")];
        for pid in 100..400 {
            rows.push(p(pid, pid - 1, "/bin/c"));
        }
        rows.push(P {
            env: &["GITPULSE_RUN_ID=deep"],
            ..p(99, 1, "/bin/root")
        });
        let (mut scan, _) = scanner(rows);
        let view = scan.scan(&ctx(1));
        assert!(view.ok);
        let deep = view.trees.iter().find(|t| t.tree == "run:deep").unwrap();
        // Within MAX_DEPTH hops of the root, the memo carries the tree down.
        assert!(deep.members as usize > MAX_DEPTH, "{deep:?}");
    }

    /// Real: a fixture process carrying a run id, allocating 128 MiB (under
    /// the 512 MiB ceiling), started by a shell that exits at once — so
    /// launchd adopts it. The scan still attributes it, and its footprint, to
    /// its run's tree through its own environment.
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    #[test]
    fn real_reparented_fixture_is_attributed_to_its_run_with_its_footprint() {
        use crate::procguard::LockedSpawn;
        let dir = tempfile::tempdir().unwrap();
        let pidfile = dir.path().join("fixture.pid");
        let run_id = format!("run-fixture-{}", std::process::id());
        let (exe, args) = fixture_command();
        let status = std::process::Command::new("/bin/sh")
            .arg("-c")
            .arg("\"$0\" \"$@\" >/dev/null 2>&1 & exit 0")
            .arg(&exe)
            .args(&args)
            .env(
                FIXTURE_ENV,
                format!("sleep=30,alloc_mib=128,pidfile={}", pidfile.display()),
            )
            .env(RUN_ID_ENV, &run_id)
            .stdin(std::process::Stdio::null())
            .status_locked()
            .unwrap();
        assert!(status.success());
        let pid = fixture_pid(&pidfile);
        let me = i32::try_from(std::process::id()).unwrap();
        // The shell that started it has exited, so the fixture was adopted:
        // by launchd on macOS, and on Linux by pid 1 or whichever subreaper
        // (`systemd --user`, a container's init) the host has. Either way it
        // is out of this test's tree, so its own environment is the only way
        // back to its run.
        let adopted = (0..100).any(|_| {
            std::thread::sleep(std::time::Duration::from_millis(20));
            probe_one(pid).is_some_and(|f| {
                if cfg!(target_os = "macos") {
                    f.ppid == 1
                } else {
                    f.ppid > 0 && f.ppid != me
                }
            })
        });
        let mut scanner = Scanner::os();
        let view = scanner.scan(&ScanContext::here());
        kill_fixture(pid);
        assert!(adopted, "the fixture's starting shell never let go of it");
        let tree = view
            .trees
            .iter()
            .find(|t| t.run_id.as_deref() == Some(run_id.as_str()))
            .unwrap_or_else(|| panic!("no tree for {run_id}: {:?}", view.trees));
        assert_eq!(tree.members, 1, "{tree:?}");
        assert!(
            matches!(tree.footprint, Reading::Value(bytes) if bytes >= 128 << 20),
            "{tree:?}"
        );
    }

    /// Real: the scan describes every process the table lists, other users'
    /// included. `PROC_PIDTBSDINFO` refuses those with `EPERM`; before the
    /// short-info fallback a quarter of this host's table (232 of 943) was
    /// dropped and "other users" read 0, an undercount reported as complete.
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    #[test]
    fn real_scan_counts_other_users_processes_instead_of_dropping_them() {
        let mut listed = Vec::new();
        os::list_pids(&mut listed).unwrap();
        let view = Scanner::os().scan(&ScanContext::here());
        assert!(view.ok, "{:?}", view.error);
        // launchd / init, pid 1, is root's on every host this runs on.
        assert!(view.other_users >= 1, "{view:?}");
        // Processes come and go between the two reads; a whole class of them
        // missing does not.
        let floor = listed.len() * 9 / 10;
        assert!(
            view.processes as usize >= floor,
            "described {} of {} listed",
            view.processes,
            listed.len()
        );
    }

    /// A recycled pid: the same number, a later start. Its identity is read
    /// again, never inherited — so a pid a dead Claude held does not keep
    /// counting as a session once `sleep` (or anything else) is given it.
    #[test]
    fn a_recycled_pid_never_inherits_the_cached_identity() {
        let mut cache = IdentityCache::new();
        let reads = std::cell::Cell::new(0);
        let read = |exec: &str| {
            reads.set(reads.get() + 1);
            (
                Identity::new("x".into(), Some(exec.into()), Vec::new(), None),
                true,
            )
        };
        let first = cached_identity(&mut cache, 77, 1_000, "x", || read(CLAUDE));
        assert_eq!(first.kind, Some(AgentKind::Claude));
        // The same process, next tick: read once, reused.
        let again = cached_identity(&mut cache, 77, 1_000, "x", || read("/bin/sleep"));
        assert_eq!(again.kind, Some(AgentKind::Claude));
        assert_eq!(reads.get(), 1);
        // Same pid and start_us, but exec changed the process name: re-read.
        let execed = cached_identity(&mut cache, 77, 1_000, "sleep", || {
            reads.set(reads.get() + 1);
            (
                Identity::new("sleep".into(), Some("/bin/sleep".into()), Vec::new(), None),
                true,
            )
        });
        assert_eq!(execed.kind, None);
        assert_eq!(reads.get(), 2);
        // The pid recycled to a process that started later.
        let reused = cached_identity(&mut cache, 77, 2_000, "x", || read("/bin/sleep"));
        assert_eq!(reused.kind, None);
        assert_eq!(reads.get(), 3);
        // No start time to compare: never trusted from the cache.
        cached_identity(&mut cache, 88, 0, "x", || read(CLAUDE));
        cached_identity(&mut cache, 88, 0, "x", || read(CLAUDE));
        assert_eq!(reads.get(), 5);
        // An incomplete identity read (e.g. transient cmdline failure) is not
        // cached and is retried on the next scan.
        let incomplete = cached_identity(&mut cache, 99, 3_000, "node", || {
            reads.set(reads.get() + 1);
            (
                Identity::new(
                    "node".into(),
                    Some("/usr/bin/node".into()),
                    Vec::new(),
                    None,
                ),
                false,
            )
        });
        assert_eq!(incomplete.kind, None);
        let recovered = cached_identity(&mut cache, 99, 3_000, "node", || {
            reads.set(reads.get() + 1);
            (
                Identity::new(
                    "node".into(),
                    Some("/usr/bin/node".into()),
                    vec![
                        "node".into(),
                        "/opt/homebrew/lib/node_modules/@anthropic-ai/claude-code/cli.js".into(),
                    ],
                    None,
                ),
                true,
            )
        });
        assert_eq!(recovered.kind, Some(AgentKind::Claude));
        assert_eq!(reads.get(), 7);
    }

    #[test]
    fn go_durations_parse() {
        assert_eq!(go_duration_s("1h"), Some(3_600));
        assert_eq!(go_duration_s("2m30s"), Some(150));
        assert_eq!(go_duration_s("10s"), Some(10));
        assert_eq!(go_duration_s("1.5h"), None);
        assert_eq!(go_duration_s("0s"), None);
        assert_eq!(go_duration_s("h"), None);
        assert_eq!(go_duration_s("12"), None);
    }

    /// The signal guard reads the table through the same attribution the
    /// sampler uses: a hosted agent is hosted, a foreign one is not, a hosted
    /// child under it is in the tree, and arguments are read only for this
    /// user's processes.
    #[test]
    fn the_signal_table_marks_hosted_agents_and_reads_arguments_for_this_user_only() {
        let (mut scan, _) = scanner(vec![
            P {
                env: &["GITPULSE_SESSION_ID=s-1"],
                ..p(20, 1, CLAUDE)
            },
            p(21, 20, "/bin/sleep"),
            p(30, 1, CLAUDE),
            P {
                uid: 0,
                ..p(40, 1, "/usr/libexec/logd")
            },
        ]);
        let table = scan
            .table(|pid| Some(vec![format!("argv-of-{pid}")]))
            .expect("the fixture table reads");
        let row = |pid: i32| table.rows.iter().find(|r| r.pid == pid).unwrap();
        assert_eq!(table.me_uid, ME);
        assert!(row(20).hosted && row(20).agent == Some(AgentKind::Claude));
        assert!(
            row(21).hosted && row(21).agent.is_none(),
            "a child in the tree"
        );
        assert!(!row(30).hosted && row(30).agent == Some(AgentKind::Claude));
        assert_eq!(
            row(20).argv.as_deref(),
            Some(&["argv-of-20".to_string()][..])
        );
        assert!(
            row(40).argv.is_none(),
            "another user's arguments are not read, and so not claimed"
        );
        assert_eq!(row(40).uid, 0);
    }

    #[test]
    fn a_table_that_could_not_be_read_is_an_error_never_an_empty_table() {
        let mut scan = Scanner::new(Box::new(Fixture {
            facts: Arc::new(Mutex::new(Vec::new())),
            cwds: HashMap::new(),
            fds: HashMap::new(),
            fail: Some("the kernel said no".into()),
        }));
        let error = scan.table(|_| None).expect_err("a refused read");
        assert!(error.contains("the kernel said no"), "{error}");
    }

    #[test]
    fn the_uid_line_of_proc_status_gives_real_effective_and_saved() {
        let status = "Name:\tssh-agent\nUmask:\t0077\nState:\tS (sleeping)\n\
                      Uid:\t1001\t1002\t1003\t1002\nGid:\t1001\t1001\t1001\t1001\n";
        assert_eq!(
            parse_status_uids(status),
            Some(Creds {
                real: 1001,
                effective: 1002,
                saved: 1003
            })
        );
        for bad in [
            "",
            "Name:\tx\n",
            "Uid:\n",
            "Uid:\t1\t2\n",
            "Uid:\t1\tx\t3\t4\n",
            "Uid:\t-1\t2\t3\t4\n",
        ] {
            assert_eq!(parse_status_uids(bad), None, "{bad:?}");
        }
    }

    /// A source that reports credentials, and the executable the kernel runs,
    /// for some pids, and that can say its sender is root.
    struct WithCreds {
        inner: Fixture,
        creds: HashMap<i32, Creds>,
        exes: HashMap<i32, String>,
        root: bool,
        /// Reports the executable the kernel runs (Linux), so an unreadable
        /// one is an unknown identity.
        reports_exe: bool,
    }

    impl ProcSource for WithCreds {
        fn read(&mut self, out: &mut Vec<ProcFacts>) -> Result<(), String> {
            self.inner.read(out)
        }
        fn cwd(&self, pid: i32) -> Option<PathBuf> {
            self.inner.cwd(pid)
        }
        fn fd_path(&self, pid: i32, fd: i32) -> Reading<String> {
            self.inner.fd_path(pid, fd)
        }
        fn me_uid(&self) -> u32 {
            self.inner.me_uid()
        }
        fn creds(&self, pid: i32) -> Option<Creds> {
            self.creds.get(&pid).copied()
        }
        fn real_exe(&self, pid: i32) -> Option<String> {
            self.exes.get(&pid).cloned()
        }
        fn reports_real_exe(&self) -> bool {
            self.reports_exe
        }
        fn is_root(&self) -> bool {
            self.root
        }
    }

    /// The kernel makes `/proc/<pid>` root's for a process that is not
    /// dumpable, so a scan sees this user's own process as root's. The signal
    /// table takes the ids from the credentials instead, and reads the
    /// arguments of a process that is this user's by them.
    #[test]
    fn the_signal_table_takes_uids_from_credentials_not_from_the_proc_directory_owner() {
        let facts = Arc::new(Mutex::new(facts_of(vec![
            P {
                uid: 0,
                ..p(50, 1, "/usr/bin/ssh-agent")
            },
            P {
                uid: 0,
                ..p(51, 1, "/usr/libexec/logd")
            },
            p(52, 1, "/bin/sleep"),
        ])));
        let mut scan = Scanner::new(Box::new(WithCreds {
            inner: Fixture {
                facts,
                cwds: HashMap::new(),
                fds: HashMap::new(),
                fail: None,
            },
            creds: HashMap::from([
                (
                    50,
                    Creds {
                        real: ME,
                        effective: ME,
                        saved: ME,
                    },
                ),
                (
                    51,
                    Creds {
                        real: 0,
                        effective: 0,
                        saved: 0,
                    },
                ),
                (
                    52,
                    Creds {
                        real: ME,
                        effective: 7,
                        saved: 9,
                    },
                ),
            ]),
            exes: HashMap::new(),
            root: false,
            reports_exe: false,
        }));
        let table = scan
            .table(|pid| Some(vec![format!("argv-of-{pid}")]))
            .expect("the fixture table reads");
        let row = |pid: i32| table.rows.iter().find(|r| r.pid == pid).unwrap();
        assert_eq!(row(50).uid, ME, "the owner of /proc/50 was root's");
        assert_eq!((row(50).ruid, row(50).suid), (Some(ME), Some(ME)));
        assert!(
            row(50).argv.is_some(),
            "this user's, so its arguments are read"
        );
        assert_eq!(row(51).uid, 0);
        assert!(row(51).argv.is_none(), "root's stay unread");
        assert_eq!(
            (row(52).uid, row(52).ruid, row(52).suid),
            (7, Some(ME), Some(9)),
            "uid is the effective id; the real and saved ids are kept apart"
        );
        assert!(
            row(52).argv.is_some(),
            "a real uid of this user is this user's"
        );
    }

    #[test]
    fn a_source_that_reports_no_credentials_leaves_the_one_uid_it_has() {
        let (mut scan, _) = scanner(vec![p(60, 1, "/bin/sleep")]);
        let table = scan.table(|_| None).expect("reads");
        assert_eq!(table.rows[0].uid, ME);
        assert_eq!((table.rows[0].ruid, table.rows[0].suid), (None, None));
    }

    fn source_with(
        rows: Vec<P>,
        root: bool,
        exes: HashMap<i32, String>,
        reports_exe: bool,
    ) -> Scanner {
        Scanner::new(Box::new(WithCreds {
            inner: Fixture {
                facts: Arc::new(Mutex::new(facts_of(rows))),
                cwds: HashMap::new(),
                fds: HashMap::new(),
                fail: None,
            },
            creds: HashMap::new(),
            exes,
            root,
            reports_exe,
        }))
    }

    fn root_source(rows: Vec<P>, root: bool, exes: HashMap<i32, String>) -> Scanner {
        source_with(rows, root, exes, false)
    }

    /// Class 4 of ft-1d9f44d5. A sender that is root can signal every process,
    /// so the arguments of every process are what `-f` is tested against.
    #[test]
    fn a_root_sender_reads_the_arguments_of_every_process_and_another_sender_only_its_own() {
        let rows = || {
            vec![
                p(70, 1, "/bin/sleep"),
                P {
                    uid: 1001,
                    ..p(71, 1, "/usr/bin/worker")
                },
            ]
        };
        let argv = |pid: i32| Some(vec![format!("argv-of-{pid}")]);
        let table = root_source(rows(), true, HashMap::new())
            .table(argv)
            .expect("reads");
        assert!(table.rows.iter().all(|r| r.argv.is_some()));
        let table = root_source(rows(), false, HashMap::new())
            .table(argv)
            .expect("reads");
        let of = |pid: i32| table.rows.iter().find(|r| r.pid == pid).unwrap();
        assert!(of(70).argv.is_some(), "its own");
        assert!(of(71).argv.is_none(), "another user's stays unread");
    }

    /// The read of other users' arguments is bounded, and what the bound leaves
    /// out is unread, never a shorter table passed off as the whole one.
    #[test]
    fn a_root_sender_stops_reading_other_users_arguments_at_the_budget() {
        let rows = (71..76)
            .map(|pid| P {
                uid: 1001,
                ..p(pid, 1, "/usr/bin/worker")
            })
            .collect();
        let mut scan = root_source(rows, true, HashMap::new());
        let table = scan
            .table_within(|_| Some(vec!["0123456789".to_string()]), 25)
            .expect("reads");
        let read = table.rows.iter().filter(|r| r.argv.is_some()).count();
        // 11 bytes each: 0, 11, 22 are under 25, 33 is not.
        assert_eq!(
            read,
            3,
            "{:?}",
            table
                .rows
                .iter()
                .map(|r| r.argv.is_some())
                .collect::<Vec<_>>()
        );
        assert_eq!(table.rows.len(), 5, "no row is dropped, only left unread");
    }

    /// Class 5. A process run from a GitPulse or agent executable under another
    /// `argv[0]` is that executable's: the table carries the kernel's path.
    #[test]
    fn the_signal_table_carries_the_executable_the_kernel_runs_and_names_an_agent_by_it() {
        let rows = vec![
            // exec'd with a path that is not the agent's
            p(80, 1, "/opt/other/otherprog"),
            p(81, 1, "/opt/other/otherprog"),
            p(82, 1, "/bin/sleep"),
        ];
        let exes = HashMap::from([
            (80, CLAUDE.to_string()),
            (81, "/tmp/lab/gitpulse-aliased".to_string()),
            (82, "/bin/sleep".to_string()),
        ]);
        let table = root_source(rows, false, exes)
            .table(|pid| Some(vec![format!("argv-of-{pid}")]))
            .expect("reads");
        let row = |pid: i32| table.rows.iter().find(|r| r.pid == pid).unwrap();
        assert_eq!(row(80).agent, Some(AgentKind::Claude));
        assert_eq!(row(80).exec.as_deref(), Some("/opt/other/otherprog"));
        assert_eq!(row(80).real_exe.as_deref(), Some(CLAUDE));
        assert_eq!(row(81).agent, None);
        assert_eq!(
            row(81).real_exe.as_deref(),
            Some("/tmp/lab/gitpulse-aliased")
        );
        assert_eq!(row(82).agent, None);
    }

    #[test]
    fn a_cmdline_keeps_an_empty_argument_between_two_and_drops_trailing_ones() {
        let split = split_cmdline;
        assert_eq!(split(b"a\0b\0"), vec!["a", "b"]);
        assert_eq!(split(b"a\0\0b\0"), vec!["a", "", "b"]);
        assert_eq!(split(b"\0x\0"), vec!["", "x"]);
        assert_eq!(split(b"x\0\0"), vec!["x"]);
        assert_eq!(split(b"x\0\0\0"), vec!["x"]);
        assert_eq!(split(b"a b\0c\xffd\0"), vec!["a b", "c\u{fffd}d"]);
        // A blanked argument area is no arguments, not seventeen empty ones.
        assert!(split(&[0u8; 17]).is_empty());
        assert!(split(b"").is_empty());
    }

    /// A binary replaced since the process started reads `... (deleted)`: it is
    /// still that program.
    #[test]
    fn a_deleted_executable_is_still_the_program_it_names() {
        let rows = vec![p(80, 1, "/opt/other/otherprog")];
        let exes = HashMap::from([(80, format!("{CLAUDE} (deleted)"))]);
        let table = source_with(rows, false, exes, true)
            .table(|pid| Some(vec![format!("argv-of-{pid}")]))
            .expect("reads");
        let row = &table.rows[0];
        assert_eq!(row.real_exe.as_deref(), Some(CLAUDE));
        assert_eq!(row.agent, Some(AgentKind::Claude));
        assert!(!row.exe_unknown);
    }

    /// Where the OS reports the executable, a process whose own cannot be read,
    /// or is the dynamic loader, is of unknown identity; where it does not
    /// (macOS), none is.
    #[test]
    fn an_unreadable_executable_or_the_loader_is_an_unknown_identity_only_where_the_os_reports_it()
    {
        let rows = || {
            vec![
                p(81, 1, "/opt/other/unreadable"),
                p(82, 1, "/lib/ld-linux-aarch64.so.1"),
                p(83, 1, "/bin/sleep"),
                P {
                    uid: 1001,
                    ..p(84, 1, "/usr/bin/foreign")
                },
            ]
        };
        let exes = HashMap::from([
            (82, "/lib/ld-linux-aarch64.so.1".to_string()),
            (83, "/bin/sleep".to_string()),
        ]);
        let argv = |pid: i32| Some(vec![format!("argv-of-{pid}")]);
        let table = source_with(rows(), false, exes.clone(), true)
            .table(argv)
            .expect("reads");
        let unknown: Vec<i32> = table
            .rows
            .iter()
            .filter(|r| r.exe_unknown)
            .map(|r| r.pid)
            .collect();
        assert_eq!(
            unknown,
            vec![81, 82],
            "unreadable and the loader; a process the sender cannot read at all is not one"
        );
        let table = source_with(rows(), false, exes, false)
            .table(argv)
            .expect("reads");
        assert!(table.rows.iter().all(|r| !r.exe_unknown));
    }

    #[test]
    fn the_dynamic_loader_is_told_by_its_name() {
        for loader in [
            "/lib/ld-linux-aarch64.so.1",
            "/lib64/ld-linux-x86-64.so.2",
            "/usr/lib/ld.so",
            "/lib/ld-2.31.so",
            "ld-linux.so.3",
        ] {
            assert!(is_dynamic_loader(loader), "{loader}");
        }
        for other in [
            "/bin/sleep",
            "/usr/bin/ldd",
            "/usr/bin/ld",
            "/opt/old-linux",
        ] {
            assert!(!is_dynamic_loader(other), "{other}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_linux_proc_cwd_with_a_deleted_suffix_keeps_its_path_unless_literally_on_disk() {
        let dir = tempfile::tempdir().expect("tempdir");
        let gone = dir.path().join("gone-worktree");
        let marked = PathBuf::from(format!("{} (deleted)", gone.display()));
        assert_eq!(super::parse_proc_cwd_link(marked), Some(gone));

        let literal_deleted = dir.path().join("real (deleted)");
        std::fs::create_dir(&literal_deleted).expect("create dir with deleted suffix");
        assert_eq!(
            super::parse_proc_cwd_link(literal_deleted.clone()),
            Some(literal_deleted)
        );

        assert_eq!(
            super::parse_proc_cwd_link(PathBuf::from("relative (deleted)")),
            None
        );
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn linux_cwd_returns_the_path_even_after_the_directory_is_deleted() {
        use crate::procguard::LockedSpawn;
        let dir = tempfile::tempdir().expect("tempdir");
        let work = dir.path().join("vanished");
        std::fs::create_dir(&work).expect("create vanished dir");
        let pidfile = dir.path().join("child.pid");
        let (exe, args) = fixture_command();
        let mut child = std::process::Command::new(&exe)
            .args(&args)
            .env(
                FIXTURE_ENV,
                format!("sleep=30,pidfile={}", pidfile.display()),
            )
            .current_dir(&work)
            .stdout(std::process::Stdio::null())
            .spawn_locked()
            .expect("spawn child in vanished dir");
        let pid = fixture_pid(&pidfile);
        std::fs::remove_dir(&work).expect("remove child cwd while alive");
        let resolved = super::os::cwd(pid);
        let _ = child.kill();
        let _ = child.wait();
        assert_eq!(resolved, Some(work));
    }

    #[test]
    fn collect_throttle_candidates_skips_session_roots_and_helpers_and_resolves_worker_cwd() {
        let facts = Arc::new(Mutex::new(antigravity_facts(vec![
            p(100, 1, "/usr/local/bin/claude"),
            p(101, 100, "/Users/dev/.cargo/bin/cargo"),
            p(102, 100, "/Users/dev/.local/bin/devmap"),
            p(103, 100, "/Users/dev/.local/bin/gitpulse-mcp"),
            p(
                200,
                1,
                "/Applications/Antigravity.app/Contents/MacOS/Antigravity",
            ),
            p(202, 200, AG_LANGUAGE_SERVER),
            p(201, 202, "/Users/dev/.rustup/toolchains/stable/bin/rustc"),
        ])));
        let mut scanner = Scanner::new(Box::new(Fixture {
            facts,
            cwds: HashMap::from([
                (100, PathBuf::from("/Users/dev/repo-a")),
                (200, PathBuf::from("/")),
                (201, PathBuf::from("/Users/dev/opted-out-repo")),
            ]),
            fds: HashMap::new(),
            fail: None,
        }));
        let out = scanner.collect_throttle_candidates(999).expect("scan");
        let pids: Vec<i32> = out.iter().map(|c| c.pid).collect();
        assert_eq!(
            pids,
            vec![101, 201],
            "interactive session roots (100, 200) and helper binaries (102, 103) must be excluded"
        );
        assert_eq!(out[0].session_cwd.as_deref(), Some("/Users/dev/repo-a"));
        assert_eq!(
            out[1].session_cwd.as_deref(),
            Some("/Users/dev/opted-out-repo"),
            "worker cwd must override IDE root cwd == /"
        );
    }

    #[test]
    fn a_worker_outside_every_repository_carries_its_ancestors_working_directories() {
        let facts = Arc::new(Mutex::new(facts_of(vec![
            p(100, 1, "/usr/local/bin/claude"),
            p(101, 100, "/Users/dev/.cargo/bin/cargo"),
            p(
                102,
                101,
                "/Users/dev/repo/target/debug/build/serde-1/build-script-build",
            ),
            p(103, 102, "/usr/bin/cc"),
        ])));
        let registry = "/Users/dev/.cargo/registry/src/index/serde-1.0.0";
        let mut scanner = Scanner::new(Box::new(Fixture {
            facts,
            cwds: HashMap::from([
                (100, PathBuf::from("/Users/dev/repo")),
                (101, PathBuf::from("/Users/dev/repo")),
                (102, PathBuf::from(registry)),
                (103, PathBuf::from(registry)),
            ]),
            fds: HashMap::new(),
            fail: None,
        }));
        let out = scanner.collect_throttle_candidates(999).expect("scan");
        let lineage = |pid: i32| {
            out.iter()
                .find(|c| c.pid == pid)
                .map(|c| c.lineage_cwds.clone())
                .unwrap_or_else(|| panic!("{pid} not a candidate: {out:?}"))
        };
        assert_eq!(lineage(102), vec!["/Users/dev/repo".to_string()]);
        assert_eq!(
            lineage(103),
            vec![registry.to_string(), "/Users/dev/repo".to_string()],
            "nearest first, each directory once"
        );
    }

    #[test]
    fn linux_slows_only_what_it_can_put_back_and_restores_the_value_it_found() {
        // The usual limit (0) cannot cover any return trip: not slowed, and said why.
        let refused = linux_may_slow(0, 0, false).unwrap_err();
        assert!(refused.contains("RLIMIT_NICE is 0"), "{refused}");
        // A limit that covers the old value (20 - 5 = 15), or a privileged caller.
        assert_eq!(linux_may_slow(5, 15, false), Ok(true));
        assert!(linux_may_slow(5, 14, false).is_err());
        assert_eq!(linux_may_slow(0, 0, true), Ok(true));
        // Already at or past the slowed value: nothing to do, nothing to undo.
        assert_eq!(linux_may_slow(LINUX_SLOW_NICE, 0, false), Ok(false));
        assert_eq!(linux_may_slow(15, 0, false), Ok(false));

        // Restored to what it had, or to the default when that record is gone.
        assert_eq!(linux_restore_nice(Some(5), LINUX_SLOW_NICE), Some(5));
        assert_eq!(linux_restore_nice(None, LINUX_SLOW_NICE), Some(0));
        // Someone changed it since: theirs to keep.
        assert_eq!(linux_restore_nice(Some(5), 12), None);
    }

    const AG_LANGUAGE_SERVER: &str =
        "/Applications/Antigravity.app/Contents/Resources/bin/language_server";

    /// [`facts_of`], with Antigravity's `language_server` given the flag that
    /// identifies it (`facts_of` passes the executable as the only argument).
    fn antigravity_facts(rows: Vec<P>) -> Vec<ProcFacts> {
        let mut facts = facts_of(rows);
        for f in &mut facts {
            if f.ident.name == "language_server" {
                f.ident = Arc::new(Identity::new(
                    "language_server".into(),
                    Some(AG_LANGUAGE_SERVER.into()),
                    vec![
                        AG_LANGUAGE_SERVER.into(),
                        "--override_ide_name".into(),
                        "antigravity".into(),
                    ],
                    LaunchKey::from_env(std::iter::empty::<&str>()),
                ));
            }
        }
        facts
    }

    #[test]
    fn an_ide_s_terminal_shells_are_never_slowed_only_its_agent_s_work() {
        let facts = Arc::new(Mutex::new(antigravity_facts(vec![
            p(
                200,
                1,
                "/Applications/Antigravity.app/Contents/MacOS/Antigravity",
            ),
            // The agent server and a build it started.
            p(202, 200, AG_LANGUAGE_SERVER),
            p(
                203,
                202,
                "/Users/dev/.rustup/toolchains/stable/bin/rustc",
            ),
            // The editor's terminal host, the person's shell, and their build.
            p(
                210,
                200,
                "/Applications/Antigravity.app/Contents/Frameworks/Antigravity Helper.app/Contents/MacOS/Antigravity Helper",
            ),
            p(211, 210, "/bin/zsh"),
            p(212, 211, "/Users/dev/.cargo/bin/cargo"),
        ])));
        let mut scanner = Scanner::new(Box::new(Fixture {
            facts,
            cwds: HashMap::from([
                (200, PathBuf::from("/")),
                (203, PathBuf::from("/Users/dev/repo")),
                (211, PathBuf::from("/Users/dev/repo")),
                (212, PathBuf::from("/Users/dev/repo")),
            ]),
            fds: HashMap::new(),
            fail: None,
        }));
        let out = scanner.collect_throttle_candidates(999).expect("scan");
        let pids: Vec<i32> = out.iter().map(|c| c.pid).collect();
        assert_eq!(
            pids,
            vec![203],
            "only the agent server's build; not the server itself, the terminal host, the shell or what was typed in it"
        );
    }

    const CURSOR_APP: &str = "/Applications/Cursor.app/Contents/MacOS/Cursor";
    const CURSOR_NODE: &str =
        "/opt/homebrew/Caskroom/cursor-cli/2026.11.19-f005e9d/dist-package/node";
    const CURSOR_INDEX: &str =
        "/opt/homebrew/Caskroom/cursor-cli/2026.11.19-f005e9d/dist-package/index.js";

    /// `cursor-agent` is a launcher that runs `exec -a "$0" node [flags] index.js`
    /// (read from the installed launcher, 2026-11-27), so the executable is
    /// `node` and only argv[0] names it. The app bundle's binary is exactly
    /// `Cursor`; its helpers and macOS's `CursorUIViewService` are not agents.
    #[test]
    fn cursor_app_and_cli_are_recognised_without_false_positives() {
        let cases: Vec<(&str, Vec<String>, Option<AgentKind>)> = vec![
            (CURSOR_APP, args(&[CURSOR_APP]), Some(AgentKind::Cursor)),
            (
                CURSOR_NODE,
                args(&["cursor-agent", "--use-system-ca", CURSOR_INDEX]),
                Some(AgentKind::Cursor),
            ),
            (
                CURSOR_NODE,
                args(&["/opt/homebrew/bin/cursor-agent", CURSOR_INDEX]),
                Some(AgentKind::Cursor),
            ),
            ("/opt/homebrew/bin/cursor-agent", args(&["cursor-agent"]), Some(AgentKind::Cursor)),
            (
                "/Applications/Cursor.app/Contents/Frameworks/Cursor Helper (Renderer).app/Contents/MacOS/Cursor Helper (Renderer)",
                args(&["Cursor Helper (Renderer)"]),
                None,
            ),
            (
                "/System/Library/PrivateFrameworks/TextInputUIMacHelper.framework/Versions/A/XPCServices/CursorUIViewService.xpc/Contents/MacOS/CursorUIViewService",
                args(&["CursorUIViewService"]),
                None,
            ),
            // A node that is not the launcher, and a non-runtime that merely
            // borrowed the name.
            (CURSOR_NODE, args(&["node", CURSOR_INDEX]), None),
            ("/bin/sleep", args(&["cursor-agent", "30"]), None),
        ];
        for (exec, argv, want) in cases {
            assert_eq!(classify_argv(exec, &argv), want, "{exec} {argv:?}");
        }
        assert!(name_selects_procargs("Cursor"));
        assert!(name_selects_procargs("cursor-agent"));
        assert!(!name_selects_procargs("Cursor Helper (Renderer)"));
        assert!(!name_selects_procargs("CursorUIViewService"));
        assert_eq!(AgentKind::Cursor.name(), "cursor");
        // Only the app runs from `/`; the CLI works in the person's directory.
        assert!(is_exec_ide_hosted(CURSOR_APP, AgentKind::Cursor));
        assert!(!is_exec_ide_hosted(CURSOR_NODE, AgentKind::Cursor));
    }

    /// The Cursor app hosts the person's editor and terminals, and nothing in
    /// it marks an agent server to slow: the whole tree is spared, and the
    /// session is still seen (a vacuous "nothing slowed" is not enough).
    #[test]
    fn a_cursor_app_tree_is_a_session_and_is_never_slowed() {
        let facts = Arc::new(Mutex::new(facts_of(vec![
            p(300, 1, CURSOR_APP),
            p(
                301,
                300,
                "/Applications/Cursor.app/Contents/Frameworks/Cursor Helper.app/Contents/MacOS/Cursor Helper",
            ),
            p(302, 301, "/bin/zsh"),
            p(303, 302, "/Users/dev/.cargo/bin/cargo"),
        ])));
        let mut scanner = Scanner::new(Box::new(Fixture {
            facts,
            cwds: HashMap::from([
                (300, PathBuf::from("/")),
                (302, PathBuf::from("/Users/dev/repo")),
                (303, PathBuf::from("/Users/dev/repo")),
            ]),
            fds: HashMap::new(),
            fail: None,
        }));
        let out = scanner.collect_throttle_candidates(999).expect("scan");
        assert!(
            out.is_empty(),
            "nothing in a Cursor app tree is slowed: {out:?}"
        );
        let table = scanner.relief_table(999);
        assert_eq!(table.sessions.len(), 1, "{table:?}");
        assert_eq!(table.sessions[0].kind, AgentKind::Cursor);
        assert!(table.sessions[0].members.iter().all(|m| m.exempt));
    }

    /// On Windows the start time is the process birth reader's. Every consumer
    /// (the steward lease, the session snapshot) reads `None` as "no live
    /// writer", so a `None` for this very process would make every foreign
    /// lease look stale there.
    #[cfg(any(windows, target_os = "macos", target_os = "linux"))]
    #[test]
    fn a_live_process_has_a_stable_nonzero_start_time_and_no_pid_has_none() {
        let me = std::process::id();
        let first = process_start_us(me).expect("own start time is readable");
        assert!(first > 0);
        assert_eq!(process_start_us(me), Some(first));
        assert_eq!(process_start_us(0), None);
    }

    /// The classifiers compare `claude`, not `claude.exe`, and an npm package
    /// on Windows is laid out with backslashes. Runs everywhere through the
    /// platform flag: a Windows host is only where the flag is on by itself.
    #[test]
    fn windows_spellings_classify_as_the_agents_they_are() {
        let on = |exec: &str, arg1: Option<&str>| classify_as(exec, arg1, true);
        assert_eq!(on("C:/u/bin/claude.exe", None), Some(AgentKind::Claude));
        assert_eq!(on("C:/u/bin/codex.exe", None), Some(AgentKind::Codex));
        assert_eq!(on("C:/u/bin/agy.exe", None), Some(AgentKind::Antigravity));
        assert_eq!(
            on("C:/p/Antigravity.EXE", None),
            Some(AgentKind::Antigravity)
        );
        assert_eq!(
            on("C:/u/bin/devcouncil.exe", None),
            Some(AgentKind::DevCouncil)
        );
        assert_eq!(on("C:/u/bin/manvi.exe", None), Some(AgentKind::Manvi));
        // The suffix is only dropped where the platform says so.
        assert_eq!(classify_as("/u/bin/claude.exe", None, false), None);
        // A runtime hosting an agent's script, spelled the Windows way.
        let claude_js =
            r"C:\Users\u\AppData\Roaming\npm\node_modules\@anthropic-ai\claude-code\cli.js";
        let codex_js = r"C:\Users\u\AppData\Roaming\npm\node_modules\@openai\codex\bin\codex.js";
        assert_eq!(
            on("C:/n/node.exe", Some(claude_js)),
            Some(AgentKind::Claude)
        );
        assert_eq!(on("C:/n/node.exe", Some(codex_js)), Some(AgentKind::Codex));
        assert_eq!(classify_as("/n/node", Some(claude_js), false), None);
        // Not an agent: a bare `.exe` and a runtime running something else.
        assert_eq!(on("C:/n/.exe", None), None);
        assert_eq!(on("C:/n/node.exe", Some(r"C:\proj\build.js")), None);
    }

    /// A directory a caller holds as `\\?\C:\x` is also named `C:\x` by an
    /// argument, and the two are one directory; a UNC root has no such form.
    #[test]
    fn a_verbatim_directory_is_also_spelled_plainly() {
        let spellings = dir_spellings(Path::new(r"\\?\C:\work\lane"));
        assert!(
            spellings.contains(&PathBuf::from(r"C:\work\lane")),
            "{spellings:?}"
        );
        assert!(spellings.contains(&PathBuf::from(r"\\?\C:\work\lane")));
        let unc = dir_spellings(Path::new(r"\\?\UNC\host\share\x"));
        assert_eq!(unc, vec![PathBuf::from(r"\\?\UNC\host\share\x")]);
    }

    /// Windows only, and never run by the author: a child standing in a known
    /// directory is found by every reader the scan is made of, in the
    /// spellings its callers use, with the start time the birth reader gives.
    #[cfg(all(windows, target_pointer_width = "64"))]
    #[test]
    fn the_windows_reader_sees_a_child_its_directory_arguments_parent_and_start() {
        use crate::engine::process::canonicalize_plain;
        use crate::procguard::LockedSpawn;
        use std::process::Stdio;
        struct Reaped(std::process::Child);
        impl Drop for Reaped {
            fn drop(&mut self) {
                let _ = self.0.kill();
                let _ = self.0.wait();
            }
        }
        let root = tempfile::tempdir().unwrap();
        let lane = root.path().join("lane");
        std::fs::create_dir(&lane).unwrap();
        let me = i32::try_from(std::process::id()).unwrap();
        let mut child = Reaped(
            std::process::Command::new("ping")
                .args(["-n", "30", "127.0.0.1"])
                .env(RUN_ID_ENV, "run-win-scan")
                .current_dir(&lane)
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .spawn_locked()
                .expect("spawn ping"),
        );
        let pid = i32::try_from(child.0.id()).unwrap();

        // It shows in the table, and its directory and arguments become
        // readable once the loader has finished with it.
        let mut cwd = None;
        for _ in 0..200 {
            let mut pids = Vec::new();
            os::list_pids(&mut pids).expect("the process table");
            cwd = os::cwd(pid).filter(|_| pids.contains(&pid));
            if cwd.is_some() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(100));
        }
        let cwd = cwd.expect("the child is listed and its directory read");
        assert_eq!(
            canonicalize_plain(&cwd).unwrap(),
            canonicalize_plain(&lane).unwrap()
        );
        let argv = os::argv_of(pid, &mut Vec::new()).expect("its command line");
        // The command line is as typed; the image name is in its on-disk case.
        assert!(
            argv[0].eq_ignore_ascii_case("ping") || argv[0].eq_ignore_ascii_case("ping.exe"),
            "{argv:?}"
        );
        assert!(argv.iter().any(|arg| arg == "127.0.0.1"), "{argv:?}");

        // Parent and start: the start is the birth reader's number.
        let (ppid, start_us) = os::pid_ppid_start(pid).expect("parent and start");
        assert_eq!(ppid, me);
        assert!(start_us > 0);
        assert_eq!(process_start_us(pid.unsigned_abs()), Some(start_us));
        // Creation times have 100 ns resolution; `start_us` is those truncated.
        assert_eq!(
            crate::workbench::process_birth::started_unix_nanos(pid.unsigned_abs())
                .map(|nanos| nanos / 1_000),
            Some(start_us)
        );

        // The facts a scan tick carries, and the launch it read from the
        // environment.
        let facts = probe_one(pid).expect("facts");
        assert_eq!((facts.ppid, facts.start_us), (me, start_us));
        assert!(
            facts.ident.name.eq_ignore_ascii_case("ping"),
            "{:?}",
            facts.ident.name
        );
        assert!(facts
            .ident
            .exec
            .as_deref()
            .is_some_and(|exec| exec.to_ascii_lowercase().ends_with("ping.exe")));
        assert_eq!(
            facts
                .ident
                .launch
                .as_ref()
                .and_then(|l| l.run_id.as_deref()),
            Some("run-win-scan")
        );
        assert_eq!(facts.uid, os::OsSource::new().me_uid());

        // The directory is found whichever way the caller spells it.
        let plain = canonicalize_plain(&lane).unwrap();
        let verbatim = lane.canonicalize().unwrap();
        for dir in [&lane, &plain, &verbatim] {
            assert!(
                working_in(dir).expect("scan").contains(&pid),
                "not found in {dir:?}"
            );
            assert!(
                processes_using(dir)
                    .expect("a process is using it")
                    .contains(&pid),
                "not found in {dir:?}"
            );
        }

        // What the directory-use check reads of it is whole, so it is proven.
        let mut scratch = Vec::new();
        let used = os::read_use(pid, &mut scratch).expect("a row");
        assert!(used.mine && !used.unproven(), "{used:?}");
        assert!(used
            .env
            .as_ref()
            .is_some_and(|env| env.contains(&format!("{RUN_ID_ENV}=run-win-scan"))));

        // The session scan lists it as a link, though it is no agent.
        let table = os::read_session_rows().expect("the sessions table");
        let link = table.links.get(&pid).expect("the child is in the links");
        assert_eq!((link.ppid, link.start_us), (me, start_us));
        assert!(table.rows.iter().all(|row| row.pid != pid));
        assert!(observe_sessions().is_ok());

        // Gone is gone: an exited process holds nothing.
        child.0.kill().unwrap();
        child.0.wait().unwrap();
        assert!(os::read_use(pid, &mut scratch).is_none());
    }

    /// One ancestor walk serves every caller: the pure identity walk and the injected-closure
    /// walk the hooks and the sampler use must give the same answer about what is above a
    /// process. Init is never an agent, whatever a table says of pid 1.
    #[test]
    fn the_two_ancestor_entry_points_agree_that_init_is_not_an_agent_and_on_a_recycled_parent() {
        use std::collections::HashMap;
        // Pid 1 is called a session by a confused table; 50 is its child.
        let table: HashMap<i32, (ProcLink, Option<(AgentKind, bool)>)> = HashMap::from([
            (
                1,
                (
                    ProcLink {
                        ppid: 0,
                        start_us: 10,
                    },
                    Some((AgentKind::Claude, false)),
                ),
            ),
            (
                50,
                (
                    ProcLink {
                        ppid: 1,
                        start_us: 500,
                    },
                    None,
                ),
            ),
        ]);
        let identity = ancestor_agent_identity_from(50, |pid| table.get(&pid).cloned(), |_| None);
        let injected = agent_ancestor_of(
            50,
            1,
            500,
            &|pid| table.get(&pid).map(|(link, _)| (link.ppid, link.start_us)),
            &|pid| table.get(&pid).is_some_and(|(_, class)| class.is_some()),
        );
        assert_eq!(identity, None, "the identity walk stops at init");
        assert_eq!(injected, None, "so does the walk every other caller uses");

        // A parent that started after its child is a recycled pid, for both.
        let recycled: HashMap<i32, (ProcLink, Option<(AgentKind, bool)>)> = HashMap::from([
            (
                80,
                (
                    ProcLink {
                        ppid: 2,
                        start_us: 900,
                    },
                    Some((AgentKind::Claude, false)),
                ),
            ),
            (
                90,
                (
                    ProcLink {
                        ppid: 80,
                        start_us: 200,
                    },
                    None,
                ),
            ),
        ]);
        assert_eq!(
            ancestor_agent_identity_from(90, |pid| recycled.get(&pid).cloned(), |_| None),
            None
        );
        assert_eq!(
            agent_ancestor_of(
                90,
                80,
                200,
                &|pid| recycled
                    .get(&pid)
                    .map(|(link, _)| (link.ppid, link.start_us)),
                &|pid| recycled.get(&pid).is_some_and(|(_, class)| class.is_some()),
            ),
            None
        );
    }

    #[test]
    fn scanner_scan_derives_session_scan_with_roots_from_facts_and_bounds_cwd_queries() {
        use std::sync::atomic::{AtomicBool, Ordering};
        let repo = tempfile::tempdir().unwrap();
        std::fs::create_dir(repo.path().join(".git")).unwrap();
        let repo_root = std::fs::canonicalize(repo.path()).unwrap();

        struct CountingSource {
            facts: Vec<ProcFacts>,
            cwds: HashMap<i32, PathBuf>,
            queried_cwds: Arc<Mutex<Vec<i32>>>,
            fail: Arc<AtomicBool>,
        }

        impl ProcSource for CountingSource {
            fn read(&mut self, out: &mut Vec<ProcFacts>) -> Result<(), String> {
                if self.fail.load(Ordering::Acquire) {
                    return Err("synthetic process table failure".into());
                }
                out.clear();
                out.extend(self.facts.iter().cloned());
                Ok(())
            }

            fn cwd(&self, pid: i32) -> Option<PathBuf> {
                self.queried_cwds.lock().unwrap().push(pid);
                self.cwds.get(&pid).cloned()
            }

            fn fd_path(&self, _pid: i32, _fd: i32) -> Reading<String> {
                Reading::Unavailable(Why::Unsupported)
            }

            fn me_uid(&self) -> u32 {
                ME
            }
        }

        let queried_cwds = Arc::new(Mutex::new(Vec::new()));
        let fail = Arc::new(AtomicBool::new(false));
        let facts = vec![
            ProcFacts {
                pid: 50,
                ppid: 1,
                uid: ME,
                start_us: 100,
                ident: Arc::new(Identity::new(
                    "zsh".into(),
                    Some("/bin/zsh".into()),
                    Vec::new(),
                    None,
                )),
                footprint: Reading::Value(1024),
                written: Reading::Value(0),
                cpu_ns: Reading::Value(0),
            },
            ProcFacts {
                pid: 100,
                ppid: 50,
                uid: ME,
                start_us: 200,
                ident: Arc::new(Identity::new(
                    "claude".into(),
                    Some("/usr/local/bin/claude".into()),
                    vec!["claude".into()],
                    None,
                )),
                footprint: Reading::Value(4096),
                written: Reading::Value(0),
                cpu_ns: Reading::Value(0),
            },
            ProcFacts {
                pid: 200,
                ppid: 100,
                uid: ME,
                start_us: 300,
                ident: Arc::new(Identity::new(
                    "waylode-mcp".into(),
                    Some("/usr/local/bin/waylode-mcp".into()),
                    Vec::new(),
                    None,
                )),
                footprint: Reading::Value(2048),
                written: Reading::Value(0),
                cpu_ns: Reading::Value(0),
            },
        ];

        let mut scanner = Scanner::new(Box::new(CountingSource {
            facts,
            cwds: HashMap::from([(100, repo_root.clone())]),
            queried_cwds: Arc::clone(&queried_cwds),
            fail: Arc::clone(&fail),
        }));
        let ctx = ScanContext {
            me_pid: 200,
            now_us: 1_000_000,
            home: None,
            governed: false,
        };

        let view = scanner.scan(&ctx);
        assert!(view.ok);
        let session_scan = scanner
            .take_session_scan()
            .expect("scan() must populate last_session_scan")
            .expect("session scan should succeed");
        assert_eq!(session_scan.scan.sessions.len(), 1);
        assert_eq!(session_scan.scan.sessions[0].pid, 100);
        assert_eq!(
            session_scan.scan.caller,
            Some(CallerIdentity {
                pid: 100,
                start_us: 200,
            })
        );
        assert_eq!(
            session_scan.workspace_roots.get(&100),
            Some(&vec![repo_root.clone()])
        );
        let cwds = queried_cwds.lock().unwrap();
        assert!(
            !cwds.is_empty() && cwds.iter().all(|&pid| pid == 100),
            "cwd must only be queried for classified agent PIDs, got: {:?}",
            *cwds
        );
        drop(cwds);

        // On-demand scan_sessions_with_roots reuses the same Scanner.
        let direct = scanner
            .scan_sessions_with_roots(&ctx)
            .expect("direct scan should succeed");
        assert_eq!(direct.scan.sessions.len(), 1);
        assert_eq!(direct.scan.sessions[0].pid, 100);

        // Read errors propagate fail-closed into take_session_scan().
        fail.store(true, Ordering::Release);
        let failed_view = scanner.scan(&ctx);
        assert!(!failed_view.ok);
        let failed_sessions = scanner
            .take_session_scan()
            .expect("failed scan must still publish Err");
        assert!(failed_sessions.is_err());
    }
}
