// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! The hermetic test environment is only as good as its coverage: a suite that
//! does not run in it reads the developer's git config, `~/.claude`, trust
//! store and `tools.json`, and a raw `set_var` is a process-global write nothing
//! restores. Both are properties of the *source*, so they are asserted over the
//! source, the way `tests/spawn_seam.rs` asserts the spawn seam.

mod common;
#[path = "common/sleep_scan.rs"]
mod sleep_scan;

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

fn rust_files(dir: &Path, out: &mut Vec<PathBuf>) {
    for entry in std::fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            rust_files(&path, out);
        } else if path.extension().is_some_and(|ext| ext == "rs") {
            out.push(path);
        }
    }
}

fn manifest(sub: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(sub)
}

fn brings_the_hermetic_environment(path: &Path) -> bool {
    std::fs::read_to_string(path).unwrap().lines().any(|line| {
        let line = line.trim();
        line == "mod common;"
            || line == "pub mod common;"
            || (line.starts_with("#[path =") && line.contains("test_support/env.rs"))
    })
}

/// Every integration crate links the library without `cfg(test)`, so none of
/// them gets the hermetic environment from the library. Each one has to bring
/// it: by declaring `mod common;` (which includes it) or by including
/// `test_support/env.rs` itself.
#[test]
fn every_integration_test_crate_runs_in_the_hermetic_environment() {
    let mut files = Vec::new();
    let tests = manifest("tests");
    for entry in std::fs::read_dir(&tests).unwrap() {
        let path = entry.unwrap().path();
        if path.extension().is_some_and(|ext| ext == "rs") {
            files.push(path);
        }
    }
    assert!(files.len() > 40, "found only {} test crates", files.len());
    let outside: Vec<String> = files
        .iter()
        .filter(|path| !brings_the_hermetic_environment(path))
        .map(|path| path.file_name().unwrap().to_string_lossy().into_owned())
        .collect();
    assert!(
        outside.is_empty(),
        "these test crates neither declare `mod common;` nor include \
         `src/test_support/env.rs`, so they run against the developer's home: {outside:?}"
    );
}

/// The other targets that link the library without `cfg(test)`: the binaries,
/// the examples, and every target of a crate under `crates/` that depends on
/// `waylode`. Their tests reach the real stores just the same: one crate's left
/// "always ask" trust records in the profile of whoever ran it. No list of the
/// calls that write is kept here, because it would miss the next one.
#[test]
fn every_test_outside_the_library_runs_in_the_hermetic_environment() {
    let rust_in = |dir: PathBuf| -> Vec<PathBuf> {
        let Ok(entries) = std::fs::read_dir(dir) else {
            return Vec::new();
        };
        entries
            .map(|entry| entry.unwrap().path())
            .filter(|path| path.extension().is_some_and(|ext| ext == "rs"))
            .collect()
    };
    let mut roots = vec![manifest("src/main.rs")];
    roots.extend(rust_in(manifest("src/bin")));
    roots.extend(rust_in(manifest("examples")));
    let mut linked = 0;
    let mut outside: Vec<PathBuf> = Vec::new();
    for entry in std::fs::read_dir(manifest("../crates")).unwrap() {
        let krate = entry.unwrap().path();
        let Ok(cargo) = std::fs::read_to_string(krate.join("Cargo.toml")) else {
            continue;
        };
        if !cargo.contains("path = \"../../src-tauri\"") {
            continue;
        }
        linked += 1;
        roots.extend(["src/lib.rs", "src/main.rs"].map(|root| krate.join(root)));
        roots.extend(rust_in(krate.join("src/bin")));
        outside.extend(rust_in(krate.join("tests")));
    }
    assert!(linked >= 3, "found only {linked} crates that link waylode");
    // A target has tests when its root does, or a module file it declares does.
    let has_test = |path: &Path| {
        std::fs::read_to_string(path)
            .is_ok_and(|text| text.lines().any(|line| line.trim() == "#[test]"))
    };
    outside.extend(roots.into_iter().filter(|root| {
        let declared = std::fs::read_to_string(root).unwrap_or_default();
        has_test(root)
            || declared.lines().any(|line| {
                line.trim_start_matches("pub ")
                    .strip_prefix("mod ")
                    .and_then(|rest| rest.strip_suffix(';'))
                    .is_some_and(|name| has_test(&root.with_file_name(format!("{name}.rs"))))
            })
    }));
    outside.retain(|path| !brings_the_hermetic_environment(path));
    assert!(
        outside.is_empty(),
        "tests here write to the real profile of whoever runs them. Include \
         `src/test_support/env.rs` with `#[path]` in: {outside:#?}"
    );
}

/// The environment writes shipped code makes: the file, the exact line, how many
/// times it appears there, and why. Everything else is a test's, and goes through
/// `bind_env`.
const PRODUCTION_ENV_WRITES: &[(&str, &str, usize, &str)] = &[(
    "src/headless_credentials.rs",
    "std::env::remove_var(CREDENTIAL_FD_ENV);",
    2,
    "claim_fd forgets the credential descriptor on both paths, so no child process inherits it",
)];

/// `set_var` and `remove_var` write one slot shared by every thread, and a test
/// that fails between the write and its undo leaves the value for every later
/// test. `test_support/env.rs` owns the only sanctioned form (`bind_env`, which
/// serializes and restores on drop).
#[test]
fn no_test_mutates_the_environment_outside_the_env_owner() {
    let mut files = Vec::new();
    rust_files(&manifest("src"), &mut files);
    rust_files(&manifest("tests"), &mut files);
    let owner = manifest("src/test_support/env.rs");
    let this = manifest("tests/hermetic_contract.rs");
    let mut offenders = Vec::new();
    let mut shipped = vec![0; PRODUCTION_ENV_WRITES.len()];
    for path in files {
        if path == owner || path == this {
            continue;
        }
        let text = std::fs::read_to_string(&path).unwrap();
        for (index, line) in text.lines().enumerate() {
            let code = line.trim_start();
            if code.starts_with("//") {
                continue;
            }
            let row = PRODUCTION_ENV_WRITES
                .iter()
                .position(|(file, write, ..)| path == manifest(file) && code == *write);
            if let Some(row) = row {
                shipped[row] += 1;
                continue;
            }
            if code.contains("set_var(") || code.contains("remove_var(") {
                offenders.push(format!("{}:{}: {}", path.display(), index + 1, code.trim()));
            }
        }
    }
    assert!(
        offenders.is_empty(),
        "raw environment mutation outside src/test_support/env.rs; use \
         `env_serial()` + `bind_env(..).set(..)` so it is serialized and restored:\n{}",
        offenders.join("\n")
    );
    let expected: Vec<usize> = PRODUCTION_ENV_WRITES.iter().map(|row| row.2).collect();
    assert_eq!(
        shipped, expected,
        "PRODUCTION_ENV_WRITES no longer matches the shipped code: {PRODUCTION_ENV_WRITES:?}"
    );
}

/// The integration-test side of `src/test_support.rs::hermetic_canary`: the two
/// state directories the library exposes resolve under this process's root, and
/// git reads no configuration from outside it.
#[test]
fn integration_tests_resolve_state_under_the_per_process_root() {
    let _serial = common::env::env_serial();
    let root = common::env::hermetic::root();
    for (what, path) in [
        (
            "default_config_dir",
            waylode_lib::tool_config::default_config_dir(),
        ),
        (
            "default_cache_dir",
            waylode_lib::tool_config::default_cache_dir(),
        ),
    ] {
        let path = path.unwrap_or_else(|| panic!("{what} did not resolve"));
        assert!(
            path.starts_with(&root),
            "{what} resolved to {}, outside {}",
            path.display(),
            root.display()
        );
    }
    assert_eq!(std::env::var("GIT_CONFIG_NOSYSTEM").as_deref(), Ok("1"));
    assert!(
        PathBuf::from(std::env::var_os("GIT_CONFIG_GLOBAL").unwrap()).starts_with(&root),
        "GIT_CONFIG_GLOBAL points outside the hermetic root"
    );
}

/// Environment names production reads that are neither removed by the hermetic
/// constructor nor GitPulse/Manvi/lappi/portless-prefixed (those are removed by
/// prefix). One entry per name, with the reason it may be inherited. A new name
/// that is not here fails `every_environment_name_read_under_src_is_scrubbed_or_allowed`:
/// either the constructor removes it (`SCRUBBED` in `src/test_support/env.rs`)
/// or it is listed here with a reason.
const ALLOWED_ENV_NAMES: &[(&str, &str)] = &[
    (
        "GITHUB_STEP_SUMMARY",
        "written to, never read from: a sandbox test that could not run says NOT CHECKED in the CI summary, where a passing test's output is not shown; no result depends on it",
    ),
    (
        "HOME",
        "rewritten to the per-process root by the constructor",
    ),
    (
        "USERPROFILE",
        "rewritten to the per-process root by the constructor",
    ),
    (
        "APPDATA",
        "rewritten to the per-process root by the constructor",
    ),
    (
        "LOCALAPPDATA",
        "rewritten to the per-process root by the constructor",
    ),
    (
        "XDG_CONFIG_HOME",
        "rewritten to the per-process root by the constructor",
    ),
    (
        "XDG_CACHE_HOME",
        "rewritten to the per-process root by the constructor",
    ),
    (
        "XDG_DATA_HOME",
        "rewritten to the per-process root by the constructor",
    ),
    (
        "XDG_STATE_HOME",
        "rewritten to the per-process root by the constructor",
    ),
    (
        "CLAUDE_CONFIG_DIR",
        "rewritten to the per-process root by the constructor",
    ),
    (
        "GIT_CONFIG_GLOBAL",
        "rewritten to the pinned config by the constructor",
    ),
    ("GIT_CONFIG_NOSYSTEM", "set to 1 by the constructor"),
    (
        "CARGO_HOME",
        "kept on purpose: the rustup shims tests spawn find their toolchain there",
    ),
    (
        "PATH",
        "kept on purpose: tests spawn git, cargo and the fixture tools through it",
    ),
    (
        "USER",
        "a login name, not a state location: Keep Awake's sudoers setup reads it only when getpwuid(geteuid()) gives no valid name, and validates it",
    ),
    (
        "CI",
        "read-only runner marker, selects strictness; carries no state location",
    ),
    (
        "CARGO_LLVM_COV",
        "set by cargo-llvm-cov for a coverage run; read-only marker",
    ),
    (
        "LLVM_PROFILE_FILE",
        "set by cargo-llvm-cov; names the profile output, written not read for state",
    ),
    (
        "CARGO_TARGET_DIR",
        "cargo's own build-output location: the lease wrapper reads it only to decide whether the build is in a scratch directory and to record its owner, and tests that spawn cargo must see the caller's value to find their artifacts",
    ),
    (
        "CARGO_PKG_NAME",
        "set by cargo for every test process, never by a developer: a sandbox test checks that its child does not get it",
    ),
    (
        "UPDATE_BINARY_PARITY_FIXTURE",
        "opt-in: rewrites the committed binary-graph fixture instead of comparing with it, on request",
    ),
    (
        "CARGO_SLOT_HELD",
        "set by the machine-wide cargo slot gate; read-only marker",
    ),
    (
        "CARGO_CREV_ROOT_DIR_OVERRIDE",
        "dependency-review tool override, opt-in test driver",
    ),
    ("RAYON_NUM_THREADS", "thread-count tuning only"),
    (
        "DEVELOPER_DIR",
        "Xcode toolchain selection for spawned native builds, not GitPulse state",
    ),
    (
        "GNUPGHOME",
        "git signing fixture input; reviewed as a test driver, not rewritten",
    ),
    (
        "CLAUDECODE",
        "agent-host marker read for context detection; not scrubbed, no state location",
    ),
    (
        "CLAUDE_CODE_ENTRYPOINT",
        "agent-host marker read for context detection; not scrubbed, no state location",
    ),
    (
        "CLAUDE_ENV_FILE",
        "agent-host file the hook appends exports to; not scrubbed, test-bound where read",
    ),
    (
        "ANTIGRAVITY_EDITOR_APP_ROOT",
        "editor install location probe, read-only",
    ),
    (
        "PLUGIN_ROOT",
        "plugin-host marker read by a fixture, read-only",
    ),
    (
        "GRAFT_NOTIFY_SOCKET",
        "external notifier socket name read by an adapter test, opt-in",
    ),
    (
        "QD_CALLER_RECORDS_BIN",
        "path of an external tool's binary, opt-in test driver",
    ),
    (
        "MAC_HEAVY_LABEL",
        "launchd label of the heavy-job lane, read-only",
    ),
    (
        "PROCGUARD_SELF_AIM",
        "test-only fault-injection switch set by the test that reads it",
    ),
    (
        "LEDGER_WIRE_DUMP",
        "opt-in test driver: where a wire dump is written",
    ),
    ("GP_MEASURE_REPO", "opt-in measurement input"),
    ("PROFILE_REPO", "opt-in measurement input"),
    (
        "ACKCOST_SETS",
        "opt-in measurement input: how many sets the ignored ack-cost measurement runs (src/terminal/tests/ack_cost.rs)",
    ),
    (
        "ACKCOST_GAP_MS",
        "opt-in measurement input: the pause between that measurement's sets, in milliseconds",
    ),
    (
        "MAVI_LIVE_CLAUDE",
        "opt-in test driver: an ignored test runs the real Claude CLI only when set to 1",
    ),
    (
        "MAVI_LIVE_RESUME_DIR",
        "opt-in test driver: checkout of a real conversation an ignored test resumes",
    ),
    (
        "MAVI_LIVE_RESUME_ID",
        "opt-in test driver: id of a real conversation an ignored test resumes",
    ),
    (
        "MAVI_TRANSCRIPT",
        "opt-in test driver: transcript an ignored test converts into a fixture",
    ),
    (
        "MAVI_HISTORY_OUT",
        "opt-in test driver: where an ignored test writes the converted fixture",
    ),
    (
        "ADV_CODEX_FILES",
        "adversarial-suite parameter, set by the parent test for its child",
    ),
    (
        "ADV_OPEN_DB",
        "adversarial-suite parameter, set by the parent test for its child",
    ),
    ("ADV_OUT", "adversarial-suite parameter, opt-in output path"),
    ("ADV_ROWS", "adversarial-suite parameter, opt-in size"),
    (
        "ADV_W3C_CHILD_SOCKET",
        "adversarial-suite parameter, set by the parent test for its child",
    ),
    (
        "ADV_W4B_PROBE",
        "adversarial-suite parameter, set by the parent test for its child",
    ),
    (
        "ADV_W4B_PROBE_GIT",
        "adversarial-suite parameter, set by the parent test for its child",
    ),
    (
        "APPIMAGE",
        "set by the Linux AppImage runtime; read-only install marker, no state location",
    ),
    (
        "COMPUTERNAME",
        "set by Windows; read-only host name for the alert scanner's local-host check, no state location",
    ),
    (
        "HOSTNAME",
        "read-only host name the daemon's status report shows (falling back to /etc/hostname), no state location",
    ),
    (
        "GIT_AUTHOR_NAME",
        "git's own commit identity, which an in-process commit has to take from the same place; a test that needs it absent removes it",
    ),
    (
        "GIT_AUTHOR_EMAIL",
        "git's own commit identity, which an in-process commit has to take from the same place; a test that needs it absent removes it",
    ),
    (
        "GIT_AUTHOR_DATE",
        "git's own commit identity, which an in-process commit has to take from the same place; a test that needs it absent removes it",
    ),
    (
        "GIT_COMMITTER_NAME",
        "git's own commit identity, which an in-process commit has to take from the same place; a test that needs it absent removes it",
    ),
    (
        "GIT_COMMITTER_EMAIL",
        "git's own commit identity, which an in-process commit has to take from the same place; a test that needs it absent removes it",
    ),
    (
        "GIT_COMMITTER_DATE",
        "git's own commit identity, which an in-process commit has to take from the same place; a test that needs it absent removes it",
    ),
];

/// Every `const NAME: &str = "literal"` under `src`, by name. A name may be
/// defined in several modules, so each maps to every literal it takes; a read of
/// `NAME` is then checked against all of them.
fn string_consts(text: &str, out: &mut BTreeMap<String, BTreeSet<String>>) {
    let bytes = text.as_bytes();
    let mut from = 0;
    while let Some(at) = text[from..].find("const ") {
        let start = from + at + "const ".len();
        from = start;
        let name: String = text[start..]
            .chars()
            .take_while(|ch| ch.is_ascii_alphanumeric() || *ch == '_')
            .collect();
        if name.is_empty() {
            continue;
        }
        let after = start + name.len();
        let Some(eq) = text[after..].find('=') else {
            continue;
        };
        let ty = text[after..after + eq].replace(' ', "");
        if !(ty == ":&str" || ty == ":&'staticstr") {
            continue;
        }
        let mut lit = after + eq + 1;
        while lit < bytes.len() && bytes[lit].is_ascii_whitespace() {
            lit += 1;
        }
        if bytes.get(lit) != Some(&b'"') {
            continue;
        }
        if let Some(end) = text[lit + 1..].find('"') {
            out.entry(name)
                .or_default()
                .insert(text[lit + 1..lit + 1 + end].to_string());
        }
    }
}

/// What the scan saw: names read through a literal or a resolvable const, the
/// reads whose argument is a runtime value (invisible by construction), and the
/// literals that are not environment-name shaped.
struct EnvReads {
    names: BTreeMap<String, BTreeSet<String>>,
    dynamic: Vec<String>,
    not_names: usize,
}

fn scan_env_reads(roots: &[PathBuf]) -> EnvReads {
    let mut files = Vec::new();
    for root in roots {
        rust_files(root, &mut files);
    }
    let mut sources = Vec::new();
    let mut consts = BTreeMap::new();
    for path in files {
        let text = std::fs::read_to_string(&path).unwrap();
        string_consts(&text, &mut consts);
        sources.push((path, text));
    }
    let mut reads = EnvReads {
        names: BTreeMap::new(),
        dynamic: Vec::new(),
        not_names: 0,
    };
    for (path, text) in &sources {
        let rel = path
            .strip_prefix(manifest(""))
            .unwrap_or(path)
            .display()
            .to_string();
        for needle in ["env::var(", "env::var_os("] {
            let mut from = 0;
            while let Some(at) = text[from..].find(needle) {
                let arg_at = from + at + needle.len();
                from = arg_at;
                // Skip a read that sits on a commented line.
                let line_start = text[..arg_at].rfind('\n').map_or(0, |n| n + 1);
                if text[line_start..arg_at].trim_start().starts_with("//") {
                    continue;
                }
                let arg = text[arg_at..]
                    .trim_start()
                    .trim_start_matches('&')
                    .trim_start();
                let literals: Vec<String> = if let Some(rest) = arg.strip_prefix('"') {
                    rest.find('"')
                        .map(|end| rest[..end].to_string())
                        .into_iter()
                        .collect()
                } else {
                    let ident: String = arg
                        .chars()
                        .take_while(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '_' | ':'))
                        .collect();
                    let last = ident.rsplit("::").next().unwrap_or("");
                    match consts.get(last) {
                        Some(values) if !last.is_empty() => values.iter().cloned().collect(),
                        _ => {
                            let line = text[..arg_at].matches('\n').count() + 1;
                            reads.dynamic.push(format!("{rel}:{line}: {needle}{ident}"));
                            continue;
                        }
                    }
                };
                for name in literals {
                    let shaped = name
                        .chars()
                        .next()
                        .is_some_and(|ch| ch.is_ascii_uppercase())
                        && name
                            .chars()
                            .all(|ch| ch.is_ascii_uppercase() || ch.is_ascii_digit() || ch == '_');
                    if shaped {
                        reads.names.entry(name).or_default().insert(rel.clone());
                    } else {
                        reads.not_names += 1;
                    }
                }
            }
        }
    }
    reads
}

/// The environment is only hermetic for the names the constructor knows about,
/// so a name production starts reading tomorrow must be decided on the day it is
/// added: removed by the constructor (a `GITPULSE_`, `MANVI_`, `LAPPI_` or
/// `PORTLESS_` name is removed by prefix) or listed in `ALLOWED_ENV_NAMES` with a
/// reason. Reads through a variable (`env::var(name)`) cannot be named by a
/// source scan; they are printed so a reviewer can see the blind spot, not
/// counted as clean.
#[test]
fn every_environment_name_read_under_src_is_scrubbed_or_allowed() {
    let reads = scan_env_reads(&[manifest("src")]);
    assert!(
        reads.names.len() > 40,
        "the scan found only {} names; it has stopped reading the source",
        reads.names.len()
    );
    let allowed: BTreeMap<&str, &str> = ALLOWED_ENV_NAMES.iter().copied().collect();
    assert_eq!(
        allowed.len(),
        ALLOWED_ENV_NAMES.len(),
        "ALLOWED_ENV_NAMES lists a name twice"
    );
    let unclassified: Vec<String> = reads
        .names
        .iter()
        .filter(|(name, _)| {
            !common::env::hermetic::is_scrubbed(name)
                && !common::env::hermetic::is_kept_test_knob(name)
                && !allowed.contains_key(name.as_str())
        })
        .map(|(name, files)| format!("{name} (read in {files:?})"))
        .collect();
    assert!(
        unclassified.is_empty(),
        "environment names read under src/ that the hermetic constructor neither removes \
         nor keeps on purpose. Add the name to `SCRUBBED` in src/test_support/env.rs, or to \
         ALLOWED_ENV_NAMES here with a reason:\n{}\n(blind spot: {} reads take a runtime value \
         and cannot be named: {:?})",
        unclassified.join("\n"),
        reads.dynamic.len(),
        reads.dynamic
    );
    let stale: Vec<&str> = allowed
        .keys()
        .copied()
        .filter(|name| !reads.names.contains_key(*name) || common::env::hermetic::is_scrubbed(name))
        .collect();
    assert!(
        stale.is_empty(),
        "ALLOWED_ENV_NAMES entries nothing reads, or that the constructor now removes: {stale:?}"
    );
}

/// Scoped names the suites set for a child process they spawn. The child is the
/// same test binary and inherits `GITPULSE_TEST_HERMETIC_ROOT`, so its
/// constructor returns before it scrubs anything: the value the parent set
/// arrives intact. Nothing a developer exports reaches these, so they are not
/// kept; each is listed with the test that sets it.
const SET_FOR_A_CHILD: &[(&str, &str)] = &[
    (
        "GITPULSE_E2E_GRANT_REPO",
        "cli_e2e and build_cache_integration pass the fixture repository to their grant helper",
    ),
    (
        "GITPULSE_E2E_MAIN",
        "repository_trust passes the main checkout to its isolated subprocess",
    ),
    (
        "GITPULSE_E2E_WORKTREE",
        "repository_trust passes the linked worktree to its isolated subprocess",
    ),
    (
        "WAYLODE_E2E_OLD",
        "repository_trust passes the earlier repository to its isolated subprocess",
    ),
    (
        "WAYLODE_E2E_NEW",
        "repository_trust passes the repository made in its place to its isolated subprocess",
    ),
    (
        "WAYLODE_E2E_RECORD",
        "repository_trust passes the name of the trust record to its isolated subprocess",
    ),
    (
        "GITPULSE_E2E_READY",
        "repository_trust passes the readiness file to its isolated subprocess",
    ),
    (
        "GITPULSE_PROBE_FULL_STDERR",
        "logging_process selects the stderr-pipe mode of its child",
    ),
    (
        "GITPULSE_PROBE_STATUS_FILE",
        "logging_process names the status file of each child",
    ),
    (
        "GITPULSE_LOGGING_PROBE",
        "logging_process selects the mode of its child",
    ),
    (
        "GITPULSE_FAKE_AGENT_ROLE",
        "mcp_sessions selects the role of the fake agent it spawns",
    ),
    (
        "GITPULSE_LOG_DIR",
        "mcp_sessions and logging_process give each child the log directory it writes to",
    ),
    (
        "GITPULSE_SIGNAL_TEARDOWN_DIR",
        "signal_teardown passes the scratch directory to the child it signals",
    ),
    (
        "GITPULSE_FSEVENT_FAULT",
        "native_watcher_faults selects the injected fault of its child",
    ),
    (
        "DISPLAY",
        "hermetic_contract's desktop-session probe exports it to its child",
    ),
    (
        "WAYLAND_DISPLAY",
        "hermetic_contract's desktop-session probe exports it to its child",
    ),
    (
        "DBUS_SESSION_BUS_ADDRESS",
        "hermetic_contract's desktop-session probe exports it to its child",
    ),
    (
        "XDG_RUNTIME_DIR",
        "hermetic_contract's desktop-session probe removes it for its child, to prove an unset one stays unset",
    ),
];

/// The integration crates, benches and the workspace crates' own tests read
/// scoped names too, and the source scan above does not see them. A name read
/// there that the constructor removes is a switch a developer can export and the
/// test never sees: it must be kept on purpose (`KEPT_PREFIXES`) or be a value the
/// suite sets for a child (`SET_FOR_A_CHILD`).
#[test]
fn every_scoped_name_a_test_reads_survives_the_constructor_or_is_set_for_a_child() {
    let mut roots = vec![manifest("tests"), manifest("benches")];
    for krate in std::fs::read_dir(manifest("../crates")).unwrap() {
        let krate = krate.unwrap().path();
        roots.extend(
            ["tests", "benches"]
                .map(|dir| krate.join(dir))
                .into_iter()
                .filter(|dir| dir.is_dir()),
        );
    }
    let reads = scan_env_reads(&roots);
    let scoped: BTreeMap<&String, &BTreeSet<String>> = reads
        .names
        .iter()
        .filter(|(name, _)| common::env::hermetic::is_scrubbed(name))
        .collect();
    assert!(
        reads.names.len() > 20,
        "the scan found only {} names under tests, benches and crates; it has stopped reading them",
        reads.names.len()
    );
    let child: BTreeMap<&str, &str> = SET_FOR_A_CHILD.iter().copied().collect();
    assert_eq!(
        child.len(),
        SET_FOR_A_CHILD.len(),
        "SET_FOR_A_CHILD lists a name twice"
    );
    let swallowed: Vec<String> = scoped
        .iter()
        .filter(|(name, _)| !child.contains_key(name.as_str()))
        .map(|(name, files)| format!("{name} (read in {files:?})"))
        .collect();
    assert!(
        swallowed.is_empty(),
        "tests read these names, but the hermetic constructor removes them from the test \
         process, so a value a developer exports never arrives. If a developer sets it, \
         add it to `KEPT_PREFIXES` in src/test_support/env.rs with the reason; if the \
         suite sets it for a child process, add it to SET_FOR_A_CHILD here:\n{}\n(blind \
         spot: {} reads take a runtime value and cannot be named: {:?})",
        swallowed.join("\n"),
        reads.dynamic.len(),
        reads.dynamic
    );
    let stale: Vec<&str> = child
        .keys()
        .copied()
        .filter(|name| !scoped.contains_key(&name.to_string()))
        .collect();
    assert!(
        stale.is_empty(),
        "SET_FOR_A_CHILD entries no test reads, or the constructor no longer removes: {stale:?}"
    );
}

/// A name being on the kept list is a claim about a process the constructor ran
/// in. Run it: a fresh copy of this binary, with the hermetic markers removed so
/// its constructor really runs, is started with the opt-in drivers and a
/// terminal's session variables exported, and reports what is left. The drivers
/// survive and the session variables do not.
#[test]
fn an_exported_opt_in_driver_reaches_the_test_process_and_a_session_variable_does_not() {
    use waylode_lib::procguard::LockedSpawn;
    let kept = [
        "WAYLODE_MANVI_BIN",
        "GITPULSE_MANVI_BIN",
        "GITPULSE_DEVMAP_BIN",
        "GITPULSE_HOST_LOAD_ONCE",
        "WAYLODE_REQUIRE_PRIVATE_GROUP_TEST",
        "WAYLODE_LIVE_REQUIRE_BINARIES",
    ];
    let gone = [
        "GITPULSE_SESSION_ID",
        "GITPULSE_RUSTC_BIN",
        "MANVI_STATE_DIR",
        "LAPPI_SOCKET",
        "DC_COMPAT_BINARY",
    ];
    let mut command = std::process::Command::new(std::env::current_exe().unwrap());
    command
        .args([
            "--exact",
            "scrub_probe_child",
            "--ignored",
            "--nocapture",
            "--test-threads=1",
        ])
        .env_remove("GITPULSE_TEST_HERMETIC_ROOT")
        .env_remove("GITPULSE_TEST_HERMETIC_OWNER")
        .env("GITPULSE_TEST_SCRUB_PROBE_KEPT", kept.join(","))
        .env("GITPULSE_TEST_SCRUB_PROBE_GONE", gone.join(","));
    for name in kept.into_iter().chain(gone) {
        command.env(name, "/exported/by/a/developer");
    }
    let output = command.output_locked().unwrap();
    let text = String::from_utf8_lossy(&output.stdout).into_owned()
        + &String::from_utf8_lossy(&output.stderr);
    assert!(
        output.status.success() && text.contains("scrub probe: ok"),
        "the child did not see the drivers kept and the session variables removed:\n{text}"
    );
}

/// The child half of the test above. Ignored so it only runs when spawned.
#[test]
#[ignore = "child of an_exported_opt_in_driver_reaches_the_test_process_and_a_session_variable_does_not"]
fn scrub_probe_child() {
    let names = |key: &str| {
        std::env::var(key)
            .expect("probe list")
            .split(',')
            .map(String::from)
            .collect::<Vec<_>>()
    };
    for name in names("GITPULSE_TEST_SCRUB_PROBE_KEPT") {
        assert_eq!(
            std::env::var(&name).as_deref(),
            Ok("/exported/by/a/developer"),
            "{name} was exported and did not survive the constructor"
        );
    }
    for name in names("GITPULSE_TEST_SCRUB_PROBE_GONE") {
        assert!(
            std::env::var_os(&name).is_none(),
            "{name} survived the constructor"
        );
    }
    println!("scrub probe: ok");
}

/// The desktop session is removed like any session variable, but kept aside so
/// a test that drives a real toolkit can put it back. A fresh copy of this
/// binary, its constructor really running, is started with a desktop session
/// exported: the variables are gone, and `restore_desktop_session` brings back
/// exactly the ones that were set.
#[test]
fn the_desktop_session_is_removed_and_comes_back_only_on_request() {
    use waylode_lib::procguard::LockedSpawn;
    let mut command = std::process::Command::new(std::env::current_exe().unwrap());
    command
        .args([
            "--exact",
            "desktop_session_probe_child",
            "--ignored",
            "--nocapture",
            "--test-threads=1",
        ])
        .env_remove("GITPULSE_TEST_HERMETIC_ROOT")
        .env_remove("GITPULSE_TEST_HERMETIC_OWNER")
        .env("DISPLAY", ":99")
        .env("WAYLAND_DISPLAY", "wayland-probe")
        .env("DBUS_SESSION_BUS_ADDRESS", "unix:path=/probe/bus")
        .env_remove("XDG_RUNTIME_DIR");
    for key in common::env::hermetic::DESKTOP_SESSION {
        command.env_remove(format!("GITPULSE_TEST_DESKTOP_{key}"));
    }
    let output = command.output_locked().unwrap();
    let text = String::from_utf8_lossy(&output.stdout).into_owned()
        + &String::from_utf8_lossy(&output.stderr);
    assert!(
        output.status.success() && text.contains("desktop probe: ok"),
        "the child did not see the desktop session removed and then restored:\n{text}"
    );
}

/// The child half of the test above. Ignored so it only runs when spawned.
#[test]
#[ignore = "child of the_desktop_session_is_removed_and_comes_back_only_on_request"]
fn desktop_session_probe_child() {
    for key in common::env::hermetic::DESKTOP_SESSION {
        assert!(
            std::env::var_os(key).is_none(),
            "{key} survived the constructor"
        );
    }
    common::env::hermetic::restore_desktop_session();
    assert_eq!(std::env::var("DISPLAY").as_deref(), Ok(":99"));
    assert_eq!(
        std::env::var("WAYLAND_DISPLAY").as_deref(),
        Ok("wayland-probe")
    );
    assert_eq!(
        std::env::var("DBUS_SESSION_BUS_ADDRESS").as_deref(),
        Ok("unix:path=/probe/bus")
    );
    assert!(
        std::env::var_os("XDG_RUNTIME_DIR").is_none(),
        "a variable that was not set came back"
    );
    println!("desktop probe: ok");
}

/// Lines (1-based, with their text) where an elapsed time is compared against a
/// `Duration::from_*` that is not wrapped in `coverage_relaxed`.
///
/// A limit is the text after the `<` up to the first `,`, `;`, `{` or `=>`, which ends the
/// comparison inside `assert!(elapsed < Duration::from_secs(5), "..")`. It is
/// read across lines because rustfmt breaks a long assertion so the `Duration`
/// sits on the line after `elapsed <`; a per-line check missed every one of
/// those. Only a comparison counts: a benchmark that reports `{elapsed:?}` has
/// no `<` after `elapsed` and is not flagged. Comment lines are skipped.
fn bare_wall_clock_limits(text: &str) -> Vec<(usize, String)> {
    let lines: Vec<&str> = text.lines().collect();
    let mut found = Vec::new();
    for (index, line) in lines.iter().enumerate() {
        let code = line.trim_start();
        if code.starts_with("//") {
            continue;
        }
        let Some(limit_start) = elapsed_comparison_end(code) else {
            continue;
        };
        let mut limit = String::from(&code[limit_start..]);
        for next in lines.iter().skip(index + 1).take(2) {
            if limit_end(&limit).is_some() {
                break;
            }
            limit.push(' ');
            limit.push_str(next.trim());
        }
        let limit = &limit[..limit_end(&limit).unwrap_or(limit.len())];
        if limit.contains("Duration::from_") && !limit.contains("coverage_relaxed") {
            found.push((index + 1, code.to_string()));
        }
    }
    found
}

/// Where a limit's text ends: the `,` that precedes an assertion message, the
/// `;` of a statement, the `{` of an `if`/`while` body, or a match arm's `=>`.
fn limit_end(text: &str) -> Option<usize> {
    text.find([',', ';', '{'])
        .into_iter()
        .chain(text.find("=>"))
        .min()
}

/// Byte offset just past the `<` of an `elapsed < ..` / `.elapsed() < ..` /
/// `x.elapsed < ..` comparison on this line, if there is one.
fn elapsed_comparison_end(code: &str) -> Option<usize> {
    let mut from = 0;
    while let Some(found) = code[from..].find("elapsed") {
        let after = from + found + "elapsed".len();
        let rest = code[after..].trim_start_matches("()").trim_start();
        // `<` and `<=` compare; `<<` is a shift and never follows `elapsed`
        // in a limit.
        if let Some(tail) = rest.strip_prefix('<') {
            if !tail.starts_with('<') {
                return Some(code.len() - tail.len());
            }
        }
        from = after;
    }
    None
}

/// A wall-clock limit asserted as a bare `Duration::from_millis(400)` is a limit
/// nobody scaled for an instrumented or loaded runner, and when it includes a
/// process spawn it fails on contention rather than on a bug. Every such
/// assertion goes through `coverage_relaxed`, the one helper, so the scaling
/// rule lives in one place.
#[test]
fn no_wall_clock_assertion_bypasses_the_scaling_helper() {
    let mut files = Vec::new();
    rust_files(&manifest("src"), &mut files);
    rust_files(&manifest("tests"), &mut files);
    let owner = manifest("src/test_support/env.rs");
    let this = manifest("tests/hermetic_contract.rs");
    let bin = manifest("src/bin");
    let mut offenders = Vec::new();
    for path in files {
        // `src/bin/*` are separate crates with no access to the helper.
        if path == owner || path == this || path.starts_with(&bin) {
            continue;
        }
        let text = std::fs::read_to_string(&path).unwrap();
        for (line, code) in bare_wall_clock_limits(&text) {
            offenders.push(format!("{}:{}: {}", path.display(), line, code));
        }
    }
    assert!(
        offenders.is_empty(),
        "wall-clock limits must be written `coverage_relaxed(Duration::from_..)`:\n{}",
        offenders.join("\n")
    );
}

/// The guard above is only worth having if it sees the shapes the suite really
/// contains, so its matcher is pinned on them directly.
#[test]
fn the_wall_clock_matcher_sees_single_line_and_wrapped_limits_only() {
    let flagged = |source: &str| bare_wall_clock_limits(source).len();
    // Single line, field or binding, either spelling of the elapsed time.
    assert_eq!(
        flagged("assert!(elapsed < Duration::from_secs(10), \"x\");"),
        1
    );
    assert_eq!(
        flagged("assert!(t.elapsed() < Duration::from_millis(5));"),
        1
    );
    assert_eq!(
        flagged("assert!(answer.elapsed < Duration::from_secs(10));"),
        1
    );
    // The rustfmt-wrapped form: the limit is on the next line.
    assert_eq!(
        flagged("assert!(\n    elapsed < std::time::Duration::from_secs(5),\n    \"slow\"\n);"),
        1
    );
    assert_eq!(
        flagged("assert!(\n    elapsed <\n        Duration::from_secs(5),\n    \"slow\"\n);"),
        1
    );
    assert_eq!(flagged("assert!(elapsed <= Duration::from_secs(5));"), 1);
    // Routed through the helper, in either layout.
    assert_eq!(
        flagged("assert!(elapsed < coverage_relaxed(Duration::from_secs(5)));"),
        0
    );
    assert_eq!(
        flagged(
            "assert!(\n    elapsed < coverage_relaxed(Duration::from_secs(5)),\n    \"slow\"\n);"
        ),
        0
    );
    // Not assertions: a deadline loop and a match guard compare against a variable.
    assert_eq!(
        flagged("while t.elapsed() < timeout {\n    let d = Duration::from_secs(1);\n}"),
        0
    );
    assert_eq!(
        flagged(
            "Ok(None) if started.elapsed() < timeout => {\n    sleep(Duration::from_millis(5));\n}"
        ),
        0
    );
    // Not limits: a reported time, a non-Duration bound, a Duration in the message,
    // and a comment.
    assert_eq!(flagged("println!(\"took {elapsed:?}\");"), 0);
    assert_eq!(
        flagged("assert!(elapsed < budget, \"over {:?}\", Duration::from_secs(1));"),
        0
    );
    assert_eq!(
        flagged("let elapsed = started.elapsed();\nlet wait = Duration::from_secs(5);"),
        0
    );
    assert_eq!(flagged("// assert!(elapsed < Duration::from_secs(5));"), 0);
}

/// Commits `count` empty commits dated `epoch` in a fresh repository whose only
/// global git config is the file at `global`, and returns how many entries
/// `HEAD`'s reflog holds afterwards.
fn reflog_entries_after_commits(global: &Path, epoch: u64, count: usize) -> usize {
    use waylode_lib::procguard::LockedSpawn;
    waylode_lib::engine::process::run_process_with_unlimited_spawn_rate();
    let dir = tempfile::TempDir::new().unwrap();
    let date = format!("{epoch} +0000");
    let git = |args: &[&str]| {
        let output = std::process::Command::new("git")
            .args(args)
            .current_dir(dir.path())
            .env("GIT_CONFIG_GLOBAL", global)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_AUTHOR_NAME", "Test User")
            .env("GIT_AUTHOR_EMAIL", "test@example.com")
            .env("GIT_COMMITTER_NAME", "Test User")
            .env("GIT_COMMITTER_EMAIL", "test@example.com")
            .env("GIT_AUTHOR_DATE", &date)
            .env("GIT_COMMITTER_DATE", &date)
            .output_locked()
            .expect("spawn git");
        assert!(
            output.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8_lossy(&output.stdout).into_owned()
    };
    git(&["init", "-q", "-b", "main"]);
    for i in 0..count {
        git(&["commit", "-q", "--allow-empty", "-m", &format!("c{i}")]);
    }
    git(&["reflog", "show", "--format=%H", "HEAD"])
        .lines()
        .count()
}

/// Git 2.54's `commit` runs `maintenance run --auto`, which expires reflog
/// entries older than the expiry once 100 of them have aged out, so a fixture
/// dated at a fixed epoch loses its history the day the epoch turns old. The
/// fixture here is dated a year before the epoch the suites use and carries
/// more than 100 entries, so it is past every expiry git has.
#[test]
fn a_git_config_written_through_the_helper_keeps_a_year_old_reflog_whole() {
    const A_YEAR: u64 = 365 * 24 * 60 * 60;
    const FIXTURE_EPOCH: u64 = 1_790_000_000;
    const COMMITS: usize = 130;
    let scratch = tempfile::TempDir::new().unwrap();
    let global = scratch.path().join("gitconfig");
    common::env::write_git_config(&global, "").unwrap();
    assert_eq!(
        reflog_entries_after_commits(&global, FIXTURE_EPOCH - A_YEAR, COMMITS),
        COMMITS,
        "auto-maintenance expired reflog entries of a fixture config written through the helper"
    );
}

/// The application's own git runs with `GIT_CONFIG_GLOBAL` stripped and reads
/// `$HOME/.gitconfig`, so the hermetic home has to carry the same pin.
#[test]
fn the_hermetic_home_pins_git_maintenance_for_the_applications_own_git() {
    for path in [
        common::env::hermetic::pinned_git_config(),
        PathBuf::from(std::env::var_os("HOME").unwrap()).join(".gitconfig"),
    ] {
        let text = std::fs::read_to_string(&path).unwrap_or_default();
        assert!(
            text.contains(common::env::GIT_MAINTENANCE_PIN),
            "{} does not pin git maintenance",
            path.display()
        );
    }
}

/// A test that points `GIT_CONFIG_GLOBAL` at a config of its own (`/dev/null`,
/// an empty file) drops the hermetic config and with it the maintenance pin.
/// Every file that assigns the variable goes through the helper.
#[test]
fn every_test_that_assigns_git_config_global_goes_through_the_pinning_helper() {
    let mut files = Vec::new();
    rust_files(&manifest("src"), &mut files);
    rust_files(&manifest("tests"), &mut files);
    let mut offenders = Vec::new();
    for file in files {
        if file.ends_with("test_support/env.rs") || file.ends_with("tests/hermetic_contract.rs") {
            continue;
        }
        let text = std::fs::read_to_string(&file).unwrap();
        if !assigns_git_config_global(&text) {
            continue;
        }
        if !text.contains("pinned_git_config") && !text.contains("write_git_config") {
            offenders.push(file.display().to_string());
        }
    }
    assert!(
        offenders.is_empty(),
        "these files assign GIT_CONFIG_GLOBAL without pinned_git_config()/write_git_config(): {offenders:?}"
    );
}

/// Whether the text assigns `GIT_CONFIG_GLOBAL` (as an `.env(..)`, `.set(..)` or
/// `set_var(..)` argument, possibly broken onto the next line by rustfmt), as
/// opposed to reading it or listing it among variables to strip.
fn assigns_git_config_global(text: &str) -> bool {
    text.match_indices("\"GIT_CONFIG_GLOBAL\"").any(|(at, _)| {
        let before = text[..at].trim_end();
        before.ends_with(".env(") || before.ends_with(".set(") || before.ends_with("set_var(")
    })
}

// ---------------------------------------------------------------------------
// Short sleeps in test code
// ---------------------------------------------------------------------------

/// The reasons a sub-100 ms sleep may stay in test code, each with the rule that
/// makes it safe. The test for each is the same: would the assertion that follows
/// be MORE likely to fail if the sleep were ten times longer, as it is on a host
/// that stretches short sleeps? Only a sleep for which the answer is no may be
/// listed, and a sleep that paces a burst and then asserts a count or a time
/// belongs in `clock-seam-needed` until it is converted, never in another bucket.
const SLEEP_REASONS: &[(&str, &str)] = &[
    (
        "bounded-poll",
        "inside a loop that re-checks a condition until a deadline; the loop, not \
         the sleep, decides (checked: the sleep must sit in a loop)",
    ),
    (
        "unbounded-poll",
        "inside a loop that re-checks a flag or condition with no clock of its own \
         (a peer thread, accept loop or sampler that ends when told to; the test's \
         own join or timeout bounds it); checked: the sleep must sit in a loop",
    ),
    (
        "hold",
        "keeps a resource, lock or process busy for a concurrency test; the length \
         is not asserted and a longer hold only widens the overlap",
    ),
    (
        "mtime-gap",
        "separates two file or clock timestamps; a longer gap only helps",
    ),
    (
        "production-backoff-parity",
        "the fixture mirrors a production retry or backoff pause",
    ),
    (
        "race-widen",
        "gives another thread time to reach a state before the test proceeds; the \
         assertion holds whether or not it did, so a stretch cannot break it",
    ),
    (
        "linger",
        "waits a fixed time for something NOT to happen after the awaited event \
         (a duplicate, a stray write); a stretch only strengthens the evidence",
    ),
    (
        "spacing",
        "spaces independent operations or paces a stress loop; every assertion \
         is on invariants that hold for any spacing",
    ),
    (
        "fixture-delay",
        "a stub peer, child process or fake that answers late on purpose; the \
         delay is the input, not a wait",
    ),
    (
        "clock-seam-needed",
        "paces behaviour the assertion depends on, and the code under test has no \
         clock to inject; named debt, not a pass",
    ),
];

/// The committed list of sub-100 ms (or unprovable) sleeps in test code.
const SLEEP_ALLOWLIST: &str = include_str!("common/sleep_allowlist.txt");

struct SleepAllowlist {
    /// Anchor -> (reason, 1-based line in the list file).
    sites: BTreeMap<String, (String, usize)>,
    /// Path prefixes whose sleeps another lane owns, with that lane's reason.
    prefixes: Vec<(String, String)>,
    /// The exact number of short sleeps each prefix covers today.
    prefix_counts: BTreeMap<String, usize>,
    /// Malformed or duplicate lines.
    problems: Vec<String>,
}

/// Whether some file or directory of the crate has a path starting with
/// `prefix` (a text prefix, so `tests/adv_m1_` names a family of files).
fn path_prefix_matches_a_file(prefix: &str) -> bool {
    let full = manifest(prefix);
    full.exists()
        || full
            .parent()
            .and_then(|dir| std::fs::read_dir(dir).ok())
            .is_some_and(|mut entries| {
                entries.any(|entry| {
                    entry.is_ok_and(|e| {
                        e.path()
                            .to_string_lossy()
                            .starts_with(&*full.to_string_lossy())
                    })
                })
            })
}

fn reason_is_known(reason: &str) -> bool {
    SLEEP_REASONS.iter().any(|(name, _)| *name == reason)
        || reason
            .strip_prefix("owned-elsewhere:")
            .is_some_and(|owner| !owner.trim().is_empty())
}

/// `site | path | function | ordinal | reason` and `prefix | path-prefix |
/// owned-elsewhere:<owner> | <count>`; `#` starts a comment. A prefix states
/// exactly how many short sleeps it covers, so it can neither be idle nor
/// quietly absorb a new one.
fn parse_sleep_allowlist(text: &str) -> SleepAllowlist {
    let mut list = SleepAllowlist {
        sites: BTreeMap::new(),
        prefixes: Vec::new(),
        prefix_counts: BTreeMap::new(),
        problems: Vec::new(),
    };
    for (index, raw) in text.lines().enumerate() {
        let line = raw.split('#').next().unwrap_or("").trim();
        if line.is_empty() {
            continue;
        }
        let at = index + 1;
        let fields: Vec<&str> = line.split('|').map(str::trim).collect();
        match fields.as_slice() {
            ["site", file, func, ordinal, reason] => {
                let key = format!("{file}|{func}|{ordinal}");
                if ordinal.parse::<usize>().is_err() {
                    list.problems
                        .push(format!("line {at}: ordinal `{ordinal}` is not a number"));
                } else if !reason_is_known(reason) {
                    list.problems
                        .push(format!("line {at}: unknown reason `{reason}`"));
                } else if list
                    .sites
                    .insert(key.clone(), (reason.to_string(), at))
                    .is_some()
                {
                    list.problems
                        .push(format!("line {at}: `{key}` is listed twice"));
                }
            }
            ["prefix", prefix, reason, count] if reason.starts_with("owned-elsewhere:") => {
                match count.parse::<usize>() {
                    Err(_) => list
                        .problems
                        .push(format!("line {at}: count `{count}` is not a number")),
                    Ok(0) => list.problems.push(format!(
                        "line {at}: a prefix that covers no sleep is a standing exemption; delete it"
                    )),
                    Ok(_) if !reason_is_known(reason) => list
                        .problems
                        .push(format!("line {at}: unknown reason `{reason}`")),
                    Ok(_) if !path_prefix_matches_a_file(prefix) => list
                        .problems
                        .push(format!("line {at}: nothing under `{prefix}`")),
                    Ok(n) => {
                        list.prefixes.push((prefix.to_string(), reason.to_string()));
                        list.prefix_counts.insert(prefix.to_string(), n);
                    }
                }
            }
            _ => list
                .problems
                .push(format!("line {at}: cannot read `{line}`")),
        }
    }
    list
}

/// Every sleep in the crate's test code (sources and integration tests), flagged
/// or not. This file and the scanner carry sleeps in snippets only.
fn test_code_sleeps() -> Vec<sleep_scan::Site> {
    let mut files = Vec::new();
    rust_files(&manifest("src"), &mut files);
    rust_files(&manifest("tests"), &mut files);
    let this = manifest("tests/hermetic_contract.rs");
    let scanner = manifest("tests/common/sleep_scan.rs");
    files.retain(|file| *file != this && *file != scanner);
    sleep_scan::scan(&manifest(""), &files)
}

/// A host that stretches a 10 ms sleep to tens of milliseconds turns every test
/// that paces behaviour or asserts timing around a short sleep red with no change
/// to the code. Every sub-100 ms sleep in test code, and every one whose length
/// cannot be proved, is therefore listed in `tests/common/sleep_allowlist.txt`
/// with the reason it cannot flake; a new one fails here until it is converted to
/// a condition wait (`test_support::wait_until`) or listed with an honest reason.
#[test]
fn every_short_sleep_in_test_code_is_listed_with_a_reason() {
    let list = parse_sleep_allowlist(SLEEP_ALLOWLIST);
    let sites = test_code_sleeps();
    assert!(
        sites.len() > 300,
        "the scan saw only {} sleeps in test code; it has stopped finding them",
        sites.len()
    );
    let unlisted: Vec<String> = sites
        .iter()
        .filter(|site| site.flagged())
        .filter(|site| {
            !list.sites.contains_key(&site.key())
                && !list
                    .prefixes
                    .iter()
                    .any(|(prefix, _)| site.file.starts_with(prefix))
        })
        .map(|site| {
            format!(
                "site | {} | {} | {} | <reason>    # line {}{}: sleep({})",
                site.file,
                site.func,
                site.ordinal,
                site.line,
                if site.in_loop { " (in a loop)" } else { "" },
                site.arg
            )
        })
        .collect();
    assert!(
        unlisted.is_empty(),
        "{} test sleep(s) under 100 ms (or of unprovable length) are not in \
         tests/common/sleep_allowlist.txt. Wait on the condition with \
         `test_support::wait_until`, or add a line with one of {:?}:\n{}",
        unlisted.len(),
        SLEEP_REASONS
            .iter()
            .map(|(name, _)| *name)
            .collect::<Vec<_>>(),
        unlisted.join("\n")
    );
}

/// An allowlist entry that no longer matches a short sleep is a list that has
/// stopped checking: a converted sleep must leave the list in the same change.
#[test]
fn the_sleep_allowlist_names_only_sleeps_that_exist_and_reasons_that_hold() {
    let list = parse_sleep_allowlist(SLEEP_ALLOWLIST);
    assert!(list.problems.is_empty(), "{:#?}", list.problems);
    let sites: BTreeMap<String, sleep_scan::Site> = test_code_sleeps()
        .into_iter()
        .map(|site| (site.key(), site))
        .collect();
    let mut stale = Vec::new();
    let mut not_polls = Vec::new();
    for (key, (reason, line)) in &list.sites {
        match sites.get(key) {
            Some(site) if site.flagged() => {
                if matches!(reason.as_str(), "bounded-poll" | "unbounded-poll") && !site.in_loop {
                    not_polls.push(format!("line {line}: {key} is not inside a loop"));
                }
            }
            _ => stale.push(format!("line {line}: {key}")),
        }
    }
    assert!(
        stale.is_empty(),
        "these allowlist entries match no short sleep (converted, moved or renamed); \
         remove them:\n{}",
        stale.join("\n")
    );
    let mut miscounted = Vec::new();
    for (prefix, _) in &list.prefixes {
        let found = sites
            .values()
            .filter(|site| site.flagged() && site.file.starts_with(prefix))
            .count();
        if found != list.prefix_counts[prefix] {
            miscounted.push(format!(
                "{prefix}: the list says {}, the scan finds {found}",
                list.prefix_counts[prefix]
            ));
        }
    }
    assert!(
        miscounted.is_empty(),
        "an owned-elsewhere prefix must state exactly how many short sleeps it covers; \
         update the count (and review the new sleep) or convert the sites to per-site \
         entries:\n{}",
        miscounted.join("\n")
    );
    assert!(
        not_polls.is_empty(),
        "`bounded-poll` and `unbounded-poll` are for a sleep inside a loop that re-checks \
         a condition:\n{}",
        not_polls.join("\n")
    );
}

/// The scan is only worth having if it sees every spelling the suite contains
/// and refuses what it cannot judge, so its matcher is pinned on them directly.
#[test]
fn the_sleep_scanner_sees_every_spelling_and_fails_closed() {
    use sleep_scan::scan_snippet;
    let flagged = |source: &str| {
        scan_snippet(source)
            .into_iter()
            .filter(|site| site.flagged())
            .count()
    };
    // Spellings of a short sleep.
    for short in [
        "fn t() { thread::sleep(Duration::from_millis(5)); }",
        "fn t() { std::thread::sleep(std::time::Duration::from_millis(99)); }",
        "fn t() { sleep(Duration::from_micros(500)); }",
        "fn t() { sleep(Duration::from_nanos(1)); }",
        "fn t() { sleep(Duration::from_secs_f64(0.05)); }",
        "fn t() { sleep(Duration::from_secs_f32(0.099)); }",
        "async fn t() { tokio::time::sleep(Duration::from_millis(10)).await; }",
        "fn t() { clock.sleep(Duration::from_millis(10)); }",
        "fn t() { sleep(Duration::from_millis(1_0)); }",
        "fn t() { sleep(coverage_relaxed(Duration::from_millis(5))); }",
        "fn t() { sleep(Duration::from_millis(30) * 2); }",
        "fn t() { sleep(Duration::from_millis(40) + Duration::from_millis(40)); }",
        "fn t() { sleep(Duration::ZERO); }",
    ] {
        assert_eq!(flagged(short), 1, "{short}");
    }
    // Names resolve within the file, and the value decides.
    assert_eq!(
        flagged("const SETTLE: Duration = Duration::from_millis(20);\nfn t() { sleep(SETTLE); }"),
        1
    );
    assert_eq!(
        flagged("const POLL_MS: u64 = 5;\nfn t() { sleep(Duration::from_millis(POLL_MS)); }"),
        1
    );
    assert_eq!(
        flagged("fn t() { let nap = Duration::from_millis(7); sleep(nap); }"),
        1
    );
    assert_eq!(
        flagged("const SLOW: Duration = Duration::from_millis(250);\nfn t() { sleep(SLOW); }"),
        0
    );
    // A name defined twice with different values cannot be judged.
    assert_eq!(
        flagged(
            "fn a() { let nap = Duration::from_millis(500); }\n\
             fn b() { let nap = Duration::from_millis(5); sleep(nap); }"
        ),
        1
    );
    // Unprovable lengths fail closed.
    for unknown in [
        "fn t(hold: Duration) { sleep(hold); }",
        "fn t(ms: u64) { sleep(Duration::from_millis(ms)); }",
        "fn t() { sleep(POLL.min(left)); }",
        "fn t() { sleep(Duration::from_millis(rng.next() % 26)); }",
    ] {
        assert_eq!(flagged(unknown), 1, "{unknown}");
        assert!(scan_snippet(unknown)[0].nanos.is_none(), "{unknown}");
    }
    // Long enough, or not a sleep at all.
    for fine in [
        "fn t() { sleep(Duration::from_millis(100)); }",
        "fn t() { sleep(Duration::from_secs(1)); }",
        "fn t() { sleep(Duration::from_secs_f64(0.1)); }",
        "fn t() { sleep(crate::test_support::coverage_relaxed(Duration::from_millis(500))); }",
        "fn t() { sleep(Duration::from_millis(60) + Duration::from_millis(60)); }",
        "fn sleep(pid: i32) -> bool { pid > 0 }",
        "fn t() { sleeper(\"5\"); let sleepers = 1; }",
        "fn t() { // sleep(Duration::from_millis(5))\n}",
        "fn t() { let s = \"sleep(Duration::from_millis(5))\"; }",
        "fn t() { let s = r#\"sleep(Duration::from_millis(5))\"#; }",
        "fn t() { /* sleep(Duration::from_millis(5)) */ }",
    ] {
        assert_eq!(flagged(fine), 0, "{fine}");
    }
    // The anchor counts every sleep of a function, whatever its length, and
    // qualifies a method by its impl.
    let sites = scan_snippet(
        "fn a() { sleep(Duration::from_secs(1)); sleep(Duration::from_millis(5)); }\n\
         impl Drop for Guard { fn drop(&mut self) { sleep(Duration::from_millis(5)); } }\n\
         impl<T> Waiter<T> where T: Send { fn drop(&mut self) { sleep(Duration::from_millis(5)); } }",
    );
    let keys: Vec<String> = sites.iter().map(sleep_scan::Site::key).collect();
    assert_eq!(
        keys,
        [
            "snippet.rs|a|0",
            "snippet.rs|a|1",
            "snippet.rs|Guard::drop|0",
            "snippet.rs|Waiter::drop|0"
        ]
    );
    // `impl Trait` in a parameter list is not an impl block.
    let helper = scan_snippet("fn wait_for(mut done: impl FnMut() -> bool) { sleep(D); }");
    assert_eq!(helper[0].key(), "snippet.rs|wait_for|0");
    // Loops: a poll is in one, a plain wait and a Drop impl are not.
    let in_loop = |source: &str| scan_snippet(source)[0].in_loop;
    assert!(in_loop("fn t() { while !done() { sleep(D); } }"));
    assert!(in_loop("fn t() { for _ in 0..9 { sleep(D); } }"));
    assert!(in_loop("fn t() { let s = loop { sleep(D); }; }"));
    assert!(in_loop("fn t() { 'outer: loop { if x { sleep(D); } } }"));
    assert!(in_loop(
        "fn t() { while unsafe { probe() } != pid && now() < deadline { sleep(D); } }"
    ));
    assert!(in_loop(
        "fn t() { let s = (0..100).find_map(|_| { sleep(D); probe() }); }"
    ));
    assert!(!in_loop("fn t() { sleep(D); }"));
    assert!(!in_loop(
        "impl Drop for G { fn drop(&mut self) { sleep(D); } }"
    ));
    assert!(!in_loop("fn t() { v.for_each(|x| { sleep(D); }); }"));
}

/// What is test code decides what is scanned, so the boundary is pinned.
#[test]
fn the_sleep_scanner_scans_test_code_and_only_test_code() {
    let root = tempfile::TempDir::new().unwrap();
    let write = |rel: &str, text: &str| {
        let path = root.path().join(rel);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, text).unwrap();
        path
    };
    let nap = "fn nap() { std::thread::sleep(std::time::Duration::from_millis(5)); }\n";
    let files = vec![
        write("src/prod.rs", nap),
        write(
            "src/bad.rs",
            &format!("#[cfg(not(test))]\nmod m {{ {nap} }}\n"),
        ),
        write(
            "src/anyof.rs",
            &format!("#[cfg(any(test, unix))]\nmod m {{ {nap} }}\n"),
        ),
        write(
            "src/inline.rs",
            &format!("fn p() {{}}\n#[cfg(test)]\nmod tests {{ {nap} }}\n"),
        ),
        write(
            "src/allof.rs",
            &format!("#[cfg(all(test, unix))]\nmod tests {{ {nap} }}\n"),
        ),
        write(
            "src/test_fn.rs",
            &format!("#[test]\nfn t() {{ {nap} }}\nfn after() {{}}\n"),
        ),
        write("src/host.rs", "#[cfg(test)]\nmod adv;\nmod real;\n"),
        write("src/host/adv.rs", nap),
        write("src/host/real.rs", nap),
        write("src/named_tests.rs", nap),
        write("src/mod_host/mod.rs", "#[cfg(test)]\nmod inner;\n"),
        write("src/mod_host/inner.rs", nap),
        write("tests/integration.rs", nap),
        write("src/test_support/helper.rs", nap),
    ];
    let seen: BTreeSet<String> = sleep_scan::scan(root.path(), &files)
        .into_iter()
        .map(|site| site.file)
        .collect();
    let expected: BTreeSet<String> = [
        "src/inline.rs",
        "src/allof.rs",
        "src/test_fn.rs",
        "src/host/adv.rs",
        "src/named_tests.rs",
        "src/mod_host/inner.rs",
        "tests/integration.rs",
        "src/test_support/helper.rs",
    ]
    .into_iter()
    .map(String::from)
    .collect();
    assert_eq!(seen, expected);
    assert!(sleep_scan::cfg_requires_test("test"));
    assert!(sleep_scan::cfg_requires_test("all(unix, test)"));
    assert!(sleep_scan::cfg_requires_test("any(test, all(test, unix))"));
    assert!(!sleep_scan::cfg_requires_test("any(test, unix)"));
    assert!(!sleep_scan::cfg_requires_test("not(test)"));
    assert!(!sleep_scan::cfg_requires_test("all(testing, unix)"));
}

/// A `prefix | .. | owned-elsewhere:..` line allowlists EVERY short sleep ever
/// added under it. One that covers no short sleep today is not holding a
/// conversion in flight, it is a standing exemption for the next sleep someone
/// adds to that file, with no test left to refuse it.
#[test]
fn an_owned_elsewhere_prefix_covers_a_sleep_that_exists_today() {
    let list = parse_sleep_allowlist(SLEEP_ALLOWLIST);
    let sites = test_code_sleeps();
    let idle: Vec<&str> = list
        .prefixes
        .iter()
        .map(|(prefix, _)| prefix.as_str())
        .filter(|prefix| {
            !sites
                .iter()
                .any(|site| site.flagged() && site.file.starts_with(prefix))
        })
        .collect();
    assert!(
        idle.is_empty(),
        "these owned-elsewhere prefixes cover no short sleep, so they silently allow every \
         future one: {idle:?}"
    );
}

/// A duration name is judged by the one definition the file has. A parameter of
/// another function that happens to share the name of a literal-valued binding
/// elsewhere in the file is not that definition: its value is the caller's, so
/// the sleep is unprovable and must be flagged.
#[test]
fn a_parameter_sharing_a_name_with_a_long_binding_elsewhere_is_unprovable() {
    let sites = sleep_scan::scan_snippet(
        "fn a() { let nap = Duration::from_millis(500); sleep(nap); }\n\
         fn b(nap: Duration) { sleep(nap); }",
    );
    let in_b = sites.iter().find(|site| site.func == "b").unwrap();
    assert!(
        in_b.flagged(),
        "`sleep(nap)` with `nap` a parameter was judged {:?} ns from another function's binding",
        in_b.nanos
    );
}
