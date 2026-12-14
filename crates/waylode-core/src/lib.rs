//! `waylode-core` — pure-Rust headless Git engine, collision radar, MCP, hook,
//! ledger, worktree, and workspace library.
//!
//! Contains zero Tauri, GTK, WebKit, `wry`, `tao`, `muda`, or `rfd`
//! dependencies. Desktop-only capabilities integrate through explicit traits
//! and hook callbacks registered by `src-tauri` at startup.

#[cfg(test)]
mod adv_b2073_tests;
#[cfg(all(test, unix))]
mod adv_w3gb2_tests;
pub mod acp;
#[cfg(all(test, target_os = "macos"))]
mod adv_w3l2_tests;
#[cfg(all(test, target_os = "macos"))]
mod adv_w4b_tests;
pub mod agent_connect;
pub mod agent_env;
pub mod agent_mailbox;
pub mod ai;
pub mod alerts;
pub mod analyzer;
pub mod browser;
pub mod campaigns;
pub mod ci_local;
pub mod codeintel;
pub mod coverage_toolchain;
pub mod daemon;
pub mod daemon_lock;
pub mod deadline;
pub mod desktop;
pub mod devmap;
pub mod diff;
pub mod docs;
pub mod engine;
pub mod env_compat;
pub mod firebase;
pub mod fs_entry;
pub mod github;
pub mod grants;
pub mod graph;
pub mod harness;
pub mod hooks;
pub mod host_mode;
pub mod idle_trim;
pub mod ingest;
pub mod insights;
pub mod ipc_error;
pub mod isolation;
pub mod lappi;
pub mod leak_scan;
pub mod ledger;
pub mod limits;
pub mod listeners;
#[cfg(unix)]
pub mod local_socket;
pub mod logging;
pub mod lru_map;
pub mod markdown;
pub mod mcp;
pub mod ndjson;
pub mod ops;
pub mod output;
pub mod pools;
#[cfg(all(test, unix))]
mod private_group_live_tests;
pub mod procguard;
pub mod remote;
pub mod repository_trust;
pub mod rt;
pub mod runner;
pub mod secitem;
pub mod secrets;
pub mod singleflight;
pub mod stack;
pub mod storage;
pub mod supervisor;
pub mod syntax;
pub mod sysload;
pub mod task_source;
pub mod tasks;
pub mod teardown;
pub mod terminal;
#[cfg(test)]
pub mod test_support;
pub mod tool_capability;
pub mod tool_config;
pub mod tool_install;
#[cfg(any(test, feature = "trust-cli"))]
pub mod trust_cli;
pub mod updates;
pub mod watcher;
pub mod win_private;
pub mod workbench;
pub mod workspace;
pub mod workspace_registry;
