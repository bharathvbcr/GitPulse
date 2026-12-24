// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

/** The app's terminal worker with the app's module, which breaks or loses its drawing when a check says so. */
import "./softwareContexts";
import "./losingWasm";
import "./losingContexts";
import "../src/lib/terminal/rust/worker";
