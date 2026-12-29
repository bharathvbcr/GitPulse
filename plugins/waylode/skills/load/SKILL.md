---
name: load
description: Check host load before heavy builds, tests, or parallel agent fan-out, and handle load refusals or deferred MCP reads. Use before cargo/go/vitest/pytest runs, before spawning multiple parallel workers, or whenever host load is elevated, severe, or UNKNOWN.
argument-hint: "[check | budget]"
license: MIT
compatibility: Cross-host (Claude Code, Antigravity, Codex, Cursor, Manvi). Uses waylode_host_load over MCP (all hosts) and waylode-hook command-gate (Claude Code, and Cursor when the person turned it on) while Waylode is running.
metadata:
  mcp-protocol: "2026-07-28"
  agent-plugins: "1.0.0"
---

# Waylode host load and concurrency budgeting

Waylode's desktop app continuously measures host pressure (memory pressure, swap, memory compressor, CPU load, thermal state, battery, and free disk) and publishes one authoritative verdict. Both the `waylode_host_load` MCP tool (available to every host) and `waylode-hook command-gate` read that verdict without independently hammering the machine.

## Before heavy builds or parallel fan-out

1. **Query `waylode_host_load`** (`repo_path` optional) — or read the **`host load:`** line in your SessionStart brief:
   - Inspect `tier` (`clear` | `elevated` | `severe`), `level`, `binding` (what resource is constraining the host), `defer_background`, `recommended_max_workers`, `sensor_state`, `disk_free_bytes`, `relief`, and `governor`.
2. **`UNKNOWN` / `ok: false`** means Waylode could not read a live verdict (the desktop app is not running, is too old, or measurement is disabled). Heavy commands are then **not load-checked**: treat the host as potentially loaded and keep builds and worker counts conservative.
3. **Run one heavy build/test per session at a time.** Do not overlap `cargo`, `go test`, or full test suites within one agent, and respect Waylode's build-lease wrapper when active.

## Parallel agent session budgets

When fanning out workers (`waylode:parallel-tasks`, `waylode_kickoff_agent`, `waylode_terminal_spawn`):

| Host load `tier` | `defer_background` | Recommended parallel workers | Heavy builds |
| --- | --- | --- | --- |
| `clear` | `false` | Up to `min(recommended_max_workers, MAX_CHILDREN_PER_PARENT)` (typically 2–4; hard cap `8`) | Normal capped jobs below |
| `elevated` | `false` / `true` | At most `min(recommended_max_workers, 2)` — finish active workers before spawning new ones | Cap parallelism tightly; serialize builds |
| `severe` | `true` | **0 new workers** — pause fan-out, let active lanes finish, and run `waylode:wrap-up --sessions-only` if idle sessions are parked | Defer all non-essential heavy runs |

## Keep heavy commands capped

| Work | Smaller form |
| --- | --- |
| `cargo build`, `check`, `clippy`, `test` | `CARGO_BUILD_JOBS=2 cargo …`; for tests also `-- --test-threads=2` |
| `go build`, `go test` | `GOMAXPROCS=4 go test -p 2 …`; always `-timeout` and `GOMEMLIMIT` for `go test ./...` or `-fuzz` |
| `vitest` / `jest` | `--maxWorkers=2` (or targeted test files first) |
| `grep -r` | add `--exclude-dir` for build/dependency dirs; never `-z`, `-a`, or `--null-data` over a tree |
| `rg` | keep ignore rules; if `-uu` or `--no-ignore` is needed, add `-g '!target*'` and `--max-filesize 1M` |
| Python training / benchmarks | bound memory first (smaller batch/sample or `ulimit`) |

Pipe long output into a bounded reader (`head`, `tail`). Stop any dev server, VM, or container you started once finished.

## Handling deferred MCP reads (`deferred: true`)

Under host pressure, read-only MCP calls (and `waylode-mcp call`, which exits `3`) may return `deferred: true` with `retry_after_ms`:

- **Back off for `retry_after_ms`** rather than retrying in a tight loop.
- Do not interpret a deferred empty list as "clean" or "zero items" — it is an incomplete answer until a non-deferred read completes.
- If reads remain deferred after 2–3 backed-off retries, pause heavy work and report the binding load condition from `waylode_host_load`.

## When `command-gate` refuses a command

The reply names the tier and binding resource. That is a fact about the machine, not a permission prompt:

- **Wait, then run it once** (on the order of a few minutes, or until `waylode_host_load` drops out of `severe`).
- **Never retry in a loop.** Five identical refusals in ten minutes escalate to `STOP: you are looping`. Stop running heavy commands and tell the user the host is overloaded.
- **Never dodge the gate** by switching build tools, wrapping in `bash -c`, or running through another script.
- Use the wait time for non-heavy work (reading code, editing, reviewing plans).
- If urgent, tell the user — they can set **Settings → Agents → Host load → Command gate** to **Advise** or **Off**.

## Avoid duplicate MCP servers

Every agent session starts its own copy of every configured MCP server, consuming RAM that builds and tests need:

- If you load standalone `devmap mcp` alongside `waylode-mcp`, set **`WAYLODE_MCP_NO_DEVMAP=1`** on `waylode-mcp` so the 11 embedded `devmap_*` tools are not duplicated.
- Never register **both** the Waylode plugin and a separate direct `waylode` MCP entry in the same host profile (run `bun run mcp:doctor` and `devmap doctor` to spot duplicates).
