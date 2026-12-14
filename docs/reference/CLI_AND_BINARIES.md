<!-- AUTO-GENERATED FILE. DO NOT EDIT DIRECTLY. -->
<!-- Sources: Cargo.toml manifests, crates/waylode-worktree/src/main.rs, src-tauri/src/hooks/mod.rs, src-tauri/src/bin/waylode-hook.rs, crates/waylode-gate-proxy/src/main.rs -->
<!-- Regenerate with: bun run docs:generate -->

# CLI and Binaries Reference

Canonical reference for workspace executables, library crates, `waylode-worktree` subcommands, `waylode-hook` subcommands, and `waylode-gate-proxy`.

## Workspace Binaries

| Binary | Package | Source | Required Features | Manifest |
| --- | --- | --- | --- | --- |
| `waylode` | `waylode` | `src-tauri/src/main.rs` | `gui` | `src-tauri/Cargo.toml` |
| `waylode-gate-proxy` | `waylode-gate-proxy` | `crates/waylode-gate-proxy/src/main.rs` | none (headless-capable) | `crates/waylode-gate-proxy/Cargo.toml` |
| `waylode-hook` | `waylode` | `src-tauri/src/bin/waylode-hook.rs` | none (headless-capable) | `src-tauri/Cargo.toml` |
| `waylode-mcp` | `waylode` | `src-tauri/src/bin/waylode-mcp.rs` | none (headless-capable) | `src-tauri/Cargo.toml` |
| `waylode-ptyd` | `waylode` | `src-tauri/src/bin/waylode-ptyd.rs` | none (headless-capable) | `src-tauri/Cargo.toml` |
| `waylode-rustc` | `waylode-worktree` | `crates/waylode-worktree/src/bin/waylode-rustc.rs` | none (headless-capable) | `crates/waylode-worktree/Cargo.toml` |
| `waylode-worktree` | `waylode-worktree` | `crates/waylode-worktree/src/main.rs` | none (headless-capable) | `crates/waylode-worktree/Cargo.toml` |
| `wayloded` | `waylode` | `src-tauri/src/bin/wayloded.rs` | none (headless-capable) | `src-tauri/Cargo.toml` |

## Workspace Library Crates

| Crate | Manifest | Description |
| --- | --- | --- |
| `waylode-gate-proxy` | `crates/waylode-gate-proxy/Cargo.toml` | Fail-closed verdict relay for remote agent hosts: accepts the Mac's signed gate verdict or denies |
| `waylode-protocol` | `src-tauri/crates/waylode-protocol/Cargo.toml` | Mobile-safe shared protocol, Noise IK E2EE tunnel, P-256 approval verification, and canonicalization crate for GitPulse |
| `waylode-vt` | `src-tauri/crates/waylode-vt/Cargo.toml` | Terminal state core for Waylode: an alacritty_terminal engine behind a Handler wrapper that fixes soft-wrap, ED 2 and SGR 21 behaviour |
| `waylode-worktree` | `crates/waylode-worktree/Cargo.toml` | Standalone worktree & branch orchestrator and DevMap delta overlay compiler for parallel agentic lanes |

## `waylode-worktree` CLI

Parsed from `crates/waylode-worktree/src/main.rs` (**21** `Subcommand` variants).

### Subcommand Dispatch Table (21 variants)

| Subcommand | Rust Variant | Description |
| --- | --- | --- |
| `create` | `Create` | Create a worktree (full, --zero-copy, or DevMap-expanded --sparse) |
| `switch` | `Switch` | Locate an existing branch worktree (or create with --create) |
| `isolate` | `Isolate` | Provision CoW caches and DevMap state into an existing worktree |
| `compile-overlay` | `CompileOverlay` | Compile dirty files into overlay.json + CAS ASTs + RoaringBitmap CSR nodes |
| `expand-cone` | `ExpandCone` | Expand scope paths via DevMap file-dependency graph into --cone dirs |
| `status` | `Status` | Inspect worktrees, zero-copy vs local DevMap state, overlays & agent lanes |
| `claim` | `Claim` | Register or update an agent lane's file & symbol intent claims |
| `release` | `Release` | Release a finished agent lane's claim record |
| `msg-send` | `MsgSend` | Post a bounded message to <git-common-dir>/gitpulse/lanes/messages.json |
| `msg-inbox` | `MsgInbox` | Read direct + broadcast coordination messages from the lane bus |
| `radar` | `Radar` | Run 3-layer collision radar (claims + 1-hop CSR semantic + ODB merge-tree) |
| `verify` | `Verify` | Run the 6-point branch integration verification algorithm |
| `merge` | `Merge` | Execute ODB-quarantined worktree merge & teardown pipeline |
| `prune` | `Prune` | Prune clean, 6-point-integrated worktrees with process reaping |
| `build` | `Build` | Run cargo in a worktree with zero-copy waylode-rustc build caching |
| `cache-stats` | `CacheStats` | Inspect or prune <git-common-dir>/gitpulse/build-cache |
| `campaign` | `Campaign` | Enforce formal multi-lane leases, SHA-256 BULLETIN & sole-integrator commits |
| `land-batch` | `LandBatch` | Batch-land multiple branches onto a target branch via LandQueueRegistry |
| `proposals` | `Proposals` | List or sweep persisted ODB conflict proposals (refs/gitpulse/proposals/) |
| `checkpoint-restore` | `CheckpointRestore` | Restore a worktree's tracked tree to a refs/gitpulse/turns/ checkpoint |
| `ref-inventory` | `RefInventory` | Read-only inventory of non-standard ref namespaces (refs/backup, refs/gitpulse, etc.) |

## `waylode-hook` CLI

Parsed from `src-tauri/src/hooks/mod.rs` (**10** hook subcommands) and `src-tauri/src/bin/waylode-hook.rs`.

### Hook Subcommands

| Subcommand | Injected on Launched Sessions | Summary |
| --- | --- | --- |
| `collision-guard` | yes (`INJECTED_SUBCOMMANDS`) | PreToolUse: warn or block an edit another worktree or session holds |
| `command-gate` | yes (`INJECTED_SUBCOMMANDS`) | PreToolUse: judge a shell command against the command policy |
| `session-brief` | no | SessionStart: brief the agent on live worktrees, sessions and tasks |
| `notify` | no | Notification: forward an agent notification to the app (takes the matcher name) |
| `deliver` | no | Stop (asyncRewake): wake the agent with a message waiting for it (exit 2) |
| `peer-inbox` | no | Hand the agent the messages its peer sessions left for it |
| `stop-or-notify` | no | Stop: deliver a waiting message, else notify |
| `permission-bridge` | no (unregistered — see note below) | PermissionRequest: route the prompt to the app's permission queue |
| `worktree-create` | no | WorktreeCreate: make the worktree and print its path (exit 75: use plain git) |
| `worktree-remove` | no | WorktreeRemove: remove the worktree |

> **Why `permission-bridge` is unregistered:** Although `waylode-hook permission-bridge` is compiled into the binary as the sole subcommand allowed to emit a `PermissionRequest` `allow` verdict, it is intentionally **not** registered in `plugins/waylode/hooks/hooks.json` or injected by `src-tauri/src/workbench/claude_hook.rs` until the local `approval-broker.sock` authenticates itself to callers (preventing a local process from pre-binding the socket path and forging `AllowOnce` verdicts).

### Unix Lease Wrapper Mode

- `waylode-hook lease -- <program> [args]: run a build once a build slot is free` (Unix-only; dispatched before hook deadlines and signal guards).

### `waylode-hook term` Subcommands (8 verbs)

| Verb | Description |
| --- | --- |
| `spawn` | Spawn a scoped child PTY (`shell`, `claude`, `agy`, `codex`, `manvi`, `grok`) |
| `exec` | Run a gated shell command and wait for OSC 133 completion/exit output |
| `open-file` | Open a repository file in a right-hand terminal split pane |
| `list` | List child sessions (add `--include-repo-shells` when enabled in Settings) |
| `wait` | Wait on a child session (`OSC 133`, `OSC 7501`, pattern, or loopback port) |
| `read` | Read secret-scrubbed `vt100` screen lines or last OSC 133 block |
| `send` | Send policy-gated plain-text input to a child session |
| `close` | Terminate and close a child session spawned by this caller |

## `waylode-gate-proxy` CLI

Parsed from `crates/waylode-gate-proxy/src/main.rs` (fail-closed stdin/stdout Ed25519 verdict verifier; no sockets, no TLS).

- **Flags / Environment:** `--mac-pubkey <64 hex>` (or `WAYLODE_GATE_MAC_PUBKEY`), optional `--deadline-secs <n>` (default `30`, clamped to `600`).
- **Exit Codes:** `0` = no decision, `2` = deny (including any verification or configuration failure), `3` = ask. There is no exit code for allow.
