// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { readFileSync } from "node:fs";
import { describe, expect, it } from "vitest";
import { render } from "svelte/server";
import PullRequestStackNavBar from "./PullRequestStackNavBar.svelte";
import { buildPrStackIndex } from "../../github/prStackChain";
import { pullRequestFixture } from "../../github/pullRequestFixture";

describe("PullRequestStackNavBar and PullRequestDetail stack wiring", () => {
  it("renders chain position, parent link, child link, and current PR marker for a 3-PR stack", () => {
    const pr1 = pullRequestFixture({ number: 101, title: "Part 1", head_ref: "feat/b1", base_ref: "main" });
    const pr2 = pullRequestFixture({ number: 102, title: "Part 2", head_ref: "feat/b2", base_ref: "feat/b1" });
    const pr3 = pullRequestFixture({ number: 103, title: "Part 3", head_ref: "feat/b3", base_ref: "feat/b2" });
    const index = buildPrStackIndex([pr1, pr2, pr3]);
    const ctx2 = index.byNumber.get(102);
    if (!ctx2) throw new Error("Expected stack context for #102");

    const { body } = render(PullRequestStackNavBar, {
      props: {
        stackContext: ctx2,
        currentNumber: 102,
        onSelectPr: () => {},
      },
    });

    expect(body).toContain('data-testid="pr-stack-nav"');
    expect(body).toContain("Stack 2 of 3");
    expect(body).toContain("(base: main)");
    expect(body).toContain('data-testid="pr-stack-parent"');
    expect(body).toContain("Parent #101");
    expect(body).toContain('data-testid="pr-stack-child"');
    expect(body).toContain("Child #103");
    expect(body).toContain('data-testid="pr-stack-item-101"');
    expect(body).toContain('data-testid="pr-stack-item-102"');
    expect(body).toContain('aria-current="page"');
    expect(body).toContain('data-testid="pr-stack-item-103"');
  });

  it("embeds PullRequestStackNavBar in PullRequestDetail and wires stack grouping in GitHubPanel", () => {
    const detailSource = readFileSync(new URL("./PullRequestDetail.svelte", import.meta.url), "utf8");
    expect(detailSource).toContain("<PullRequestStackNavBar");
    expect(detailSource).toContain("stackContext?: PrStackContext | null;");
    expect(detailSource).toContain("onSelectPr?: (number: number) => void;");

    const panelSource = readFileSync(new URL("../GitHubPanel.svelte", import.meta.url), "utf8");
    expect(panelSource).toContain('data-testid="pr-group-stack-toggle"');
    expect(panelSource).toContain("groupPullRequestsByStack(visiblePrs)");
    expect(panelSource).toContain("stackContext={prStackIndex?.byNumber.get(number) ?? null}");
    expect(panelSource).toContain("onSelectPr={(target) => void revealPr(target)}");
  });
});
