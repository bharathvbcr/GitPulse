//! Headless Git, worktree, DevMap, and code-intelligence core library for Waylode.
//!
//! This crate intentionally has zero dependency on Tauri, GTK3, WebKit2GTK,
//! markdown/syntax highlighters, PTYs, or remote relay crates. Desktop-only
//! integrations (`desktop`, `watcher`, `workbench`, `terminal`, `ledger`,
//! `harness`, `insights`, etc.) plug in at runtime via [`host`].

#![allow(dead_code)]

pub mod agent_mailbox;
pub mod analyzer;
pub mod codeintel;
pub mod deadline;
pub mod devmap;
pub mod diff;
pub mod engine;
pub mod env_compat;
pub mod fs_entry;
pub mod graph;
pub mod harness;
pub mod host;
pub mod idle_trim;
pub mod ids;
pub mod ipc_error;
pub mod limits;
pub mod logging;
pub mod lru_map;
pub mod ops;
pub mod output;
pub mod paths;
pub mod pools;
pub mod process_birth;
pub mod procguard;
pub mod redact;
pub mod repo_tuning_index;
pub mod repository_trust;
pub mod singleflight;
pub mod supervisor;
pub mod sysload;
pub mod win_private;

// Internal bridge modules delegating upward calls to `host` hooks.
#[doc(hidden)]
pub mod ci_local;
#[doc(hidden)]
pub mod desktop;
#[doc(hidden)]
pub mod insights;
#[doc(hidden)]
pub mod leak_scan;
#[doc(hidden)]
pub mod ledger;
pub mod stack;
#[doc(hidden)]
pub mod storage;
#[doc(hidden)]
pub mod terminal;
#[doc(hidden)]
pub mod tool_capability;
#[doc(hidden)]
pub mod tool_config;
#[doc(hidden)]
pub mod tool_install;
#[doc(hidden)]
pub mod updates;
#[doc(hidden)]
pub mod watcher;
#[doc(hidden)]
pub mod workbench;
#[doc(hidden)]
pub mod workspace_registry;

#[cfg(any(test, feature = "test-support"))]
pub mod test_support;
