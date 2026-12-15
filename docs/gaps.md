<!-- generated:gaps:start -->
<!-- Generated from docs/gaps.json. Do not edit by hand; run `bun run check:docs-drift -- --write`. -->

# Known Gaps & Verification Ledger

Canonical structured inventory of public Waylode Primary gaps, generated deterministically from [`docs/gaps.json`](gaps.json).
Tracked entries: **6** (6 open/in-progress).

| ID | Status | Owning loop | Summary | Evidence |
| --- | --- | --- | --- | --- |
| `GAP-001` | `open` | `platform-windows-linux` | Windows and Linux release installers are CI-built and covered by automated suites, but manual release qualification on physical hosts remains macOS-only. | `docs/FEATURES.md:8`, `docs/FEATURES.md:204-206` |
| `GAP-002` | `open` | `terminal-host` | Non-Unix platforms (Windows) still run the in-process PTY engine in TerminalSessions rather than a persistent detached ConPTY host daemon. | `docs/TERMINAL_HOST.md:32-33`, `src-tauri/src/terminal/host/proto.rs:26-28` |
| `GAP-003` | `open` | `mavi-agent-runtime` | Mavi SSH threads terminate when the SSH connection drops (resume continues from the remote transcript) and Codex app-server streaming is not yet wired. | `docs/MAVI.md:280-282`, `docs/MAVI.md:289-292` |
| `GAP-004` | `open` | `worktree-merge-train` | Conflict proposals under refs/gitpulse/proposals/ can be listed, loaded, and swept, but no shipped workflow creates conflict proposals automatically yet. | `docs/FEATURES.md:133`, `src/lib/components/WorktreesPanel.svelte:896-901` |
| `GAP-005` | `open` | `notifications-platform` | Desktop notifications and the Unix agent-notify socket bridge are implemented on macOS only; Windows and Linux report unsupported. | `wiki/MCP and Agents.md:95-97`, `docs/FEATURES.md:223` |
| `GAP-006` | `open` | `turn-checkpoints` | Turn checkpoints have an in-app list and diff viewer plus MCP read/restore plumbing, but capture remains opt-in via tools.json without a UI restore button. | `docs/FEATURES.md:64`, `src/lib/components/TurnCheckpointsPanel.svelte:19-24` |

<!-- generated:gaps:end -->
