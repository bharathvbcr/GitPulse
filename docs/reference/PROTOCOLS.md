<!-- AUTO-GENERATED FILE. DO NOT EDIT DIRECTLY. -->
<!-- Sources: src-tauri/src/terminal/host/proto.rs, src-tauri/src/mcp/mod.rs, and versioned protocol constants across src-tauri/src/ and crates/ -->
<!-- Regenerate with: bun run docs:generate -->

# Wire Protocols and Schema Versions

Canonical reference for wire protocol versions and versioned schema constants parsed directly from Rust source.

## `waylode-ptyd` Terminal Host Protocol

Defined in `src-tauri/src/terminal/host/proto.rs`.

| Constant | Value | Source |
| --- | --- | --- |
| `PROTOCOL` | `6` | `src-tauri/src/terminal/host/proto.rs` |
| `COMPAT_PROTOCOLS` | `&[v4::PROTOCOL, 5]` | `src-tauri/src/terminal/host/legacy.rs` |
| `MAX_HEADER_BYTES` | `512 * 1024` | `src-tauri/src/terminal/host/proto.rs` |
| `MAX_PAYLOAD_BYTES` | `64 * 1024` | `src-tauri/src/terminal/host/proto.rs` |

## MCP Protocol (`waylode-mcp`)

Defined in `src-tauri/src/mcp/mod.rs`.

| Constant | Value |
| --- | --- |
| `PROTOCOL_VERSION` | `"2026-07-28"` |
| `LEGACY_VERSIONS` | `"2025-11-25"`, `"2024-11-05"` |

## Other Versioned Protocols and Schemas

Discovered **24** additional versioned protocol/wire/schema constants across `src-tauri/src/` and `crates/`.

| Source | Constant | Type | Value |
| --- | --- | --- | --- |
| `src-tauri/src/acp/protocol.rs` | `ACP_PROTOCOL_VERSION` | `u32` | `1` |
| `src-tauri/src/alerts/bridge.rs` | `PROTOCOL_VERSION` | `u64` | `1` |
| `src-tauri/src/campaigns/replay_bundle.rs` | `REPLAY_BUNDLE_VERSION` | `&str` | `"waylode-replay-bundle/v1"` |
| `src-tauri/src/daemon/protocol.rs` | `PROTOCOL_VERSION` | `&str` | `"waylode-daemon/v1"` |
| `src-tauri/src/desktop/awake/model.rs` | `SESSION_SCHEMA_VERSION` | `u32` | `1` |
| `src-tauri/src/engine/agent_bus/split_groups.rs` | `SPLIT_GROUPS_VERSION` | `u32` | `1` |
| `src-tauri/src/engine/handoff.rs` | `ENVELOPE_VERSION` | `u32` | `1` |
| `src-tauri/src/harness/protocol.rs` | `PROTOCOL_VERSION` | `i64` | `1` |
| `src-tauri/src/insights/claims.rs` | `FILE_CLAIM_SCHEMA_VERSION` | `u32` | `1` |
| `src-tauri/src/lappi/client.rs` | `SCHEMA_VERSION` | `u64` | `1` |
| `src-tauri/src/lappi/record.rs` | `RECORD_VERSION` | `u64` | `1` |
| `src-tauri/src/ledger/attribution.rs` | `COMMAND_META_VERSION` | `i64` | `2` |
| `src-tauri/src/ledger/mod.rs` | `SCHEMA_VERSION` | `i64` | `1` |
| `src-tauri/src/ledger/mod.rs` | `WRITER_VERSION` | `i64` | `2` |
| `src-tauri/src/mods/schema.rs` | `MOD_SCHEMA_ID` | `&str` | `"waylode-mod/1"` |
| `src-tauri/src/remote/config.rs` | `REMOTE_CONFIG_SCHEMA_VERSION` | `u32` | `1` |
| `src-tauri/src/runner/bundle.rs` | `FORMAT_VERSION` | `u32` | `1` |
| `src-tauri/src/runner/cloud.rs` | `CONTRACT_VERSION` | `u64` | `1` |
| `src-tauri/src/runner/registry.rs` | `VERSION` | `u32` | `1` |
| `src-tauri/src/runner/wire.rs` | `WIRE_VERSION` | `u32` | `1` |
| `src-tauri/src/sysload/relief_status.rs` | `VERSION` | `u32` | `1` |
| `src-tauri/src/sysload/snapshot.rs` | `VERSION` | `u32` | `2` |
| `src-tauri/src/terminal/host/compat_v4.rs` | `PROTOCOL` | `u32` | `4` |
| `src-tauri/src/tool_config.rs` | `CONFIG_VERSION` | `u32` | `1` |
