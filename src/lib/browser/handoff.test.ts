import { describe, expect, it, vi } from "vitest";
import type { BrowserElementPick } from "./browserSession";
import type { ElementHandoffPayload } from "./elementPicker";
import {
  buildElementAttachmentDraft,
  maviRecipientCandidates,
  routeElementHandoff,
  stageElementHandoffInMavi,
  type MaviDraftTarget,
} from "./handoff";
import { MAX_MAVI_ATTACHMENTS, MAX_MAVI_IMAGE_BYTES } from "../mavi/attachments";
import type { ThreadRecord } from "../mavi/threads";
import type { MaviAttachmentDraft, MaviSummary } from "../mavi/types";
import type { RecipientCandidate } from "../terminal/recipient";

const REPO = "/work/repo";
const OTHER_REPO = "/work/other";

function makePick(overrides: Partial<BrowserElementPick> = {}): BrowserElementPick {
  return {
    selector: "button#save.primary",
    short_selector: "button#save",
    tag: "button",
    id: "save",
    classes: ["primary"],
    text: "Save changes",
    url: "http://localhost:5173/settings",
    rect: { x: 10, y: 20, width: 120, height: 36 },
    viewport_width: 800,
    viewport_height: 600,
    ...overrides,
  };
}

function makePayload(overrides: Partial<ElementHandoffPayload> = {}): ElementHandoffPayload {
  return {
    picks: [makePick()],
    note: "Fix the padding on this button",
    captureMode: "crop",
    imagePath: "/tmp/waylode/crop-1.png",
    imageBase64: "iVBORw0KGgo=",
    includeStyles: false,
    includeAncestors: false,
    ...overrides,
  };
}

function makeMaviStore(): MaviDraftTarget & {
  drafts: Record<string, string>;
  draftAttachments: Record<string, MaviAttachmentDraft[]>;
} {
  const drafts: Record<string, string> = {};
  const draftAttachments: Record<string, MaviAttachmentDraft[]> = {};
  return {
    drafts,
    draftAttachments,
    setDraft(key: string, text: string) {
      if (text) drafts[key] = text;
      else delete drafts[key];
    },
    setDraftAttachments(key: string, attachments: readonly MaviAttachmentDraft[]) {
      if (attachments.length > 0) draftAttachments[key] = [...attachments];
      else delete draftAttachments[key];
    },
  };
}

function makeThread(key: string, overrides: Partial<ThreadRecord> = {}): ThreadRecord {
  return {
    key,
    sessionId: `mavi-${key}`,
    title: `Thread ${key}`,
    target: { kind: "local", root: REPO },
    mode: "ask",
    model: null,
    conversationId: null,
    createdAt: 1,
    lastActivityAt: 1,
    seenAt: 1,
    movedToTerminalAt: null,
    ...overrides,
  };
}

function makeSummary(id: string, phase: MaviSummary["phase"] = "idle"): MaviSummary {
  return {
    id,
    backend: "claude",
    target: { kind: "local", root: REPO },
    mode: "ask",
    model: null,
    phase,
    conversation_id: null,
    pending: 0,
    turns: 1,
    cost_usd: 0,
    touched: [],
    background_tasks: 0,
    started_at_ms: 1,
    last_activity_ms: 1,
    exit: null,
    exit_ok: true,
    last_turn: "ok",
  };
}

describe("maviRecipientCandidates", () => {
  it("includes only live local threads not moved to terminal and marks active/visible", () => {
    const liveActive = makeThread("t1");
    const liveBg = makeThread("t2");
    const ended = makeThread("t3");
    const moved = makeThread("t4", { movedToTerminalAt: 123 });
    const ssh = makeThread("t5", { target: { kind: "ssh", host: "box", dir: "/srv" } });

    const candidates = maviRecipientCandidates({
      records: [liveActive, liveBg, ended, moved, ssh],
      summaries: {
        "mavi-t1": makeSummary("mavi-t1", "idle"),
        "mavi-t2": makeSummary("mavi-t2", "working"),
        "mavi-t3": makeSummary("mavi-t3", "ended"),
        "mavi-t4": makeSummary("mavi-t4", "idle"),
        "mavi-t5": makeSummary("mavi-t5", "idle"),
      },
      openKey: "t1",
      panes: [{ key: "t1" }],
      viewing: true,
    });

    expect(candidates.map((c) => c.id)).toEqual(["mavi:t1", "mavi:t2"]);
    expect(candidates[0]).toMatchObject({
      kind: "mavi",
      launcher: "mavi",
      checkout: REPO,
      live: true,
      visible: true,
      active: true,
      threadKey: "t1",
    });
    expect(candidates[1]).toMatchObject({
      visible: false,
      active: false,
      threadKey: "t2",
    });
  });
});

describe("routeElementHandoff", () => {
  it("stages attachment draft and framed DOM + note in active Mavi thread and focuses it without auto-submitting", async () => {
    const store = makeMaviStore();
    store.setDraft("t1", "Existing note");
    const showMaviThread = vi.fn();
    const composeMaviThread = vi.fn();
    const insertTerminal = vi.fn();
    const promptShellFallback = vi.fn();

    const candidates: RecipientCandidate[] = [
      { id: "mavi:t1", kind: "mavi", launcher: "mavi", checkout: REPO, live: true, visible: true, active: true, threadKey: "t1" },
      { id: "tab-claude", kind: "terminal", launcher: "claude", checkout: REPO, live: true, visible: true },
    ];

    const result = await routeElementHandoff(makePayload(), {
      candidates,
      checkout: REPO,
      maviStore: store,
      showMaviThread,
      composeMaviThread,
      insertTerminal,
      promptShellFallback,
    });

    expect(result).toEqual({ kind: "mavi-thread", threadKey: "t1", warning: null });
    expect(showMaviThread).toHaveBeenCalledWith("t1");
    expect(insertTerminal).not.toHaveBeenCalled();
    expect(composeMaviThread).not.toHaveBeenCalled();
    expect(store.draftAttachments["t1"]).toHaveLength(1);
    expect(store.draftAttachments["t1"]![0]).toMatchObject({
      path: "/tmp/waylode/crop-1.png",
      kind: "image",
      mimeType: "image/png",
      previewDataUrl: "data:image/png;base64,iVBORw0KGgo=",
    });
    expect(store.drafts["t1"]).toContain("Existing note\n\n<browser-element>\n");
    expect(store.drafts["t1"]).toContain("</browser-element>\n\nFix the padding on this button");
  });

  it("inserts a single-line framed prompt via insertTerminal when no Mavi thread is open and a terminal agent is live", async () => {
    const store = makeMaviStore();
    const showMaviThread = vi.fn();
    const composeMaviThread = vi.fn();
    const insertTerminal = vi.fn<(tabId: string, prompt: string) => string | null>(() => null);
    const promptShellFallback = vi.fn();

    const candidates: RecipientCandidate[] = [
      { id: "tab-shell", kind: "terminal", launcher: "shell", checkout: REPO, live: true, visible: true },
      { id: "tab-claude", kind: "terminal", launcher: "claude", checkout: REPO, live: true, visible: false },
    ];

    const result = await routeElementHandoff(makePayload(), {
      candidates,
      checkout: REPO,
      maviStore: store,
      showMaviThread,
      composeMaviThread,
      insertTerminal,
      promptShellFallback,
    });

    expect(result).toEqual({ kind: "terminal", tabId: "tab-claude" });
    expect(insertTerminal).toHaveBeenCalledTimes(1);
    const [tabId, prompt] = insertTerminal.mock.calls[0]!;
    expect(tabId).toBe("tab-claude");
    expect(prompt).not.toMatch(/[\r\n\x00-\x1f\x7f-\x9f]/);
    expect(prompt).toContain("<browser-element>");
    expect(prompt).toContain("</browser-element> Note: Fix the padding on this button");
    expect(showMaviThread).not.toHaveBeenCalled();
    expect(promptShellFallback).not.toHaveBeenCalled();
  });

  it("does not silently inject into a raw shell PTY when only a shell tab is live; offers new Mavi thread or explicit shell", async () => {
    const store = makeMaviStore();
    const showMaviThread = vi.fn();
    const composeMaviThread = vi.fn<
      (message: string, options?: { newWorktree?: boolean; attachments?: readonly MaviAttachmentDraft[] }) => void
    >();
    const insertTerminal = vi.fn<(tabId: string, prompt: string) => string | null>(() => null);
    const shell: RecipientCandidate = { id: "tab-shell", kind: "terminal", launcher: "shell", checkout: REPO, live: true, visible: true };

    // User chooses "mavi"
    const resMavi = await routeElementHandoff(makePayload(), {
      candidates: [shell],
      checkout: REPO,
      maviStore: store,
      showMaviThread,
      composeMaviThread,
      insertTerminal,
      promptShellFallback: async () => "mavi",
    });
    expect(resMavi).toEqual({ kind: "mavi-compose", warning: null });
    expect(insertTerminal).not.toHaveBeenCalled();
    expect(composeMaviThread).toHaveBeenCalledTimes(1);
    const [msg, opts] = composeMaviThread.mock.calls[0]!;
    expect(msg).toContain("<browser-element>");
    expect(opts?.attachments).toHaveLength(1);

    // User chooses "cancel"
    const resCancel = await routeElementHandoff(makePayload(), {
      candidates: [shell],
      checkout: REPO,
      maviStore: store,
      showMaviThread,
      composeMaviThread,
      insertTerminal,
      promptShellFallback: async () => "cancel",
    });
    expect(resCancel).toEqual({ kind: "cancelled" });
    expect(insertTerminal).not.toHaveBeenCalled();

    // User explicitly chooses "shell"
    const resShell = await routeElementHandoff(makePayload(), {
      candidates: [shell],
      checkout: REPO,
      maviStore: store,
      showMaviThread,
      composeMaviThread,
      insertTerminal,
      promptShellFallback: async () => "shell",
    });
    expect(resShell).toEqual({ kind: "terminal", tabId: "tab-shell" });
    expect(insertTerminal).toHaveBeenCalledTimes(1);
  });

  it("enforces MAX_MAVI_ATTACHMENTS (12) and MAX_MAVI_IMAGE_BYTES (5 MiB) with clear warnings", () => {
    const store = makeMaviStore();
    const full: MaviAttachmentDraft[] = Array.from({ length: MAX_MAVI_ATTACHMENTS }, (_, i) => ({
      id: `existing-${i}`,
      path: `/tmp/file-${i}.png`,
      relativePath: null,
      name: `file-${i}.png`,
      kind: "image",
      mimeType: "image/png",
      sizeBytes: 100,
    }));
    store.setDraftAttachments("t1", full);

    const staged = stageElementHandoffInMavi("t1", makePayload(), store, REPO);
    expect(store.draftAttachments["t1"]).toHaveLength(MAX_MAVI_ATTACHMENTS);
    expect(staged.warning).toContain(`${MAX_MAVI_ATTACHMENTS}`);

    // Oversized image (> 5 MiB)
    const oversizedBase64 = "A".repeat(Math.ceil(((MAX_MAVI_IMAGE_BYTES + 64) * 4) / 3));
    const built = buildElementAttachmentDraft(
      { captureMode: "crop", imagePath: null, imageBase64: oversizedBase64 },
      OTHER_REPO,
    );
    expect(built.warning).toContain("5.0 MiB");
    expect(built.draft?.dataBase64).toBeUndefined();
    expect(built.draft?.previewDataUrl).toBeUndefined();
  });
});
