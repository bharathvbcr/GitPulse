//! Plan and apply against a temp HOME and a recording runner; the real `~` and
//! the real agent CLIs are never touched.

use super::*;
use std::cell::RefCell;

type Call = (String, Vec<String>);

struct FakeRunner {
    calls: RefCell<Vec<Call>>,
    /// Answers `get` calls: (agent program, server_name, success, output).
    get: RefCell<Vec<(String, String, bool, String)>>,
    /// Answers `<program> mcp list` calls: (agent program, success, output).
    mcp_list: RefCell<Vec<(String, bool, String)>>,
    /// Answers `claude plugin list --json` / `agy plugin list --json`: (success, output).
    plugins: RefCell<(bool, String)>,
    /// Answers `agy plugin validate ...`: (success, output).
    validate: RefCell<(bool, String)>,
    /// Answers `claude plugin marketplace add ...`: (success, output).
    plugin_marketplace: RefCell<(bool, String)>,
    /// Answers `claude plugin install ...`: (success, output).
    plugin_install: RefCell<(bool, String)>,
    /// When true, a successful `plugin install` flips `plugins` to `waylode_plugin(true)`.
    plugin_install_activates: bool,
    /// When true, a successful `mcp remove waylode` flips `get` for `waylode` to `NOT_FOUND`.
    remove_clears_waylode: bool,
    add_ok: bool,
    remove_ok: bool,
}

impl FakeRunner {
    fn new(get: Vec<(&str, bool, &str)>) -> Self {
        FakeRunner {
            calls: RefCell::new(Vec::new()),
            get: RefCell::new(
                get.into_iter()
                    .map(|(p, s, o)| (p.to_string(), SERVER_NAME.to_string(), s, o.to_string()))
                    .collect(),
            ),
            mcp_list: RefCell::new(Vec::new()),
            plugins: RefCell::new((true, "[]".to_string())),
            validate: RefCell::new((true, r#"{"findings":[]}"#.to_string())),
            plugin_marketplace: RefCell::new((true, String::new())),
            plugin_install: RefCell::new((true, String::new())),
            plugin_install_activates: false,
            remove_clears_waylode: false,
            add_ok: true,
            remove_ok: true,
        }
    }
    fn with_legacy(self, program: &str, success: bool, output: &str) -> Self {
        self.get.borrow_mut().push((
            program.to_string(),
            LEGACY_SERVER_NAME.to_string(),
            success,
            output.to_string(),
        ));
        self
    }
    fn with_mcp_list(self, program: &str, success: bool, output: &str) -> Self {
        self.mcp_list
            .borrow_mut()
            .push((program.to_string(), success, output.to_string()));
        self
    }
    fn with_plugins(self, success: bool, output: &str) -> Self {
        *self.plugins.borrow_mut() = (success, output.to_string());
        self
    }
    fn with_validate(self, success: bool, output: &str) -> Self {
        *self.validate.borrow_mut() = (success, output.to_string());
        self
    }
    fn with_plugin_marketplace(self, success: bool, output: &str) -> Self {
        *self.plugin_marketplace.borrow_mut() = (success, output.to_string());
        self
    }
    fn with_plugin_install(self, success: bool, output: &str) -> Self {
        *self.plugin_install.borrow_mut() = (success, output.to_string());
        self
    }
    fn with_live_plugin_state(mut self) -> Self {
        self.plugin_install_activates = true;
        self.remove_clears_waylode = true;
        self
    }
    fn plugin_actions(&self) -> Vec<Call> {
        self.calls
            .borrow()
            .iter()
            .filter(|(_, a)| {
                a.first().map(String::as_str) == Some("plugin")
                    && matches!(
                        a.get(1).map(String::as_str),
                        Some("marketplace") | Some("install")
                    )
            })
            .cloned()
            .collect()
    }
    fn adds(&self) -> Vec<Call> {
        self.calls
            .borrow()
            .iter()
            .filter(|(_, a)| a.get(1).map(String::as_str) == Some("add"))
            .cloned()
            .collect()
    }
    fn removes(&self) -> Vec<Call> {
        self.calls
            .borrow()
            .iter()
            .filter(|(_, a)| a.get(1).map(String::as_str) == Some("remove"))
            .cloned()
            .collect()
    }
}

impl CliRunner for FakeRunner {
    fn run(&self, program: &str, args: &[String]) -> Result<CliRun, String> {
        self.calls
            .borrow_mut()
            .push((program.to_string(), args.to_vec()));
        if args.first().map(String::as_str) == Some("plugin") {
            match args.get(1).map(String::as_str) {
                Some("validate") => {
                    let (success, output) = self.validate.borrow().clone();
                    return Ok(CliRun { success, output });
                }
                Some("marketplace") => {
                    let (success, output) = self.plugin_marketplace.borrow().clone();
                    return Ok(CliRun { success, output });
                }
                Some("install") => {
                    let (success, output) = self.plugin_install.borrow().clone();
                    if success && self.plugin_install_activates {
                        *self.plugins.borrow_mut() = (true, waylode_plugin(true));
                    }
                    return Ok(CliRun { success, output });
                }
                _ => {
                    let (success, output) = self.plugins.borrow().clone();
                    return Ok(CliRun { success, output });
                }
            }
        }
        if args.get(1).map(String::as_str) == Some("list") {
            let answers = self.mcp_list.borrow();
            if let Some((_, success, output)) = answers.iter().find(|(p, _, _)| p == program) {
                return Ok(CliRun {
                    success: *success,
                    output: output.clone(),
                });
            }
            return Ok(CliRun {
                success: true,
                output: "NAME  TYPE  STATUS  COMMAND/URL\n".to_string(),
            });
        }
        if args.get(1).map(String::as_str) == Some("get") {
            let server_name = args.get(2).map(String::as_str).unwrap_or(SERVER_NAME);
            let answers = self.get.borrow();
            if let Some((_, _, success, output)) = answers
                .iter()
                .find(|(p, srv, _, _)| p == program && srv == server_name)
            {
                return Ok(CliRun {
                    success: *success,
                    output: output.clone(),
                });
            }
            if server_name == LEGACY_SERVER_NAME {
                return Ok(CliRun {
                    success: false,
                    output: format!("No MCP server named \"{LEGACY_SERVER_NAME}\""),
                });
            }
            return Err("no answer scripted".into());
        }
        if args.get(1).map(String::as_str) == Some("remove") {
            if self.remove_ok
                && self.remove_clears_waylode
                && args.get(2).map(String::as_str) == Some(SERVER_NAME)
            {
                for entry in self.get.borrow_mut().iter_mut() {
                    if entry.0 == program && entry.1 == SERVER_NAME {
                        entry.2 = false;
                        entry.3 = NOT_FOUND.to_string();
                    }
                }
            }
            return Ok(CliRun {
                success: self.remove_ok,
                output: if self.remove_ok {
                    String::new()
                } else {
                    "remove failed".into()
                },
            });
        }
        Ok(CliRun {
            success: self.add_ok,
            output: if self.add_ok {
                String::new()
            } else {
                "boom".into()
            },
        })
    }
}

const NOT_FOUND: &str = "No MCP server named \"waylode\"";

struct Fixture {
    _dir: tempfile::TempDir,
    home: PathBuf,
    bundle: PathBuf,
}

#[allow(dead_code)]
impl Fixture {
    fn new() -> Self {
        fixture()
    }
}

fn fixture() -> Fixture {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().join("home");
    let bundle = dir.path().join("Waylode.app/Contents/MacOS");
    std::fs::create_dir_all(&home).unwrap();
    std::fs::create_dir_all(&bundle).unwrap();
    for name in ["waylode-mcp", "waylode-hook"] {
        std::fs::write(bundle.join(name), b"#!/bin/sh\n").unwrap();
    }
    Fixture {
        _dir: dir,
        home,
        bundle,
    }
}

fn env<'a>(
    fx: &Fixture,
    runner: &'a dyn CliRunner,
    find: &'a dyn Fn(&str) -> Option<String>,
) -> ConnectEnv<'a> {
    ConnectEnv {
        home: fx.home.clone(),
        antigravity_home: None,
        cargo_bin: fx.home.join(".cargo/bin"),
        mcp: Ok(fx.bundle.join("waylode-mcp")),
        hook: Ok(fx.bundle.join("waylode-hook")),
        find_tool: find,
        runner,
    }
}

fn both(name: &str) -> Option<String> {
    matches!(name, "claude" | "codex").then(|| format!("/fake/bin/{name}"))
}

fn none(_: &str) -> Option<String> {
    None
}

fn action<'a>(plan: &'a ConnectPlan, id: &str) -> &'a ConnectAction {
    plan.actions.iter().find(|a| a.id == id).unwrap()
}

#[test]
fn plan_is_side_effect_free_and_lists_links_and_registrations() {
    let fx = fixture();
    let runner = FakeRunner::new(vec![
        ("/fake/bin/claude", false, NOT_FOUND),
        ("/fake/bin/codex", false, NOT_FOUND),
    ]);
    let plan = build_plan(&env(&fx, &runner, &both));
    assert!(plan.available && plan.has_work());
    assert_eq!(plan.agents_found, ["claude", "codex"]);
    assert_eq!(plan.actions.len(), 6);
    assert!(plan
        .actions
        .iter()
        .all(|a| a.state == ConnectActionState::Todo));
    assert!(!fx.home.join(".local").exists(), "a plan must not write");
    assert!(runner.adds().is_empty(), "a plan must not register");
}

#[test]
fn register_argv_is_exact_for_each_agent() {
    let fx = fixture();
    let runner = FakeRunner::new(vec![
        ("/fake/bin/claude", false, NOT_FOUND),
        ("/fake/bin/codex", false, NOT_FOUND),
    ]);
    apply(&env(&fx, &runner, &both));
    let mcp = fx.bundle.join("waylode-mcp").to_string_lossy().into_owned();
    let to_strings = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
    assert_eq!(
        runner.plugin_actions(),
        vec![
            (
                "/fake/bin/claude".to_string(),
                to_strings(&["plugin", "marketplace", "add", "bharathvbcr/GitPulse"])
            ),
            (
                "/fake/bin/claude".to_string(),
                to_strings(&["plugin", "install", "waylode@waylode"])
            ),
        ]
    );
    assert_eq!(
        runner.adds(),
        vec![(
            "/fake/bin/codex".to_string(),
            to_strings(&["mcp", "add", "waylode", "--", &mcp])
        ),]
    );
    let gets: Vec<Call> = runner
        .calls
        .borrow()
        .iter()
        .filter(|(_, a)| a[1] == "get")
        .cloned()
        .collect();
    assert_eq!(gets[0].1, to_strings(&["mcp", "get", "waylode"]));
    assert_eq!(gets[1].1, to_strings(&["mcp", "get", "gitpulse"]));
    assert_eq!(gets[2].1, to_strings(&["mcp", "get", "waylode", "--json"]));
    assert_eq!(gets[3].1, to_strings(&["mcp", "get", "gitpulse", "--json"]));
}

#[cfg(unix)]
#[test]
fn apply_creates_links_and_legacy_aliases_and_second_apply_is_idempotent() {
    let fx = fixture();
    let runner =
        FakeRunner::new(vec![("/fake/bin/claude", false, NOT_FOUND)]).with_live_plugin_state();
    let only_claude = |n: &str| (n == "claude").then(|| "/fake/bin/claude".to_string());
    let first = apply(&env(&fx, &runner, &only_claude));
    assert!(first.results.iter().all(|r| r.ok), "{:?}", first.results);
    assert!(first.plan.claude_hooks_active);
    for (link_name, target_name) in [
        ("waylode-mcp", "waylode-mcp"),
        ("waylode-hook", "waylode-hook"),
        ("gitpulse-mcp", "waylode-mcp"),
        ("gitpulse-hook", "waylode-hook"),
    ] {
        let link = fx.home.join(".local/bin").join(link_name);
        assert_eq!(
            std::fs::read_link(&link).unwrap(),
            fx.bundle.join(target_name),
            "{link_name}"
        );
    }

    // Claude now reports the installed waylode@waylode plugin active.
    let runner = FakeRunner::new(vec![("/fake/bin/claude", false, NOT_FOUND)])
        .with_plugins(true, &waylode_plugin(true));
    let second = apply(&env(&fx, &runner, &only_claude));
    assert!(!second.plan.has_work());
    assert!(second.plan.claude_hooks_active);
    assert!(runner.adds().is_empty(), "idempotent: no mcp add");
    assert!(
        runner.plugin_actions().is_empty(),
        "idempotent: no second plugin install"
    );
    assert!(second.results.iter().all(|r| r.ok));
}

#[test]
fn hard_link_or_copy_links_without_cmd_shims() {
    let fx = fixture();
    let src = fx.bundle.join("waylode-mcp");
    let dst = fx.home.join(".local/bin/waylode-mcp.exe");
    hard_link_or_copy(&src, &dst).expect("hard_link_or_copy succeeds");
    assert_eq!(std::fs::read(&dst).unwrap(), std::fs::read(&src).unwrap());
    assert!(!fx.home.join(".local/bin/waylode-mcp.cmd").exists());
}

#[cfg(unix)]
#[test]
fn never_overwrites_a_file_or_a_link_pointing_elsewhere() {
    let fx = fixture();
    let bin = fx.home.join(".local/bin");
    std::fs::create_dir_all(&bin).unwrap();
    std::fs::write(bin.join("waylode-mcp"), b"mine").unwrap();
    let elsewhere = fx.home.join("other-hook");
    std::fs::write(&elsewhere, b"other").unwrap();
    std::os::unix::fs::symlink(&elsewhere, bin.join("waylode-hook")).unwrap();

    let runner = FakeRunner::new(vec![]);
    let out = apply(&env(&fx, &runner, &none));
    let mcp = action(&out.plan, "link:waylode-mcp");
    let hook = action(&out.plan, "link:waylode-hook");
    assert_eq!(mcp.state, ConnectActionState::Blocked);
    assert!(mcp.detail.contains("not a link"));
    assert_eq!(hook.state, ConnectActionState::Blocked);
    assert!(hook.detail.contains("not to this app"));
    assert_eq!(std::fs::read(bin.join("waylode-mcp")).unwrap(), b"mine");
    assert_eq!(
        std::fs::read_link(bin.join("waylode-hook")).unwrap(),
        elsewhere
    );
}

#[test]
fn detects_and_cleans_legacy_gitpulse_entries_in_claude_and_codex() {
    let fx = fixture();
    let codex_legacy = r#"{"name":"gitpulse","transport":{"type":"stdio","command":"/Applications/GitPulse.app/Contents/MacOS/gitpulse-mcp","args":[]}}"#;
    let runner = FakeRunner::new(vec![
        ("/fake/bin/claude", false, NOT_FOUND),
        ("/fake/bin/codex", false, NOT_FOUND),
    ])
    .with_legacy(
        "/fake/bin/claude",
        true,
        "gitpulse:\n  Scope: User config (available in all your projects)\n  Command: /old/gitpulse-mcp\n",
    )
    .with_legacy("/fake/bin/codex", true, codex_legacy);

    let out = apply(&env(&fx, &runner, &both));
    let claude_clean = action(&out.plan, "cleanup-legacy:claude");
    let codex_clean = action(&out.plan, "cleanup-legacy:codex");
    assert_eq!(claude_clean.state, ConnectActionState::Todo);
    assert_eq!(codex_clean.state, ConnectActionState::Todo);
    let removes = runner.removes();
    assert_eq!(
        removes,
        vec![
            (
                "/fake/bin/claude".to_string(),
                vec![
                    "mcp".into(),
                    "remove".into(),
                    "gitpulse".into(),
                    "-s".into(),
                    "user".into()
                ]
            ),
            (
                "/fake/bin/codex".to_string(),
                vec!["mcp".into(), "remove".into(), "gitpulse".into()]
            ),
        ]
    );
    assert!(out
        .results
        .iter()
        .filter(|r| r.id.starts_with("cleanup-legacy:"))
        .all(|r| r.ok));
}

#[test]
fn an_existing_registration_with_another_command_is_left_alone() {
    let fx = fixture();
    let runner = FakeRunner::new(vec![(
        "/fake/bin/claude",
        true,
        "waylode:\n  Command: waylode-mcp\n",
    )]);
    let only_claude = |n: &str| (n == "claude").then(|| "/fake/bin/claude".to_string());
    let out = apply(&env(&fx, &runner, &only_claude));
    let reg = action(&out.plan, "register:claude");
    assert_eq!(reg.state, ConnectActionState::Blocked);
    assert!(reg.detail.contains("`waylode-mcp`"));
    assert!(runner.adds().is_empty());
}

#[test]
fn codex_registration_is_read_from_json() {
    let fx = fixture();
    let mcp = fx.bundle.join("waylode-mcp");
    // Built as JSON, not formatted into text: a Windows path carries backslashes
    // that a bare `{}` would leave as invalid escapes.
    let json = serde_json::json!({
        "name": "waylode",
        "transport": {"type": "stdio", "command": mcp.to_string_lossy(), "args": []},
    })
    .to_string();
    let runner = FakeRunner::new(vec![("/fake/bin/codex", true, json.as_str())]);
    let only_codex = |n: &str| (n == "codex").then(|| "/fake/bin/codex".to_string());
    let plan = build_plan(&env(&fx, &runner, &only_codex));
    assert_eq!(
        action(&plan, "register:codex").state,
        ConnectActionState::Done
    );
}

#[test]
fn a_check_that_could_not_run_is_not_read_as_not_registered() {
    let fx = fixture();
    let runner = FakeRunner::new(vec![("/fake/bin/claude", false, "network timeout")]);
    let only_claude = |n: &str| (n == "claude").then(|| "/fake/bin/claude".to_string());
    let out = apply(&env(&fx, &runner, &only_claude));
    let reg = action(&out.plan, "register:claude");
    assert_eq!(reg.state, ConnectActionState::Blocked);
    assert!(reg.detail.contains("Could not check"));
    assert!(
        runner.adds().is_empty(),
        "unknown must never trigger an add"
    );
}

#[test]
fn a_refused_add_is_reported_per_action() {
    let fx = fixture();
    let mut runner = FakeRunner::new(vec![("/fake/bin/codex", false, NOT_FOUND)]);
    runner.add_ok = false;
    let only_codex = |n: &str| (n == "codex").then(|| "/fake/bin/codex".to_string());
    let out = apply(&env(&fx, &runner, &only_codex));
    let result = out
        .results
        .iter()
        .find(|r| r.id == "register:codex")
        .unwrap();
    assert!(!result.ok);
    assert!(result.message.contains("boom"));
}

#[test]
fn without_agent_clis_only_links_are_offered() {
    let fx = fixture();
    let runner = FakeRunner::new(vec![]);
    let plan = build_plan(&env(&fx, &runner, &none));
    assert!(plan.agents_found.is_empty());
    assert!(plan
        .actions
        .iter()
        .all(|a| a.kind == ConnectActionKind::Link));
    assert!(runner.calls.borrow().is_empty());
}

#[test]
fn nothing_is_offered_when_no_bundled_binary_was_found() {
    let fx = fixture();
    let runner = FakeRunner::new(vec![]);
    let mut e = env(&fx, &runner, &both);
    e.mcp = Err("waylode-mcp is not next to this app.".into());
    e.hook = Err("waylode-hook is not next to this app.".into());
    let plan = build_plan(&e);
    assert!(!plan.available);
    assert!(plan.actions.is_empty());
    assert!(plan.reason.contains("not next to this app"));
    assert!(apply(&e).results.is_empty());
    assert!(!fx.home.join(".local").exists());
}

#[cfg(unix)]
#[test]
fn the_real_runner_passes_the_argv_through_a_bounded_child() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("argv.log");
    let script = dir.path().join("claude");
    std::fs::write(
        &script,
        format!(
            "#!/bin/sh\nprintf '%s\\n' \"$@\" > '{}'\necho ok\n",
            log.display()
        ),
    )
    .unwrap();
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
    let args: Vec<String> = [
        "mcp",
        "add",
        "--scope",
        "user",
        "waylode",
        "--",
        "/x y/waylode-mcp",
    ]
    .iter()
    .map(|s| s.to_string())
    .collect();
    let run = BoundedCliRunner
        .run(&script.to_string_lossy(), &args)
        .unwrap();
    assert!(run.success && run.output.contains("ok"));
    let logged = std::fs::read_to_string(&log).unwrap();
    assert_eq!(logged.lines().collect::<Vec<_>>(), args);
}

#[test]
fn relative_or_empty_home_offers_nothing_and_writes_nothing() {
    let fx = fixture();
    let runner = FakeRunner::new(vec![("/fake/bin/claude", false, NOT_FOUND)]);
    for home in [PathBuf::new(), PathBuf::from("relative/home")] {
        let mut e = env(&fx, &runner, &both);
        e.home = home;
        let plan = build_plan(&e);
        assert!(!plan.available, "no absolute home must not be offered");
        assert!(plan.actions.is_empty());
        assert!(plan.reason.contains("home directory"), "{}", plan.reason);
        let outcome = apply(&e);
        assert!(outcome.results.is_empty(), "apply must do nothing");
    }
    assert!(!std::path::Path::new(".local/bin/waylode-mcp").exists());
    assert!(runner.adds().is_empty());
}

#[test]
fn translocated_bundle_is_refused_with_a_move_instruction() {
    let fx = fixture();
    let runner = FakeRunner::new(vec![("/fake/bin/claude", false, NOT_FOUND)]);
    let mut e = env(&fx, &runner, &both);
    let moved = PathBuf::from(
        "/private/var/folders/xy/T/AppTranslocation/ABCD/d/Waylode.app/Contents/MacOS",
    );
    e.mcp = Ok(moved.join("waylode-mcp"));
    e.hook = Ok(moved.join("waylode-hook"));
    let plan = build_plan(&e);
    assert!(!plan.available);
    assert!(plan.actions.is_empty());
    assert!(plan.reason.contains("/Applications"), "{}", plan.reason);
    assert!(apply(&e).results.is_empty());
    assert!(!fx.home.join(".local").exists());
    assert!(runner.adds().is_empty());
}

#[test]
fn link_details_say_what_depends_on_path() {
    let fx = fixture();
    let runner = FakeRunner::new(vec![]);
    let e = env(&fx, &runner, &none);
    let before = build_plan(&e);
    assert!(action(&before, "link:waylode-hook")
        .detail
        .contains("must be on your shell's PATH"));
    let outcome = apply(&e);
    let done = action(&outcome.plan, "link:waylode-hook");
    // Unix links and Windows hard-links (or copies) need no privilege, so the
    // action is done; elsewhere it stays to do and says why, and the plan
    // keeps naming the PATH note.
    #[cfg(any(unix, windows))]
    assert_eq!(done.state, ConnectActionState::Done);
    #[cfg(not(any(unix, windows)))]
    {
        assert_eq!(done.state, ConnectActionState::Todo);
        let refusal = outcome
            .results
            .iter()
            .find(|r| r.id == "link:waylode-hook")
            .expect("the hook link was attempted");
        assert!(!refusal.ok);
        assert!(
            refusal
                .message
                .contains("links are not created on this platform"),
            "{}",
            refusal.message
        );
    }
    assert!(
        done.detail.contains("must be on your shell's PATH"),
        "{}",
        done.detail
    );
}

/// `claude plugin list --json` with Waylode's plugin installed, in the shape
/// Claude Code 2026 prints (only the fields read here matter).
fn waylode_plugin(enabled: bool) -> String {
    format!(
        r#"[{{"id":"waylode@waylode","version":"1.4.0","scope":"user","enabled":{enabled},
            "mcpServers":{{"waylode":{{"type":"stdio","command":"waylode-mcp","args":[]}}}}}},
           {{"id":"other@market","enabled":true,"mcpServers":{{"other":{{"command":"x"}}}}}}]"#
    )
}

fn only_claude(n: &str) -> Option<String> {
    (n == "claude").then(|| "/fake/bin/claude".to_string())
}

#[test]
fn a_server_the_waylode_plugin_provides_is_not_registered_a_second_time() {
    let fx = fixture();
    let runner = FakeRunner::new(vec![("/fake/bin/claude", false, NOT_FOUND)])
        .with_plugins(true, &waylode_plugin(true));
    let out = apply(&env(&fx, &runner, &only_claude));
    let reg = action(&out.plan, "register:claude");
    assert_eq!(reg.state, ConnectActionState::Done, "{}", reg.detail);
    assert!(reg.detail.contains("waylode@waylode"), "{}", reg.detail);
    assert!(reg.detail.contains("PATH"), "{}", reg.detail);
    assert!(runner.adds().is_empty(), "no duplicate user-scope server");
}

#[test]
fn a_disabled_plugin_does_not_count_as_providing_the_server() {
    let fx = fixture();
    let runner = FakeRunner::new(vec![("/fake/bin/claude", false, NOT_FOUND)])
        .with_plugins(true, &waylode_plugin(false));
    let plan = build_plan(&env(&fx, &runner, &only_claude));
    assert!(!plan.claude_hooks_active);
    let plugin_action = action(&plan, "plugin:claude");
    assert_eq!(plugin_action.kind, ConnectActionKind::Plugin);
    assert_eq!(plugin_action.state, ConnectActionState::Todo);
}

#[test]
fn a_plugin_check_that_could_not_run_blocks_the_registration() {
    let fx = fixture();
    for (success, output) in [
        (false, "error: unknown command 'plugin'"),
        (true, "not json"),
    ] {
        let runner = FakeRunner::new(vec![("/fake/bin/claude", false, NOT_FOUND)])
            .with_plugins(success, output);
        let out = apply(&env(&fx, &runner, &only_claude));
        let reg = action(&out.plan, "register:claude");
        assert_eq!(reg.state, ConnectActionState::Blocked, "{output}");
        assert!(reg.detail.contains("plugin"), "{}", reg.detail);
        assert!(runner.adds().is_empty());
    }
}

#[test]
fn plugin_and_registration_together_are_reported_as_two_servers() {
    let fx = fixture();
    let runner = FakeRunner::new(vec![(
        "/fake/bin/claude",
        true,
        "waylode:\n  Scope: User config (available in all your projects)\n  Command: /old/waylode-mcp\n",
    )])
    .with_plugins(true, &waylode_plugin(true));
    let plan = build_plan(&env(&fx, &runner, &only_claude));
    let reg = action(&plan, "register:claude");
    assert_eq!(reg.state, ConnectActionState::Blocked);
    assert!(reg.detail.contains("two"), "{}", reg.detail);
    assert_eq!(reg.commands, ["claude mcp remove waylode -s user"]);
}

#[test]
fn a_different_registration_shows_the_commands_that_switch_it() {
    let fx = fixture();
    // The commands are shell text, so the path is quoted the way `shell_quote`
    // quotes it: a Windows path (backslashes, a drive colon) needs the quotes.
    let mcp = shell_quote(&fx.bundle.join("waylode-mcp").to_string_lossy());
    let codex_json = r#"{"name":"waylode","transport":{"type":"stdio","command":"/Users/me/.cargo/bin/waylode-mcp","args":[]}}"#;
    let runner = FakeRunner::new(vec![
        (
            "/fake/bin/claude",
            true,
            "waylode:\n  Scope: Local config (private to you in this project)\n  Command: waylode-mcp\n",
        ),
        ("/fake/bin/codex", true, codex_json),
    ]);
    let out = apply(&env(&fx, &runner, &both));
    let claude = action(&out.plan, "register:claude");
    assert_eq!(claude.state, ConnectActionState::Blocked);
    assert_eq!(
        claude.commands,
        [
            "claude mcp remove waylode -s local".to_string(),
            format!("claude mcp add --scope user waylode -- {mcp}"),
        ]
    );
    let codex = action(&out.plan, "register:codex");
    assert_eq!(codex.state, ConnectActionState::Blocked);
    assert!(codex.detail.contains("/Users/me/.cargo/bin/waylode-mcp"));
    assert_eq!(
        codex.commands,
        [
            "codex mcp remove waylode".to_string(),
            format!("codex mcp add waylode -- {mcp}"),
        ]
    );
    assert!(runner.adds().is_empty(), "switching is the user's to run");
    assert!(
        !runner
            .calls
            .borrow()
            .iter()
            .any(|(_, a)| a.get(1).map(String::as_str) == Some("remove")),
        "Connect never removes a registration"
    );
}

#[cfg(unix)]
#[test]
fn a_link_pointing_elsewhere_shows_the_command_that_repoints_it() {
    let fx = fixture();
    let bin = fx.home.join(".local/bin");
    std::fs::create_dir_all(&bin).unwrap();
    let foreign = fx.home.join("custom-hook-wrapper");
    std::fs::write(&foreign, b"#!/bin/sh\n").unwrap();
    std::os::unix::fs::symlink(&foreign, bin.join("waylode-hook")).unwrap();
    let runner = FakeRunner::new(vec![]);
    let plan = build_plan(&env(&fx, &runner, &none));
    let hook = action(&plan, "link:waylode-hook");
    assert_eq!(hook.state, ConnectActionState::Blocked);
    assert_eq!(
        hook.commands,
        [format!(
            "ln -sfn {} {}",
            fx.bundle.join("waylode-hook").display(),
            bin.join("waylode-hook").display()
        )]
    );
    assert!(action(&plan, "link:waylode-mcp").commands.is_empty());
}

#[cfg(unix)]
#[test]
fn repoints_dangling_and_stale_waylode_or_gitpulse_symlinks_atomically() {
    let fx = fixture();
    let bin = fx.home.join(".local/bin");
    std::fs::create_dir_all(&bin).unwrap();

    // 1. Dangling DMG symlink (moved/unmounted app volume).
    std::os::unix::fs::symlink(
        "/Volumes/Waylode/Waylode.app/Contents/MacOS/waylode-hook",
        bin.join("waylode-hook"),
    )
    .unwrap();

    // 2. Live symlink pointing to an older GitPulse.app binary.
    let old_bundle = fx.home.join("OldGitPulse.app/Contents/MacOS");
    std::fs::create_dir_all(&old_bundle).unwrap();
    let old_mcp = old_bundle.join("gitpulse-mcp");
    std::fs::write(&old_mcp, b"#!/bin/sh\n").unwrap();
    std::os::unix::fs::symlink(&old_mcp, bin.join("waylode-mcp")).unwrap();

    let runner = FakeRunner::new(vec![]);
    let plan = build_plan(&env(&fx, &runner, &none));
    assert_eq!(
        action(&plan, "link:waylode-hook").state,
        ConnectActionState::Todo
    );
    assert_eq!(
        action(&plan, "link:waylode-mcp").state,
        ConnectActionState::Todo
    );

    let outcome = apply(&env(&fx, &runner, &none));
    assert!(
        outcome.results.iter().all(|r| r.ok),
        "{:?}",
        outcome.results
    );
    assert_eq!(
        std::fs::read_link(bin.join("waylode-hook")).unwrap(),
        fx.bundle.join("waylode-hook")
    );
    assert_eq!(
        std::fs::read_link(bin.join("waylode-mcp")).unwrap(),
        fx.bundle.join("waylode-mcp")
    );
    assert!(!outcome.plan.has_work());
}

#[test]
fn an_older_cargo_install_copy_is_named_beside_the_link() {
    let fx = fixture();
    let cargo_bin = fx.home.join(".cargo/bin");
    std::fs::create_dir_all(&cargo_bin).unwrap();
    // `cargo install` names it `waylode-hook.exe` on Windows.
    let copy = cargo_bin.join(link_dest_name("waylode-hook"));
    std::fs::write(&copy, b"old").unwrap();
    let runner = FakeRunner::new(vec![]);
    let plan = build_plan(&env(&fx, &runner, &none));
    let hook = action(&plan, "link:waylode-hook");
    assert_eq!(
        hook.state,
        ConnectActionState::Todo,
        "the copy does not block the link"
    );
    assert!(
        hook.detail.contains(&copy.display().to_string()),
        "{}",
        hook.detail
    );
    assert!(
        hook.detail.contains("bun run mcp:install"),
        "{}",
        hook.detail
    );
    assert_eq!(hook.commands, ["cargo uninstall waylode"]);
    let mcp = action(&plan, "link:waylode-mcp");
    assert!(mcp.commands.is_empty(), "no copy of waylode-mcp there");
}

#[test]
fn the_claude_registration_says_which_profile_it_writes() {
    let fx = fixture();
    let runner = FakeRunner::new(vec![("/fake/bin/claude", false, NOT_FOUND)]);
    let plan = build_plan(&env(&fx, &runner, &only_claude));
    let plugin = action(&plan, "plugin:claude");
    assert!(
        plugin.detail.contains("CLAUDE_CONFIG_DIR"),
        "{}",
        plugin.detail
    );
    assert!(
        plugin.detail.contains("Copy setup prompt"),
        "{}",
        plugin.detail
    );
}

#[test]
fn json_answers_are_read_through_a_wrapper_notice_and_trailing_hook_noise() {
    // What a real `claude` prints here, stdout and stderr merged: a shell
    // wrapper's notice before the JSON and a SessionEnd hook line after it.
    let fx = fixture();
    let noisy = format!(
        "claude: ignoring CLAUDE_CONFIG_DIR from the shell; this directory has no seat pin\n{}\nSessionEnd hook [/x/hook.sh] failed: Hook cancelled\n",
        waylode_plugin(true)
    );
    let runner =
        FakeRunner::new(vec![("/fake/bin/claude", false, NOT_FOUND)]).with_plugins(true, &noisy);
    let plan = build_plan(&env(&fx, &runner, &only_claude));
    let reg = action(&plan, "register:claude");
    assert_eq!(reg.state, ConnectActionState::Done, "{}", reg.detail);

    let mcp = fx.bundle.join("waylode-mcp");
    let json = format!(
        "warning: something\n{}\ntrailing\n",
        serde_json::json!({
            "name": "waylode",
            "transport": {"type": "stdio", "command": mcp.to_string_lossy()},
        })
    );
    let runner = FakeRunner::new(vec![("/fake/bin/codex", true, json.as_str())]);
    let only_codex = |n: &str| (n == "codex").then(|| "/fake/bin/codex".to_string());
    let plan = build_plan(&env(&fx, &runner, &only_codex));
    assert_eq!(
        action(&plan, "register:codex").state,
        ConnectActionState::Done
    );
}

#[test]
fn build_plan_uses_shared_host_preflight_seam_once() {
    use std::cell::RefCell;

    let fx = fixture();
    let mcp = fx.bundle.join("waylode-mcp");
    let claude_ok = format!("waylode:\n  Command: {}\n", mcp.display());
    let codex_ok = serde_json::json!({
        "name": "waylode",
        "transport": {"type": "stdio", "command": mcp.to_string_lossy()},
    })
    .to_string();
    let runner = FakeRunner::new(vec![
        ("/fake/bin/claude", true, claude_ok.as_str()),
        ("/fake/bin/codex", true, codex_ok.as_str()),
    ]);
    let probes = RefCell::new(Vec::new());
    let find = |name: &str| {
        probes.borrow_mut().push(name.to_string());
        Some(format!("/fake/bin/{name}"))
    };
    let plan = build_plan(&env(&fx, &runner, &find));
    assert_eq!(*probes.borrow(), vec!["claude", "cursor", "codex", "agy"]);
    assert_eq!(
        plan.agents_found,
        vec!["claude", "codex", "antigravity", "cursor"]
    );
    assert_eq!(
        plan.agent_commands
            .iter()
            .map(|c| (c.agent.as_str(), c.label.as_str()))
            .collect::<Vec<_>>(),
        vec![
            (
                IntegrationHost::Claude.as_str(),
                IntegrationHost::Claude.label()
            ),
            (
                IntegrationHost::Codex.as_str(),
                IntegrationHost::Codex.label()
            ),
            (
                IntegrationHost::Antigravity.as_str(),
                IntegrationHost::Antigravity.label()
            ),
            (
                IntegrationHost::Cursor.as_str(),
                IntegrationHost::Cursor.label()
            ),
            ("opencode", "OpenCode"),
        ]
    );
}

#[test]
fn coinstalled_devmap_mcp_auto_injects_waylode_mcp_no_devmap_env() {
    let fx = fixture();
    let runner = FakeRunner::new(vec![
        ("/fake/bin/claude", false, NOT_FOUND),
        ("/fake/bin/codex", false, NOT_FOUND),
    ]);
    runner.get.borrow_mut().extend([
        (
            "/fake/bin/claude".to_string(),
            "devmap".to_string(),
            true,
            "devmap:\n  Command: /usr/local/bin/devmap\n".to_string(),
        ),
        (
            "/fake/bin/codex".to_string(),
            "devmap".to_string(),
            true,
            "{\"name\":\"devmap\",\"transport\":{\"type\":\"stdio\",\"command\":\"/usr/local/bin/devmap\"}}".to_string(),
        ),
    ]);
    let out = apply(&env(&fx, &runner, &both));
    let mcp = fx.bundle.join("waylode-mcp").to_string_lossy().into_owned();
    let to_strings = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
    assert_eq!(
        runner.adds(),
        vec![(
            "/fake/bin/codex".to_string(),
            to_strings(&[
                "mcp",
                "add",
                "waylode",
                "--env",
                "WAYLODE_MCP_NO_DEVMAP=1",
                "--",
                &mcp
            ])
        ),]
    );
    assert!(action(&out.plan, "plugin:claude")
        .commands
        .iter()
        .any(|c| c.contains("WAYLODE_MCP_NO_DEVMAP=1")));
    assert!(action(&out.plan, "register:codex")
        .target
        .contains("WAYLODE_MCP_NO_DEVMAP=1"));
    assert_eq!(
        shell_quote("bad;id$(rm)"),
        "'bad;id$(rm)'",
        "shell_quote must single-quote shell metacharacters"
    );
}

#[test]
fn legacy_gitpulse_plugin_is_flagged_for_migration_instead_of_done() {
    let fx = fixture();
    let legacy_only = r#"[{"id":"gitpulse@gitpulse","version":"0.9.0","scope":"user","enabled":true,
        "mcpServers":{"gitpulse":{"type":"stdio","command":"gitpulse-mcp","args":[]}}}]"#;
    let runner = FakeRunner::new(vec![("/fake/bin/claude", false, NOT_FOUND)])
        .with_plugins(true, legacy_only);
    let out = apply(&env(&fx, &runner, &only_claude));
    let reg = action(&out.plan, "register:claude");
    assert_eq!(reg.state, ConnectActionState::Blocked, "{}", reg.detail);
    assert!(reg.detail.contains("Migration needed"), "{}", reg.detail);
    assert!(reg.detail.contains("gitpulse@gitpulse"), "{}", reg.detail);
    assert!(
        reg.commands
            .iter()
            .any(|c| c == "claude plugin uninstall gitpulse@gitpulse"),
        "{:?}",
        reg.commands
    );
    assert!(
        reg.commands
            .iter()
            .any(|c| c == "claude plugin install waylode@waylode"),
        "{:?}",
        reg.commands
    );
    assert!(runner.adds().is_empty());

    // Legacy plugin alongside modern waylode@waylode also stays Blocked until removed.
    let both_plugins = r#"[
        {"id":"waylode@waylode","version":"1.4.0","scope":"user","enabled":true,
         "mcpServers":{"waylode":{"type":"stdio","command":"waylode-mcp","args":[]}}},
        {"id":"gitpulse@gitpulse","version":"0.9.0","scope":"user","enabled":true,
         "mcpServers":{"gitpulse":{"type":"stdio","command":"gitpulse-mcp","args":[]}}}
    ]"#;
    let runner = FakeRunner::new(vec![("/fake/bin/claude", false, NOT_FOUND)])
        .with_plugins(true, both_plugins);
    let plan = build_plan(&env(&fx, &runner, &only_claude));
    let reg = action(&plan, "register:claude");
    assert_eq!(reg.state, ConnectActionState::Blocked, "{}", reg.detail);
    assert_eq!(reg.commands, ["claude plugin uninstall gitpulse@gitpulse"]);
}

#[test]
fn multi_host_commands_align_with_devmap_integrate_and_native_agy_contracts() {
    let fx = fixture();
    let runner = FakeRunner::new(vec![]);
    let plan = build_plan(&env(&fx, &runner, &none));
    for host in ["cursor", "opencode"] {
        let entry = plan
            .agent_commands
            .iter()
            .find(|c| c.agent == host)
            .unwrap_or_else(|| panic!("missing agent command for {host}"));
        assert!(
            entry.add.contains(&format!(
                "devmap integrate {host} --servers-only --scope user --servers-stdin"
            )) && !entry.add.contains("--dry-run")
                && !entry.add.contains("--apply"),
            "{host}: {}",
            entry.add
        );
        assert!(
            entry.verify.contains(&format!(
                "devmap integrate {host} --servers-only --scope user --servers-stdin --dry-run"
            )),
            "{host}: {}",
            entry.verify
        );
        assert!(entry.add.contains(r#""name":"waylode""#), "{}", entry.add);
    }
    let agy = plan
        .agent_commands
        .iter()
        .find(|c| c.agent == "antigravity")
        .expect("missing agent command for antigravity");
    assert!(
        agy.add.starts_with("agy mcp add waylode -- "),
        "{}",
        agy.add
    );
    assert_eq!(agy.verify, "agy mcp list");
}

fn only_agy(n: &str) -> Option<String> {
    (n == "agy").then(|| "/fake/bin/agy".to_string())
}

#[test]
fn antigravity_cli_registers_verifies_and_cleans_legacy_gitpulse() {
    let fx = fixture();
    let mcp = fx.bundle.join("waylode-mcp").to_string_lossy().into_owned();
    let runner = FakeRunner::new(vec![]).with_mcp_list(
        "/fake/bin/agy",
        true,
        "NAME      TYPE   STATUS   COMMAND/URL\ngitpulse  stdio  enabled  /old/gitpulse-mcp\n",
    );
    let out = apply(&env(&fx, &runner, &only_agy));
    assert_eq!(out.plan.agents_found, vec!["antigravity"]);
    assert_eq!(
        runner.adds(),
        vec![(
            "/fake/bin/agy".to_string(),
            vec![
                "mcp".into(),
                "add".into(),
                "waylode".into(),
                "--".into(),
                mcp
            ]
        )]
    );
    assert_eq!(
        runner.removes(),
        vec![(
            "/fake/bin/agy".to_string(),
            vec!["mcp".into(), "remove".into(), "gitpulse".into()]
        )]
    );
    assert!(out.results.iter().all(|r| r.ok), "{:?}", out.results);
}

#[test]
fn antigravity_plugin_validated_with_agy_cli_marks_done_and_detects_duplicates_and_failures() {
    let fx = fixture();
    let plugin_dir = fx.home.join(".gemini/config/plugins/waylode");
    std::fs::create_dir_all(&plugin_dir).unwrap();
    std::fs::write(plugin_dir.join("plugin.json"), r#"{"name":"waylode"}"#).unwrap();
    std::fs::write(
        plugin_dir.join("mcp.json"),
        r#"{"mcpServers":{"waylode":{"type":"stdio","command":"./bin/waylode-mcp"}}}"#,
    )
    .unwrap();
    let agy_plugins = serde_json::json!([{
        "name": "waylode",
        "enabled": true,
        "path": plugin_dir.to_string_lossy(),
        "mcpServers": ["waylode"]
    }])
    .to_string();

    let runner = FakeRunner::new(vec![]).with_plugins(true, &agy_plugins);
    let out = apply(&env(&fx, &runner, &only_agy));
    let reg = action(&out.plan, "register:antigravity");
    assert_eq!(reg.state, ConnectActionState::Done, "{}", reg.detail);
    assert!(runner.adds().is_empty(), "plugin provides server");
    assert!(runner
        .calls
        .borrow()
        .iter()
        .any(|(p, a)| p == "/fake/bin/agy" && a.get(1).map(String::as_str) == Some("validate")));

    // Strict validation failure blocks instead of registering a second server.
    let bad_runner = FakeRunner::new(vec![])
        .with_plugins(true, &agy_plugins)
        .with_validate(
            false,
            r#"{"findings":[{"severity":"error","message":"bad hook"}]}"#,
        );
    let bad_plan = build_plan(&env(&fx, &bad_runner, &only_agy));
    let bad_reg = action(&bad_plan, "register:antigravity");
    assert_eq!(bad_reg.state, ConnectActionState::Blocked);
    assert!(bad_reg.detail.contains("bad hook"), "{}", bad_reg.detail);
    assert!(bad_reg.commands[0].contains("agy plugin validate"));

    // Both plugin and mcp_config.json `waylode` entry -> Blocked duplicate.
    std::fs::write(
        fx.home.join(".gemini/config/mcp_config.json"),
        serde_json::json!({
            "mcpServers": {
                "waylode": { "command": fx.bundle.join("waylode-mcp").to_string_lossy() }
            }
        })
        .to_string(),
    )
    .unwrap();
    let dup_runner = FakeRunner::new(vec![]).with_plugins(true, &agy_plugins);
    let dup_plan = build_plan(&env(&fx, &dup_runner, &only_agy));
    let dup_reg = action(&dup_plan, "register:antigravity");
    assert_eq!(dup_reg.state, ConnectActionState::Blocked);
    assert!(
        dup_reg.detail.contains("two `waylode` servers"),
        "{}",
        dup_reg.detail
    );
    assert_eq!(dup_reg.commands, ["agy mcp remove waylode"]);
}

#[test]
fn antigravity_honors_antigravity_home_cleans_legacy_plugin_and_supports_ide_only_mcp_config() {
    let fx = fixture();
    let agy_home = fx.home.join("custom/.gemini/antigravity");
    let cfg_dir = fx.home.join("custom/.gemini/config");
    let legacy_plugin = cfg_dir.join("plugins/gitpulse");
    std::fs::create_dir_all(&legacy_plugin).unwrap();
    std::fs::write(
        legacy_plugin.join(".gitpulse-managed"),
        "managed_by=gitpulse\n",
    )
    .unwrap();
    std::fs::write(
        cfg_dir.join("mcp_config.json"),
        serde_json::json!({
            "mcpServers": {
                "other": { "command": "/usr/local/bin/other" },
                "gitpulse": { "command": "/old/gitpulse-mcp" }
            }
        })
        .to_string(),
    )
    .unwrap();

    let runner = FakeRunner::new(vec![]);
    let mut e = env(&fx, &runner, &none);
    e.antigravity_home = Some(agy_home);

    let plan = build_plan(&e);
    assert_eq!(plan.agents_found, vec!["antigravity"]);
    assert_eq!(
        action(&plan, "register:antigravity").state,
        ConnectActionState::Todo
    );
    assert_eq!(
        action(&plan, "cleanup-legacy:antigravity").state,
        ConnectActionState::Todo
    );
    assert_eq!(
        action(&plan, "cleanup-legacy:antigravity-plugin").state,
        ConnectActionState::Todo
    );

    let out = apply(&e);
    assert!(out.results.iter().all(|r| r.ok), "{:?}", out.results);
    assert!(
        !legacy_plugin.exists(),
        "legacy .gitpulse-managed plugin removed"
    );

    let saved: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(cfg_dir.join("mcp_config.json")).unwrap())
            .unwrap();
    assert_eq!(
        saved["mcpServers"]["waylode"]["command"],
        fx.bundle.join("waylode-mcp").to_string_lossy().as_ref()
    );
    assert_eq!(
        saved["mcpServers"]["other"]["command"],
        "/usr/local/bin/other"
    );
    assert!(saved["mcpServers"].get("gitpulse").is_none());
    assert_eq!(
        action(&out.plan, "register:antigravity").state,
        ConnectActionState::Done
    );
}

#[test]
fn cursor_registers_in_mcp_json_cleans_legacy_and_detects_local_plugin() {
    let fx = fixture();
    let cursor_dir = fx.home.join(".cursor");
    std::fs::create_dir_all(&cursor_dir).unwrap();
    std::fs::write(
        cursor_dir.join("mcp.json"),
        serde_json::json!({
            "mcpServers": {
                "devmap": { "type": "stdio", "command": "/usr/local/bin/devmap", "args": ["mcp"] },
                "gitpulse": { "type": "stdio", "command": "/old/gitpulse-mcp" }
            }
        })
        .to_string(),
    )
    .unwrap();

    let runner = FakeRunner::new(vec![]);
    let out = apply(&env(&fx, &runner, &none));
    assert_eq!(out.plan.agents_found, vec!["cursor"]);
    assert!(out.results.iter().all(|r| r.ok), "{:?}", out.results);
    assert_eq!(
        action(&out.plan, "register:cursor").state,
        ConnectActionState::Done
    );
    let saved: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(cursor_dir.join("mcp.json")).unwrap())
            .unwrap();
    assert_eq!(
        saved["mcpServers"]["waylode"]["command"],
        fx.bundle.join("waylode-mcp").to_string_lossy().as_ref()
    );
    assert_eq!(
        saved["mcpServers"]["devmap"]["command"],
        "/usr/local/bin/devmap"
    );
    assert!(saved["mcpServers"].get("gitpulse").is_none());

    // Local Cursor plugin (.cursor-plugin/plugin.json + .mcp.json) alongside mcp.json -> Blocked duplicate.
    let local_plugin = cursor_dir.join("plugins/local/waylode");
    std::fs::create_dir_all(local_plugin.join(".cursor-plugin")).unwrap();
    std::fs::write(
        local_plugin.join(".cursor-plugin/plugin.json"),
        r#"{"name":"waylode","displayName":"Waylode"}"#,
    )
    .unwrap();
    std::fs::write(
        local_plugin.join(".mcp.json"),
        r#"{"mcpServers":{"waylode":{"type":"stdio","command":"waylode-mcp"}}}"#,
    )
    .unwrap();
    let dup_plan = build_plan(&env(&fx, &runner, &none));
    assert_eq!(
        action(&dup_plan, "register:cursor").state,
        ConnectActionState::Blocked
    );

    // Removing mcp.json entry leaves local plugin as Done.
    std::fs::write(cursor_dir.join("mcp.json"), r#"{"mcpServers":{}}"#).unwrap();
    let plugin_only_plan = build_plan(&env(&fx, &runner, &none));
    let reg = action(&plugin_only_plan, "register:cursor");
    assert_eq!(reg.state, ConnectActionState::Done, "{}", reg.detail);
    assert!(reg.detail.contains("local Cursor"), "{}", reg.detail);
}

#[test]
fn appimage_ephemeral_mount_is_refused_in_connect_plan() {
    let fx = fixture();
    let runner = FakeRunner::new(vec![]);
    let none = |_name: &str| None;
    let mut e = env(&fx, &runner, &none);
    e.mcp = Ok(PathBuf::from(
        "/tmp/.mount_WaylodAbC123/usr/bin/waylode-mcp",
    ));
    e.hook = Ok(PathBuf::from(
        "/tmp/.mount_WaylodAbC123/usr/bin/waylode-hook",
    ));

    let plan = build_plan(&e);
    assert!(!plan.available);
    assert!(plan.actions.is_empty());
    assert!(plan.reason.contains("AppImage"), "{}", plan.reason);
}

#[cfg(unix)]
#[test]
fn foreign_dangling_symlink_is_blocked_and_apply_link_rechecks_target() {
    let fx = fixture();
    let bin_dir = fx.home.join(".local/bin");
    std::fs::create_dir_all(&bin_dir).unwrap();

    // A dangling symlink pointing to an unrelated external path must NOT be repointed.
    let foreign_link = bin_dir.join("waylode-mcp");
    std::os::unix::fs::symlink("/Volumes/ExternalDrive/custom-tool", &foreign_link).unwrap();

    let runner = FakeRunner::new(vec![]);
    let none = |_name: &str| None;
    let plan = build_plan(&env(&fx, &runner, &none));
    assert_eq!(
        action(&plan, "link:waylode-mcp").state,
        ConnectActionState::Blocked
    );

    // Direct call to `apply_link` also refuses replacing a foreign symlink (TOCTOU guard).
    let err = apply_link(&foreign_link, &fx.bundle.join("waylode-mcp")).unwrap_err();
    assert!(err.contains("foreign symlink"), "{err}");
    assert_eq!(
        std::fs::read_link(&foreign_link).unwrap(),
        PathBuf::from("/Volumes/ExternalDrive/custom-tool")
    );

    // A dangling symlink pointing into an old Waylode/GitPulse bundle IS repointable.
    let stale_waylode = bin_dir.join("waylode-hook");
    std::os::unix::fs::symlink(
        "/Applications/GitPulse.app/Contents/MacOS/gitpulse-hook",
        &stale_waylode,
    )
    .unwrap();
    let plan2 = build_plan(&env(&fx, &runner, &none));
    assert_eq!(
        action(&plan2, "link:waylode-hook").state,
        ConnectActionState::Todo
    );
    apply_link(&stale_waylode, &fx.bundle.join("waylode-hook")).unwrap();
    assert_eq!(
        std::fs::read_link(&stale_waylode).unwrap(),
        fx.bundle.join("waylode-hook")
    );
}

#[test]
fn claude_fresh_install_schedules_plugin_with_mcp_fallback_and_activates_hooks() {
    let fx = fixture();
    let runner =
        FakeRunner::new(vec![("/fake/bin/claude", false, NOT_FOUND)]).with_live_plugin_state();
    let before = build_plan(&env(&fx, &runner, &only_claude));
    assert!(!before.claude_hooks_active);
    let plugin_action = action(&before, "plugin:claude");
    assert_eq!(plugin_action.kind, ConnectActionKind::Plugin);
    assert_eq!(plugin_action.state, ConnectActionState::Todo);
    assert!(
        plugin_action
            .commands
            .iter()
            .any(|c| c.starts_with("claude mcp add --scope user waylode -- ")),
        "{:?}",
        plugin_action.commands
    );

    let out = apply(&env(&fx, &runner, &only_claude));
    assert!(out.results.iter().all(|r| r.ok), "{:?}", out.results);
    assert!(out.plan.claude_hooks_active);
    assert!(!out.plan.has_work());
    assert!(
        runner.adds().is_empty(),
        "plugin install replaces bare mcp add"
    );
    assert_eq!(
        runner.plugin_actions(),
        vec![
            (
                "/fake/bin/claude".to_string(),
                vec![
                    "plugin".into(),
                    "marketplace".into(),
                    "add".into(),
                    "bharathvbcr/GitPulse".into()
                ]
            ),
            (
                "/fake/bin/claude".to_string(),
                vec!["plugin".into(), "install".into(), "waylode@waylode".into()]
            ),
        ]
    );
}

#[test]
fn claude_mcp_to_plugin_upgrade_installs_plugin_and_dedups_bare_mcp() {
    let fx = fixture();
    let mcp = fx.bundle.join("waylode-mcp");
    let registered = format!(
        "waylode:\n  Scope: User config (available in all your projects)\n  Command: {}\n",
        mcp.display()
    );
    let runner = FakeRunner::new(vec![("/fake/bin/claude", true, registered.as_str())])
        .with_live_plugin_state();

    let before = build_plan(&env(&fx, &runner, &only_claude));
    assert!(!before.claude_hooks_active);
    assert_eq!(
        action(&before, "plugin:claude").state,
        ConnectActionState::Todo
    );
    assert_eq!(
        action(&before, "cleanup-duplicate:claude").state,
        ConnectActionState::Todo
    );

    let out = apply(&env(&fx, &runner, &only_claude));
    assert!(out.results.iter().all(|r| r.ok), "{:?}", out.results);
    assert!(out.plan.claude_hooks_active);
    assert!(!out.plan.has_work());
    assert_eq!(
        runner.removes(),
        vec![(
            "/fake/bin/claude".to_string(),
            vec![
                "mcp".into(),
                "remove".into(),
                "waylode".into(),
                "-s".into(),
                "user".into()
            ]
        )]
    );
}

#[test]
fn claude_plugin_plus_current_mcp_schedules_and_applies_duplicate_cleanup() {
    let fx = fixture();
    let mcp = fx.bundle.join("waylode-mcp");
    let registered = format!(
        "waylode:\n  Scope: User config (available in all your projects)\n  Command: {}\n",
        mcp.display()
    );
    let runner = FakeRunner::new(vec![("/fake/bin/claude", true, registered.as_str())])
        .with_plugins(true, &waylode_plugin(true))
        .with_live_plugin_state();

    let before = build_plan(&env(&fx, &runner, &only_claude));
    assert!(before.claude_hooks_active);
    assert_eq!(
        action(&before, "register:claude").state,
        ConnectActionState::Done
    );
    assert_eq!(
        action(&before, "cleanup-duplicate:claude").state,
        ConnectActionState::Todo
    );

    let out = apply(&env(&fx, &runner, &only_claude));
    assert!(out.results.iter().all(|r| r.ok), "{:?}", out.results);
    assert!(out.plan.claude_hooks_active);
    assert!(!out.plan.has_work());
    assert!(runner.plugin_actions().is_empty());
    assert_eq!(runner.removes().len(), 1);
}

#[test]
fn claude_plugin_offline_failure_exposes_mcp_fallback_and_preserves_existing_mcp() {
    let fx = fixture();
    let mcp = fx.bundle.join("waylode-mcp");
    let registered = format!(
        "waylode:\n  Scope: User config (available in all your projects)\n  Command: {}\n",
        mcp.display()
    );
    let runner = FakeRunner::new(vec![("/fake/bin/claude", true, registered.as_str())])
        .with_plugin_marketplace(false, "network unreachable: github.com");

    let out = apply(&env(&fx, &runner, &only_claude));
    let plugin_res = out
        .results
        .iter()
        .find(|r| r.id == "plugin:claude")
        .expect("plugin:claude result");
    assert!(!plugin_res.ok);
    assert!(
        plugin_res.message.contains("network unreachable"),
        "{}",
        plugin_res.message
    );
    let dedup_res = out
        .results
        .iter()
        .find(|r| r.id == "cleanup-duplicate:claude")
        .expect("cleanup-duplicate:claude result");
    assert!(!dedup_res.ok);
    assert!(
        runner.removes().is_empty(),
        "must not remove working bare MCP entry when plugin install fails"
    );
    assert!(!out.plan.claude_hooks_active);
    let plugin_action = action(&out.plan, "plugin:claude");
    assert!(
        plugin_action
            .commands
            .iter()
            .any(|c| c.starts_with("claude mcp add --scope user waylode -- ")),
        "{:?}",
        plugin_action.commands
    );
}

#[test]
fn claude_plugin_install_failure_after_existing_marketplace_preserves_mcp() {
    let fx = fixture();
    let mcp = fx.bundle.join("waylode-mcp");
    let registered = format!(
        "waylode:\n  Scope: User config (available in all your projects)\n  Command: {}\n",
        mcp.display()
    );
    let runner = FakeRunner::new(vec![("/fake/bin/claude", true, registered.as_str())])
        .with_plugin_marketplace(false, "marketplace already exists")
        .with_plugin_install(false, "timeout fetching waylode@waylode");

    let out = apply(&env(&fx, &runner, &only_claude));
    let plugin_res = out
        .results
        .iter()
        .find(|r| r.id == "plugin:claude")
        .expect("plugin:claude result");
    assert!(!plugin_res.ok);
    assert!(
        plugin_res.message.contains("timeout fetching"),
        "{}",
        plugin_res.message
    );
    assert!(
        runner.removes().is_empty(),
        "must not remove bare MCP entry when plugin install fails"
    );
    assert_eq!(runner.plugin_actions().len(), 2);
}
