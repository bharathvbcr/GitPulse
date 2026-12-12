<!-- agent-navigation:start -->
## Navigate with DevMap and Waylode Insights

Ask these two before reading files. They answer different questions, neither substitutes for the other, and neither is `rg`.

**DevMap — where the code is and what it touches.** `devmap_search` to locate, `devmap_explore` for structure, `devmap_neighbors` and `devmap_impact` for callers and blast radius, `devmap_trace` for how two symbols connect, `devmap_affected_tests` for what to run, `devmap_dead_symbols` before deleting, `devmap_clones` before adding a near-copy, `devmap_preview` to ask what an unsaved edit would break. The `devmap` CLI answers the same questions when the MCP tools are not loaded. Pass `repo_path` (the absolute repository path) on every `devmap_*` call and check `repository.root` in the envelope. Read `truncated` and `walk_incomplete` before treating an empty list as "nothing exists" — on an unbuilt or degraded index every question answers "nothing", and `devmap_status` is what distinguishes the two. Generated state is per-worktree and is not copied by Git; if the store is missing, run `devmap build --manifest` from this worktree's root rather than copying a sibling's database.

**Waylode Insights — who else is in this repository right now.** `waylode_insights` first: it names the other worktrees, the running agent sessions, uncommitted work, contended files and index health in one call. Then `waylode_collision_risk` before touching a file another worktree may hold, `waylode_active_changes` for what is in flight, `waylode_change_context` / `waylode_provenance` for what changed and why, and `waylode_ledger_events` for the recorded history. It is served over MCP; when that connection is not loaded or has dropped, the same tools answer from the shell through the same binary: `waylode-mcp tools`, `waylode-mcp describe <tool>`, `waylode-mcp call <tool> repo_path=<absolute path> [key=value ...]`, and `waylode-mcp read <waylode:// URI>` (pass JSON for array and object arguments, e.g. `paths='["src/a.rs","src/b.rs"]'`, or pass a full JSON payload with `--json '{...}'`; a bare string also works for a single-item string array; a write needs `--write`; exit 3 means the answer is incomplete (`ok: false`, `available: false`, a non-empty `error`, `deferred`, `truncated`, `deadline_expired`, a non-empty `walk_incomplete`, or a cut result), and exit 4 that it timed out). Set `WAYLODE_MCP_NO_DEVMAP=1` when pairing `waylode-mcp` with a standalone `devmap mcp` server to avoid duplicate `devmap_*` registrations. That covers a missing or dead connection, not load: a read deferred under load is deferred there too. Its facets fail independently: check each `ok`, because a facet that could not scan is not a facet that came back clean.

Navigating the graph perfectly and then editing a file a sibling lane is holding is still a collision, which is why both are named here.

This binds every agent working in this repository, not only the one reading this file. When you delegate — a subagent, a worktree lane, a handoff plan — name DevMap and Waylode Insights in the prompt with the same precedence, rather than leaving that agent to grep its way in. When either tool cannot answer (truncated, `walk_incomplete`, empty on a built index, or a capability it does not have), record the gap and say so; do not silently fall back to grep and report the result as if the graph had confirmed it.
<!-- agent-navigation:end -->

# Code navigation for every agent

## Product stack

DevCouncil is **components and modules**. Manvi wraps them. Waylode uses
Manvi for policy, workbench, and agent hosting, and DevCouncil components
(`devmap` CLI, vendored `devmap-*` crates, verification reads) for code
intelligence. Prefer the existing module rather than copying it. Update one
module at a time; do not assume the whole suite is required. Canonical write-up:
[docs/MODULE_INTEGRATION.md](docs/MODULE_INTEGRATION.md).

Start with DevMap in this repository. From the repository root, run
`devmap paths --json` to resolve the database and `repo_map` paths, then run
`devmap status --json` before relying on graph answers. Read the resolved
`repo_map` file for ownership; do not assume the legacy
`.devcouncil/repo_map.json` location.
Generated state is per-worktree and is not copied by Git. If the store or map
is missing, run `devmap build --manifest` from this worktree's root, then check
status and read the map again. A plain build updates only the database.
Never copy another worktree's database to conceal missing local state.
The CLI and Waylode MCP both query the DevMap store. Always pass this
repository's absolute `repo_path` on every `devmap_*` and
`waylode_codeintel_*` call, and check `repository.root` in the envelope
before trusting the answer — Cursor shares one `devmap mcp` process across
workspace tabs.

- Use `devmap_search` / `waylode_codeintel_search` with this repository's
  absolute `repo_path`, or `devmap search <name> --json`, for symbol discovery.
- Use `devmap_explore` / `devmap explore <name> --json` for callers and callees
  and `devmap_impact` / `devmap impact <target> --json` before editing.
- Use `devmap_affected_tests` / `devmap affected <target> --json` for candidate
  tests. Read `truncated`, `shown`, `total`, and `walk_incomplete`; partial
  results never justify skipping the full required checks.
- Prefer the embedded `devmap_*` tool subset on `waylode-mcp` (`devmap_status`,
  `devmap_search`, `devmap_dependencies`, `devmap_impact`, `devmap_trace`,
  `devmap_neighbors`, `devmap_dead_symbols`, `devmap_clones`, `devmap_preview`,
  `devmap_explore`, `devmap_affected_tests`, `devmap_ask_evidence`,
  `devmap_blast`, `devmap_suspects`, `devmap_doc_drift`), or pair standalone
  `devmap mcp` with `WAYLODE_MCP_NO_DEVMAP=1` for the full 24-tool catalog.
  Calling one of the other upstream `devmap_*` tools on `waylode-mcp` returns
  an in-band tool error (`isError: true`) naming the matching `devmap` CLI
  command; use that CLI command or the standalone server for those.
  Preview needs the parse frontend: when `waylode-mcp` reports it unavailable,
  use `devmap preview` or the global `devmap mcp` server.
- If DevMap is unavailable or stale, state the reason and use source inspection
  while rebuilding with `devmap build --manifest`. An unavailable query is not
  evidence that there are no callers or affected tests.
- If the tools are not installed at all (`devmap` or `waylode-mcp`: command
  not found, MCP server not loaded), which is the normal state of a cloud or
  SSH session, say so once in your reply (name the missing command), skip
  the `devmap paths`/`status`/`build` steps above, and navigate by source
  inspection. That is the declared fallback, not a silent one.
  `waylode-mcp` refuses a repository that is neither approved, inside a
  trusted folder, nor inert (its own Git setup names no program to run). Trust
  is the person's step: in the app on macOS, or with `waylode-mcp trust <path>`
  in their own terminal on a headless Linux host (built from source: no Linux
  build is published). Never run `waylode-mcp trust` yourself.
  `scripts/cloud/setup.sh` installs `devmap`. See
  [docs/CLOUD_SESSIONS.md](docs/CLOUD_SESSIONS.md).

## Tool precedence and skills

DevMap is the primary index. Before editing, use DevMap impact and source
inspection to assess callers and risk. Before committing, review the full Git
diff and query impact/affected tests for the changed symbols. Neither the
index nor a skill replaces source review, regression tests, or the
repository's required verification commands (including `bun run design:gate` for
strict UI design-rule parity with CI's `Design Lint` job). Run `bun run check:failset` to
verify `plugins/waylode/skills/merge-train/failset` (`go vet` and `go test`)
locally.

Use these installed DevMap skills for code navigation:

- General navigation: [.agents/skills/devmap/SKILL.md](.agents/skills/devmap/SKILL.md)
- Debugging: [.agents/skills/devmap-debugging/SKILL.md](.agents/skills/devmap-debugging/SKILL.md)
- Exploration: [.agents/skills/devmap-exploring/SKILL.md](.agents/skills/devmap-exploring/SKILL.md)
- Impact: [.agents/skills/devmap-impact/SKILL.md](.agents/skills/devmap-impact/SKILL.md)
- Refactoring: [.agents/skills/devmap-refactoring/SKILL.md](.agents/skills/devmap-refactoring/SKILL.md)

Use these unified Waylode plugin skills (`plugins/waylode/skills/`, installed as `waylode:<name>` in Claude/Codex/Cursor and `waylode-<name>` in Antigravity):

- Repository insights & MCP reference: [plugins/waylode/skills/insights/SKILL.md](plugins/waylode/skills/insights/SKILL.md)
- Test coverage inspection & gap analysis: [plugins/waylode/skills/coverage/SKILL.md](plugins/waylode/skills/coverage/SKILL.md)
- Collision detection & lane claims: [plugins/waylode/skills/collisions/SKILL.md](plugins/waylode/skills/collisions/SKILL.md)
- Agent-to-agent (A2A) messaging & asks: [plugins/waylode/skills/a2a/SKILL.md](plugins/waylode/skills/a2a/SKILL.md)
- Parallel task fan-out & orchestration: [plugins/waylode/skills/parallel-tasks/SKILL.md](plugins/waylode/skills/parallel-tasks/SKILL.md)
- Worktree, checkpoint & stack lifecycle: [plugins/waylode/skills/worktrees/SKILL.md](plugins/waylode/skills/worktrees/SKILL.md)
- Task board management: [plugins/waylode/skills/tasks/SKILL.md](plugins/waylode/skills/tasks/SKILL.md)
- Terminal & child session orchestration: [plugins/waylode/skills/terminal/SKILL.md](plugins/waylode/skills/terminal/SKILL.md)
- Host load & concurrency budgeting: [plugins/waylode/skills/load/SKILL.md](plugins/waylode/skills/load/SKILL.md)
- Commit & merge verified lanes: [plugins/waylode/skills/commit-and-merge/SKILL.md](plugins/waylode/skills/commit-and-merge/SKILL.md)
- Multi-branch merge train & failset bisect: [plugins/waylode/skills/merge-train/SKILL.md](plugins/waylode/skills/merge-train/SKILL.md)
- Pull request merging: [plugins/waylode/skills/merge-prs/SKILL.md](plugins/waylode/skills/merge-prs/SKILL.md)
- Session drain & repository wrap-up: [plugins/waylode/skills/wrap-up/SKILL.md](plugins/waylode/skills/wrap-up/SKILL.md)

Cursor loads the unified plugin from `plugins/waylode/.cursor-plugin/plugin.json` and DevMap rules from `.cursor/rules/devmap.mdc` (generated locally by `devmap integrate cursor`).
Do not add DevMap's whole-file ownership marker to this mixed, maintained guide.

## Local verification

Run the full local contributor gate before opening a pull request or committing verified work:

- Full local CI gate: `bun run ci:local`
- Frontend typecheck and unit tests: `bun run check` and `bun run test`
- Rust format, lint, and tests:
  - `cargo fmt --manifest-path src-tauri/Cargo.toml --all -- --check`
  - `cargo clippy --manifest-path src-tauri/Cargo.toml --locked --all-targets -- -D warnings`
  - `cargo test --manifest-path src-tauri/Cargo.toml`
- Shell scripts: run `bun run check:shell` after editing any tracked shell script (`.sh` files, `.githooks/*`, or extensionless shell wrappers such as `scripts/bin/codesign` and `scripts/bin/lipo`); it runs `shellcheck -x` and is enforced in both CI and `bun run ci:local`.

Run `bun run ci:local` from the repository root to execute the local verification gates (contract checks, Svelte/TypeScript checks, frontend unit/timezone/browser tests, Vite build, subpackage typechecks and tests, portable E2E suites, Rust checks/tests, and coverage floors). It continues past failures to report all issues in one pass and prints `Tested-tree: <id>` only when every gate passes on an unchanged working tree.

To run the subpackage and portable E2E suites individually from the repository root:

- `bun run typecheck:core` — TypeScript check for `packages/waylode-core`
- `bun run test:core` — Vitest suite for `packages/waylode-core`
- `bun run typecheck:mobile` — TypeScript check for `apps/mobile`
- `bun run test:mobile` — Vitest suite for `apps/mobile`
- `bun run test:e2e:portable` — Portable E2E Vitest suites (`tier2`–`tier5`; excludes local-only `tier1-feature-coverage.test.ts`)

If subpackage dependencies are not yet installed in a fresh worktree, install them first with `bun install --frozen-lockfile --cwd packages/waylode-core` and `bun install --frozen-lockfile --cwd apps/mobile` (`bun run ci:local` never runs `bun install`).

Standalone Rust crates (`crates/waylode-worktree`, `crates/waylode-gate-proxy`, `src-tauri/crates/waylode-vt`, `src-tauri/crates/waylode-protocol`) each use their own `Cargo.lock` and are not `src-tauri` Cargo workspace members. `bun run ci:local`, CI and release pre-flight check them together through `scripts/check-rust-crates.mjs`:

- `bun run check:rust-crates:fmt`
- `bun run check:rust-crates:clippy`
- `bun run check:rust-crates:test`

To verify the standalone `waylode-protocol` crate directly:

```bash
cargo fmt --manifest-path src-tauri/crates/waylode-protocol/Cargo.toml -- --check
cargo clippy --manifest-path src-tauri/crates/waylode-protocol/Cargo.toml --locked --all-targets -- -D warnings
cargo test --manifest-path src-tauri/crates/waylode-protocol/Cargo.toml --locked --no-fail-fast -- --test-threads=1
```

See [CONTRIBUTING.md](CONTRIBUTING.md) for the complete verification suite, contract checks, and environment details.

## Local hooks and verification

`bun install` (or `bun install --frozen-lockfile`) runs the `prepare` script (`scripts/setup-githooks.mjs`), which sets `core.hooksPath` to `.githooks` automatically in local clones and worktrees (skipped when `CI` is set or `--ignore-scripts` is passed). `.githooks/pre-commit` validates commit author/committer identities first, then runs `scripts/pre-commit-checks.mjs` to execute path-scoped checks (`bun run check`, `bun run design:gate`, `bun run check:workflows`, `bun run check:ipc`, `bun run check:types`, `bun run check:release`, and `cargo fmt --manifest-path <manifest> --all -- --check`) against staged files in one pass without short-circuiting. Run `bun run ci:local` for the full local CI suite before opening a pull request. Use `git commit --no-verify` only for an intentional exception.

## Local coverage checks (companion crates)

`bun run check:coverage` validates the default frontend (`coverage/lcov.info`) and `src-tauri` (`lcov.info`) reports used by `scripts/ci-local.mjs`. To measure and validate an individual standalone Rust crate locally against its named floor in `scripts/check-coverage-floor.mjs`, run `cargo llvm-cov --branch` with the pinned nightly toolchain (`nightly-2026-10-05`) and pass `--rust-only --crate <name>`:

```bash
# crates/waylode-gate-proxy (pure Rust)
RUSTUP_TOOLCHAIN=nightly-2026-10-05 cargo llvm-cov --branch --manifest-path crates/waylode-gate-proxy/Cargo.toml --workspace --locked --lcov --output-path waylode-gate-proxy-lcov.info -- --test-threads=1
node scripts/check-coverage-floor.mjs --rust-only --crate waylode-gate-proxy --rust waylode-gate-proxy-lcov.info

# src-tauri/crates/waylode-vt (pure Rust)
RUSTUP_TOOLCHAIN=nightly-2026-10-05 cargo llvm-cov --branch --manifest-path src-tauri/crates/waylode-vt/Cargo.toml --workspace --locked --lcov --output-path waylode-vt-lcov.info -- --test-threads=1
node scripts/check-coverage-floor.mjs --rust-only --crate waylode-vt --rust waylode-vt-lcov.info

# crates/waylode-worktree (depends on src-tauri)
RUSTUP_TOOLCHAIN=nightly-2026-10-05 cargo llvm-cov --branch --manifest-path crates/waylode-worktree/Cargo.toml --workspace --locked --lcov --output-path worktree-lcov.info -- --test-threads=1
node scripts/check-coverage-floor.mjs --rust-only --crate waylode-worktree --rust worktree-lcov.info

# src-tauri/crates/waylode-protocol (pure Rust)
RUSTUP_TOOLCHAIN=nightly-2026-10-05 cargo llvm-cov --branch --manifest-path src-tauri/crates/waylode-protocol/Cargo.toml --workspace --locked --lcov --output-path protocol-lcov.info -- --test-threads=1
node scripts/check-coverage-floor.mjs --rust-only --crate waylode-protocol --rust protocol-lcov.info
```

## Benchmarks and regression gate

`.github/workflows/benches.yml` runs all 21 shared-harness benchmarks in smoke mode on `ubuntu-latest` and `macos-latest` (`schedule` and `workflow_dispatch` only, never `pull_request`). After uploading `bench-<os>`, it fetches the latest non-expired `bench-<os>` artifact from a successful `benches.yml` run on `main`, builds a temporary `prior-baseline.json` with `node scripts/bench-compare.mjs --results <prior-dir> --write-baseline <tmp>/prior-baseline.json`, and compares the current run against it. Scheduled runs fail closed with exit code `2` when no valid prior artifact exists, and exit code `1` on work-counter changes or gated timing regressions.

To seed the first CI baseline artifact or recover after artifact retention expires, trigger `.github/workflows/benches.yml` via `workflow_dispatch` with `bootstrap_baseline=true` on `main` (skips comparison only for that dispatch while uploading a fresh `bench-<os>` artifact).

For local developer comparisons against the committed `src-tauri/benches/baselines/local-macos-aarch64.json` baseline:

```bash
GITPULSE_BENCH_JSON_DIR="$PWD/bench-results" \
  cargo bench --manifest-path src-tauri/Cargo.toml --bench <bench> -- --smoke
node scripts/bench-compare.mjs \
  --results bench-results \
  --baseline src-tauri/benches/baselines/local-macos-aarch64.json
```

## Pull request review (Sourcery)

Sourcery reviews pull requests in this repository. After opening or pushing to a pull request, wait for the `Sourcery review` check to finish, read its summary, and follow the `<agent_instructions>` in it. If no `Sourcery review` check appears within 5 minutes, or it appears but has not finished within 15 minutes, carry on without it and say so.

## Dependency audit

`.github/workflows/bun-audit.yml` audits all three Bun lockfiles and all five primary Cargo manifests (sharing `src-tauri/deny.toml`). Local equivalents:

- Bun (root, with the two dated dev-only ignores): `bun audit --ignore=GHSA-gcqx-w48m-w2h4 --ignore=GHSA-fc5q-39xc-vjpf`
- Bun (clean packages, zero ignores): `(cd apps/mobile && bun audit)` and `(cd packages/waylode-core && bun audit)`
- Cargo (all five primary manifests against the shared policy): `cargo deny --manifest-path <Cargo.toml> --all-features check --config src-tauri/deny.toml` for `src-tauri/Cargo.toml`, `crates/waylode-worktree/Cargo.toml`, `src-tauri/crates/waylode-vt/Cargo.toml`, `src-tauri/crates/waylode-protocol/Cargo.toml`, and `crates/waylode-gate-proxy/Cargo.toml`. Smaller crates emit non-fatal `warning[advisory-not-detected]` messages for the four `src-tauri`-only advisory ignores.
