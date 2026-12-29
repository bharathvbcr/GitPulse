// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

/**
 * Stands in for Node's `node:diagnostics_channel` in the page. `@xterm/addon-ligatures`
 * bundles `lru-cache`, which opens two channels as the module loads. Vite puts an empty
 * module there, so the call throws and takes the importer down with it. Nobody can
 * subscribe here, and with no subscribers `lru-cache` never publishes.
 */
export const channel = (_name: string) => ({ hasSubscribers: false, publish: () => {} });
export const tracingChannel = (_name: string) => ({ hasSubscribers: false });
