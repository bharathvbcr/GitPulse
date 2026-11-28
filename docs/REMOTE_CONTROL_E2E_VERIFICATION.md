# Remote Control & Empirical Host Verification

This document records:
1. Control-plane protocol, Noise `IK` transport, approval-broker, and Direct-SSH / local-host verification notes (`wayloded`, `waylode-protocol`, `HostNoiseManager`, `RevocationCache`, `ApprovalBroker`, and `SteeringIngressGate`). Hosted relay integration lives outside the public Primary repository and is skipped unless a relay checkout is explicitly provided locally.
2. Read-only, non-destructive empirical host probes conducted on a macOS workstation for `codex`, `claude` CLI + Claude Desktop (`claude-desktop`), and `agy` CLI + Antigravity Desktop (`Antigravity.app`).

---

## 1. Local Control Plane, Direct-SSH & E2EE Protocol Verification

### Scope & Hermeticity
- **Local / Direct-SSH surface**: `wayloded`, `waylode-ptyd`, `waylode-protocol`, `HostNoiseManager`, `RevocationCache`, `ApprovalBroker`, and `SteeringIngressGate` are verified locally over loopback / hermetic test harnesses without requiring any hosted relay service.
- **External relay integration (`src-tauri/tests/remote_relay_e2e.rs`)**: Skips cleanly when the `go` toolchain or an external relay source checkout is absent. On environments with an external relay checkout configured, the test uses isolated temporary `HOME`, trust store, and `GIT_CONFIG_GLOBAL` (`mod common;`) while preserving `GOPATH`/`GOMODCACHE`/`GOCACHE`.
- **Protocol & security invariants verified locally**:
  - Noise `IK` (`Noise_IK_25519_ChaChaPoly_SHA256`) handshake and `OuterFrame` encryption/decryption (`NoiseHandshake::new_initiator` <-> `HostNoiseManager::accept_mobile`), pinning peer static X25519 keys against verified `DeviceCertificate` v2 records and `RevocationCache`.
  - P-256 `SignedApprovalDecision` (`allow_once`) verification via `ApprovalBroker::resolve_signed` and `SignedSteeringConfirm` verification via `SteeringIngressGate::verify_strict`, with replay rejection (`BrokerError::NonceReplayed`, `ProtocolError::ReplayDetected`).
  - Revocation enforcement (`HostNoiseManager::evict_revoked` and `ApprovalBroker::resolve_signed` returning `Err(BrokerError::DeviceRevoked(_))`).
- **Hermetic test contract check (`cargo test --manifest-path src-tauri/Cargo.toml --test hermetic_contract`)**:
  - `src-tauri/tests/remote_relay_e2e.rs` introduced **0** violations across hermetic, env-isolation, wall-clock scaling, and sleep-scanner checks.

---

## 2. Empirical Host Behavior Probes (Read-Only, Non-Destructive)

All probes below were executed read-only on this macOS arm64 workstation (Go `1.27.4`, Rust `1.100.0`) without modifying `~/.codex`, `~/.claude`, `~/.gemini`, or any installed desktop application settings.

### 2.1 `codex` CLI (`codex app-server` & TUI hooks)

- **Observed installation state**:
  - `which codex`: not found in default `PATH`.
  - `~/.local/bin/codex`: **broken symlink** targeting `~/.codex/packages/standalone/current/bin/codex`.
  - `~/.codex/packages/`: does not exist; no `/opt/homebrew/Cellar/codex` or `/Applications/Codex.app` installed.
  - Historical `~/.codex/` directory exists with `config.toml` (`project_doc_max_bytes = 65536`), `AGENTS.md -> ~/.claude/CLAUDE.md`, `skills/`, and SQLite state files (`state_5.sqlite`, `logs_2.sqlite`, `goals_1.sqlite`, `memories_1.sqlite`, `queue_1.sqlite`).
- **What is verified**:
  - No runnable `codex` binary is currently present on this host.
  - Waylode's `src-tauri/src/remote/codex_app_server.rs` protocol adapter (`item/commandExecution/requestApproval`, `item/fileChange/requestApproval`, policy-override refusal) is verified only against Rust unit tests with mock stdio streams.
- **What remains unverified empirically**:
  - Live `codex --version`, `codex app-server --help`, `codex app-server generate-json-schema`, and whether Codex TUI supports a native `PermissionRequest` hook schema cannot be empirically verified until a live `codex` binary is reinstalled.

### 2.2 `claude` CLI & Claude Desktop (`claude-desktop`)

- **Observed versions**:
  - `claude` CLI: **`2.1.331 (Claude Code)`** (versions `2.1.314`, `2.1.325`, `2.1.327`, `2.1.328`, `2.1.329`, `2.1.330`, `2.1.331` in `~/.local/share/claude/versions/`).
  - Claude Desktop: `/Applications/Claude.app` (`com.anthropic.claudefordesktop`), **`6.6395.1`**.
  - Claude Desktop's bundled Claude Code binary: `~/Library/Application Support/Claude/claude-code/2.1.326/c4434d650cb3/claude.app/Contents/MacOS/claude` — reports **`2.1.326 (Claude Code)`**.
- **Observed CLI capabilities (`claude 2.1.331 --help` & binary inspection)**:
  - Supports `--settings`, `--setting-sources`, `--plugin-dir`, `--plugin-url`, `--include-hook-events`, `--permission-mode`, `--permission-prompts`, `--permission-prompt-tool`, and `--remote-control`.
  - Both CLI `2.1.331` and Desktop-bundled `2.1.326` binaries contain hook event symbols: `PermissionRequest`, `PreToolUse`, `PostToolUse`, `Stop`, `UserPromptSubmit`, `Notification`.
  - Existing `~/.claude/settings.json` has `hooks` keys: `['Notification', 'PostToolUse', 'PostToolUseFailure', 'PreToolUse', 'SessionEnd', 'SessionStart', 'Stop', 'UserPromptSubmit']` (`PermissionRequest` is not currently configured in the user's live settings file, and was not mutated).
- **Key empirical finding on Claude Desktop (`6.6395.1`)**:
  - Inspecting live Claude Desktop child processes (`ps -ww` on active `entrypoint: "claude-desktop"` PIDs) confirms Claude Desktop launches its bundled `2.1.326` `claude` binary with:
    - `--output-format stream-json --input-format stream-json`
    - **`--setting-sources=user,project,local`** (proving Claude Desktop loads `~/.claude/settings.json` alongside project and local settings, merged with its inline `--settings` JSON for `deniedMcpServers` and `sandbox`)
    - **`--permission-prompt-tool=stdio`** (in those active sessions paired with `--permission-mode=bypassPermissions`).
- **Verified vs. still requiring interactive desktop UI test**:
  - **Verified (read-only)**: Claude Desktop runs a standard Claude Code `2.1.326` binary containing `PermissionRequest` and explicitly passes `--setting-sources=user,project,local`, so user-level hooks in `~/.claude/settings.json` are in scope.
  - **Still requires an interactive Desktop UI click test**: Whether Claude Desktop in interactive (non-bypass) mode invokes a `~/.claude/settings.json` `PermissionRequest` hook *before* its `--permission-prompt-tool=stdio` Electron dialog and cleanly honors hook stdout allow/deny decisions without UI race/freeze. Until tested interactively, Claude Desktop sessions should be verified with a live non-bypass UI prompt before promoting beyond conservative fallback.

### 2.3 `agy` CLI & Antigravity Desktop (`Antigravity.app`)

- **Observed versions**:
  - `agy` CLI: `~/.local/bin/agy`, version **`1.5.15`**.
  - Antigravity Desktop: `/Applications/Antigravity.app` (`com.google.antigravity`), version **`2.34.0`** (newer than the `2.32.1` reference in earlier design notes).
  - Antigravity IDE: `/Applications/Antigravity IDE.app` (`com.google.antigravity-ide`), version **`2.7.0`**.
- **Observed CLI flags & subcommands (`agy 1.5.15 --help`, `agy plugin --help`)**:
  - **Per-invocation `--settings` EXISTS**:
    `--settings`: `"Settings for this session only, never saved: a JSON object of settings.json keys, inline or as a file path"`.
  - **Per-invocation `--plugin-dir` DOES NOT EXIST**: `agy --help` has no `--plugin-dir` or `--plugin-url` flag. Plugins are managed persistently via `agy plugin {list, import, install, uninstall, enable, disable, validate, link}`.
  - Other notable flags/subcommands: `--dangerously-skip-permissions`, `--mode (accept-edits, auto, plan)`, `--sandbox`, `--remote-control`, `agy remote-control {start, status, stop}`, `agy acp` (Agent Client Protocol stdio server).
  - `~/.gemini/antigravity-cli/settings.json` top-level keys: `['model', 'permissions', 'trustedWorkspaces']`.
- **Observed hook symbols in `agy 1.5.15`**:
  - Binary string inspection shows `PreToolUse`, `PostToolUse`, `Stop`.
  - **No `PermissionRequest` hook symbol** was found in `agy 1.5.15`.
- **Architectural conclusion**:
  - Even with `Antigravity.app 2.34.0` (above `2.32.1`) and `agy 1.5.15`, `agy` still does **not** expose a `PermissionRequest` hook or a per-invocation `--plugin-dir` flag (only `--settings` and persistent `agy plugin install/enable`).
  - This empirically confirms Waylode's conservative capability modeling for Antigravity: `ApprovalChannel::NativeOnly` (`ungated: true`, `supports_remote_approval: false`), persistent plugin management via `agy plugin`, and honest `"Queued (next turn)"` steering semantics for idle sessions.
