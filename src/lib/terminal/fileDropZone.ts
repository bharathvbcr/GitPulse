// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import type { Action } from "svelte/action";
import { terminalDropZones, type DropZoneTarget } from "./dropZoneRegistry";

/** A zone as its owner describes it; where it is comes from the node it is on. */
export type FileDropZoneSpec = Omit<DropZoneTarget, "getRect" | "element">;

/** Makes a node take files, from another app and from inside the window alike. */
export const fileDropZone: Action<HTMLElement, FileDropZoneSpec> = (node, initial) => {
  let spec = initial;
  const register = () =>
    terminalDropZones.register({
      id: spec.id,
      excludes: spec.excludes,
      getRect: () => node.getBoundingClientRect(),
      element: () => node,
      isVisible: () => spec.isVisible(),
      canSplitEdges: (paths, filesOnly) => spec.canSplitEdges?.(paths, filesOnly) ?? false,
      onHover: (region, paths, filesOnly) => spec.onHover?.(region, paths, filesOnly),
      onDrop: (paths, region, filesOnly) => spec.onDrop(paths, region, filesOnly),
    });
  let unregister = register();
  return {
    update(next) {
      const moved = next.id !== spec.id;
      if (moved) unregister();
      spec = next;
      if (moved) unregister = register();
    },
    destroy: () => unregister(),
  };
};
