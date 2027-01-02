# Contributing to Waylode

For user workflows, start with the [documentation index](docs/README.md). The public
website is maintained in the separate Portfolio repository; documentation changes
here do not deploy it.

Thank you for contributing to Waylode! We welcome pull requests, bug reports, and feature proposals.

---

## 1. Development Prerequisites

Ensure you have the following tools installed on your development machine:

| Tool | Version | Why this floor |
| --- | --- | --- |
| **Bun** | `1.5.0` | The only JavaScript runtime. It installs dependencies from `bun.lock`, runs the package scripts and executes the tools they start (Vite, Vitest, svelte-check, `tsc`, the Tauri CLI): `[run] bun = true` in `bunfig.toml` overrides their `node` shebangs, so Node.js is neither needed nor used. `packageManager` in `package.json` names the version CI uses. |
| **Rust** | `1.100+` (`stable`, edition 2021) | Matches `rust-version = "1.100"` in `src-tauri/Cargo.toml`; needs the `clippy` and `rustfmt` components — CI fails on either. `rustup component add clippy rustfmt` |
| **cargo-llvm-cov** | latest | Generates the Rust LCOV report that `bun run ci:local` enforces coverage floors against. `rustup component add llvm-tools-preview` then `cargo install cargo-llvm-cov --locked` |
| **cargo-nextest** | latest | Runs the Rust suites in `bun run ci:local` (through `cargo llvm-cov nextest`), one process per test, four at a time (`src-tauri/.config/nextest.toml`). CI still runs them under `cargo test`. `cargo install cargo-nextest --locked` |
| **actionlint** | latest | Lints the GitHub Actions workflows in `bun run ci:local`. `release.yml` runs only on a `v*` tag, so this is the only gate that reads it before a release. `brew install actionlint` |
| **Git** | any maintained release | Not just for version control: Waylode shells out to `git` for every repository operation, so the binary on your `PATH` is part of the runtime. |
| **GitHub CLI** (`gh`) | optional | The GitHub panel (PRs, issues, workflow runs) and Health (Dependabot and code scanning alerts) use it. Everything else works without it. |

**Platform toolchains** — Tauri builds a native binary, so each OS needs its own:

- **macOS**: Xcode Command Line Tools (`xcode-select --install`). Releases are built for Apple silicon (`aarch64-apple-darwin`) only.
- **Windows**: the MSVC build tools and the WebView2 runtime (preinstalled on Windows 11 and current Windows 10).
- **Linux (Ubuntu/Debian)**:
  ```sh
  sudo apt-get install -y libwebkit2gtk-4.1-dev libgtk-3-dev build-essential curl wget file libxdo-dev libssl-dev libayatana-appindicator3-dev librsvg2-dev pkg-config
  ```

---

## 2. Getting Started

Clone the repository and launch the development environment:

```sh
# 1. Clone the repo
git clone https://github.com/bharathvbcr/GitPulse.git
cd GitPulse

# 2. Install frontend dependencies
bun install --frozen-lockfile

# 3. Point git at the repository's hooks (one-time, per clone)
git config core.hooksPath .githooks

# 4. Start Tauri in development mode (hot-reloads Rust & Svelte)
bun run tauri dev
```

> [!IMPORTANT]
> Step 3 installs `.githooks/pre-push`, which refuses a release tag that would
> publish the wrong tree. The release workflow triggers on `v*`, checks the tag
> out and builds *that* tree, so a tag left behind on an older commit passes
> every gate in CI and ships a self-consistent build of code you did not mean to
> release — the one release failure a workflow cannot see, because it cannot
> know which commit you meant. Deliberately re-releasing an older commit is
> `git push --no-verify`.

> [!NOTE]
> The dev launcher automatically finds a free Vite port (5173, falling back through 5174–5193). Set `GITPULSE_DEV_PORT=<port>` to pin a custom port.

---

### Repository navigation

From each checkout, run `devmap paths --json` and `devmap status --json`, then
read the resolved `repo_map`. If the store or map is missing, run
`devmap build --manifest` in that worktree and check status again. Generated
state is not carried by Git. Follow [AGENTS.md](AGENTS.md) for DevMap
navigation, impact and change checks; partial graph results do not
replace the required verification.

---

## 3. Running the Tests

Agentic task brief coverage lives in `src/lib/workbench/briefs.test.ts` and the
native `canonical_task_briefs_use_native_storage_without_starting_a_model_worker`
test in `src-tauri/src/workbench.rs`. These verify version binding, complete
repository vectors, bounded text, restart persistence and stale-source refusal.
Canonical formatting and corrupt/large storage cases are covered upstream by
DevCouncil's `workbench_briefs.rs` tests (wrapped by Manvi's `dc-store`); its Go store tests exercise
the real persistent child. The disposable [workbench harness](harness/README.md)
checks the rendered copy action without changing the OS clipboard.

Terminal preparation and claim tests live in
`src-tauri/src/workbench/terminal_launch.rs`. They create disposable Git
repositories/worktrees and exercise the native adapter against the real profile
store. Upstream `workbench_runs.rs` covers one-use claims, concurrent claim races,
capacity, uncertain lifecycle outcomes, rollback and migration. These checks do
not launch a coding agent or qualify managed permission/recovery behavior.

Task organization and handoff helpers have adjacent tests under
`src/lib/workbench/`: `taskCompose`, `taskOrganize`, `taskMenu`, `taskDelete`,
`taskEnhance` and `taskActions.stress`. The documentation contracts can be run
without a native build:

```sh
bun run test -- scripts/architecture-docs-contract.test.ts scripts/documented-counts-contract.test.ts scripts/agent-guidance.test.ts
```

**The full local contributor gate:**

```sh
bun run ci:local
```

This validates the current host. Run it before opening a pull request. A pull
request runs the checks, unit tests and clippy on all three platforms, and the
Linux Rust suite; the Windows and macOS Rust suites and the coverage floors run
on `main` after the merge. To run them on a branch first, and for what to do when
`main` goes red, see [docs/CI.md](docs/CI.md).

The browser regressions run under both Chrome (`bun run test:browser:all`) and WKWebView
(`bun run test:webkit:all`, macOS only), because a fixture can pass under one engine and fail under the
other. `ci:local` runs both, so prefer it over the individual commands. A frontend build alone does not
qualify the native application.

The Rust test gate builds an instrumented copy of the crate (about 50 GiB in
`<cargo target>/llvm-cov-target`). The runner deletes it itself once the coverage floor has
read `lcov.info`, and also when a gate fails, or when something later in the run throws after
the Rust test gate has returned. If that gate's own runner throws, nobody knows whether cargo
ran, so the directory is left. It prints what it removed and how much it freed. A Ctrl-C or `kill` that stops
the runner itself is not covered, so check for the directory after one. Set
`CI_LOCAL_KEEP_COVERAGE_BUILD=1` (or `true`, `yes`; any other value, `0` and `no` included,
deletes) to keep it: an incremental coverage rebuild is about 15 minutes faster, at the cost of
the disk space.

What it will delete, and when it will not:

- It deletes the directory cargo-llvm-cov used: `CARGO_LLVM_COV_TARGET_DIR` (and
  `CARGO_LLVM_COV_BUILD_DIR` beside it) if set, else `llvm-cov-target` under the target
  directory `cargo metadata` reports. An empty variable counts as unset, as it does for
  cargo-llvm-cov. A value with a `..` component is refused, because cargo-llvm-cov lets the OS
  resolve it through symlinks and the runner will not guess where that leads.
- Only a build this run wrote: the directory must not have existed before the Rust test gate,
  or must have changed while it ran, and the gate must have got as far as running cargo (a
  slot-gate give-up, exit 75, did not). A directory that predates the run unchanged is left
  alone.
- Inside the repository, `llvm-cov-target` is deleted. A symlink is never followed, and neither
  the repository, your home directory, cargo's regular target directory nor anything that
  looks like one is.
- Outside the repository (a shared target directory), only `<CARGO_TARGET_DIR>/llvm-cov-target`
  or the exact path `CARGO_LLVM_COV_TARGET_DIR` names, and only if it is named
  `llvm-cov-target` and holds a cargo marker (`CACHEDIR.TAG` or `.rustc_info.json`). A target
  moved outside the repository by `.cargo/config.toml` or `CARGO_BUILD_TARGET_DIR` rather than
  `CARGO_TARGET_DIR` is refused, not followed. Because another worktree's coverage run may be
  using a shared directory, it is also refused if any live process names it in its arguments or
  runs an executable from inside it (a process's working directory is not checked), or if `ps`
  cannot be read. The coverage run is serialised machine-wide but this delete happens after it,
  so with a shared target directory prefer `CI_LOCAL_KEEP_COVERAGE_BUILD=1` while others are
  building.

Two ci:local runs, or a run and anything else, never delete each other's build because each
run takes a lock file beside the directory (`llvm-cov-target.ci-local.lock`, created
exclusively, holding its pid, its process start time and the resolved path) before the Rust
test gate starts and removes it after cleanup, on every path including a throw. A lock whose
process is alive and started when the lock says belongs to another run: this run refuses
("another ci:local run (pid N) is using it") and leaves its lock alone. A lock whose process
is gone, or whose pid was reused by a different process, is stale and is replaced, and the
output says so. A lock that cannot be created (a read-only parent) is a refusal, never a
removal. The lock applies inside and outside the repository, and the live-process check
(every spelling of the path, including the `/private` form, on path boundaries) runs in both
as a second guard. What stays uncovered: a bare `cargo llvm-cov` from another shell, which
holds no lock, that is between child processes at that instant and reaches the directory
through a symlink the runner does not resolve to the same path; and a lock file left by a
crashed run whose pid is still alive and started at the recorded time is indistinguishable
from a live one until that process exits.

A build that could not be removed is reported as `COVERAGE BUILD NOT REMOVED` with the reason,
in the run's log and its summary. That includes the case where the Rust test gate passed but
nothing was found where the build should be. If every gate passed but the build was not
removed, `ci:local` exits 4 rather than 0 (1 still means a gate failed); a build kept on request
exits 0.

> [!IMPORTANT]
> **macOS is the platform this project is developed and hand-tested on.** CI
> runs the automated suites elsewhere, but no one drives a running Windows or
> Linux build regularly, so a change that only breaks there will not be caught
> by a person — only by whatever assertion happens to cover it. If you are
> touching anything platform-shaped, read
> [platform coverage](https://github.com/bharathvbcr/GitPulse/blob/90362c2eaee356294574da6427a637c048fbcf18/docs/QUALIFICATION.md#platform-coverage) first: it
> separates what is *known absent* off macOS from what is merely *unverified*,
> and those need different treatment. Write the other platform's behaviour as a
> `cfg` arm you can compile here rather than relying on a build nobody runs —
> the Windows target cannot even be cross-checked from a macOS checkout
> (`libsqlite3-sys` needs a Windows toolchain).

It expands to the full suite — frontend type check, Vitest under V8 coverage, Vite
build, `cargo fmt`, `cargo clippy -D warnings`, the Rust suites under `cargo llvm-cov`,
and `bun run check:coverage` to enforce the floors against the two LCOV reports those
runs just produced. It regenerates both reports rather than trusting whatever is left
on disk. Run only one full gate per checkout: frontend reports and `dist/` are
shared outputs. Concurrent native coverage runs also need separate
`CARGO_LLVM_COV_TARGET_DIR` directories. The coverage tool cleans its artifacts
before building; sharing that directory can remove another run's still-running
test executable and cause cascading process-directory and harness-copy errors.
Use a separate `CARGO_TARGET_DIR` for builds as well. For standalone coverage,
write each report to its own `--output-path` and pass that exact file to
`bun scripts/check-coverage-floor.mjs --rust <report>`; never treat a report
left by a different run as verification of the current one.

While iterating you will usually want the narrower commands instead:

| Command | Scope | Typical runtime |
| --- | --- | --- |
| `bun run test` | Vitest suite (2,000+ tests across `src/`) | seconds |
| `bunx vitest run src/lib/graph` | One directory | sub-second |
| `bunx vitest watch` | Re-runs on save | continuous |
| `bun run coverage` | Vitest with V8 coverage into `coverage/` | ~1 min |
| `cargo test --manifest-path src-tauri/Cargo.toml` | Rust unit + integration suites (850+ tests) | ~1 min |
| `cargo test --manifest-path src-tauri/Cargo.toml updates::` | One Rust module | seconds |
| `cd src-tauri/crates/waylode-protocol && cargo +nightly fuzz run <target> -- -max_total_time=60` | One cargo-fuzz target of the protocol crate (nightly + `cargo install cargo-fuzz --locked`; targets listed in `docs/SECURITY.md`, Fuzzing) | 1 min |
| `cargo test --manifest-path src-tauri/Cargo.toml --test ipc_bridge_integration` | Commands driven through the real IPC bridge on Tauri's MockRuntime | seconds |
| `bun run check:coverage` | Validate both LCOV reports and enforce floors (needs a prior `bun run coverage` and `cargo llvm-cov` run) | seconds |

### Test conventions

- **Frontend tests sit next to the code** — `foo.ts` is tested by `foo.test.ts`, or by
  `__tests__/foo.test.ts` where a directory has many. Both layouts are in use; match
  the directory you are editing.
- **Suffixes carry meaning.** `.stress.test.ts` covers scale and pathological
  topologies, `.fuzz.test.ts` feeds randomized input, `.property.test.ts` asserts
  invariants rather than examples. A change to the graph renderer or lane solver is
  expected to keep the existing stress suites green, not to weaken them.
- **Rust tests are inline `#[cfg(test)] mod tests`** in the module they cover.
  Anything touching the filesystem uses `tempfile` and sets an explicit git identity —
  CI runners have no global `user.name`, and a test that assumes one fails only there.
- **Every bug fix ships with a test that fails against the unfixed code.** This is the
  one review comment you can count on receiving.

---

## 4. Contract Verification

Waylode enforces strict contracts between the Rust backend and TypeScript frontend.
These are not style checks — each one catches a class of drift that types alone cannot:

```mermaid
flowchart TD
    subgraph PreCommit["Pre-Commit Verification Suite"]
        FrontendChecks["Frontend: <code>bun run check</code> & <code>bun run test</code>"]
        RustChecks["Rust: <code>cargo fmt</code> & <code>cargo clippy</code> & <code>cargo test</code>"]
        IPCCheck["IPC Contract: <code>bun run check:ipc</code>"]
        TypeCheck["Type Contract: <code>bun run check:types</code>"]
        ReleaseCheck["Release Manifests: <code>bun run check:release</code>"]
        CoverageCheck["Coverage Floors: <code>bun run check:coverage</code>"]
        WorkflowCheck["Workflow Lint: <code>bun run check:workflows</code>"]
    end

    FrontendChecks --> AllPass{"All Checks Pass?"}
    RustChecks --> AllPass
    IPCCheck --> AllPass
    TypeCheck --> AllPass
    ReleaseCheck --> AllPass
    CoverageCheck --> AllPass
    WorkflowCheck --> AllPass

    AllPass -->|Yes| ReadyPR["Ready for Pull Request"]
    AllPass -->|No| FixCode["Fix Drift / Errors"]
```

| Command | Purpose |
| --- | --- |
| `bun run check` | Runs `svelte-check` (TypeScript 6 compatibility API for Svelte) and stable TypeScript 7 `tsc` type validation on `tsconfig.node.json` |
| `bun run test` | Runs the Vitest frontend unit and integration test suite (2,000+ tests) |
| `bun run test:tz` | Runs local-time frontend tests (due dates, pulse metrics, commit cadence) across `America/New_York`, `Pacific/Auckland`, and `Asia/Kolkata` to catch timezone and DST regressions |
| `bun run gusset:check` | Runs `go/cmd/gusset-check` (`go/go.mod`: `go 1.27.5`) against DevCouncil's umbrella archive when sibling `DevCouncil` and `gusset` checkouts are present |
| `bun run check:ipc` | Verifies the Rust `cmd_*` registry (680 handlers) and frontend `invoke()` calls match with zero untracked orphans, and that every `#[tauri::command]` in the crate is actually registered |
| `bun run vendor:check` | Verifies no vendored crate has been edited here, and compares the complete transformed snapshot against upstream when that repository is present — including deleted files and resolved `Cargo.toml` changes. `bun run vendor -- --crate=NAME` stages an isolated crate refresh while preserving the other recorded crates; every refresh replaces the live tree only after the full requested snapshot is ready. |
| `bun run check:vendor-edits` | The gate CI and `ci:local` run: `vendor:check` with `--allow-drift`, so a vendored file edited here fails while upstream drift is printed but does not. Bare `vendor:check` fails on drift alone by design — it is the check to run right after `bun run vendor`, not a gate |
| `bun run check:vendor-schema` | Pins vendored `CURRENT_SCHEMA_VERSION` against the installed `devmap` CLI (when present) so an incompatible store is reported explicitly |
| `bun run check:schema-parity` | Asks every reader of DevCouncil's schemas which ones it reads, and compares each answer with what DevCouncil's checkout writes: the full `protocols/schema-versions/v1.json` format vector (including `csr_graph_version` and `resolution_reuse_epoch`), devmap store, dc-store, workbench, extraction, and stack lease. The readers are the vendored crates, `devmap` and `dcstore` on PATH, the `waylode-mcp` on PATH, the one bundled in `/Applications/Waylode.app` (`--app` for another), and the DevCouncil commits Manvi and Jarvis pin. Pins are judged by the constants at the pinned commit. The check also compares Waylode's copy of Manvi's serve contract with Manvi's, and Manvi's mirror of DevCouncil's `devmap.mcp.schema.json`, at Manvi's checked-out commit, with the file at the DevCouncil commit Manvi pins (both read from Git). That mirror row is red whenever it cannot compare, a missing Manvi checkout included; it reads `absent` only under `--source-only` with no checkout found or named by `WAYLODE_MANVI_ROOT`. Each row ends `match`, `stale`, `unverifiable` or `absent`. Only `match` and `absent` pass, and a run where nothing was checked fails. `--source-only` skips installed-binary probes and runs in both `ci:local` and hosted CI (`ci.yml`) against pinned `DEVMAP_REV` |
| `bun run check:types` | Verifies that Rust serde structs match their TypeScript interfaces field-for-field and wire-type-for-wire-type, across 252 contracts (709 structs, 4908 fields) |
| `bun run check:release` | Asserts all version manifests are in sync: `package.json`, `tauri.conf.json`, `Cargo.toml`, `Cargo.lock`, companion crate manifests/locks under `crates/` and internal crate locks under `src-tauri/crates/`, plus every plugin manifest *discovered* under `plugins/<name>/` — the per-client manifests are found rather than listed, so a package added for a new agent client is covered the moment it exists |
| `bun run release:bump -- <version>` | Bumps every app, crate, lockfile, and plugin manifest to `<version>` (`X.Y.Z` or `X.Y.Z-beta.N`), toggles `bundle.windows.wix.version` and `bundle.targets` for beta vs stable, optionally promotes `CHANGELOG.md` (`--promote-changelog`), supports `--dry-run`, and verifies the tree with `check-release-version.mjs` |
| `bun run mcp:install` | Installs `waylode-mcp` and `waylode-hook` onto PATH via `cargo install`, so both binaries agent clients spawn are tracked and refreshable rather than hand-placed copies. The hook is not optional: `plugins/waylode/hooks/hooks.json` spawns it by bare name, and a host that cannot start a hook records a non-blocking error and proceeds, so an absent one disables the collision guard and command gate silently |
| `bun run mcp:doctor` | Handshakes the `waylode-mcp` on PATH and asks the `waylode-hook` who it is, asserting both report this tree's version and that the hook serves every subcommand `hooks/hooks.json` declares. A third verdict asks what *source* they were built from: version is a release identity and does not move between releases, so a hook built before a fix reports a matching version and once passed this check while still running the pre-fix code. `mcp:install` records a digest of the compiled sources and this re-derives it. Each half carries its own verdict — *absent*, *unresponsive*, *stale*, *unverifiable* or *matching* — because a healthy server reporting a clean pass over silently disabled hooks is the substitution this check exists to refuse, and an install nobody recorded must not read the same as one that was checked and matched. Not in `ci:local`: CI does not install either binary, and a check that cannot run must not look like one that passed |
| `bun run check:coverage` | Validates both LCOV reports structurally and enforces the coverage floors (frontend 90% lines / 85% branches, Rust 80% lines); a report that cannot be parsed fails loudly rather than passing by default. `--json` emits the same verdict for a machine |
| `bun run check:workflows` | Lints every workflow with actionlint; a missing actionlint exits 2 (could not run) rather than 1 (workflows are faulty). It also fails any job or step in a workflow the release gate reads (`ci.yml`, `coverage.yml`, taken from `release-state.mjs`) that can skip or fail silently — a job `if:` other than the one that leaves a job out of pull requests only (docs/CI.md), `continue-on-error`, a `needs:` on a skippable job, a step `if:` other than `!cancelled()`, `github.event_name != 'pull_request'` or a platform selector, a matrix `exclude`, a job that calls a reusable workflow (`uses`) or has no `steps` — unless `RELEASE_GATE_ALLOWLIST` lists it with a reason, because the gate reads the run's conclusion and a skipped job leaves it `success` |
| `bun run release:notes -- --tag vX.Y.Z` | Prints the changelog section the release workflow will use as the release body; exits 1 if that tag has no section |
| `bun run release:ready` | Checks that CI and coverage already succeeded for this commit, without creating or mutating a draft. Requires `RELEASE_TAG`, `RELEASE_COMMIT`, and `GH_REPO`. Run this before moving a `v*` tag; prepare cannot wait out an in-flight matrix |
| `bun run ci:local` | Executes the complete local CI suite (format, clippy, tests, builds, coverage floors) in one command, then deletes the ~50 GiB coverage build unless `CI_LOCAL_KEEP_COVERAGE_BUILD=1`; exits 4 if every gate passed but it could not be removed. It does not run `bun audit` or `cargo deny` (`bun-audit.yml`), the Go `vet` and `-race` jobs, the scheduled deep and parallel-test workflows, or the Linux and Windows builds, which only CI runs |
| `cargo clippy --manifest-path src-tauri/Cargo.toml --all-targets -- -D warnings` | Rust linting (warnings treated as errors) |
| `cargo test --manifest-path src-tauri/Cargo.toml` | Rust backend test suite |

For the DevMap watcher/diagnostics boundary, run `bun run test -- src/lib/diagnostics src/lib/codeintel src/lib/async/pacedQueue.test.ts src/lib/components/CodeGraphCanvas.test.ts src/lib/motion/__tests__/frameScheduler.test.ts`, then `cargo test --manifest-path src-tauri/Cargo.toml --lib devmap:: -- --test-threads=4` and the same Rust command with `watcher::`. These cover malformed status, explicit failed reports, busy-writer subprocess suppression, generated-state feedback, source/ref preservation, bounded scheduling, and 10,000 browser notifications without persistence writes. `bun run test:browser` and `bun run test:webkit` exercise the visible suppression counter and retain real application exceptions. Use the runtime and stress buttons in `harness/devmap.html` for the graph matrix; its error/rejection listeners must remain active through settled frames. Results and remaining gates are recorded in [QUALIFICATION.md at commit 90362c2e](https://github.com/bharathvbcr/GitPulse/blob/90362c2eaee356294574da6427a637c048fbcf18/docs/QUALIFICATION.md); the dated DevMap verification ledger is [DEVMAP_AUDIT.md at commit 16483b7d](https://github.com/bharathvbcr/GitPulse/blob/16483b7de2b5c74003c7e7af046f7142ece7699b/docs/archive/DEVMAP_AUDIT.md).

### Contracts enforced by tests rather than scripts

The `check:*` commands above are the gates you run by name. A second set of
contracts is enforced by tests under `scripts/`, which run with `bun run test`.
They exist because each guards a class of drift that no type check can see —
several were added after the drift had already happened.

| Test | What breaks without it |
| --- | --- |
| `invoke-args-contract` | A renamed command argument. `check:ipc` proves the command exists; nothing proved the call sites send what it declares, and a wrong name fails at runtime with a deserialization error in whichever path calls it. 94 call sites. |
| `view-menu-contract` | A registered view missing from the native menu, in either direction. This happened three times — `tab-manvi`, then Storage and Reflog — because view ids are derived from the registry in TypeScript and hand-written as constants in Rust. |
| `agents-surface-contract` | The Agents surface becoming unreachable. Agents is a workspace surface like Fleet and Tasks, not a registered repository view, so `view-menu-contract` does not force its native action id, menu parse arm, tab-bar entry, palette command or handler into existence; this test does. |
| `menu-state-contract` | A native-menu payload the Rust validator refuses. `cmd_set_menu_state` validates before it applies and a refusal applies nothing, so one malformed payload does not degrade the menu bar, the tray and the status popover — it freezes all three on the last state Rust accepted, while the frontend logs `desktop:menu-state` and retries. (An unknown action id is the exception: Rust names it and `menuSync.ts` resends without that entry.) Nothing on the TypeScript side enforced the rules, so the suite could not tell a payload that renders from one that can never be sent. This reads every ceiling, enum, action id and refusal message out of `state.rs` and `actions.rs` and holds `menuContract.ts` to them; `menuContract.test.ts` then uses that mirror to prove `buildMenuState` is total. |
| `pulse-expiry-contract` | A steady host read as a stopped sensor. The app sends an unchanged host-load pulse again after `PULSE_RESEND_AFTER`, on the next tick, and the page takes `PULSE_EXPIRY_MS` of silence for no reading. The limit plus one sleep of `CALM_ACTIVE_CADENCE_MS`, the slowest a window on screen is sampled at, must stay below the expiry: a pulse held back just under the limit is followed by one such sleep when active work ends on that tick. |
| `policy-gate-calls-contract` | An action of Waylode's own that Manvi refuses because it was asked about with plain words. The app's Stash was one: on the app's route the same command is allowed. Every shipped call with plain words, in the app and in the `waylode-worktree` command line tool, is listed by function or subcommand, with its kind and a reason; a call without a row, a row without its call and a different number of calls all fail. |
| `mcp-host-command-posture-contract` | A command an MCP caller wrote being run without the isolation posture being read first. |
| `blocking-command-async-contract` | A command that reads files or waits on a lock declared as a plain `#[tauri::command] pub fn`, which runs on the GUI thread: a slow disk on a loaded host then freezes the window while the diagnostics view polls it. The 2026-11-16 diagnostics showed this for `cmd_diagnostic_log_tail` and `cmd_daemon_status`. |
| `check-schema-parity.adversarial` | The adversarial cases for `check-schema-parity`'s extraction-schema row: constants that only appear inside comments (the extractor is comment-blind), hostile manifest values, and fake `devmap` binaries that answer wrongly or not at all. |
| `check-schema-parity.lease.adversarial` | The adversarial cases for `check-schema-parity`'s stack-lease format row: `rustConstant` shapes it must refuse (`pub(crate)`, underscores, hex, expressions, a missing constant), differing cfg-gated or `cfg(test)` copies, a pin from before the lease file existed (unverifiable, not a match or a crash), a failing `git show`, and a reader or writer on either side of the format |
| `adv_w3b_sibling_scripts` | A bad `GITPULSE_VENDOR_GIT_TIMEOUT_MS` that `check-schema-parity` or `gusset-check` reports as a stack trace instead of one `FAIL:` line with exit 2, and a `git` that hangs inside `findSibling` and does the same. |
| `adv_w5b_signal_guard` (`src-tauri/tests/`) | The signal guard answering silently for a command the real procps, psmisc or sysvinit tool turns into a signal on a protected process: regular-expression syntax and character-set differences, `pidof` by path, programs the shell reader does not resolve, a root sender reading other users' arguments, an executable that cannot be identified. Every test is `#[ignore]`d and refuses to run outside the Linux container `tests/fixtures/adv_w4a/run.sh` starts (it sends real signals), so an ordinary run reports them as not run. |
| `adv_w5b_mac_diff` (`src-tauri/tests/`) | The macOS side of the same differential: it prints the guard's verdict for 198 lines of shell and a lab of 42 sleepers so a build of `1ba087a0` and a later build can be compared line by line (nothing asked about or refused may get quieter). `#[ignore]`d; reads the process table and signals nothing. |
| `event-contract` | An event name that drifts. An emit nobody hears looks like a feature that never fires; a listener for an event nobody sends waits forever. Neither produces an error. |
| `bench-gate-adversary` | A registered bench that gates nothing. `bench-compare` fails on a changed work counter or a gated time; a bench whose time rows are all `.ungated()` and whose counters are constants of its own input (`NOTICES`, `CALLS`, a payload length) passes when the code under test is 100 times slower (measured on `alerts_worker_throughput` and `notify_stdin_bench`). Also the sentences in `docs/PERFORMANCE.md` about the baseline step and the notify bench's card. Red on the W5a lane tip. |
| `perf-docs-contract` | Generated performance tables or headline claims drifting from committed `src-tauri/benches/baselines/*.json` files, stale `~41 ms` claims reappearing outside the frozen historical record in `docs/PERFORMANCE.md`, or the frozen historical block (`docs/PERFORMANCE.md` L1352–L1386) / `local-macos-aarch64.json` being altered. |
| `bench-workflow-contract` | Nightly `.github/workflows/benches.yml` dropping explicit runner-class/baseline mapping, swallowing extended-bench failures with `\|\| true`, omitting `bench-results/**/*.json` from artifact uploads, or regressing `idle_trim_soak` back to monotonic `ru_maxrss` on macOS. |
| `policy-status-contract` | A gate verdict the frontend does not know, which renders as the fallback — a refusal shown as something milder. |
| `verdict-contract` | Two consumers of the shared policy contract disagreeing about what a decision means. The harness reports `action: "allow"` for five different things — a clean pass, a posture demotion, a grant, an executor-widened scope, and a decision reached with rungs that could not run — and only one of them is a clean pass. It also pins the vendored `contracts/` copy against its checksums, so a contract edited here instead of at its source fails rather than forking. |
| `serve-ops-contract` | The Rust side of the `manvi serve` seam sending a field, or naming an op, that Manvi's published contract (`contracts/serve.ops.schema.json`) does not declare. Go ignores unknown fields on purpose, so the drop is silent at runtime; this is how a task's `allowed_commands` stopped being honoured. |
| `command-policy-contract` | A native mutation that reaches Git without passing the write gate. |
| `command-gate-fidelity-contract` | A guarded command describing gentler arguments than the `GitWriter` call it actually executes. The test follows private helpers transitively and compares every literal flag on both sides of the gate. |
| `writer-parity-adv` | A branch, tag, release or selective-patch command that stops calling the `GitWriter::*_argv` builder its writer runs, or hand-copies a `"git"` literal into `guard()` again. `commands/parity_tests.rs` is the runtime half: judged argv equals spawned argv. |
| `file-gate-fidelity-contract` | A command that may delete a file declaring a fixed `modify`, `write`, or `create` operation to the file gate and ledger. |
| `vendor-contract` | A path dependency that leaves the repository, which makes a lone checkout stop building — and nothing else notices until a fresh clone or a CI runner without the sibling repos fails. Also pins the distinction the vendor check exists for: an upstream that is not checked out is reported *unavailable*, never *matches*. |
| `provenance-verdict-contract` | A verdict written into a git note that the freshness badge does not recognise. The badge fails closed — an unrecognised verdict is never rendered as a pass — which is the safe behaviour and also a silent one: a writer that started emitting a new word would put a permanent amber badge on every verified commit with nothing to say why. Writers are found by scanning for `VerificationNote` constructions, so a second one is covered without anyone remembering. It also holds the Rust pass set in `engine/provenance.rs` (which decide `verified` and `confidence` for `gitpulse_provenance`) equal to the badge's, so an agent and the screen read the same verdict words as a pass. |
| `bundle-binary-contract` | The Tauri bundler choosing the wrong binary. `src/bin/*.rs` is auto-discovered, so adding `gitpulsed` gave the package three binaries and `GitPulse.app` shipped the headless daemon as its executable — an installed app that opens nothing. Every other gate passed, because each binary was individually fine; only the choice of which to bundle was wrong, and no test runs the bundler. |
| `windows-test-manifest-contract` | Windows `cargo test --lib` dying at load with `STATUS_ENTRYPOINT_NOT_FOUND` before any unit test runs. `rustc-link-arg-tests` covers `tests/*.rs` and tauri-winres covers named bins; the lib harness is neither. Catch-all `/MANIFEST:EMBED` reaches it, but the same flag while tauri-winres still embeds RT_MANIFEST is CVT1100 on `gitpulse.exe`. |
| `build-script-index` | The build script making itself stale. `src-tauri/build.rs` watches git's index, so a git call there that writes the index (a plain `git status` refreshes it) makes the next build compile the whole crate again. |
| `lib-crate-type-contract` | A second full link of the lib per build that nothing reads. `src-tauri`'s lib is `["cdylib", "rlib"]`; `staticlib` was dropped because the desktop app, the headless binaries, the benches and `crates/waylode-worktree` all use the rlib. Pins the exact list, and fails if `src-tauri/gen/apple` appears, since an iOS build would link `libwaylode_lib.a` and need `staticlib` back. |
| `windows-installer-contract` | Windows MSI upgrades silently breaking across the GitPulse-to-Waylode rename, or the NSIS installer leaving a duplicate `GitPulse` uninstall entry behind. Pins `bundle.windows.wix.upgradeCode` to `tauri-bundler`'s exact UUIDv5 for `"GitPulse"` and checks the NSIS hooks in `src-tauri/windows/nsis-hooks.nsh`, which also have to move a running helper aside without closing it. |
| `pr-timing-contract` | `gh` being asked for a field it does not know, which fails the whole PR listing; and "not reviewed yet" collapsing into "reviewed instantly". Field parity moved to `check:types` once the interface left the component. |
| `wire-type-locality-contract` | A serde payload shape being declared inside a component, or inlined as an `invoke<{...}>` / `listen<{...}>` type argument, where `check:types` cannot reach it and a second copy can drift silently. Every instance found so far had already gone stale — TerminalRunResult, GitHubContext, ConflictChunk, CommitDetailsPayload, FileBlobPayload. |
| `gh-json-fields-contract` | A `gh ... --json` list drifting from either gh's vocabulary or the struct that parses the reply. Asking for a field gh does not know fails the entire listing; asking for too few fails nothing at all, and the unrequested field deserializes to a default, so a title renders empty forever. |
| `enum-variant-contract` | A serde enum variant being renamed on one side only. `check:types` compares struct fields and skips enums, so this drift is silent: TypeScript still compiles, the union still lists a valid string, and the comparison just stops matching. It also rejects a data-carrying variant listed as a bare string, which would typecheck and then fail to deserialize. |
| `commit-graph-write-contract` | The user-clicked commit-graph write (Owner Decision 3) gaining a second way to run. Pins that only the Storage panel's confirm click reaches `cmd_commit_graph_write`, that no MCP, ingest, hook, timer or harness source names the writer, that the command preflights, judges and runs one argv from one builder, and that the writer names no git config. |
| `tuning-apply-contract` | The user-clicked repository tuning apply (owner decision 2026-11-06) gaining a second way to run. Pins that only the Storage panel's confirm click reaches `cmd_tuning_apply`, that no MCP, ingest, hook, timer, watcher or harness source names it, and that the command re-plans, compares the previewed argv, judges every line with the gate and only then runs. The Rust twin is `src-tauri/tests/tuning_apply_reach.rs`. |
| `ipc-type-coverage-contract` | The unchecked half of the IPC surface going unnoticed. `check:types` reports OK for the payloads it lists; this pins the ones it does not, with a reason each, so a new command cannot join the unchecked set silently. |
| `error-classifier-evasion` | The `error-classifier-contract` scan missing a classifier it should report (renamed variable, regex held in a const, `String(e)` receiver, equality, a catch binding under another name). Every evasion found in review is a plain case that must be reported, beside controls that must stay quiet; the one the scan still cannot see is an `it.fails`, so teaching the scan flips it red until it moves. |
| `local-launcher-contract` | The backend's agent classifier (`AgentKind::name`, sent as `TerminalContext.agent`) and the frontend's `LOCAL_OSC52_LAUNCHERS` disagreeing about which foreground is a local agent. An agent kind missing from the set would make its clipboard writes ask and its OSC 7501 badge say "not a local agent" while the Rust notice names it. It also pins the shared "not a local agent" wording (spec 004 T-04, T-41). |
| `error-classifier-contract` | A backend error being classified by a phrase inside its text. A command rejects with `{ kind, message, detail? }` and `src/lib/ipc/invoke.ts` is the one place that reads it; a string search, regex or literal comparison on a value that derives from a catch binding, `.message`, `String(x)` or `formatError(x)` (or reads like a message by name or phrase) anywhere else breaks silently when a Rust message is reworded or wrapped by a caller, and text a repository controls can pose as it. Every remaining match is listed by its exact source line with the reason it is not a classifier, or with the command or report that has no kind yet, so a new search in a listed file fails; a listed entry that stops matching fails too. The kind list itself is pinned against Rust by `enum-variant-contract`, and `src-tauri/src/ipc_error/wire_cases.json` is the payload per kind that Rust's tests and the frontend's guard both read. |
| `platform-vocabulary-contract` | A component writing one platform's words, or one platform's modifier glyphs, for every host. Four settings surfaces and twenty tooltips shipped macOS wording and raw ⌘/⌥/⌃ to Windows and Linux readers, and none of it is visible to anyone developing on a Mac — which is everyone who wrote it. The command palette's hand-rolled `replaceAll("⌘"…)` is the same shape: it covered two of the four glyphs, so the terminal dock's `⌃\`` reached Windows intact. Platform words and glyph rewriting therefore have one owner, `src/lib/ui/platformCopy.ts`. |
| `apple-bridge-contract` | The Apple Intelligence bridge linking in a way that changes the rest of the process or breaks older macOS releases. Two link-time rules are invisible from Rust and Swift source: a plain `-framework FoundationModels` is a hard `LC_LOAD_DYLIB` so Macs older than 26 fail to launch, while building the Swift shim at the crate's floor instead of macOS 26 pulls in back-deployment compatibility shims (`swiftCompatibilityConcurrency`) that install process-wide executor hooks (`terminal_pty_stress`'s blocked-reader case timed out under them). Weak-links `FoundationModels` behind `#available`, builds the shim at macOS 26, and pins the on-device provider name against its Rust constant so requests do not silently forward to an unconfigured Manvi sidecar. |
| `build-script-index` | The build script making its own next run necessary. It watches git's index for the build id, so a git command in it that writes the index would compile the whole crate again on the next build; the test runs the script's git commands in a real repository and reads the index's date before and after. |
| `mac-material-contract` | A macOS dialog blurring twice, or an always-on chrome surface regaining a backdrop filter. Both cost frames rather than pixels, so neither is visible in review: a `backdrop-filter` makes its element a backdrop root, which leaves a card inside a blurred scrim paying for a filter whose only input is the scrim's flat wash. The scrim rules are guarded by a discovery assertion because they first shipped passing against zero matches. |
| `task-materials-contract` | Tasks editors and nested controls covering shared glass with opaque fills, missing blur on overlapping surfaces, or liquid scope selection losing its accessible state. |
| `svelte-close-then-read-contract` | A handler that closes a block and then reads a `{@const}` derived from it. The `{@const}` re-derives from the nulled state inside the click and throws before the block is torn down: the branch menu's Push, Pull and Checkout did nothing but raise "Cannot read properties of null". A lower bound — it sees inline handlers only. |
| `a11y-suppression-contract` | A bare `svelte-ignore`. A suppressed rule and a rule that passed look identical in `bun run check` output. |
| `greppable-source-contract` | A raw NUL byte in a source file. ripgrep and `grep` sniff for it, classify the whole file as binary and skip it in silence — so a search for a symbol that IS in the file reports that the file does not use it. `DiffViewer.svelte` carried four (cache keys joined on a literal NUL), `fileRail.ts`, `FleetView.svelte` and `operation.test.ts` one each, and every `rg` over them came back clean. The escape says the same thing in plain text. |
| `terminal-isolation-contract` | An import that would give the AI or MANVI sidecar a route to the terminal PTY, which SECURITY.md says they cannot reach. |
| `bun-audit-ignores-contract` | An advisory ignore that stops being a decision. `bun audit --ignore=<GHSA>` accepts a finding no release can clear, and an ignore with no reason and no end date is how a gate quietly stops gating. Each must be one GHSA id, named in the comment above it with why it is safe, and carry a `revisit by YYYY-MM-DD` that has not passed; a blanket `--audit-level` or `--prod` (which would hide every other advisory) is refused. Each rule is shown failing on its own mutation. |
| `native-test-quiet-contract` | A native test putting an icon in the Dock and a menu bar on the screen of whoever ran it. Tao launches a real loop as a Regular application and activates it unless told otherwise, even when every window the test builds is hidden, so a `harness = false` target that runs one must call `tests/common/quiet_app.rs` between `build` and `run`. A detector self-test pins the shape before and after, because a scan that finds no targets passes. |
| `ci-shards-contract` | The macOS Rust shards dropping part of the suite while every job is green. The shard count is spelled in the matrix, the `--partition hash:M/N` denominator, the job name, the completeness check's `--shards` and its report list, and none of them is compiled against another: a matrix of two with a denominator of three never runs a third of the tests. It also pins that a shard runs under the serial `ci` nextest profile, that the completeness job runs after a red shard rather than only a green one, and that Linux and Windows keep the in-process `--test-threads=1` gate. Each rule is shown failing on its own mutation. |
| `cloud-bootstrap` | The cloud/SSH DevMap bootstrap (`scripts/cloud/`) claiming more than it did. The `SessionStart` hook must stay silent off-cloud and say DevMap is unavailable rather than nothing, and must name a release install without calling it the repo's pin. `setup.sh` must verify the release archive's SHA-256, build the `DEVMAP_REV` in `ci.yml` under `--from-source`, exit 0 for anything but `--strict` (an unknown argument included), and never print `AVAILABLE` for an install that did not happen. |
| `devmap-pin-contract` | A stale or loose pin on the `devmap` CLI that CI builds for the tests driving it. The pin only protects anything while it is a full 40-character commit SHA (a branch or an abbreviation moves under the cache key), every `cargo install --git` uses it with `--locked`, the cache key moves with it, and every job that installs the CLI then runs `check:vendor-schema`, so a re-vendor that bumps the store schema fails the job instead of passing on an older CLI. The schema number the workflow comment states is also held against the vendored `CURRENT_SCHEMA_VERSION`. Each rule is shown failing on its own mutation. |
| `egress-contract` | Rust code gaining a way onto the network that nobody reviewed. Every place our own Rust opens a connection is listed with a count and a reason, so a new HTTP client, socket or `curl` fails until someone says what it contacts and why. It reads source text: a dependency that connects by itself is not seen. |
| `auto-verify-contract` | A second way to record the person's answer about automatic verification, or a second place that sends a task to be checked. Only the desktop command calls the setter, and one function makes the call. It reads source text. |
| `default-network-contract` | A setting that is on by default using the network without the privacy notice saying so. Every such yes-or-no switch in the app's preferences, Manvi chat's, the background features and `tools.json` is listed as local or networked, and a networked one needs its row in `PRIVACY.md` with the way to turn it off. Uses that start by themselves with no such switch (two that come with a view, automatic task verification and automatic task suggestions) are listed by hand; a new one of that kind is not found. Settings kept in other files, such as Keep Awake's, are not covered. |
| `parity-advantages` | `docs/parity/ADVANTAGES.md` claiming a promise is guarded by a test that was renamed or deleted. |
| `update-privacy-contract` | The release check gaining a repository path or a credential flag, which SECURITY.md says it never sends. |
| `diagnostics-contract` | The crash log going quiet. The panic hook captures its logger at install time, so installing it before `logging::init()` binds nothing and every later panic is recorded where no one can read it — a hook that looks installed and is inert. It also pins the reverse gap: a new `[[bin]]` inherits neither the logger nor the hook and is absent from `LOGGED_BINARIES`, so it writes no durable log, and nothing about a silent binary looks wrong. Both lists are derived from Cargo.toml rather than restated here. |
| `plugin-contract` | The Agent Plugins 1.0 package drifting from the published schemas. A extra top-level field, a mismatched `$schema` version between `plugin.json` and `mcp.json`, or a `command` that is a shell string rather than one token, and a conformant client rejects or skips the package while Settings still copies it. |
| `codex-plugin-contract` | The native Codex manifest, repo marketplace entry, or Tauri resource map disappearing or pointing at a second package root. It also pins the portable `.mcp.json` and shared skill paths. |
| `managed-provider-parity-contract` | Three processes disagreeing about which agents may run in the *managed* lane. The renderer offers the choice, the Rust workbench prepares and launches the attempt, and the harness has to own an adapter that speaks the provider's protocol — and each disagreement fails differently and quietly. Renderer wider than Rust: the option is offered and the launch refused, with nothing telling the reader that was inevitable. Rust wider than the harness: the attempt is stored and claimed, taking the checkout's capacity, and only then dies. Harness wider than Rust: an adapter nobody can reach. The lists are read from the deciding code rather than restated, and the harness arm reports that it could not look when the sibling checkout is absent instead of passing as though it had compared. |
| `notification-snooze-contract` | The activity inbox's Snooze and the macOS banner's Snooze deferring the same notice by different amounts. Both write `attention.update` for one inbox row, so the renderer's `attentionWrite` and the coordinator's `SNOOZE_SECONDS` must agree, and the banner's "Snooze 1 hour" title assumes a whole number of hours. |
| `repository-trust-control-contract` | The trust refusal naming a control the UI does not have. Rust owns the message and Svelte owns the button; no compiler and no runtime path compares them, so a rename drifts silently — and the reader, handed words that match nothing on screen, concludes the control was removed. It said "Extend Trust" while the button read "Extend trust to every worktree". Also pins that the refusal offers approving the worktree *before* the panel (one dialog, no navigation, and the grant covers every worktree) and that the panel is still mounted where the message says to look. |
| `repository-trust-scope-contract` | A trust scope the desktop spells differently from Rust. `repository_trust::TrustScope` is sent by serde name and read in `repositoryTrust.ts` as a string union, so a variant added on one side is compared against `"none"` by a screen that has never heard of it and the repository reads as admitted (or asked about again). "Inert" is the first scope that is neither trusted nor refused, which makes that a security question: a screen that called an inert repository trusted would skip the prompt its terminals and agents still need. Also pins `isFullyTrusted` against `"inert"` and the one sentence the app and `docs/SECURITY.md` use for an inert repository. |
| `headless-build-contract` | A GUI-only crate reaching the headless build. `waylode-hook`, `waylode-mcp`, `wayloded` and `waylode-ptyd` build with `--no-default-features` only while every desktop crate (`tauri`, `wry`, `rfd` and the Tauri plugins) is optional and enabled solely by the `gui` feature; one non-optional line puts GTK and WebKit back into the Linux graph with nothing in the Rust source to say so. It also pins that `check:headless` builds exactly the `[[bin]]`s that do not require `gui`, locked, that it also checks `crates/waylode-worktree`, whose own manifest and lockfile must stay free of the desktop crates, and that a workflow step runs the headless tests (`check:headless-tests`: the trust CLI end to end and the build-specific texts, failing when none of the headless-only tests executed) rather than only compiling. The library's own test target does not compile without `gui`, so those integration tests are the headless coverage. |
| `headless-container-contract` | The headless container image missing a file its build needs. `Containerfile.headless` copies the sources folder by folder, so every other build stays green while this one stops at once. Every target `Cargo.toml` names, every file the shipped source compiles in, and every file the build script reads from outside `src-tauri` must be in what it copies. |
| `cursor-plugin-contract` | The plugin logo going missing or moving somewhere no client reads it. Cursor is the only one of the three that renders a `logo`; Claude Code documents no field for one, and the Agent Plugins schema sets `additionalProperties: false`, so the same key in `plugin.json` invalidates the package. The test resolves the logo, keeps it inside the package, and checks the bytes are really a PNG — a `logo` naming a deleted file still parses, and nothing else looks. |
| `l5-cursor-docs-claims`, `adv-l5-cursor-docs` | A false claim about what Cursor's hook pages document in `docs/QUALIFICATION.md` ("Plugin hooks per agent host"). Four "not in any page read" claims there were wrong in turn — the `timeout` unit, Cursor's tool names, a quoted "not supported" for a cell that says `No`, and `cursor_version` — so these pin the corrected text against quotes from the live pages and require the row to state how its absence claims were searched. |
| `portable-paths.contract` | A `file:` URL's `pathname` used as a filesystem path. It is a real path on macOS and Linux and "/D:/a/repo/…" on Windows, so it passes review and every local run, then fails only on the Windows runner — and fails silently in the worse half of the cases: fed to a directory scan it returns `[]`, and the assertions built on it pass while checking nothing. Two of the three Windows CI failures on 2026-09-03 were this. |
| `fleet-surface-contract` | The workspace-wide Fleet dashboard becoming unreachable. Every repository view is kept reachable by `view-menu-contract`, which walks the view registry — but Fleet is deliberately not a `ViewTab` (a ViewTab is stored on the active repository's session and its panel content is keyed on `currentPath` in `ViewSectionPanel`), so none of that machinery covers it. This pins its three entry points, the Rust/TypeScript agreement on its action id, and the rule that it is swapped by hiding rather than unmounting: an `{#if}`/`{:else}` swap would destroy the repository subtree on every toggle and kill the live terminal PTY inside it. |
| `advisory-lockfile-contract` | Cargo.lock rolling back to urlpattern 0.3 (and the unic-* crates cargo-audit flags) or the frontend returning to the deprecated `lucide-svelte` package. The Health scan would catch this only after the next advisory refresh. |
| `xterm-deps-contract` | An `@xterm/*` package left in `package.json` after nothing loads it (`@xterm/addon-fit` outlived the device-cell fit and every install fetched it), or an imported one the manifest does not declare. Imports are found in tracked source with comments blanked across lines, so a commented-out `import` does not keep a dead dependency alive, and `bun.lock`'s workspace entry must list the same `@xterm/*` set as the manifest. |
| `onboarding-contract` | First-run tour entry points becoming unwired, missing repository-folder purpose strings, or unrelated privacy requests entering the bundle. |
| `documented-counts-contract` | A count in the docs drifting from the code. The Rust test total was understated fourfold before this existed. |
| `perf-claims-contract` | Published performance figures in product docs drifting from committed benchmark baselines, citing superseded numbers, or omitting walk/serialize/decode scope. |
| `each-key-contract` | Duplicate external rows crashing a keyed Svelte list. Evaluates the actual template expressions with repeated documentation links, backlinks, operation warnings, CI steps, and storage recommendations. Runtime races and reconciliation are covered by the diagnostics browser harness. |
| `conventional-grammar-contract` | The frontend and `analyzer/conventional.rs` disagreeing about what counts as a Conventional Commit. Pulse's hygiene metric carried its own regex with a fixed 11-type vocabulary, so `wip:` and `fix(build system): x` counted for the commit badges and the `type:` filter but not for the metric. The pattern is re-derived from the Rust source rather than restated. |
| `architecture-docs-contract` | Architecture dependency and module claims, plus local documentation links after guide moves. |
| `archive-separation-contract` | `docs/ARCHIVE_SEPARATION.md` outliving its own premise. The plan says a task cannot carry an `archived` flag because the vendored `dc-store` has no column to store it, no `items.put` field to write it and no `items.list` filter to read it — three claims about files in this repository, each of which stops being true the day upstream lands the field. A stale "this is blocked" is a standing instruction to avoid work that is now possible, so a failure here is the signal to execute the plan and delete it. It also pins the seam from the other side: the plan promises the switch costs four functions in one module, which only holds while no other surface decides for itself what archived means. The status-literal rule is scoped to a `status` token, because `"done"` is also an `ActionState` and a rule keyed on the word alone fails the board for `row.state === "done"`. |
| `coverage-exclusions-contract` | A file the frontend coverage floor ignores with no owner and review date, or with a date that has passed. Every exclusion in `vitest.config.ts` carries `owner: <who>; review by <YYYY-MM-DD>`, and `graphStore.ts` and `repoMetrics.ts` must stay counted. |
| `wall-clock-contract` | An elapsed-time assertion in a test written as a bare number. Every limit goes through `wallClockBudget` (`src/lib/testing/wallClock.ts`), which scales it for a coverage run the way `coverage_relaxed` does for Rust. |
| `health-failure-codes-contract` | The Health view saying "Local audit incomplete" and naming no cause. `audit_is_complete` in `analyzer/deps.rs` disqualifies a scan on a fixed list of failure issue codes, and the frontend maps the same codes to scanner names so it can say WHICH audit failed — two hand-kept copies of one list, where drift is silent: a newly added scanner would clear `audit_complete` while the UI stayed mute about it. The Rust array is parsed from source rather than restated. |
| `cli-help-contract`, `cli-json-contract` | A script entry point losing `--help` or `--json`, or their exit codes diverging. |
| `start-packed-programs` | A headless download holding a program that cannot start: one that fails its version call, or a musl one that needs a loader the user's machine does not have. Also holds that both headless release jobs run the check before they pack. |
| `release-workflow` | Release preflight losing a gate, a job that can write to the release starting before the tests pass, the two halves of the macOS app each embedding a frontend build of their own, or the release body reverting to a literal block. |
| `fuzz-workflow-contract` | A fuzz job running on the pinned stable toolchain. The repository-root `rust-toolchain.toml` overrides the nightly that `dtolnay/rust-toolchain` installs, so a bare `cargo fuzz run` hands libFuzzer's `-Z` sanitizer flags to stable rustc, and every target fails before it fuzzes anything. Every `cargo fuzz` call in `fuzz.yml` must name `+nightly` while a stable channel is pinned, and `docs/SECURITY.md` must spell the local command the same way. |
| `agent-guidance` | Both guides give DevMap precedence, do not name GitNexus, and link five installed DevMap skills; Git ignore rules preserve those skills and the plugin marketplace while excluding local agent state. |
| `vendor-crates-isolated` | Scoped and atomic vendoring, bounded manifest reads, and sibling discovery from linked worktrees. |
| `version-source-contract` | The app version being retyped anywhere outside a manifest. `codex-plugin-contract` asserted `manifest.version === "0.0.5"` against the real tree: correct the day it was written, which is why it passed review, and broken by the next `chore(release)` bump. The silent half is worse — `release-notes.test.ts` went on calling an 0.0.5 section "the current" one and passing. A hardcoded version is only catchable at the moment it is typed, because at that moment it equals `package.json`'s; the scan therefore looks for the *current* version across `scripts/`, `src/`, `src-tauri/src/` and `.github/`, and points you at `appVersion()`. It also runs `check-release-version.mjs`'s own discovery against this repository — every one of that script's tests builds a synthetic scratch tree, so the gate that stops a mismatched release had no coverage over the tree it gates. |
| `effect-loop-contract` | A pane that crashes itself with `effect_update_depth_exceeded`. The scan walks `src/` for three shapes: (1) a `$state` read+write inside a synchronous callback registered from `$effect` (`Metric.subscribe` delivers the current snapshot *synchronously*, which is how PulseView's workspace LOC strip and StoragePanel's `historyVersion += 1` froze); (2) a `$state` read+write in the `$effect` body itself, after `untrack(...)` and after stripping those sync-callback arguments so they stay check (1) — PulseView's `loadedPath` load effect; (3) a `$storeName` auto-subscription plus `name.set` / `name.update` / `name.setError` in the same effect after `untrack` (App's `$repoStore.error` → `repoStore.setError(null)` forwarding). Svelte runes (`state`, `derived`, `effect`, `props`, `bindable`, `inspect`, `host`) are not stores. It guards the SHAPE only — `bun run test` runs `environment: "node"`, where `$effect` compiles out, so the behaviour is checked in a real browser via `harness/` (see `harness/README.md`). |
| `harness-fixture-contract` | A stress-harness fixture that has drifted from the interface it stands in for. The harness is the only place `$effect` actually runs, so a fixture answering a shape the app no longer reads turns a verification that could not run into one that looks like it ran and passed. `cmd_get_language_stats` sat there returning `{languages, total_code_lines}` long after the command started returning `{stats, truncated, ...}`, and every harness run since had been exercising an empty language bar and reporting it fine. The field list is derived from `src/lib/fleet/types.ts` rather than restated, because a hand-copied list is the same staleness one level up. |
| `codesign-shim-contract` | The macOS universal bundle that now *has* every helper still dies at codesign. Tauri copies every `[[bin]]` into `Contents/MacOS` and signs them in manifest order — main binary first. Once `Info.plist` is in the bundle, codesign treats that file as the bundle executable and every other Mach-O in the same directory as nested code that must already be signed. `lipo` produces unsigned helpers, so the main-binary sign fails with `code object is not signed at all / In subcomponent: <helper>`. A thin `tauri build` cannot see it: linker ad-hoc signatures survive a single-arch copy. `scripts/bin/codesign` signs every sibling Cargo.toml declares, with Tauri's own identity and flags, before the main binary. The contract drives that with a recorder, and on Darwin reproduces Apple's nested-code refusal against `/usr/bin/codesign` so a future codesign that stops caring would fail the characterisation rather than leave the shim looking load-bearing. |
| `pre-push-hook-contract` | A release tag that publishes a tree nobody meant to ship. `release.yml` triggers on `v*`, checks the tag out, and builds *that* tree — so every gate it runs (version manifests, changelog section) is evaluated at the tagged commit, and a tag left behind on an older commit passes all of them. `v0.0.6` sat 26 commits back with its own self-consistent 0.0.6 manifests and a 30-line `[0.0.6]` changelog section, so nothing in CI could have objected. The job cannot know which commit you meant; only the machine holding both the tag and the work can, which is why the check is a pre-push hook (`git config core.hooksPath .githooks`). The contract exists because an unrun hook and a passing hook look identical, and it derives the guarded glob from the workflow's own trigger so widening one without the other fails here. |
| `pre-commit-hook-contract` | The pre-commit hook letting a staged file through unchecked: a `.rs` file that `rustfmt` would change, a frontend file that fails `bun run check`, or a workflow file that fails `check:workflows`. A missing tool has to fail the commit by name, not skip the check. |
| `fixture-author-hook-contract` | A test-fixture identity becoming the author or committer of a real commit. A fixture that writes `user.email` into this checkout's git config signs every later commit with it, and `.githooks/pre-commit` is what refuses that — but an unrun hook looks the same as a passing one. The test drives the real hook against real `git commit`s: the contract identity and the other fixture addresses are refused as author, as committer, and on an amend that would keep a fixture author, and a real identity still commits. Only `git commit` runs pre-commit, so the test also drives `.githooks/pre-merge-commit` against a real merge and `.githooks/pre-push` against real pushes to a bare remote: a fixture commit that bypassed pre-commit is refused at push, on an existing or a new branch, while one the remote already holds does not block later pushes. Pushing to a second remote, annotated-tag taggers, forty refs in one push, a five-thousand-commit history, addresses holding spaces, and a pushed object that cannot be read (refused, never passed) are covered too. The rule lives in `.githooks/lib/fixture-identity.sh`; it and `GitWriter::is_fixture_author_email` are both tested against `.githooks/lib/fixture-identity.cases`. |
| `owner-home-path-contract` | The owner's home folder (`/Users/<owner>`, `/home/<owner>`, `C:\Users\<owner>` or the dashed Claude project-directory form, in any case) in a tracked file. It names the person and makes a command or test work on one machine only. Prose says "this repository", a command takes `--project-root "$PWD"`, a fixture uses a neutral home such as `/Users/someone`, and a test that needs a sibling checkout finds it with `findSibling` or `tool_install::find_sibling`. The scan is `git grep` over tracked files; a scan that could not run fails rather than reading as clean, and a planted-file control proves each spelling is caught before the repository's silence is trusted. |
| `crash-windows-contract` | The list of crash windows in three write paths (the ledger, the ops log in `git_writer.rs`, worktree merge) drifting from the Rust source. `scripts/crash-windows.json` ties each window to its injection point and the test that proves recovery, or lists it uncovered with the reason. The test fails on a test-only hook in the scanned files that no row names, a row naming a hook or test that is gone, a cited test that is `#[ignore]`d or cfg-gated without the row saying so, and a duplicate id. It reads source text and does not run the Rust tests. Its scope is those files only, not the codebase; `crash-windows` holds the checking logic and its unit tests. |
| `crash-report-contract` | The crash report's four Rust writers moving: the one panic hook recording the marker, `begin_session` in `setup`, `mark_clean_exit` in the single teardown run, and `record_web_content` in the web-content termination handler. It reads source text only; the hooks firing is covered by the Rust tests in `logging/crash.rs`. |
| `brand-rename-contract` | Brand rename scanner boundaries in `scripts/brand-rename.mjs`: verifies lookahead token boundary handling (`GitPulse\n...` and `GitPulse's`), explicit `KEPT_STANDALONE_PATHS` allowlisting vs. blanket standalone skipping, inline `#[cfg(test)]` exclusion in Rust modules, and prompt/hook function exclusions in `terminal_command.rs` and `agy_plugin.rs`. |
| `terminal-worker-csp-contract` | The Rust terminal engine losing the right to run in the packaged app. The page's policy (`script-src 'self'`) refuses WebAssembly, so the engine compiles in a worker whose script response carries no policy; the test fails when the policy or the way the worker is served changes. |
| `licences-shown` | The licences of what the terminal engine is made from missing in `NOTICE`, in `crates/waylode-term/vt/PROVENANCE.md`, or in Settings > Updates > Open-source licences. |
| `portable-environment` | `scripts/cloud/portable.sh` losing work or taking something it should not. It packs a real repository, restores it into an empty folder with the network tools stubbed to fail, and checks what is refused: work a Git bundle drops, passwords and stashes that would leak, damaged or forged bundles, Git settings that name a program, a suite of another version, and trust inside an agent session. It also checks that every program comes from an absolute `PATH` entry outside the repository. Linux only. |
| `trust-docs-contract` | The documentation, the agent-facing text and the specification disagreeing with the trust code about who can grant trust and what an inert repository admits. Rust owns the behaviour (`repository_trust`, `trust_cli`, the headless binaries) and has its own tests; nothing else compared the prose to it, so five documents kept calling trust desktop-only after `waylode-mcp trust` shipped and the skills told agents to "ask the person to open it in Waylode" on a headless host. Also pins that no text an agent reads names the flag that skips the trust prompt, that `docs/SECURITY.md` lists what an inert repository does and does not answer (the task board's reads are refused), and that the headless build command in `docs/CLOUD_SESSIONS.md` names every binary that builds without the `gui` feature. |
| `mcp-tool-names-contract` | A message, resource or prompt in the Rust or frontend source naming an MCP tool by its `gitpulse_*` alias. `tools/list` hides the aliases by default, so a client that calls only advertised tools cannot follow it. Comments and tests may keep the old name. |
| `a11y-remediation-contract` | An accessibility fix being undone: keyboard access on clickable hotspot rows, live-region roles on action notices and error banners, and names on icon-only buttons. It strips each fix and requires the matching design-lint rule (21 to 23) to fail. |
| `channel-workflows` | The shape of the release and update-channel workflows: which job and environment may read the updater signing key, that no job holding a write token names it, and what triggers what. |
| `sign-manifests-gpg` | A release signed with a GPG key other than the committed one passing the job that signs it. |
| `sign-installers-limits` | A notarization wait with no limit, a verdict other than Accepted passing, or signed artifacts expiring before the builds they came from. |
| `sign-macos-app` | The macOS signing job signing the main program before its helpers, or archiving `._` files into the signed app. Runs the job's own lines on stand-in programs (macOS only). |
| `check-license-boundary` | A file, manifest or `REUSE.toml` entry under any proprietary Waylode licence id entering this repository. |
| `ci-plan` | A pull request leaving out a suite its change can break, a check the ruleset requires not running, or a pull request filling the shared build cache. |
| `install-scripts` | `distribution/install.sh` and `install.ps1` installing something they did not verify: a tampered archive or lockfile, a failed or missing Sigstore verifier, or disagreeing schema versions must leave nothing installed. |
| `lappi-contract` | The mirrored Lappi bundle disagreeing with itself: the wire schema, the caller-record schema and the golden vectors share one set of constants. |
| `release-versions` | The release-version grammar differing between languages. One fixture (`scripts/fixtures/release-versions.json`) drives the TypeScript, script and Rust parsers. |
| `parity-gaps` | `docs/parity/GAPS.md` and `ADVANTAGES.md` citing a repository file that is gone, or `owners.json` naming an area or section that the criteria or `GAPS.md` do not have. |
| `terminal-benchmarks-contract` | The terminal benchmarks falling out of the gates: a headless bench missing from a committed baseline, `waylode_term.wasm` growing without its `disk_bytes` baseline being raised on purpose, or the browser comparison passing with no baseline or on a noisy run. |
| `research-index-contract` | A preregistered study under `docs/research/` being renamed, or two studies sharing a number without the `INDEX.md` entry that tells them apart. |

Adding a contract test is preferred over adding a `check:*` script unless the
check is something you would want to run on its own.

### Releasing and rolling back

A release is a `vX.Y.Z` tag on a commit whose `ci.yml` and `coverage.yml` push
runs have already succeeded on GitHub. `release.yml` refuses any other commit,
and `bun run release:ready` asks the same question without creating anything.
When merges come quickly, `main` tests only some of its commits (docs/CI.md):
tag one that has finished runs, or re-run its cancelled ones once no other run is waiting.
Push the branch, wait for both workflows to go green on that commit, then push
that one tag (`git push origin vX.Y.Z`; never `--tags`). The workflow builds
a **draft**. Nothing is public until a person publishes it, after `verify`
reports the complete asset set and has opened the macOS app archive, both debs,
both MSIs and both NSIS installers to confirm each holds every `[[bin]]` in
`src-tauri/Cargo.toml` (the dmg, rpms and AppImages are not opened). A beta
(`vX.Y.Z-beta.N`) ships no rpm: its Linux legs bundle only the deb and AppImage,
because RPM forbids the `-` in its version.

`headless-release.yml` runs on the same tag and pushes only the container image,
straight to the registry. It asks for the same green commit first, and does not wait
for a run in progress: start its failed job again once both workflows are green. The
Linux suite archives are built, signed and uploaded by `release.yml` alone.

The opt-in update check (`src-tauri/src/updates`) announces a version only
once its `Waylode_X.Y.Z_SHA256SUMS.txt` asset answers an anonymous request,
which a draft's assets do not. That decides how to take a release back:

- **Delete the release, or revert it to a draft.** Its assets stop answering
  and the check stops announcing it at once. It does not make anyone who
  already installed it downgrade.
- **Marking it a pre-release does nothing.** The check never reads that flag,
  and the checksum asset stays public.
- **Fix forward with a higher patch version.** Never move or re-push a tag
  that was published: someone has already installed that build under that
  name. Deleting the tag from origin is mandatory as long as v1.3.1 clients
  exist (they announce any tag on origin without checking for a published
  release); for newer clients, deleting the tag is optional once the release is
  gone.

To delete the tag from origin, and the local copy so it is not pushed back:

```sh
git push origin :refs/tags/vX.Y.Z
git tag -d vX.Y.Z
```

`.githooks/pre-push` does not object to this, and it does not stand between you
and moving a published tag either. It skips a deletion before any tag logic
(the `[ "$local_sha" = "$zero" ] && continue` line), and it never reads the tag
already on the remote: the remote's old oid is used only to exclude commits from
the fixture-author scan. A forced push of a moved tag therefore still runs the
hook's other gates (tag at HEAD, version manifests, changelog section, green CI
on that commit) and, if they pass, goes through. A plain push of a tag that
already exists is refused by git itself (`! [rejected] vX.Y.Z -> vX.Y.Z (already
exists)`), not by the hook. This was reproduced against a scratch bare
repository with the hook active; **unverified:** GitHub's immutable releases or
a tag ruleset may still refuse the same push on the server, which a local bare
repository does not model.

The update check announces a version only once its release is published from
1.4.0 on (`release_is_published` in `src-tauri/src/updates/mod.rs` asks for the
release's `Waylode_X.Y.Z_SHA256SUMS.txt` anonymously). Every build before 1.4.0,
which includes every release published up to 1.3.1, announces the newest `v*`
tag on origin whether or not its release is published. Those users see a version
from the moment its tag is pushed, so publish the draft promptly, or delete the
tag if the run fails.

---

## 5. Architecture Orientation

Waylode is a **Tauri 2** desktop app: a Rust core that owns every privileged
operation, and a Svelte 5 frontend that owns rendering and interaction. They meet at
exactly one seam — `invoke("cmd_*")` — and that seam is machine-checked (§4).

**Product stack.** DevCouncil is components and modules. Manvi wraps them.
Waylode uses Manvi for policy, workbench, and agent hosting, and selected
DevCouncil crates plus the `devmap` CLI for code intelligence. Prefer the existing
module; update one at a time. See [Module integration](docs/MODULE_INTEGRATION.md).

```
GitPulse/
├── src/                  Svelte 5 + TypeScript frontend
│   ├── lib/stores/       Reactive state (repo, graph, filter, theme, toasts, modals)
│   ├── lib/components/   UI components; one .svelte + one .test.ts each
│   ├── lib/canvas/       GPU-accelerated commit-graph renderer
│   ├── lib/views/        View registry + navigation (routerless, 5 views)
│   └── lib/<domain>/     Pure logic: files, diff, filter, graph, coverage, health…
├── apps/mobile/          Expo SDK 58 companion app (iOS + Android; pairing is not available yet)
├── go/                   Go 1.27 helper module (go/cmd/gusset-check)
├── crates/               Top-level crates (waylode-worktree, waylode-term, waylode-cred-broker, waylode-gate-proxy, and 3 isolated GPUI prototypes)
├── src-tauri/crates/     Internal headless crates (waylode-core-lib, waylode-explorer, waylode-protocol, waylode-vt)
├── src-tauri/framework/  Patched Tauri, wry, tao, muda, notify and libappindicator-sys crates
└── src-tauri/src/        Rust core
    ├── commands/         #[tauri::command] handlers — the ONLY IPC entry points (680 handlers)
    ├── engine/           git CLI wrapper: reader, writer, sparse worktrees, CoW clone, agent bus, sandboxing
    ├── graph/            Lane solver, mainline pinning, filter simplification, bezier geometry, ref decorations
    ├── analyzer/         Language detection, LOC, coverage, dependency health
    ├── harness/          Manvi wrap: policy gate, sidecar protocol
    ├── firebase/         firebase CLI integration (App Hosting backends, rollouts, commit join, gated deploy)
    ├── github/           gh CLI integration (PRs, issues, runs, Dependabot, code scanning)
    ├── updates/          Opt-in release check
    ├── ledger/ tasks/ grants/ ingest/  Control plane: durable log, leases, overrides, attribution
    ├── mcp/              MCP tool surface (reads, plus trust-gated task-board & worktree tools)
    ├── bin/              Headless entry points (see below)
    ├── vendored/         Copies of selected DevCouncil and MarkDev crates (see below)
    └── terminal/ diff/ storage/ watcher/ stack/ ai/ desktop/
```

### Headless binaries

The desktop app is not the only way into the control plane. Six headless binaries build
from `src-tauri` (`wl`, `wayloded`, `waylode-mcp`, `waylode-hook`, `waylode-ptyd`, `waylode-rustc`),
and `crates/waylode-worktree` builds `waylode-worktree` and `waylode-rustc`:

| Binary | Shape | What it is for |
| --- | --- | --- |
| `wl` | Headless CLI (`--no-default-features`) | `status`, `doctor`, `open`, `worktree`, `daemon`, `best-of-n`, `campaign` (through the daemon, or `--direct` without one), `conflict`, `proposals`, `workspace`, `pr`, `provenance`, `landed`, `a2a`, `policy` (`install`, `status`, `check`, `console`) and `update` (`check`, `apply`), without Tauri/GTK/WebKit. |
| `waylode-hook` | Host hook JSON on stdin/stdout | Runs the shared hook dispatcher for agent integrations; failures yield no decision plus diagnostics, leaving the host permission flow in control. |
| `waylode-mcp` | JSON-RPC over stdio (MCP 2026-07-28) | Exposes the control plane to coding agents: 118 tools (105 `waylode_*` + 13 `devmap_*`, or 105 with `WAYLODE_MCP_NO_DEVMAP=1`), 4 prompts, and 17 `waylode://` resources (15 facets, a manifest and a health document) — read-only (`readOnlyHint: true`) insights, collisions, 3-layer agent radar, agent inbox, change context, ledger, task view, in-process DevMap code graph, and provenance, plus repository-trust-gated task-board tools (`waylode_add_task`, `waylode_import_tasks`, `waylode_complete_task`, `waylode_delete_task`, `waylode_merge_tasks`) and `waylode_worktree_*` lifecycle/coordination tools. Dual-era: modern per-request `_meta` plus legacy `initialize`. Packaged for Codex, Claude Code, Cursor, and Antigravity under `plugins/waylode/`. |
| `wayloded` | NDJSON on stdout, interval loop | *Writes* what nothing else was writing. Attribution catch-up — transcripts and reflog into the ledger — used to run only when the desktop app opened a repository, so hours of agent work with Waylode closed left a hole in the record that nothing on screen reported. |
| `waylode-ptyd` | Length-prefixed frames over a Unix socket (protocol 6) | Not a control-plane entry: the Unix terminal host, started unconditionally on Unix so PTY sessions survive a quit or crash (`keep_terminals_running` defaults to `true` for managed runs). See [docs/TERMINAL_HOST.md](docs/TERMINAL_HOST.md). |
| `waylode-worktree` | CLI (`--json` or human text) | Standalone zero-copy worktree & `--cone` sparse-checkout orchestrator, DevMap `StackedStore` (`delta.sqlite`) overlay sync, `<git-common-dir>/gitpulse/lanes/` multi-agent coordination bus, `land-batch` merge train, listing and sweeping of ODB conflict proposals (`proposals`), and 6-point merge/prune driver. See [docs/ZERO_COPY_AGENTIC_WORKTREES.md](docs/ZERO_COPY_AGENTIC_WORKTREES.md). |
| `waylode-rustc` | `RUSTC_WRAPPER` compiler wrapper | Content-addressed two-stage (Blake3 direct + `.d` dep-info / `# env-dep:`) Rust build cache sharing `.rlib` / `.rmeta` / `proc-macro` outputs across sibling worktrees via APFS `clonefile` / Linux `FICLONE`. |

`wayloded` deliberately serves no requests (that is `waylode-mcp`'s job, and
a second surface answering the same questions from the same store would be a
second thing to keep in step) and never takes a lease, checks out a task, or
writes a file — those belong to DevCouncil and Manvi modules, and a background process
holding a writer lease would contend with the agent doing the work.

```bash
wayloded --interval 300 /path/to/repo
```

Interruption is safe by construction rather than by signal handling: each
append is one transaction against a WAL database, and catch-up is idempotent
against a watermark read back out of the ledger, so the next cycle re-does
whatever an interrupted one did not finish and writes it exactly once.

### Vendored crates

Waylode links 20 vendored crates it does not own — 10 `dc-*` crates (`dc-evidence`,
`dc-glob`, `dc-grep`, `dc-lappi`, `dc-parse-repair`, `dc-proc`, `dc-redact`,
`dc-regress`, `dc-regress-store`, `dc-store`), 5 `devmap-*` crates
(`devmap-analyze`, `devmap-extract`, `devmap-query`, `devmap-resolve`,
`devmap-store`), and `mcp-negotiation` from DevCouncil, plus 4 `markdev-*` crates
(`markdev-highlight`, `markdev-html`, `markdev-md`, `markdev-vault`) from MarkDev
(parse/highlight with default features off).
Manvi is the wrap around those DevCouncil components at runtime (`manvi serve`);
its analysis crates are not a vendor origin. They used to
be reached by relative path (`../../../../../Manvi/crates/…`), which meant a
checkout of Waylode alone did not build: it needed unrelated repositories
present, at the right depth, on every machine and every CI runner.

They are copied into `src-tauri/vendored/` instead, with
`src-tauri/vendored/VENDOR.json` recording, per crate, where it came from, the
upstream commit, every manifest rewrite, and a hash of every file.

```bash
bun run vendor:check
```

**Do not edit these copies.** A fix belongs upstream, followed by:

```bash
bun run vendor
```

Three things the tooling is careful about, each of which was a way to get this
subtly wrong:

* **Inheritance is resolved, not carried.** The upstreams use workspace
  inheritance, and they disagree — DevCouncil's rust/ workspace is edition
  2021 / resolver 3, MarkDev is a separate workspace — so a single workspace here
  could not serve both. Each vendored manifest gets the concrete values its own
  upstream would have supplied, every substitution is listed in `VENDOR.json`,
  and an inheritance form the script does not recognise is a hard failure
  rather than something passed through to fail later as a confusing cargo
  error.
* **`tests/` and `[dev-dependencies]` are not vendored.** Waylode has never
  run these crates' tests — as path dependencies outside its workspace, cargo
  does not build them — and `devmap-store` dev-depends on `devmap-serve`, which
  is outside this closure. The omission is recorded per crate rather than left
  to be inferred from an absence.
* **An upstream that is not checked out is reported `unavailable`, never
  `matches`.** `vendor:check` verifies two different things: that no copy has
  been edited here, which always runs; and that each copy still matches
  upstream, which needs the sibling repository. When it is missing the run says
  so and states that it is not a clean bill of health.

### The layers, and what each one owns

**1. Rust core — the only thing that touches the system.**
No frontend code shells out, reads a file, or opens a socket. Every such operation is
a `cmd_*` handler. `engine/process/` is the canonical owner of process execution
(`run_bounded_capped`, `capture_command`, admission gate, deadlines, and child env
pinning), while `engine/git_cli.rs` owns git invocations through it: stripping ambient
`GIT_*` configuration, disabling terminal prompts and interactive credential helpers,
and bounding both output size and wall-clock time. New code that runs a process goes
**through** `engine/process/` (or `engine/git_cli.rs` for git), not beside it.

**2. The IPC seam — narrow, typed, and verified.**
A command is added in four places, in this order: implement in
`src-tauri/src/commands/`, register in `src-tauri/src/lib.rs`, invoke from a store or
component, then run `bun run check:ipc`. A handler with no caller and a call with no
handler both fail the build.

**3. Svelte 5 stores — the state machines.**
State lives in stores, not components. `repoStore` owns the repository lifecycle
(open, tabs, status polling, mutations); `graphStore` owns history loading and lane
layout; `filterStore`, `themeStore`, `interfaceStore`, `modalStore`, and `toastStore`
own their slices. Components subscribe and render; they do not own durable state.

**4. Views — routerless.**
There is no router. `src/lib/views/viewRegistry.ts` is the single source of truth for
which views exist and how they are reached. Adding a view means adding a registry
entry, not a route.

**5. The canvas renderer — the hot path.**
The commit graph is drawn on a canvas, not in the DOM, because thousands of rows in
the DOM will not hold 60fps. Everything under `src/lib/canvas/` is performance-
sensitive and covered by stress and fuzz suites. Treat a regression there as a bug
even when the picture still looks right.

### Async hygiene

Repository switching is the source of most race conditions in this codebase: a slow
response for repository A must never paint into repository B. Any component-level
async work uses `createAsyncGuard` (`src/lib/async/guard.ts`), which discards results
whose request is no longer current. This is not optional — it is the reason tab
switching is safe.

For the full treatment — runes and dependency injection, subsystem responsibilities,
renderer internals — see **[docs/ARCHITECTURE.md](docs/ARCHITECTURE.md)**.

---

## 6. Coding Standards

1. **One canonical owner.** Do not stand up a second registry, utility, or command
   path beside an existing one. Extend the view registry, the command handlers,
   `engine::process`, and `git_cli` rather than duplicating them.
2. **Strict IPC contracts.** See §4 and §5. `bun run check:ipc` must report zero drift.
3. **Async hygiene.** Use `createAsyncGuard` for component-level async work.
4. **No unchecked casts.** No `any`, no loose casts. Model every IPC payload with a
   strict type; the Rust struct and the TypeScript interface must agree field for
   field.
5. **A check that could not run must not report success.** When an operation cannot be
   performed — no `gh`, no network, no manifest — say so explicitly. "Could not check"
   and "checked, nothing found" are different answers, and the codebase keeps them
   distinct (see `warnings` / `error` fields on the GitHub and coverage payloads).
6. **Bound every external interaction.** Timeouts, output caps, and result limits are
   required, not defensive extras. Report truncation rather than silently returning a
   partial list as if it were complete.
7. **Atomic changes.** One coherent concern per pull request.

---

## 7. Submitting a Pull Request

By taking part you agree to the [Code of Conduct](CODE_OF_CONDUCT.md). For where to
ask a question, see [SUPPORT.md](SUPPORT.md); for how decisions are made,
[GOVERNANCE.md](GOVERNANCE.md).

1. Branch from `main`, with a type prefix: `feat/`, `fix/`, `docs/`, `test/`,
   `perf/` or `chore/`, then a short kebab-case description
   (`fix/blame-empty-file`). Fork the repository if you do not have write access.
2. Make the change, with tests.
3. Run `bun run ci:local` until it is green.
4. Open the PR and fill in
   [the template](.github/PULL_REQUEST_TEMPLATE.md) — it is a short checklist, not
   paperwork.
5. Use [Conventional Commits](https://www.conventionalcommits.org/) for commit
   subjects (`feat:`, `fix:`, `docs:`, `test:`, `chore:`, `perf:`). Waylode parses
   these in its own commit filter, so the repository holds itself to them.
6. Sign off every commit (`git commit -s`). This is required: see "Licence of
   contributions" below.

### Review and required checks

`main` is protected by a ruleset. Contributors' changes land through pull
requests; the maintainer can push directly as repository admin (for releases,
landing trains and automation), and everything else is subject to the ruleset. A
pull request is merged when:

- the required status checks pass (Rust Lint on ubuntu, macOS and Windows,
  Frontend on Windows, Gusset engine on Linux, and "No commit authored as a test
  fixture");
- a code owner (see [`.github/CODEOWNERS`](.github/CODEOWNERS)) has approved it
  (pushing new commits dismisses an earlier approval);
- every review conversation is resolved;
- every commit carries a sign-off. This is a project requirement checked in
  review, not something GitHub enforces automatically for commits made outside the
  web UI.

Force-pushes to and deletion of `main` are blocked, and release tags (`v*`)
cannot be deleted, force-updated or moved. Pull requests also run a dependency review, which
fails on a newly added dependency with a known high-severity advisory (for the
manifests GitHub's dependency graph reads; `bun.lock` is covered by the
dependency audit workflow), and are labelled by the paths they touch. Keep each pull request to one concern so it
can be reviewed in one sitting.

### Licence of contributions

Waylode is dual-licensed under the [MIT License](LICENSE-MIT) or the
[Apache License, Version 2.0](LICENSE-APACHE) (`MIT OR Apache-2.0`), at your
option (see [LICENSE](LICENSE)).

**Inbound = outbound (Apache-2.0 §5):** Unless you explicitly state otherwise,
any contribution intentionally submitted for inclusion in this work by you, as
defined in the Apache-2.0 license, shall be dual-licensed as above
(`MIT OR Apache-2.0`), without any additional terms or conditions.

**Developer Certificate of Origin (DCO 1.1):** We use the
[Developer Certificate of Origin 1.1](DCO.txt)
([developercertificate.org](https://developercertificate.org/)) rather than a
separate Contributor License Agreement (CLA). Signing off a commit adds a
`Signed-off-by:` line with your real name and email, certifying that you wrote
the change or otherwise have the right to submit it under the project's
open-source licenses. The `dco-check` CI workflow job (`bun run check:dco`)
automatically verifies every pull request commit for a `Signed-off-by:` trailer
and rejects unsigned commits until amended (`git commit --amend -s --no-edit`,
or `git rebase --signoff main` for several commits).

**SPDX headers & REUSE compliance:** Every new first-party source file must
include standard SPDX copyright and license headers at the top of the file
(after any `#!` shebang):

```text
// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0
```

(Use `#` in shell scripts, `/* ... */` in CSS, and `<!-- ... -->` in Svelte
components.) Non-source files (assets, lockfiles, configs, fixtures, and
vendored trees) are covered by `REUSE.toml`. The `reuse-lint` CI job runs
`reuse lint` and `bun run check:license-boundary` on every pull request to
verify REUSE 3.3 compliance and ensure no proprietary license headers enter the
public repository.

The Waylode name and logo are not covered by the MIT or Apache-2.0 licenses;
see [TRADEMARKS.md](TRADEMARKS.md).

### Looking for something to work on?

- **[docs/GOOD_FIRST_ISSUES.md](docs/GOOD_FIRST_ISSUES.md)** — a curated backlog of
  scoped, self-contained tasks with the files to touch and how to verify each one.
- Issues labelled [`good first issue`](https://github.com/bharathvbcr/GitPulse/labels/good%20first%20issue)
  and [`help wanted`](https://github.com/bharathvbcr/GitPulse/labels/help%20wanted).

### Recognition

Every kind of contribution counts — code, documentation, design, bug reports, testing,
ideas. Waylode uses the [All Contributors](https://allcontributors.org/)
specification; contributors are listed in the README. To add someone (including
yourself), comment on any issue or PR:

```
@all-contributors please add @username for code, doc
```

The bot opens a pull request that updates the README and `.all-contributorsrc`. The
[emoji key](https://allcontributors.org/docs/en/emoji-key) lists the contribution types.

---

## 8. Reporting Security Issues

Do **not** open a public issue for a security vulnerability. Follow
**[docs/SECURITY.md](docs/SECURITY.md)** and report it privately through a
[GitHub security advisory](https://github.com/bharathvbcr/GitPulse/security/advisories/new).

For conduct problems, see [CODE_OF_CONDUCT.md](CODE_OF_CONDUCT.md).
