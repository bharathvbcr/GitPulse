// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { readFileSync } from "node:fs";
import { beforeEach, describe, expect, it, vi } from "vitest";
import { get } from "svelte/store";
import { render } from "svelte/server";
import { cancelPrompt, completePrompt, promptState } from "./modalStore";
import { confirmDiscardDraft, guardDraftAction } from "./composerDraftGuard";
import {
  composerDraftStore,
  prCreateDraftKey,
  prReviewDraftKey,
} from "./composerDraftStore";
import PullRequestCreate from "../components/github/PullRequestCreate.svelte";

describe("composerDraftGuard", () => {
  beforeEach(() => {
    cancelPrompt();
    composerDraftStore.clear();
  });

  it("proceeds immediately without opening a prompt when composer is clean", async () => {
    const confirm = vi.fn(async () => false);
    const onProceed = vi.fn();

    const ok = await guardDraftAction({ dirty: false, confirm }, onProceed);

    expect(ok).toBe(true);
    expect(confirm).not.toHaveBeenCalled();
    expect(onProceed).toHaveBeenCalledTimes(1);
    expect(get(promptState)).toBeNull();
  });

  it("opens askConfirm via modalStore when dirty and keeps draft when dismissed", async () => {
    const onProceed = vi.fn();
    const pending = guardDraftAction(
      {
        dirty: true,
        title: "Discard Manvi draft?",
        message: "Your unsaved prompt will be discarded.",
        confirmLabel: "Discard draft",
      },
      onProceed,
    );

    const modal = get(promptState);
    expect(modal).not.toBeNull();
    expect(modal?.options.mode).toBe("confirm");
    expect(modal?.options.title).toBe("Discard Manvi draft?");
    if (modal?.options.mode === "confirm") {
      expect(modal.options.destructive).toBe(true);
    }

    cancelPrompt();
    const result = await pending;
    expect(result).toBe(false);
    expect(onProceed).not.toHaveBeenCalled();
  });

  it("runs onProceed when dirty draft discard is explicitly confirmed", async () => {
    const onProceed = vi.fn();
    const pending = guardDraftAction({ dirty: true }, onProceed);

    expect(get(promptState)?.options.title).toBe("Discard unsaved draft?");
    completePrompt(true);

    const result = await pending;
    expect(result).toBe(true);
    expect(onProceed).toHaveBeenCalledTimes(1);
  });

  it("confirmDiscardDraft resolves true on confirm and false on cancel", async () => {
    const p1 = confirmDiscardDraft({ dirty: true });
    completePrompt(true);
    expect(await p1).toBe(true);

    const p2 = confirmDiscardDraft({ dirty: true });
    completePrompt(false);
    expect(await p2).toBe(false);
  });
});

describe("composer hydration & guard wiring", () => {
  beforeEach(() => {
    composerDraftStore.clear();
  });

  it("hydrates PullRequestCreate fields from composerDraftStore on mount", () => {
    const key = prCreateDraftKey("/repo/app", "feat/drafts");
    composerDraftStore.set(key, {
      kind: "pr-create",
      title: "Restore PR drafts",
      body: "Draft description preserved across navigation",
      base: "develop",
      draft: true,
    });

    const { body } = render(PullRequestCreate, {
      props: {
        repoPath: "/repo/app",
        repository: "owner/app",
        headBranch: "feat/drafts",
        defaultBase: "main",
        onCreated: () => {},
        onCancel: () => {},
      },
    });

    expect(body).toContain('value="Restore PR drafts"');
    expect(body).toContain("Draft description preserved across navigation");
    expect(body).toContain('value="develop"');
  });

  it("isolates PullRequestCreate drafts by headBranch", () => {
    composerDraftStore.set(prCreateDraftKey("/repo/app", "feat/other"), {
      kind: "pr-create",
      title: "Other branch PR",
      body: "Should not appear on feat/current",
      base: "main",
      draft: false,
    });

    const { body } = render(PullRequestCreate, {
      props: {
        repoPath: "/repo/app",
        repository: "owner/app",
        headBranch: "feat/current",
        defaultBase: "main",
        onCreated: () => {},
        onCancel: () => {},
      },
    });

    expect(body).not.toContain("Other branch PR");
    expect(body).not.toContain("Should not appear on feat/current");
  });

  it("wires composerDraftStore and confirmDiscardDraft without window.confirm across all composers", () => {
    const files = [
      "../components/mavi/MaviNewThread.svelte",
      "../components/github/PullRequestCreate.svelte",
      "../components/github/PullRequestDetail.svelte",
      "../components/UnifiedPatchView.svelte",
      "../components/github/ReviewThreadCard.svelte",
      "../components/DiffViewer.svelte",
    ];

    for (const relPath of files) {
      const src = readFileSync(new URL(relPath, import.meta.url), "utf8");
      expect(src, `${relPath} should use composerDraftStore`).toContain("composerDraftStore");
      expect(src, `${relPath} must not use window.confirm`).not.toContain("window.confirm");
    }

    const guardedFiles = [
      "../components/mavi/MaviNewThread.svelte",
      "../components/github/PullRequestCreate.svelte",
      "../components/UnifiedPatchView.svelte",
      "../components/github/ReviewThreadCard.svelte",
      "../components/DiffViewer.svelte",
    ];
    for (const relPath of guardedFiles) {
      const src = readFileSync(new URL(relPath, import.meta.url), "utf8");
      expect(src, `${relPath} should use confirmDiscardDraft`).toContain("confirmDiscardDraft");
    }

    // Verify PR review key is distinct per PR number.
    expect(prReviewDraftKey("/repo", 10)).not.toBe(prReviewDraftKey("/repo", 11));
  });
});
