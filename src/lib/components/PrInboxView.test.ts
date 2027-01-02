// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { readFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { describe, expect, it } from "vitest";
import { render } from "svelte/server";
import PrInboxView from "./PrInboxView.svelte";

const here = dirname(fileURLToPath(import.meta.url));
const source = readFileSync(join(here, "PrInboxView.svelte"), "utf8");
const fleet = readFileSync(join(here, "FleetView.svelte"), "utf8");

describe("PrInboxView", () => {
  it("claims no empty inbox before GitHub was read", () => {
    const { body } = render(PrInboxView);
    expect(body).toContain("Waiting for your review");
    expect(body).not.toContain("No pull request is waiting");
  });

  it("reads when opened and on Refresh, never on a timer", () => {
    expect(source.match(/void load\(\)/g)).toHaveLength(2);
    expect(source).not.toMatch(/setInterval|createAdaptiveTimer|\$effect/);
  });

  it("is closed until a person opens it in Fleet", () => {
    expect(fleet).toContain("let reviewsOpen = $state(false);");
    expect(fleet).toContain('data-testid="fleet-reviews-toggle"');
    expect(fleet).toMatch(/\{#if reviewsOpen\}[\s\S]{0,200}load=\{loadPrInbox\}/);
  });

  it("resolves open checkouts after loading review requests and guards stale writes", () => {
    expect(source).toContain("checkoutsByRepository");
    expect(source).toContain("repoStore");
    expect(source).toContain("$state.raw");
    expect(source).toMatch(/checkoutsByRepository\([\s\S]{0,160}guard\.isLive\(\)/);
  });

  it("offers an in-app Open in repository action for matched checkouts alongside Open on GitHub", () => {
    expect(source).toContain("openPullRequest");
    expect(source).toContain("Open in repository");
    expect(source).toContain('title="Open on GitHub"');
    expect(source).toContain("openReviewRequest");
    expect(source).toContain("openExternal(row.url)");
  });
});
