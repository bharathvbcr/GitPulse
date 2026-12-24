// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import type { Component } from "svelte";
import { render } from "svelte/server";
import { describe, expect, it } from "vitest";
import ScopedSearchHost from "../../../harness/ScopedSearchHost.svelte";
import { pageSearchScope, type PageScope } from "./pageSearch.svelte";

/** A viewer that notes where it was mounted, as the diff viewer does. */
function viewer() {
  const seen: (PageScope | null)[] = [];
  const Viewer = (() => {
    seen.push(pageSearchScope());
  }) as unknown as Component<Record<string, unknown>>;
  return { seen, Viewer };
}

describe("the page search scope", () => {
  it("reaches a viewer inside the view that gives it, each its own", () => {
    const { seen, Viewer } = viewer();
    for (const scope of ["history:diff", "code:explorer"] as const) {
      expect(render(ScopedSearchHost, { props: { scope, viewer: Viewer } }).body).toContain("data-scoped-bar");
    }
    expect(seen).toEqual(["history:diff", "code:explorer"]);
  });

  it("is null for a viewer mounted anywhere else, which then keeps its own find", () => {
    const { seen, Viewer } = viewer();
    expect(render(Viewer, { props: {}, context: new Map() }).body).not.toContain("data-scoped-bar");
    expect(seen).toEqual([null]);
  });
});
