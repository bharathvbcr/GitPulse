# Research: 004 - Remote Agents From The Dock & Session Posture

## Verified in source (2026-11-28)

- **Agent kind:** `launcher_kind` keys on the program file stem (`src-tauri/src/terminal/mod.rs:2012`).
- **Hook fails open:** `waylode-hook` exits 0 with "no decision" on every failure (`src-tauri/src/bin/waylode-hook.rs`). With Manvi absent, a command "ran UNGATED" (`src-tauri/src/hooks/mod.rs:2536`).
- **agy has no gate:** no PreToolUse hook is registered (`src-tauri/src/workbench/agy_plugin.rs:36`). Antigravity ≤ 2.32.1 denies every non-`allow` answer.
- **Trust identity:** repository trust binds path + inode + birth time and fails closed without birth time (`src-tauri/src/repository_trust.rs:258`).
- **OSC 52:** parsed without regard to the session's origin (`src/lib/terminal/copyActions.ts` `parseOsc52`).
- **Mavi SSH bypass:** readiness requires only the acknowledgement (`src/lib/components/mavi/MaviNewThread.svelte:338`).
- **Unrestricted `send`:** `send` to a child whose launcher is not `shell` is ungated by design (`src-tauri/src/terminal/orchestrate.rs:5297`).
- **ssh is outside signal_guard:** `ssh` to another host is a stated, silent limit of `signal_guard` (`src-tauri/src/hooks/signal_guard.rs:166-171`).
- **Ledger versioning:** the session ledger refuses unknown versions per row (`src-tauri/src/terminal/session_ledger.rs:190`, `LEDGER_SCHEMA_VERSION = 1`).
- **Train `start_tick`:** on `train/2026-11-28-primary`, it has no caller (`runner/service.rs:2874`, re-export at `runner/mod.rs:30` only).
- **Train registry:** it rejects the whole file on an unknown version or launcher (`runner/registry.rs:271-275, 360`).
- **Train gate posture:** `RemotePosture::from_verified_manvi_hooks(bool)` takes a bare boolean (`runner/transport/mod.rs`).
- **Tauri is unconditional:** `tauri` is a non-optional dependency (`src-tauri/Cargo.toml:80`). The release workflow has `ubuntu-22.04` deb/AppImage legs.

## Reported by audit lanes (file:line in the lane reports, not re-verified)

- Batch ssh calls lack keepalive; `ControlPersist=120`.
- tmux "error connecting to" is read as no sessions.
- Quoting is ASCII-only.
- A started runner session is never a dock tab.
- The cloud cap is not real.
- `native-tls` blocks a musl build.
- About 35–45 files reference `tauri::`.
- Manvi ships static musl Linux builds.

## External documentation (fetched 2026-11-28, not exercised)

- **Claude Desktop SSH:**
  - installs a helper under remote `~/.claude/remote/`;
  - shows the host-key fingerprint;
  - auto-reconnects only with non-interactive login;
  - resolves hooks, MCP and skills from the remote `~/.claude`.
  - https://code.claude.com/docs/en/desktop.md
- **Claude inside tmux:** needs `allow-passthrough`, `focus-events` and `extended-keys` (https://code.claude.com/docs/en/terminal-config.md).
- **Antigravity:**
  - resume with `agy --conversation <id>`;
  - `agy --remote-control` and `agy --remote-agent` exist;
  - hooks live in `~/.gemini/config/hooks.json`.
  - https://antigravity.google/docs/cli/headless/ and https://antigravity.google/docs/ssh/

## Unverified

- Whether `SendEnv=-*` clears values set in the user's config, on a live host.
- The provider hook timeout under tmux.
- Remote birth-time support on target filesystems.
- musl builds of devmap and tree-sitter.
- agy under tmux on a headless host.
- The Claude managed-settings keys that `Enforced` depends on.
