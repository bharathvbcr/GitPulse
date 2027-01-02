// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { readFileSync } from "node:fs";
import { compile } from "svelte/compiler";
import { describe, expect, it } from "vitest";
import { render } from "svelte/server";
import type { Repository } from "../../workbench/client";
import ForgeImportModal from "./ForgeImportModal.svelte";
import {
  createRequestGuard,
  importDisabledHint,
  resolveDefaultBoardId,
  resolveEffectiveBoardId,
} from "./forgeImportHelpers";

function makeRepo(id: string, name: string, commonDir: string): Repository {
  return {
    id,
    name,
    identity_key: `local:${commonDir}`,
    remote_url: null,
    revision: 1,
    updated_at: 1_700_000_000,
  };
}

describe("ForgeImportModal", () => {
  it("renders nothing when closed", () => {
    const { body } = render(ForgeImportModal, { props: { isOpen: false } });
    expect(body).not.toContain('data-testid="forge-import-modal"');
  });

  it("renders GitLab/Bitbucket forge controls when open on forge tab", () => {
    const { body } = render(ForgeImportModal, {
      props: { isOpen: true, initialTab: "forge" },
    });
    expect(body).toContain('data-testid="forge-import-modal"');
    expect(body).toContain('aria-labelledby="forge-import-modal-title"');
    expect(body).toContain('data-testid="forge-discover-btn"');
    expect(body).toContain('data-testid="forge-load-btn"');
    expect(body).toContain("GitLab");
    expect(body).toContain("Bitbucket");
  });

  it("renders Linear/Jira tracker controls and board picker when open on trackers tab", () => {
    const { body } = render(ForgeImportModal, {
      props: { isOpen: true, initialTab: "trackers", repositoryId: "repo-1" },
    });
    expect(body).toContain('data-testid="tracker-fetch-btn"');
    expect(body).toContain('data-testid="linear-team-input"');
    expect(body).toContain('data-testid="tracker-board-select"');
    expect(body).toContain("Target Task Board");
    expect(body).toContain("Linear");
    expect(body).toContain("Jira");
  });

  it("renders empty-boards option when opened on trackers tab without repositoryId", () => {
    const { body } = render(ForgeImportModal, {
      props: { isOpen: true, initialTab: "trackers" },
    });
    expect(body).toContain('data-testid="tracker-board-select"');
    expect(body).toContain("No registered Task Boards");
  });
});

describe("resolveDefaultBoardId & resolveEffectiveBoardId", () => {
  const pathOptions = { caseInsensitive: false };
  const repoA = makeRepo("repo-a", "Alpha", "/repos/alpha/.git");
  const repoB = makeRepo("repo-b", "Beta", "/repos/beta/.git");
  const boards = [repoA, repoB];

  it("uses passed repositoryId prop before boards load and when present in loaded boards", () => {
    expect(resolveDefaultBoardId([], false, "repo-b", null, pathOptions)).toBe("repo-b");
    expect(resolveDefaultBoardId(boards, true, "repo-b", "/repos/alpha", pathOptions)).toBe("repo-b");
  });

  it("defaults to the board matching currentRepoPath when repositoryId is omitted", () => {
    expect(resolveDefaultBoardId(boards, true, null, "/repos/beta", pathOptions)).toBe("repo-b");
    expect(resolveDefaultBoardId(boards, true, "missing-id", "/repos/beta", pathOptions)).toBe("repo-b");
  });

  it("falls back to the first registered board when currentRepoPath does not match", () => {
    expect(resolveDefaultBoardId(boards, true, null, "/repos/unregistered", pathOptions)).toBe("repo-a");
    expect(resolveDefaultBoardId(boards, true, null, null, pathOptions)).toBe("repo-a");
  });

  it("returns null when no boards exist and no repositoryId prop is provided", () => {
    expect(resolveDefaultBoardId([], true, null, "/repos/alpha", pathOptions)).toBeNull();
    expect(resolveDefaultBoardId([], true, "stale-id", "/repos/alpha", pathOptions)).toBeNull();
  });

  it("honours an explicit user board selection while valid, falling back if removed", () => {
    expect(resolveEffectiveBoardId("repo-b", boards, true, "repo-a", "/repos/alpha", pathOptions)).toBe("repo-b");
    expect(resolveEffectiveBoardId("repo-b", [], false, "repo-a", "/repos/alpha", pathOptions)).toBe("repo-b");
    expect(resolveEffectiveBoardId("removed", boards, true, null, "/repos/beta", pathOptions)).toBe("repo-b");
  });
});

describe("importDisabledHint", () => {
  it("returns null when a target repository is selected", () => {
    expect(importDisabledHint("repo-a", 1, false, null)).toBeNull();
  });

  it("explains why import is disabled across loading, error, empty, and unselected states", () => {
    expect(importDisabledHint(null, 0, true, null)).toContain("Loading");
    expect(importDisabledHint(null, 0, false, "store offline")).toContain("store offline");
    expect(importDisabledHint(null, 0, false, null)).toContain("No registered Task Board repositories");
    expect(importDisabledHint(null, 2, false, null)).toContain("Select a target Task Board");
  });
});

describe("createRequestGuard", () => {
  it("issues monotonic tokens and invalidates superseded epochs", () => {
    const guard = createRequestGuard();
    expect(guard.disposed).toBe(false);
    expect(guard.token).toBe(0);

    const first = guard.nextToken();
    expect(first).toBe(1);
    expect(guard.isCurrent(first!)).toBe(true);

    const second = guard.nextToken();
    expect(second).toBe(2);
    expect(guard.isCurrent(first!)).toBe(false);
    expect(guard.isCurrent(second!)).toBe(true);
  });

  it("blocks new tokens and invalidates in-flight tokens after dispose", async () => {
    const guard = createRequestGuard();
    let busy = false;
    let settled = false;

    const runAction = async (work: Promise<string>) => {
      if (busy) return "blocked";
      const token = guard.nextToken();
      if (token === null) return "disposed";
      busy = true;
      try {
        await work;
        if (!guard.isCurrent(token)) return "ignored";
        settled = true;
        return "applied";
      } finally {
        if (guard.isCurrent(token)) busy = false;
      }
    };

    let resolveWork!: (value: string) => void;
    const inflight = runAction(new Promise<string>((resolve) => { resolveWork = resolve; }));

    // Overlapping call while busy is rejected immediately.
    expect(await runAction(Promise.resolve("second"))).toBe("blocked");

    // Unmounting disposes the guard before the in-flight promise settles.
    guard.dispose();
    expect(guard.disposed).toBe(true);
    expect(guard.nextToken()).toBeNull();

    resolveWork("late-response");
    expect(await inflight).toBe("ignored");
    expect(settled).toBe(false);
  });
});

describe("ForgeImportModal structural lifecycle invariants", () => {
  const readComponent = (relPath: string) =>
    readFileSync(new URL(relPath, import.meta.url), "utf8");

  it("compiles ForgeImportModal.svelte cleanly and guards all five async handlers", () => {
    const source = readComponent("./ForgeImportModal.svelte");
    const { warnings } = compile(source, { generate: "client", filename: "ForgeImportModal.svelte" });
    expect(warnings).toEqual([]);

    expect(source).toContain("requestGuard.dispose()");
    expect(source).toContain("boardsGuard.dispose()");
    // Every page of boards, and no "loaded" for a list that is not whole.
    expect(source).toContain("readRegisteredRepositories()");
    expect(source).toContain("boardsLoaded = read.complete;");
    // Writes that end after the dialog has gone are still reported.
    expect(source.match(/toastStore\.(success|error)\(/g)).toHaveLength(5);
    expect(source).toContain('data-testid="tracker-board-select"');
    expect(source).toContain('data-testid="tracker-import-disabled-hint"');

    const handlers = [
      "handleDiscover",
      "handleLoadForge",
      "handlePostNote",
      "handleFetchTrackerIssues",
      "handleImportSelected",
    ];
    for (const name of handlers) {
      const start = source.indexOf(`async function ${name}(`);
      expect(start).toBeGreaterThan(-1);
      const nextFn = source.indexOf("\n  async function ", start + 1);
      const body = nextFn === -1 ? source.slice(start, start + 1200) : source.slice(start, nextFn);
      expect(body).toContain("if (busy) return;");
      expect(body).toContain("requestGuard.nextToken()");
      expect(body).toContain("requestGuard.isCurrent(token)");
    }
  });

  it("keys ForgeImportModal by $currentRepoPath and closes on repo switch in GitHubPanel and TaskBoard", () => {
    for (const [file, openVar] of [
      ["../GitHubPanel.svelte", "forgeModalOpen"],
      ["../TaskBoard.svelte", "forgeImportOpen"],
    ] as const) {
      const source = readComponent(file);
      expect(source).toContain('const loadForgeImportModal = () => import("./forge/ForgeImportModal.svelte");');
      expect(source).toContain('{#key $currentRepoPath ?? ""}');
      expect(source).toContain("load={loadForgeImportModal}");
      expect(source).toContain(`${openVar} = false;`);
    }
  });
});
