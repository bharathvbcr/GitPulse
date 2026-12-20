// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

/**
 * The startup-safe slice of the code-map seam: the shortest-unique-suffix
 * label algorithm, which repository tabs need on the first frame.
 *
 * It lives apart from `codeMap.ts` because a bundler places modules, not
 * bindings: any eager import of `codeMap.ts` pulls the whole canvas renderer,
 * payload layout and globe projection (about 90 KB) into the startup graph,
 * although only the code-graph views, which load lazily, draw with them.
 * `codeMap.ts` re-exports this file, so code-graph code keeps one import site.
 */

export * from "../../../src-tauri/vendored/devmap-query/assets/code-map/src/labelDisambiguation";
