// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Causal tracing: what an agent's step ran on, what caused it, and why it failed.
//!
//! - [`digest`]: keyed digests of inputs. No prompt, memory file or tool schema is ever stored by
//!   this module, only a digest that says whether two steps ran on the same one.
//! - [`inputs`]: the kinds of input a step has, and the set of digests recorded for it.
//! - [`links`]: the `caused_by` member of a ledger event's `detail_json`.
//!
//! Three rules hold everywhere here:
//!
//! 1. **An input that was not seen is named as missing.** It is never left out, and never read as
//!    unchanged.
//! 2. **A link is provenance, not authority.** Knowing an id grants nothing. Links are built by
//!    Waylode's own code, never copied from an object an agent supplied.
//! 3. **A trace narrows, it does not prove.** What the analyzer finds by reading is a suspect. Only
//!    recorded replays that change one input support or refute it.

pub mod digest;
pub mod inputs;
pub mod links;
