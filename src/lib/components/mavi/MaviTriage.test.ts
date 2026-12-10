import { readFileSync } from "node:fs";
import { afterEach, describe, expect, it } from "vitest";
import { render } from "svelte/server";
import MaviApproval from "./MaviApproval.svelte";
import MaviChanges from "./MaviChanges.svelte";
import MaviRail from "./MaviRail.svelte";
import type { ThreadState, ToolItem } from "../../mavi/types";
import {
  APPROVAL_MOUNT_QUIET_MS,
  canHandleApprovalKeymap,
  findReviewTarget,
  isAllowDisarmed,
  PENDING_REQUEST_SELECTOR,
  type ApprovalCardElementLike,
} from "../../mavi/approvalGuards";
import { fallbackHostPlatform, type HostOS } from "../../platform";
import { resetHostPlatformForTests } from "../../stores/platformStore";

function mockCardElement(opts: {
  inert?: boolean;
  paneFocused?: boolean;
  rect?: { width: number; height: number; top: number; bottom: number; left: number; right: number };
} = {}): ApprovalCardElementLike {
  const {
    inert = false,
    paneFocused = true,
    rect = { width: 320, height: 120, top: 100, bottom: 220, left: 40, right: 360 },
  } = opts;
  return {
    closest(selector: string) {
      if (selector === "[inert]") return inert ? {} : null;
      if (selector === '[data-pane-focused="true"]') return paneFocused ? {} : null;
      return null;
    },
    getBoundingClientRect: () => rect,
  };
}

describe("MaviApproval keyboard triage", () => {
  const sampleTool: ToolItem = {
    kind: "tool",
    id: "tool-1",
    turn: 1,
    name: "Bash",
    input: { command: "git status", description: "Check tree" },
    partialInput: "",
    status: "running",
    result: "",
    patch: null,
    parentId: null,
    approval: {
      requestId: "req-1",
      state: "open",
      reason: null,
    },
    background: false,
    startedAt: null,
  };

  afterEach(() => resetHostPlatformForTests());

  // The keycaps follow the host platform, so each OS is pinned rather than
  // inherited from whatever machine runs the suite: a Linux runner reads
  // "Ctrl+↵", which a macOS-only expectation never saw.
  it.each<[HostOS, string, string]>([
    ["macos", "⌘↵", "⌘⌫"],
    ["linux", "Ctrl+↵", "Ctrl+⌫"],
    ["windows", "Ctrl+↵", "Ctrl+⌫"],
  ])("renders guarded modifier keycaps for Allow and Deny on %s", (os, allowKeys, denyKeys) => {
    resetHostPlatformForTests({ ...fallbackHostPlatform(), os });
    const { body } = render(MaviApproval, {
      props: {
        tool: sampleTool,
        root: "/repo",
        onAnswer: async () => {},
      },
    });
    expect(body).toContain("Allow");
    expect(body).toContain("Deny");
    expect(body).toContain(allowKeys);
    expect(body).toContain(denyKeys);
  });

  it("renders Deny as the primary safe default action ahead of Allow", () => {
    const { body } = render(MaviApproval, {
      props: {
        tool: sampleTool,
        root: "/repo",
        onAnswer: async () => {},
      },
    });
    const denyIdx = body.indexOf("Deny");
    const allowIdx = body.indexOf("Allow");
    expect(denyIdx).toBeGreaterThan(-1);
    expect(allowIdx).toBeGreaterThan(denyIdx);
    // Primary variant belongs to Deny, not Allow.
    const primaryBtn = body.slice(body.indexOf('data-variant="primary"'), body.indexOf("</button>", body.indexOf('data-variant="primary"')));
    expect(primaryBtn).toContain("Deny");
    expect(primaryBtn).not.toContain("Allow");
  });

  it("disarms Allow when tool.approval.hiddenBytes is defined", () => {
    const hiddenTool: ToolItem = {
      ...sampleTool,
      approval: {
        requestId: "req-hidden",
        state: "open",
        reason: null,
        hiddenBytes: 65536,
      },
    };
    expect(isAllowDisarmed(sampleTool)).toBe(false);
    expect(isAllowDisarmed(hiddenTool)).toBe(true);
    expect(isAllowDisarmed({ approval: null })).toBe(false);

    const { body } = render(MaviApproval, {
      props: {
        tool: hiddenTool,
        root: "/repo",
        onAnswer: async () => {},
      },
    });
    expect(body).toContain("65,536 bytes");
    expect(body).toMatch(/<button[^>]*disabled[^>]*>[\s\S]*?Allow/);
    expect(body).not.toMatch(/<button[^>]*data-variant="primary"[^>]*disabled/);
  });

  it("guards keyboard answers behind Cmd/Ctrl chords, Escape deny, and focus/inert/quiet checks in source", () => {
    const source = readFileSync(new URL("./MaviApproval.svelte", import.meta.url), "utf8");
    expect(source).toContain("const mod = event.metaKey || event.ctrlKey;");
    expect(source).toContain("if (!mod || event.altKey || event.shiftKey) return;");
    expect(source).toContain('void answer(denying ? "deny" : "allow");');
    expect(source).toContain('event.key === "Backspace" || event.key === "Delete"');
    expect(source).toContain("bind:this={cardEl}");
    expect(source).toContain("canHandleApprovalKeymap(cardEl, mountedAt");
    expect(source).toContain('if (decision === "allow" && allowDisarmed) return;');
    expect(source).toContain('if (event.key === "Escape")');
    expect(source).toContain('void answer("deny");');
  });

  it("blocks global keymap shortcuts when unfocused, inert, off-screen, or within 400ms of mounting", () => {
    const viewport = { innerWidth: 1280, innerHeight: 800 };
    const mountedAt = 1000;
    const readyNow = mountedAt + APPROVAL_MOUNT_QUIET_MS;

    expect(canHandleApprovalKeymap(undefined, mountedAt, readyNow, viewport)).toBe(false);
    expect(canHandleApprovalKeymap(mockCardElement({ paneFocused: false }), mountedAt, readyNow, viewport)).toBe(false);
    expect(canHandleApprovalKeymap(mockCardElement({ inert: true }), mountedAt, readyNow, viewport)).toBe(false);
    expect(canHandleApprovalKeymap(mockCardElement(), mountedAt, mountedAt + 399, viewport)).toBe(false);
    expect(
      canHandleApprovalKeymap(
        mockCardElement({ rect: { width: 0, height: 0, top: 0, bottom: 0, left: 0, right: 0 } }),
        mountedAt,
        readyNow,
        viewport,
      ),
    ).toBe(false);
    expect(
      canHandleApprovalKeymap(
        mockCardElement({ rect: { width: 320, height: 120, top: 900, bottom: 1020, left: 40, right: 360 } }),
        mountedAt,
        readyNow,
        viewport,
      ),
    ).toBe(false);
    expect(
      canHandleApprovalKeymap(
        mockCardElement({ rect: { width: 320, height: 120, top: -150, bottom: -30, left: 40, right: 360 } }),
        mountedAt,
        readyNow,
        viewport,
      ),
    ).toBe(false);
    expect(canHandleApprovalKeymap(mockCardElement(), mountedAt, readyNow, viewport)).toBe(true);
    expect(canHandleApprovalKeymap(mockCardElement(), mountedAt, readyNow)).toBe(true);
  });
});

describe("MaviPane review tracking for approvals and questions", () => {
  it("observes and targets both .mavi-approval[data-request] and .mavi-question[data-request]", () => {
    expect(PENDING_REQUEST_SELECTOR).toContain(".mavi-approval[data-request]");
    expect(PENDING_REQUEST_SELECTOR).toContain(".mavi-question[data-request]");

    const paneSource = readFileSync(new URL("./MaviPane.svelte", import.meta.url), "utf8");
    expect(paneSource).toContain("PENDING_REQUEST_SELECTOR");
    expect(paneSource).toContain("findReviewTarget(");
    expect(paneSource).toContain(".mavi-question[data-request]");
  });

  it("picks off-screen open MaviQuestion cards while skipping answered ones", () => {
    const answeredQ = { dataset: { request: "q-answered" } };
    const openQ = { dataset: { request: "q-open" } };
    const openApproval = { dataset: { request: "a-open" } };
    const cards = [answeredQ, openQ, openApproval];

    // Answered question is off-screen, but only q-open and a-open are open.
    expect(findReviewTarget(cards, new Set(["q-open", "a-open"]), new Set())).toBe(openQ);
    // Once openQ scrolls into view, Review advances to the remaining off-screen card.
    expect(findReviewTarget(cards, new Set(["q-open", "a-open"]), new Set(["q-open"]))).toBe(openApproval);
    // If all open cards are already on screen, Review falls back to the first open card.
    expect(findReviewTarget(cards, new Set(["q-open"]), new Set(["q-open"]))).toBe(openQ);
    // If openIds is empty, falls back to cards directly.
    expect(findReviewTarget([openQ], new Set(), new Set())).toBe(openQ);
  });
});

describe("MaviRail keyboard navigation", () => {
  it("renders without crashing and binds j/k/Arrow/Enter handlers", () => {
    const { body } = render(MaviRail, {
      props: {
        onNew: () => {},
        onOpen: () => {},
      },
    });
    expect(body).toContain('aria-label="Mavi threads"');

    const source = readFileSync(new URL("./MaviRail.svelte", import.meta.url), "utf8");
    expect(source).toContain("stepRailThreadKey");
    expect(source).toContain('lower === "j"');
    expect(source).toContain('lower === "k"');
    expect(source).toContain('event.key === "ArrowDown"');
    expect(source).toContain('event.key === "ArrowUp"');
    expect(source).toContain('event.key === "Enter"');
  });
});

describe("MaviChanges cross-worktree actions", () => {
  it("renders Open in Explorer, Open in Diff, and Open in editor even when root differs from currentRepoPath", () => {
    const thread: ThreadState = {
      items: [
        {
          kind: "tool",
          id: "t-edit",
          turn: 1,
          name: "Edit",
          input: {
            file_path: "/other/worktree/src/app.ts",
            old_string: "const a = 1;",
            new_string: "const a = 2;",
          },
          partialInput: "",
          status: "ok",
          result: "",
          patch: [
            {
              oldStart: 12,
              oldLines: 1,
              newStart: 12,
              newLines: 1,
              lines: ["-const a = 1;", "+const a = 2;"],
            },
          ],
          parentId: null,
          approval: null,
          background: false,
          startedAt: null,
        },
      ],
      turn: 1,
      conversationId: null,
      model: null,
      permissionMode: null,
      cwd: "/other/worktree",
      agentVersion: null,
      activity: null,
      costUsd: 0,
      backgroundTasks: [],
      lineAt: null,
      turnFiles: {},
      stderr: [],
      ended: null,
      lastSeq: 1,
    };

    const { body } = render(MaviChanges, {
      props: {
        thread,
        root: "/other/worktree",
        sessionId: "sess-1",
        focus: "src/app.ts",
        onHide: () => {},
      },
    });

    expect(body).toContain('data-testid="mavi-change-open-explorer"');
    expect(body).toContain('data-testid="mavi-change-open-diff"');
    expect(body).toContain('data-testid="mavi-change-open-editor"');
    expect(body).toContain("Open in Explorer");
    expect(body).toContain("Open in Diff");
    expect(body).toContain("Open in editor");

    const source = readFileSync(new URL("./MaviChanges.svelte", import.meta.url), "utf8");
    expect(source).toContain("let canOpen = $derived(Boolean(root));");
    expect(source).not.toContain("root === $currentRepoPath");
    expect(source).toContain("openInPreferredEditor(root, change.path, { line })");
  });
});
