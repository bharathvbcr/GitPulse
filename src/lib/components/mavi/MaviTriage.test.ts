import { readFileSync } from "node:fs";
import { afterEach, describe, expect, it, vi } from "vitest";
import { render } from "svelte/server";
import MaviApproval from "./MaviApproval.svelte";
import MaviChanges from "./MaviChanges.svelte";
import MaviQuestion from "./MaviQuestion.svelte";
import MaviRail from "./MaviRail.svelte";
import {
  JSON_PREVIEW_LIMIT,
  TRIAGE_REQUEST_SELECTOR,
  buildJsonPayloadView,
  createMaviKeymapRouter,
  findTriageTarget,
  formatPayloadSize,
  isMaviViewVisible,
  isOpenQuestionTool,
  resolveFocusedApprovalAction,
  type MaviApprovalAction,
  type TriageTargetElement,
} from "../../mavi/triageRouting";
import { dispatchKeymapSurfaceAction, KEYMAP_ACTION_EVENT } from "../../stores/keymapStore";
import type { ThreadState, ToolItem } from "../../mavi/types";
import { fallbackHostPlatform, type HostOS } from "../../platform";
import { resetHostPlatformForTests } from "../../stores/platformStore";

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

  it("guards keyboard answers behind Cmd/Ctrl chords in source", () => {
    const source = readFileSync(new URL("./MaviApproval.svelte", import.meta.url), "utf8");
    expect(source).toContain("const mod = event.metaKey || event.ctrlKey;");
    expect(source).toContain("if (!mod || event.altKey || event.shiftKey) return;");
    expect(source).toContain('void answer(denying ? "deny" : "allow");');
    expect(source).toContain('event.key === "Backspace" || event.key === "Delete"');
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

function makeTool(overrides: Partial<ToolItem>): ToolItem {
  return {
    kind: "tool",
    id: "t-1",
    turn: 1,
    name: "WebFetch",
    input: { url: "https://example.com" },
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
    ...overrides,
  };
}

function makeQuestionTool(requestId: string, state: "open" | "allowed" | "denied" = "open"): ToolItem {
  return makeTool({
    id: `q-${requestId}`,
    name: "AskUserQuestion",
    input: {
      questions: [
        {
          question: "How should macro nodes be traversed?",
          header: "Traversal",
          options: [
            { label: "Inline", description: "Include expanded edges" },
            { label: "Collapse", description: "Group under call-site" },
          ],
          multiSelect: false,
        },
      ],
    },
    status: state === "denied" ? "denied" : state === "allowed" ? "ok" : "running",
    approval: {
      requestId,
      state,
      reason: null,
    },
  });
}

describe("Centralized Mavi triage routing", () => {
  it("registers exactly one KEYMAP_ACTION_EVENT listener in MaviView and removes per-card listener from MaviApproval", () => {
    const approvalSource = readFileSync(new URL("./MaviApproval.svelte", import.meta.url), "utf8");
    expect(approvalSource).not.toContain("KEYMAP_ACTION_EVENT");
    expect(approvalSource).toContain("export function handleAction(");

    const bus = new EventTarget();
    const addSpy = vi.spyOn(bus, "addEventListener");
    const removeSpy = vi.spyOn(bus, "removeEventListener");

    let focusedPaneId = "pane-2";
    let visible = true;
    const pane1 = { handleApprovalAction: vi.fn((_action: MaviApprovalAction) => true) };
    const pane2 = { handleApprovalAction: vi.fn((_action: MaviApprovalAction) => true) };
    const panes: Record<string, typeof pane1> = { "pane-1": pane1, "pane-2": pane2 };

    const dispose = createMaviKeymapRouter({
      target: bus,
      isVisible: () => visible,
      getFocusedPane: () => panes[focusedPaneId],
    });

    expect(addSpy).toHaveBeenCalledTimes(1);
    expect(addSpy).toHaveBeenCalledWith(KEYMAP_ACTION_EVENT, expect.any(Function));

    // Focused pane receives mavi.approve; unfocused pane is never touched.
    expect(dispatchKeymapSurfaceAction("mavi.approve", bus)).toBe(true);
    expect(pane2.handleApprovalAction).toHaveBeenCalledWith("mavi.approve");
    expect(pane1.handleApprovalAction).not.toHaveBeenCalled();

    // Switching focus routes mavi.deny only to the newly focused pane.
    focusedPaneId = "pane-1";
    expect(dispatchKeymapSurfaceAction("mavi.deny", bus)).toBe(true);
    expect(pane1.handleApprovalAction).toHaveBeenCalledWith("mavi.deny");
    expect(pane2.handleApprovalAction).toHaveBeenCalledTimes(1);

    // Hidden / inert view blocks both mavi.approve and mavi.deny.
    visible = false;
    expect(dispatchKeymapSurfaceAction("mavi.approve", bus)).toBe(false);
    expect(dispatchKeymapSurfaceAction("mavi.deny", bus)).toBe(false);
    expect(pane1.handleApprovalAction).toHaveBeenCalledTimes(1);

    // Unrelated actions are ignored even when visible.
    visible = true;
    expect(dispatchKeymapSurfaceAction("diff.next_hunk", bus)).toBe(false);
    expect(pane1.handleApprovalAction).toHaveBeenCalledTimes(1);

    // Already-prevented events are ignored.
    const prevented = new CustomEvent(KEYMAP_ACTION_EVENT, { detail: { action: "mavi.approve" }, cancelable: true });
    prevented.preventDefault();
    bus.dispatchEvent(prevented);
    expect(pane1.handleApprovalAction).toHaveBeenCalledTimes(1);

    // Missing focused pane or pane returning false does not consume event.
    focusedPaneId = "pane-missing";
    expect(dispatchKeymapSurfaceAction("mavi.approve", bus)).toBe(false);
    panes["pane-empty"] = { handleApprovalAction: vi.fn(() => false) };
    focusedPaneId = "pane-empty";
    expect(dispatchKeymapSurfaceAction("mavi.approve", bus)).toBe(false);

    dispose();
    expect(removeSpy).toHaveBeenCalledTimes(1);
    expect(dispatchKeymapSurfaceAction("mavi.approve", bus)).toBe(false);
  });

  it("checks document visibility and inert/hidden ancestors via isMaviViewVisible", () => {
    const visibleEl = { closest: () => null };
    const inertEl = { closest: (sel: string) => (sel.includes("[inert]") ? {} : null) };
    expect(isMaviViewVisible(visibleEl)).toBe(true);
    expect(isMaviViewVisible(visibleEl, "visible")).toBe(true);
    expect(isMaviViewVisible(visibleEl, "hidden")).toBe(false);
    expect(isMaviViewVisible(inertEl, "visible")).toBe(false);
    expect(isMaviViewVisible(null, "visible")).toBe(false);
  });

  it("scrolls and focuses an off-screen approval card without answering, then executes once on screen", () => {
    const question = makeQuestionTool("req-q1");
    const approval = makeTool({ id: "t-a1", approval: { requestId: "req-a1", state: "open", reason: null } });
    expect(isOpenQuestionTool(question)).toBe(true);
    expect(isOpenQuestionTool(approval)).toBe(false);

    const scrollTo = vi.fn();
    const execute = vi.fn(() => true);

    // Off-screen: skips question, scrolls to oldest non-question approval without executing.
    const offScreenHandled = resolveFocusedApprovalAction([question, approval], new Set(), { scrollTo, execute });
    expect(offScreenHandled).toBe(true);
    expect(scrollTo).toHaveBeenCalledWith("req-a1");
    expect(execute).not.toHaveBeenCalled();

    // On-screen: executes approve/deny flow on req-a1.
    const onScreenHandled = resolveFocusedApprovalAction([question, approval], new Set(["req-a1"]), { scrollTo, execute });
    expect(onScreenHandled).toBe(true);
    expect(execute).toHaveBeenCalledWith("req-a1");

    // Question-only thread: never answered via mavi.approve / mavi.deny.
    scrollTo.mockClear();
    execute.mockClear();
    expect(resolveFocusedApprovalAction([question], new Set(["req-q1"]), { scrollTo, execute })).toBe(false);
    expect(scrollTo).not.toHaveBeenCalled();
    expect(execute).not.toHaveBeenCalled();
  });

  it("emits data-triage-request on MaviApproval and open MaviQuestion only, and finds triage targets", () => {
    const openApproval = makeTool({ approval: { requestId: "req-app", state: "open", reason: null } });
    const approvalHtml = render(MaviApproval, {
      props: { tool: openApproval, root: "/repo", onAnswer: async () => {} },
    }).body;
    expect(approvalHtml).toContain('data-triage-request="req-app"');

    const openQuestion = makeQuestionTool("req-q-open", "open");
    const openQuestionHtml = render(MaviQuestion, {
      props: { tool: openQuestion, onSubmit: async () => {}, onDecline: async () => {} },
    }).body;
    expect(openQuestionHtml).toContain('data-triage-request="req-q-open"');

    const answeredQuestion = makeQuestionTool("req-q-done", "allowed");
    const answeredQuestionHtml = render(MaviQuestion, {
      props: { tool: answeredQuestion },
    }).body;
    expect(answeredQuestionHtml).not.toContain("data-triage-request");

    // Verify MaviPane observes [data-triage-request] rather than .mavi-approval[data-request].
    const paneSource = readFileSync(new URL("./MaviPane.svelte", import.meta.url), "utf8");
    expect(paneSource).toContain("TRIAGE_REQUEST_SELECTOR");
    expect(paneSource).not.toContain(".mavi-approval[data-request]");

    // Verify findTriageTarget selects exact requestId, else first off-screen card, else first card.
    const makeEl = (id: string): TriageTargetElement => ({
      dataset: { triageRequest: id },
      scrollIntoView: vi.fn(),
      focus: vi.fn(),
    });
    const elQ = makeEl("req-q-open");
    const elA = makeEl("req-app");
    const root = {
      querySelectorAll: (selector: string) => (selector === TRIAGE_REQUEST_SELECTOR ? [elQ, elA] : []),
    };
    expect(findTriageTarget(root, new Set(["req-q-open"]))).toBe(elA);
    expect(findTriageTarget(root, new Set(["req-q-open", "req-app"]))).toBe(elQ);
    expect(findTriageTarget(root, new Set(["req-q-open", "req-app"]), "req-app")).toBe(elA);
    expect(findTriageTarget(root, new Set(["req-q-open"]), "req-missing")).toBe(elA);
    expect(findTriageTarget(null, new Set())).toBeNull();
    expect(findTriageTarget({ querySelectorAll: () => [] }, new Set())).toBeNull();
  });

  it("replaces silent 2000-char JSON slicing with bounded preview, size/truncation badges, and full JSON inspector", () => {
    const tailMarker = "END_OF_LARGE_PAYLOAD_MARKER_9999";
    const largeInput = {
      url: "https://doc.rust-lang.org/nightly/std/simd/struct.Simd.html",
      method: "GET",
      payload: "x".repeat(JSON_PREVIEW_LIMIT + 600),
      tail: tailMarker,
    };
    const view = buildJsonPayloadView(largeInput);
    expect(view.truncated).toBe(true);
    expect(view.preview.length).toBe(JSON_PREVIEW_LIMIT + 1);
    expect(view.preview.endsWith("…")).toBe(true);
    expect(view.preview).not.toContain(tailMarker);
    expect(view.raw).toContain(tailMarker);
    expect(view.sizeLabel).toMatch(/^\d+\.\d KB JSON$/);

    expect(formatPayloadSize(512)).toBe("512 B JSON");
    expect(formatPayloadSize(2048)).toBe("2.0 KB JSON");
    expect(formatPayloadSize(2 * 1024 * 1024)).toBe("2.0 MB JSON");

    const largeTool = makeTool({
      name: "WebFetch",
      input: largeInput,
      approval: { requestId: "req-large", state: "open", reason: null },
    });
    const { body } = render(MaviApproval, {
      props: { tool: largeTool, root: "/repo", onAnswer: async () => {} },
    });
    expect(body).toContain('data-testid="mavi-json-size-badge"');
    expect(body).toContain(view.sizeLabel);
    expect(body).toContain('data-testid="mavi-json-truncated-badge"');
    expect(body).toContain("Truncated");
    expect(body).toContain('data-testid="mavi-json-inspect-toggle"');
    expect(body).toContain("Inspect input");
    expect(body).toContain('data-testid="mavi-json-preview"');

    // Small payload does not show truncation badge.
    const smallTool = makeTool({
      name: "WebFetch",
      input: { url: "https://example.com" },
      approval: { requestId: "req-small", state: "open", reason: null },
    });
    const smallBody = render(MaviApproval, {
      props: { tool: smallTool, root: "/repo", onAnswer: async () => {} },
    }).body;
    expect(smallBody).toContain('data-testid="mavi-json-size-badge"');
    expect(smallBody).not.toContain('data-testid="mavi-json-truncated-badge"');
  });
});

