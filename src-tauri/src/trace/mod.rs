// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Causal tracing: what an agent's step ran on, what caused it, and why it failed.
//!
//! - [`digest`]: keyed digests of inputs. No prompt, memory file or tool schema is ever stored by
//!   this module, only a digest that says whether two steps ran on the same one.
//! - [`inputs`]: the kinds of input a step has, the set of digests recorded for it, and what kind
//!   of record showed each.
//! - [`links`]: the `caused_by` member of a ledger event's `detail_json`.
//! - [`collect`]: reads the steps behind a failure from the ledger and the campaign records.
//! - [`analyze`]: ranks what may have made a step fail. Pure.
//! - [`trials`]: recorded replays, and when they support or refute a suspect.
//! - [`report`]: the two together, as the answer a caller gets.
//! - [`agent_rows`]: the ledger rows of messages and handoffs between agents.
//!
//! Three rules hold everywhere here:
//!
//! 1. **An input that was not seen is named as missing.** It is never left out, and never read as
//!    unchanged.
//! 2. **A link is provenance, not authority.** Knowing an id grants nothing. Links are built by
//!    Waylode's own code, never copied from an object an agent supplied.
//! 3. **A trace narrows, it does not prove.** What the analyzer finds by reading is a suspect. Only
//!    recorded replays that change one input support or refute it.

pub mod agent_rows;
pub mod analyze;
pub mod collect;
pub mod digest;
pub mod inputs;
pub mod links;
pub mod report;
pub mod trials;

#[cfg(test)]
mod story_tests;
