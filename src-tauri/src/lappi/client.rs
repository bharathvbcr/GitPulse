// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Lappi Unix-socket transport and reply parser, delegated directly to the
//! canonical vendored [`dc_lappi`] crate (`DevCouncil/rust/dc-lappi`).

pub use dc_lappi::client::{
    ask, ask_for_slots, parse_reply, parse_reply_for_slots, socket_path, NotAskedReason, Outcome,
    UnavailableReason, MAX_PAYLOAD_BYTES, SCHEMA_VERSION, SOCKET_ENV, SOCKET_RELATIVE_TO_HOME,
};
