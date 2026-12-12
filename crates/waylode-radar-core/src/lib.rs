//! Standalone, desktop-free Waylode radar core.
//!
//! Owns the headless collision radar, MCP server protocol (`mcp`), hook engine
//! (`hooks`), repository trust (`repository_trust`), ledger (`ledger`), process
//! guard (`procguard`), and git engine (`engine`) required by `waylode-mcp` and
//! `waylode-hook`.
//!
//! Desktop-only crates (`tauri`, `tao`, `wry`, `gtk`, `rfd`, `syntect`,
//! `markdev-*`, `portable-pty`, `vt100`, `tree-sitter`, `notify`, `objc2-*`)
//! are intentionally excluded so standalone CLI binaries build and test
//! cleanly on headless Linux, macOS, and Windows hosts.

#![allow(dead_code, unused_imports)]

#[path = "../../../src-tauri/src/agent_env.rs"]
pub mod agent_env;
#[path = "../../../src-tauri/src/agent_mailbox.rs"]
pub mod agent_mailbox;
#[path = "../../../src-tauri/src/ai/mod.rs"]
pub mod ai;
#[path = "../../../src-tauri/src/alerts/mod.rs"]
pub mod alerts;
pub mod analyzer;
#[path = "../../../src-tauri/src/browser/mod.rs"]
pub mod browser;
#[path = "../../../src-tauri/src/ci_local.rs"]
pub mod ci_local;
#[path = "../../../src-tauri/src/codeintel/mod.rs"]
pub mod codeintel;
#[path = "../../../src-tauri/src/daemon_lock.rs"]
pub mod daemon_lock;
#[path = "../../../src-tauri/src/deadline.rs"]
pub mod deadline;
#[path = "../../../src-tauri/src/desktop_headless.rs"]
pub mod desktop;
#[path = "../../../src-tauri/src/devmap/mod.rs"]
pub mod devmap;
#[path = "../../../src-tauri/src/diff/mod.rs"]
pub mod diff;
#[path = "../../../src-tauri/src/engine/mod.rs"]
pub mod engine;
#[path = "../../../src-tauri/src/env_compat.rs"]
pub mod env_compat;
pub mod events;
#[path = "../../../src-tauri/src/fs_entry.rs"]
pub mod fs_entry;
#[path = "../../../src-tauri/src/github/mod.rs"]
pub mod github;
#[path = "../../../src-tauri/src/grants/mod.rs"]
pub mod grants;
#[path = "../../../src-tauri/src/graph/mod.rs"]
pub mod graph;
#[path = "../../../src-tauri/src/harness/mod.rs"]
pub mod harness;
#[path = "../../../src-tauri/src/hooks/mod.rs"]
pub mod hooks;
pub mod idle_trim;
pub mod ingest;
#[path = "../../../src-tauri/src/insights/mod.rs"]
pub mod insights;
#[path = "../../../src-tauri/src/ipc_error.rs"]
pub mod ipc_error;
#[path = "../../../src-tauri/src/isolation/mod.rs"]
pub mod isolation;
#[path = "../../../src-tauri/src/lappi/mod.rs"]
pub mod lappi;
#[path = "../../../src-tauri/src/leak_scan/mod.rs"]
pub mod leak_scan;
#[path = "../../../src-tauri/src/ledger/mod.rs"]
pub mod ledger;
#[path = "../../../src-tauri/src/limits.rs"]
pub mod limits;
#[path = "../../../src-tauri/src/listeners.rs"]
pub mod listeners;
#[cfg(unix)]
#[path = "../../../src-tauri/src/local_socket.rs"]
pub mod local_socket;
#[path = "../../../src-tauri/src/logging.rs"]
pub mod logging;
#[path = "../../../src-tauri/src/lru_map.rs"]
pub mod lru_map;
#[path = "../../../src-tauri/src/mcp/mod.rs"]
pub mod mcp;
#[path = "../../../src-tauri/src/ndjson.rs"]
pub mod ndjson;
#[path = "../../../src-tauri/src/ops.rs"]
pub mod ops;
#[path = "../../../src-tauri/src/output.rs"]
pub mod output;
#[path = "../../../src-tauri/src/pools.rs"]
pub mod pools;
#[path = "../../../src-tauri/src/procguard/mod.rs"]
pub mod procguard;
#[path = "../../../src-tauri/src/remote/mod.rs"]
pub mod remote;
#[path = "../../../src-tauri/src/repository_trust.rs"]
pub mod repository_trust;
#[path = "../../../src-tauri/src/rt.rs"]
pub mod rt;
#[path = "../../../src-tauri/src/secitem.rs"]
pub mod secitem;
#[path = "../../../src-tauri/src/secrets/mod.rs"]
pub mod secrets;
#[path = "../../../src-tauri/src/singleflight.rs"]
pub mod singleflight;
#[path = "../../../src-tauri/src/stack/mod.rs"]
pub mod stack;
#[path = "../../../src-tauri/src/storage/mod.rs"]
pub mod storage;
#[path = "../../../src-tauri/src/supervisor.rs"]
pub mod supervisor;
#[path = "../../../src-tauri/src/sysload.rs"]
pub mod sysload;
#[path = "../../../src-tauri/src/tasks/mod.rs"]
pub mod tasks;
pub mod terminal;
#[cfg(test)]
#[path = "../../../src-tauri/src/test_support.rs"]
pub(crate) mod test_support;
#[path = "../../../src-tauri/src/tool_capability.rs"]
pub mod tool_capability;
#[path = "../../../src-tauri/src/tool_config.rs"]
pub mod tool_config;
#[path = "../../../src-tauri/src/tool_install/mod.rs"]
pub mod tool_install;
#[path = "../../../src-tauri/src/trust_cli.rs"]
pub mod trust_cli;
#[path = "../../../src-tauri/src/updates/mod.rs"]
pub mod updates;
#[path = "../../../src-tauri/src/watcher/mod.rs"]
pub mod watcher;
#[path = "../../../src-tauri/src/win_private.rs"]
pub mod win_private;
#[path = "../../../src-tauri/src/workbench.rs"]
pub mod workbench;
#[path = "../../../src-tauri/src/workspace_registry.rs"]
pub mod workspace_registry;

pub mod cli_hook;
pub mod cli_mcp;
