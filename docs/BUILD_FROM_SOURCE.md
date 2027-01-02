# Build the full stack from source

[Documentation index](README.md) · [Installation](INSTALLATION.md) · [Contributing](../CONTRIBUTING.md)

This is optional: the packaged app already includes `waylode-mcp` and `waylode-hook`. To work on Waylode alone,
follow [Contributing](../CONTRIBUTING.md) instead.

To build and wire up **Waylode**, **DevCouncil** (`devmap`, `dcstore`, `dcverify`, `dcgrep`, `devcouncil`), **Manvi** (`manvi`), and MCP integrations from source on `main` (requires **Git**, **Bun 1.4.2**, **Rust 1.100+**, and **Go 1.27** (`go/go.mod`: `go 1.27.0`, `toolchain go1.27.5`)), paste this prompt into Claude Code, Codex, Antigravity, or Cursor (or run the fenced commands directly):

````text
Install and wire up the complete Waylode, DevCouncil, Manvi, and MCP toolchain on this machine, then verify every binary, schema, and host integration without skipping failing checks:

1. Preflight tools and checkouts:
   - Confirm `git`, `bun`, `rustc`/`cargo`, and `go` are on `PATH` (and `~/.local/bin` / Cargo / Go bin dirs are reachable).
   - Check whether sibling `GitPulse` (Waylode), `DevCouncil`, `Manvi` and `gusset` checkouts already exist; otherwise ask where to clone `https://github.com/bharathvbcr/GitPulse.git`, `https://github.com/bharathvbcr/DevCouncil.git`, `https://github.com/bharathvbcr/Manvi.git` and `https://github.com/bharathvbcr/gusset.git` into one parent directory, side by side (`DevCouncil/backend/go_orchestrator/go.mod` has a local `replace` directive pointing at sibling `gusset`, so they must sit next to each other; `Manvi/manvi/go.mod` uses pinned pseudo-versions with zero `replace` directives, and Waylode's own `go/go.mod` replaces both DevCouncil's Go module and `gusset` with the siblings), and do not install system packages outside Cargo/Go/Bun user bins without asking.

2. Install Waylode MCP, hooks, and worktree/cache CLIs (`waylode-mcp`, `waylode-hook`, `waylode-worktree`, `waylode-rustc`):
   - From a Waylode checkout (or after `git clone https://github.com/bharathvbcr/GitPulse.git && cd GitPulse`):
     ```sh
     bun install --frozen-lockfile
     bun run mcp:install
     cargo install --path crates/waylode-worktree --locked --force
     ```
   - On Windows, `waylode-worktree` isn't tested yet and may not start. If it doesn't, tell me and go on without it.
   - Skip rebuilding `waylode-mcp` / `waylode-hook` from source if I already linked them from the packaged app via Settings → Agents → Trust and plugins in `~/.local/bin`.

3. Install all DevCouncil components (`devmap`, `dcstore`, `dcverify`, `dcgrep`, `devcouncil`):
   - If a local `DevCouncil` checkout is present, run `bash scripts/install.sh`; otherwise install from GitHub:
     ```sh
     cargo install --git https://github.com/bharathvbcr/DevCouncil.git --locked --force devmap-cli
     cargo install --git https://github.com/bharathvbcr/DevCouncil.git --locked --force --bin dcstore dc-store
     cargo install --git https://github.com/bharathvbcr/DevCouncil.git --locked --force --bin dcverify dc-verify
     cargo install --git https://github.com/bharathvbcr/DevCouncil.git --locked --force --bin dcgrep dc-grep
     ```
   - Then build the Go orchestrator from the side-by-side checkout. `go install …@latest` fails here because the module has a `replace` line:
     ```sh
     go -C DevCouncil/backend/go_orchestrator install ./cmd/devcouncil
     ```

<!-- BEGIN GENERATED: gitpulse-build-manvi-install -->
4. Install Manvi (`manvi` policy harness, workbench host, and managed agent runner):
   - Manvi/manvi/go.mod uses pinned pseudo-versions with zero replace directives. Install directly or from a local `Manvi` checkout:
     ```sh
     go -C Manvi/manvi install ./cmd/manvi
     ```
<!-- END GENERATED: gitpulse-build-manvi-install -->

5. Configure MCP servers and agent plugins cleanly (preview before writing; preserve existing user-owned configs):
   - Register **either** the unified Waylode plugin (`plugins/waylode/` for Claude Code, Codex, Cursor, and Antigravity; for Antigravity, let the desktop app sync its plugin, which needs the configure-agents option on and Unix) **or** a direct `waylode` MCP registration (`waylode-mcp`), **never both** — the plugin already registers the `waylode` server (repo insights, worktree coordination, A2A messaging, collision radar, task board, and in-process `devmap_*`). Only Claude Code runs the `PreToolUse` guards.
   - Run `devmap integrate <host> --dry-run` (and `devcouncil integrate <host> --dry-run` if using the orchestrator MCP) for my active agent client(s) (`claude`, `codex`, `cursor`, `antigravity`), show me the planned file changes (noting any `not_ours` protected files), and apply only with my approval (`--apply`) so `devmap mcp` (code graph) and `devcouncil mcp` (orchestrator/leases) sit cleanly alongside `waylode-mcp`.

6. Verify end-to-end and report exact tool outputs:
   ```sh
   bun run mcp:doctor
   bun run check:schema-parity
   devmap doctor && devcouncil doctor && manvi doctor
   dcstore --version && dcverify --version && dcgrep --help >/dev/null
   ```
   - Ensure `mcp:doctor` reports matching digests for `waylode-mcp` and `waylode-hook`, and `check:schema-parity` agrees across vendored crates, `devmap`, `dcstore`, `waylode-mcp`, and `manvi`.
   - In the target repository, run `devmap paths --json` and `devmap status --json` (and `devmap build --manifest` if missing or stale).

Report what succeeded, what could not run, exact paths of installed binaries, and any MCP/plugin config changes made or awaiting approval.
````
