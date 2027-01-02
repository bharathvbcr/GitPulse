// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { createRawSnippet } from "svelte";
import { render } from "svelte/server";
import { describe, expect, it } from "vitest";
import ViewSectionPanel from "./ViewSectionPanel.svelte";

describe("the panel around a view's section", () => {
  // Scroll keys act on whatever holds focus, and a click gives focus to the
  // nearest focusable ancestor. A focusable panel took it from every click on
  // a diff inside it, and a panel does not scroll.
  it("cannot take focus, so Page Down after a click scrolls what was clicked", () => {
    const children = createRawSnippet(() => ({ render: () => "<p>a diff line</p>" }));
    const { body } = render(ViewSectionPanel, { props: { view: "history", section: "diff", children } });
    expect(body).toContain("a diff line");
    const panel = body.match(/<div[^>]*role="tabpanel"[^>]*>/)?.[0];
    expect(panel).toBeDefined();
    expect(panel).not.toContain("tabindex");
  });
});
