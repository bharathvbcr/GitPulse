// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { describe, expect, it, vi } from "vitest";
import { flushPendingWrites } from "../async/deferredWrite";
import type { MaviAttachmentDraft } from "../mavi/types";
import {
  createComposerDraftStore,
  diffCommentDraftKey,
  maviNewThreadDraftKey,
  MAX_PERSISTED_ATTACHMENTS,
  prCreateDraftKey,
  prEditDraftKey,
  prReplyDraftKey,
  prReviewDraftKey,
  resolveSessionStorage,
  STORAGE_KEY_COMPOSER_DRAFTS,
  type ComposerDraftStorage,
  type DiffCommentDraft,
  type MaviNewThreadDraft,
  type PullRequestCreateDraft,
  type PullRequestEditDraft,
  type PullRequestReplyDraft,
  type PullRequestReviewDraft,
} from "./composerDraftStore";

function memoryStorage(
  initial: Record<string, string> = {},
): ComposerDraftStorage & { map: Map<string, string> } {
  const map = new Map<string, string>(Object.entries(initial));
  return {
    map,
    getItem: (key) => map.get(key) ?? null,
    setItem: (key, value) => {
      map.set(key, value);
    },
    removeItem: (key) => {
      map.delete(key);
    },
  };
}

function fileAttachment(index: number, overrides: Partial<MaviAttachmentDraft> = {}): MaviAttachmentDraft {
  return {
    id: `att-${index}`,
    path: `/repo/src/file-${index}.ts`,
    relativePath: `src/file-${index}.ts`,
    name: `file-${index}.ts`,
    kind: "file",
    mimeType: "text/typescript",
    sizeBytes: 128,
    ...overrides,
  };
}

describe("composerDraftStore", () => {
  it("isolates draft keys across surfaces, repos, branches, PRs, threads, and diff anchors", () => {
    const store = createComposerDraftStore();

    const maviA = maviNewThreadDraftKey("/repo/a");
    const maviB = maviNewThreadDraftKey("/repo/b");
    const maviNull = maviNewThreadDraftKey(null);
    const prCreateMain = prCreateDraftKey("/repo/a", "feat/x");
    const prCreateOther = prCreateDraftKey("/repo/a", "feat/y");
    const prCreateDetached = prCreateDraftKey("/repo/a", null);
    const prReview1 = prReviewDraftKey("/repo/a", 1);
    const prReview2 = prReviewDraftKey("/repo/a", 2);
    const prReply1 = prReplyDraftKey("/repo/a", 1, "thread-1");
    const prReply2 = prReplyDraftKey("/repo/a", 1, "thread-2");
    const diff1 = diffCommentDraftKey("diff:/repo/a", "src/app.ts", "new", 10, 10);
    const diff2 = diffCommentDraftKey("diff:/repo/a", "src/app.ts", "new", 10, 12);
    const diff3 = diffCommentDraftKey("diff:/repo/a", "src/app.ts", "old", 10, 10);

    const keys = [
      maviA,
      maviB,
      maviNull,
      prCreateMain,
      prCreateOther,
      prCreateDetached,
      prReview1,
      prReview2,
      prReply1,
      prReply2,
      diff1,
      diff2,
      diff3,
    ];
    expect(new Set(keys).size).toBe(keys.length);

    store.set(prReview1, { kind: "pr-review", body: "Looks good on #1" });
    store.set(prReview2, { kind: "pr-review", body: "Needs tests on #2" });
    store.set(prReply1, { kind: "pr-reply", body: "Fixed in latest commit" });
    store.set(diff1, { kind: "diff-comment", note: "Guard null here" });
    store.set(diff2, { kind: "diff-comment", note: "Extract helper for range" });

    expect(store.get<PullRequestReviewDraft>(prReview1)?.body).toBe("Looks good on #1");
    expect(store.get<PullRequestReviewDraft>(prReview2)?.body).toBe("Needs tests on #2");
    expect(store.get<PullRequestReplyDraft>(prReply1)?.body).toBe("Fixed in latest commit");
    expect(store.get<DiffCommentDraft>(diff1)?.note).toBe("Guard null here");
    expect(store.get<DiffCommentDraft>(diff2)?.note).toBe("Extract helper for range");

    store.delete(prReview1);
    expect(store.has(prReview1)).toBe(false);
    expect(store.get<PullRequestReviewDraft>(prReview2)?.body).toBe("Needs tests on #2");

    // Empty key is ignored safely.
    store.set("", { kind: "pr-review", body: "ignored" });
    expect(store.has("")).toBe(false);
  });

  it("keeps an unsaved pull request edit across a reload, apart for each GitHub repository", () => {
    const storage = memoryStorage();
    const key = prEditDraftKey("/repo", "acme/app", 12);
    expect(prEditDraftKey("/repo", "fork/app", 12)).not.toBe(key);
    const draft: PullRequestEditDraft = {
      kind: "pr-edit", title: "New", base: "main", body: "Typed", before: { title: "Old", base: "main", body: "" },
    };
    const first = createComposerDraftStore({ storage });
    first.set(key, draft);
    first.flush();
    const restored = createComposerDraftStore({ storage });
    expect(restored.get<PullRequestEditDraft>(key)).toEqual(draft);
    restored.follow("/repo", "/moved");
    expect(restored.get(prEditDraftKey("/moved", "acme/app", 12))).toEqual(draft);
  });

  it("persists drafts via deferred write, flushes on demand / pagehide, and hydrates across reloads", () => {
    vi.useFakeTimers();
    try {
      const storage = memoryStorage();
      const first = createComposerDraftStore({ storage, flushDelayMs: 400 });
      expect(first.size()).toBe(0);

      const prKey = prCreateDraftKey("/repo", "feat/drafts");
      const prDraft: PullRequestCreateDraft = {
        kind: "pr-create",
        title: "Add composerDraftStore",
        body: "Persists drafts across navigation",
        base: "main",
        draft: true,
      };
      first.set(prKey, prDraft);
      expect(first.size()).toBe(1);
      // Deferred write: not yet flushed before timer fires.
      expect(storage.map.has(STORAGE_KEY_COMPOSER_DRAFTS)).toBe(false);

      vi.advanceTimersByTime(400);
      expect(storage.map.has(STORAGE_KEY_COMPOSER_DRAFTS)).toBe(true);

      const diffKey = diffCommentDraftKey("diff:/repo", "src/a.ts", "new", 4, 6);
      first.set(diffKey, { kind: "diff-comment", note: "Check boundary" });
      first.flush();

      const replyKey = prReplyDraftKey("/repo", 7, "t-9");
      first.set(replyKey, { kind: "pr-reply", body: "Will update shortly" });
      // Page-hide global flush writes pending state immediately.
      flushPendingWrites();

      const restored = createComposerDraftStore({ storage });
      expect(restored.size()).toBe(3);
      expect(restored.get<PullRequestCreateDraft>(prKey)).toEqual(prDraft);
      expect(restored.get<DiffCommentDraft>(diffKey)).toEqual({
        kind: "diff-comment",
        note: "Check boundary",
      });
      expect(restored.get<PullRequestReplyDraft>(replyKey)).toEqual({
        kind: "pr-reply",
        body: "Will update shortly",
      });

      // Clearing all drafts removes the persisted key on flush.
      restored.clear();
      // Second clear is a no-op.
      restored.clear();
      restored.flush();
      expect(restored.size()).toBe(0);
      expect(storage.map.has(STORAGE_KEY_COMPOSER_DRAFTS)).toBe(false);
    } finally {
      vi.useRealTimers();
    }
  });

  it("keeps binary attachments in memory only and sanitizes & bounds attachments in sessionStorage", () => {
    const storage = memoryStorage();
    const store = createComposerDraftStore({ storage });
    const key = maviNewThreadDraftKey("/repo");

    const binaryImage: MaviAttachmentDraft = {
      id: "paste-1",
      path: null,
      relativePath: null,
      name: "clipboard.png",
      kind: "image",
      mimeType: "image/png",
      sizeBytes: 4096,
      dataBase64: "iVBORw0KGgoAAAANSUhEUgAAAAUA",
      previewDataUrl: "data:image/png;base64,iVBORw0KGgoAAAANSUhEUgAAAAUA",
    };

    const manyFiles = Array.from({ length: MAX_PERSISTED_ATTACHMENTS + 4 }, (_, idx) =>
      fileAttachment(idx, {
        dataBase64: "SHOULD_NOT_BE_PERSISTED",
        previewDataUrl: "data:image/png;base64,SHOULD_NOT_BE_PERSISTED",
      }),
    );

    const draft: MaviNewThreadDraft = {
      kind: "mavi-new-thread",
      message: "Investigate test flake",
      where: "ssh",
      host: "devbox",
      dir: "~/work/gitpulse",
      newWorktree: true,
      agent: "claude",
      model: "claude-sonnet-4-6",
      effort: "high",
      mode: "edit",
      attachments: [binaryImage, ...manyFiles],
    };

    store.set(key, draft);
    // In-memory still holds full binary image and all attachments.
    const inMem = store.get<MaviNewThreadDraft>(key)!;
    expect(inMem.attachments).toHaveLength(1 + MAX_PERSISTED_ATTACHMENTS + 4);
    expect(inMem.attachments[0].dataBase64).toBe(binaryImage.dataBase64);

    store.flush();
    const raw = storage.map.get(STORAGE_KEY_COMPOSER_DRAFTS)!;
    expect(raw).not.toContain("SHOULD_NOT_BE_PERSISTED");
    expect(raw).not.toContain("iVBORw0KGgo");
    expect(raw).not.toContain("clipboard.png");

    // Reloaded store restores bounded file-path metadata without binary payloads.
    const restored = createComposerDraftStore({ storage });
    const hydrated = restored.get<MaviNewThreadDraft>(key)!;
    expect(hydrated.message).toBe("Investigate test flake");
    expect(hydrated.where).toBe("ssh");
    expect(hydrated.host).toBe("devbox");
    expect(hydrated.dir).toBe("~/work/gitpulse");
    expect(hydrated.newWorktree).toBe(true);
    expect(hydrated.agent).toBe("claude");
    expect(hydrated.model).toBe("claude-sonnet-4-6");
    expect(hydrated.effort).toBe("high");
    expect(hydrated.mode).toBe("edit");
    expect(hydrated.attachments).toHaveLength(MAX_PERSISTED_ATTACHMENTS);
    expect(hydrated.attachments[0].path).toBe("/repo/src/file-0.ts");
    expect(hydrated.attachments[0].dataBase64).toBeUndefined();
    expect(hydrated.attachments[0].previewDataUrl).toBeUndefined();
  });

  it("evicts oldest drafts when exceeding maxDrafts or maxBytes limits", () => {
    const storage = memoryStorage();
    const store = createComposerDraftStore({ storage, maxDrafts: 3, maxBytes: 240 });

    store.set("k1", { kind: "pr-review", body: "first" });
    store.set("k2", { kind: "pr-review", body: "second" });
    store.set("k3", { kind: "pr-review", body: "third" });
    // Touch k1 so k2 becomes the oldest.
    store.set("k1", { kind: "pr-review", body: "first-updated" });
    store.set("k4", { kind: "pr-review", body: "fourth" });

    expect(store.size()).toBe(3);
    expect(store.has("k2")).toBe(false);
    expect(store.get<PullRequestReviewDraft>("k1")?.body).toBe("first-updated");
    expect(store.get<PullRequestReviewDraft>("k3")?.body).toBe("third");
    expect(store.get<PullRequestReviewDraft>("k4")?.body).toBe("fourth");

    // Large entry exceeding maxBytes is skipped from storage without throwing.
    store.set("k-huge", { kind: "pr-review", body: "x".repeat(500) });
    store.flush();
    const persisted = JSON.parse(storage.map.get(STORAGE_KEY_COMPOSER_DRAFTS)!) as Record<string, unknown>;
    expect(persisted["k-huge"]).toBeUndefined();
    expect(persisted["k4"]).toBeDefined();
  });

  it("handles quota errors, missing removeItem, and corrupt storage payloads silently", () => {
    const throwingStorage: ComposerDraftStorage = {
      getItem: () => {
        throw new Error("SecurityError");
      },
      setItem: () => {
        throw new Error("QuotaExceededError");
      },
      removeItem: () => {
        throw new Error("QuotaExceededError");
      },
    };
    const store = createComposerDraftStore({ storage: throwingStorage });
    expect(store.size()).toBe(0);
    expect(() => {
      store.set("k", { kind: "diff-comment", note: "still works in memory" });
      store.flush();
      store.delete("k");
      store.flush();
    }).not.toThrow();

    // Storage without removeItem falls back to writing "{}" when cleared.
    const minimalMap = new Map<string, string>();
    const noRemoveStorage: ComposerDraftStorage = {
      getItem: (k) => minimalMap.get(k) ?? null,
      setItem: (k, v) => {
        minimalMap.set(k, v);
      },
    };
    const storeMinimal = createComposerDraftStore({ storage: noRemoveStorage });
    storeMinimal.set("k1", { kind: "diff-comment", note: "note" });
    storeMinimal.flush();
    storeMinimal.delete("k1");
    storeMinimal.flush();
    expect(minimalMap.get(STORAGE_KEY_COMPOSER_DRAFTS)).toBe("{}");

    // Corrupt, array, oversized, and mixed invalid payloads are safely ignored.
    expect(
      createComposerDraftStore({ storage: memoryStorage({ [STORAGE_KEY_COMPOSER_DRAFTS]: "{bad" }) }).size(),
    ).toBe(0);
    expect(
      createComposerDraftStore({ storage: memoryStorage({ [STORAGE_KEY_COMPOSER_DRAFTS]: "[]" }) }).size(),
    ).toBe(0);
    expect(
      createComposerDraftStore({
        storage: memoryStorage({ [STORAGE_KEY_COMPOSER_DRAFTS]: "a".repeat(200_000) }),
      }).size(),
    ).toBe(0);

    const mixed = memoryStorage({
      [STORAGE_KEY_COMPOSER_DRAFTS]: JSON.stringify({
        "": { kind: "pr-review", body: "empty key" },
        badKind: { kind: "unknown", body: "nope" },
        badMavi: { kind: "mavi-new-thread", message: 123 },
        badPrCreate: { kind: "pr-create", title: "x" },
        badPrEdit: { kind: "pr-edit", title: "x", base: "main", body: "y", before: { title: "x" } },
        emptyReview: { kind: "pr-review", body: "" },
        emptyReply: { kind: "pr-reply", body: "" },
        emptyDiff: { kind: "diff-comment", note: "" },
        validMaviWithBadAtt: {
          kind: "mavi-new-thread",
          message: "ok",
          where: "local",
          host: "",
          dir: "~/",
          newWorktree: false,
          attachments: [
            null,
            { id: "bad", path: "", name: "x", kind: "file" },
            { id: "ok", path: "/a", name: "a.ts", kind: "file", relativePath: "a.ts", mimeType: null, sizeBytes: 10 },
          ],
        },
        validDiff: { kind: "diff-comment", note: "kept" },
      }),
    });
    const hydrated = createComposerDraftStore({ storage: mixed });
    expect(hydrated.size()).toBe(2);
    expect(hydrated.get<DiffCommentDraft>("validDiff")?.note).toBe("kept");
    expect(hydrated.get<MaviNewThreadDraft>("validMaviWithBadAtt")?.attachments).toHaveLength(1);
  });

  it("resolveSessionStorage returns null in node or when window.sessionStorage throws", () => {
    expect(resolveSessionStorage()).toBeNull();
    const prevWindow = globalThis.window;
    try {
      Object.defineProperty(globalThis, "window", {
        configurable: true,
        value: {
          get sessionStorage() {
            throw new Error("blocked");
          },
        },
      });
      expect(resolveSessionStorage()).toBeNull();

      const fakeStorage = memoryStorage();
      Object.defineProperty(globalThis, "window", {
        configurable: true,
        value: { sessionStorage: fakeStorage },
      });
      expect(resolveSessionStorage()).toBe(fakeStorage);
    } finally {
      if (prevWindow === undefined) {
        delete (globalThis as { window?: unknown }).window;
      } else {
        Object.defineProperty(globalThis, "window", { configurable: true, value: prevWindow });
      }
    }
  });

  it("names the place of each inline comment being written, in the scopes asked for", () => {
    const store = createComposerDraftStore();
    const key = diffCommentDraftKey("pr:/r:7:aaa", "src/a b.ts", "new", 4, 4);
    store.set(key, { kind: "diff-comment", note: "half" });
    store.set(diffCommentDraftKey("pr:/r:71:aaa", "x", "old", 1, 1), { kind: "diff-comment", note: "other" });
    store.set("diff-comment:pr:/r:7:odd", { kind: "diff-comment", note: "no place" });
    expect(store.diffComments("pr:/r:7:")).toEqual([
      { key, scopeKey: "pr:/r:7:aaa", filePath: "src/a b.ts", side: "new", startLine: 4, endLine: 4, note: "half" },
    ]);
  });
});
