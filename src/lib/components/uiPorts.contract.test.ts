// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

/**
 * Source contracts for UI fixes carried onto the public line. Components run in
 * the browser harnesses, not under vitest (node, no DOM), so each case pins the
 * guard that closes its defect.
 */
import { readFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { describe, expect, it } from "vitest";

const here = dirname(fileURLToPath(import.meta.url));
const read = (name: string): string => readFileSync(join(here, name), "utf8");
const between = (source: string, from: string, to: string): string => {
  const start = source.indexOf(from);
  const end = source.indexOf(to, start + from.length);
  expect(start, from).toBeGreaterThanOrEqual(0);
  expect(end, to).toBeGreaterThan(start);
  return source.slice(start, end);
};

describe("Manvi approval shortcuts", () => {
  it("answers only from the focused, uncovered pane", () => {
    const card = read("mavi/MaviApproval.svelte");
    const handler = between(card, "function onKeymapAction(", "$effect(");
    expect(handler).toContain("!focused");
    // Under the expanded dock (`inert`) or any other way out of sight: what
    // the check covers is asserted in mavi/onScreen.test.ts.
    expect(handler).toContain("!reachesReader(sectionEl)");
    expect(card).toContain("bind:this={sectionEl}");
    expect(read("mavi/MaviTimeline.svelte")).toMatch(/<MaviApproval[\s\S]*?\{focused\}[\s\S]*?\/>/);
    expect(read("mavi/MaviPane.svelte")).toMatch(/<MaviTimeline\s+\{focused\}/);
  });
});

describe("Manvi find chord", () => {
  it("is taken only for the focused pane in use, before the app's window handler", () => {
    const pane = read("mavi/MaviPane.svelte");
    const registration = between(pane, "registerViewScope({", "</script>");
    for (const guard of ['scope: "view:mavi"', "focused && !showNew && Boolean(timelineRef) && reachesReader(paneEl)", "requireTargetInRoot: true", "allowBodyTarget: true", '"mavi.find_in_thread"']) {
      expect(registration).toContain(guard);
    }
    expect(registration).toContain("timelineRef?.openFind();");
  });
});

describe("split broadcast input", () => {
  it("does not copy one pane's terminal replies or binary reports into the others", () => {
    const panel = read("TerminalPanel.svelte");
    const fanOut = between(panel, "function handlePanePtyInput(", "let recipeBranchSeq");
    expect(fanOut).toMatch(/binary \|\| isTerminalReplyOnly\(data\)\) return;/);
  });

  it("skips panes that wait for an answer, and shows how many", () => {
    const panel = read("TerminalPanel.svelte");
    const waiting = between(panel, "const broadcastWaiting = ", "// Broadcast turns off once");
    expect(waiting).toContain('tabAgentStatuses[id]?.state === "blocked"');
    expect(waiting).toContain('activityToAgentStatus(activity.get(backendId))?.state === "blocked"');
    expect(between(panel, "function handlePanePtyInput(", "let recipeBranchSeq"))
      .toContain("of broadcastRecipients(broadcastTargets, broadcastWaiting, sourceTabId)");
    expect(panel).toContain("{broadcastWaiting.size} waiting for an answer, skipped");
  });

  it("gives each pane a paste in the form it takes", () => {
    const send = between(read("TerminalSession.svelte"), "export function sendRawInput(", "return true;");
    expect(send).toContain("typeRaw(binary ? data : adaptBroadcastInput(data, (term ?? leaving)?.modes.bracketedPasteMode ?? false), binary);");
  });

  it("types nothing of a pasted block into a pane that would run it line by line, and says so", () => {
    const send = between(read("TerminalSession.svelte"), "export function sendRawInput(", "return true;");
    const held = send.indexOf('if (!binary && broadcastLeavesOut(data, (term ?? leaving)?.modes.bracketedPasteMode ?? false)) return "left-out";');
    expect(held).toBeGreaterThan(-1);
    expect(held).toBeLessThan(send.indexOf("typeRaw("));
    const panel = read("TerminalPanel.svelte");
    const fanOut = between(panel, "function handlePanePtyInput(", "let recipeBranchSeq");
    expect(fanOut).toContain('=== "left-out"');
    expect(fanOut).toContain("if (!data.includes(PASTE_START)) return;");
    expect(fanOut).toContain("broadcastLeftOut = leftOut.length > 0 ? leftOutNote(leftOut) : null;");
    expect(between(panel, 'data-testid="terminal-broadcast-banner"', "Turn off")).toContain("{broadcastLeftOut}");
  });

  it("tells the paste question that broadcast is on", () => {
    expect(read("TerminalSession.svelte")).toContain("const plan = planPaste(raw, bracketed, broadcasting);");
  });

  it("asks who receives an answer before the answered pane stops waiting", () => {
    const typed = between(read("TerminalSession.svelte"), "created.onData((data) => {", "created.onBinary(");
    expect(typed.indexOf("onPtyInput?.(data, false)")).toBeGreaterThan(-1);
    expect(typed.indexOf("onPtyInput?.(data, false)")).toBeLessThan(typed.indexOf("sessionActivity.input("));
  });
});

describe("focus moving into another split pane", () => {
  it("shows the pane without taking that focus to its terminal", () => {
    const panel = read("TerminalPanel.svelte");
    expect(panel).toContain("if (activeId !== tab.id) selectTab(tab.id, false, true);");
    expect(panel).toContain("arrivedByFocus={() => focusArrivalId === tab.id}");
    // Any other way of selecting a tab focuses its terminal, as does a later reveal of this one.
    expect(between(panel, "function selectTab(", "zoomedPaneId = null")).toContain("focusArrivalId = byFocus ? id : null;");
    expect(between(panel, "const revealedId = $derived", "settleExplorerFocus();\n    });"))
      .toMatch(/revealTab\(id\);\s*focusArrivalId = null;/);
    const reveal = between(read("TerminalSession.svelte"), "export function reveal(", "export async function openFind");
    const kept = reveal.indexOf("else if (untrack(() => arrivedByFocus?.()) || isTypingBesideTerminal(document.activeElement, container?.closest(\"[data-pane-id]\"))) return;");
    // The bypass prompt's safer answer still comes first; the find box and the terminal come after.
    expect(kept).toBeGreaterThan(reveal.indexOf("if (awaitingAcknowledgement)"));
    expect(kept).toBeLessThan(reveal.indexOf("findInput?.focus()"));
  });
});

describe("task board card reads", () => {
  it("lets only the newest verdict, lineage and readiness reads draw", () => {
    const board = read("TaskBoard.svelte");
    const reads = between(board, "async function loadVerdicts(", "function loadCardReads(");
    expect(reads.match(/ticket === cardTicket/g)).toHaveLength(3);
    expect(reads).not.toContain("generation === revision && !disposed");
    expect(board).toContain("const ticket = ++cardTicket;");
  });
});

describe("runner panel reads", () => {
  it("does not draw a previous repository's sessions after a newer read", () => {
    const panel = read("runners/RunnersPanel.svelte");
    const refresh = between(panel, "async function refreshAll()", "async function handleAddRunner");
    expect(refresh.match(/ticket !== refreshTicket\) return;/g)).toHaveLength(2);
    expect(refresh).toContain("if (ticket === refreshTicket) loading = false;");
  });
});

describe("open file after HEAD moves", () => {
  it("reads the open file again when HEAD moves under an unchanged status", () => {
    const viewer = read("FileViewer.svelte");
    const effect = between(viewer, "const loadKeys = new Map", "void loadDocument(repo, path, { force: true })");
    expect(effect).toContain("$currentHeadTip");
    expect(effect).toContain("${head}");
  });
});

describe("detached windows", () => {
  it("mounts the prompt, toast and tooltip hosts their panels rely on", () => {
    const shell = read("PopoutShell.svelte");
    for (const host of ["<PromptModal />", "<ToastContainer />", "<Tooltip />"]) {
      expect(shell).toContain(host);
    }
  });

  it("opens a detached diff on the diff it was popped out of", () => {
    const button = between(read("DiffViewer.svelte"), 'data-testid="diff-popout-btn"', "</button>");
    expect(button).toContain("selection: popoutSelectionFrom($repoStore)");
    const shell = read("PopoutShell.svelte");
    expect(shell).toContain("openPopoutSelection(repoStore, selection, {");
    expect(shell).toContain("ready: whenMainReady,");
    const backend = readFileSync(join(here, "../../../src-tauri/src/desktop/popout.rs"), "utf8");
    expect(shell).toContain('.listen("popout-show-selection"');
    expect(backend).toContain('SHOW_AGAIN_EVENT: &str = "popout-show-selection"');
  });

  it("reports a window that did not open, and offers none from inside a detached one", () => {
    const viewer = read("DiffViewer.svelte");
    expect(between(viewer, 'data-testid="diff-popout-btn"', "</button>")).toContain(
      'openPopoutOrReport("diff", $currentRepoPath, toastStore.error,',
    );
    expect(viewer).toMatch(/\{#if !detached\}\s*<button[^>]*data-testid="diff-popout-btn"/);
    expect(between(read("TerminalPanel.svelte"), "onPopout={", "{onClose}")).toMatch(
      /^onPopout=\{detached\s*\? undefined\s*: \(\) => void openPopoutOrReport\("terminal", repoPath, toastStore\.error\)\}/,
    );
    expect(read("PopoutShell.svelte").match(/detached: true/g)).toHaveLength(2);
  });
});

describe("Manvi rail Enter", () => {
  it("leaves Enter on a rail control to that control", () => {
    const rail = read("mavi/MaviRail.svelte");
    const handler = between(rail, "function handleRailKeydown(", "async function startRename");
    expect(handler).toContain('closest?.("button, a")');
    expect(handler).toContain('event.key === "Enter" && !isInput && !onControl');
  });
});

describe("Manvi review of a pending question", () => {
  it("tracks and reviews open question cards as well as approvals", () => {
    const pane = read("mavi/MaviPane.svelte");
    expect(pane).toContain('.mavi-question[data-state="open"][data-request]');
    expect(between(pane, "function reviewApproval()", "async function resume()")).toContain("PENDING_PROMPT");
    expect(pane).toContain("querySelectorAll<HTMLElement>(PENDING_PROMPT)) observer.observe(el)");
  });
});

describe("screen reader mode terminal keys", () => {
  it("keeps a written Shift+Tab inside the terminal", () => {
    const session = read("TerminalSession.svelte");
    const hook = between(session, "created.onKey(", "created.on");
    expect(hook).toContain("screenReaderMode !== true) return;");
    expect(hook).toContain('if (domEvent.key === "Tab") domEvent.preventDefault();');
  });
});

describe("workspace import list keys", () => {
  it("keys a repository by its folder and a server as the backend de-duplicates it", () => {
    const modal = read("settings/WorkspaceImportModal.svelte");
    expect(modal).toContain("{#each rows as row (row.path)}");
    expect(modal).toContain("(`${mcp.source}\\u0000${mcp.name}\\u0000${mcp.command}`)");
  });
});

describe("terminal font family change", () => {
  it("refits the grid to the new cell size", () => {
    const session = read("TerminalSession.svelte");
    expect(between(session, "function applyTheme()", "appliedTheme = next;")).toContain('refitAfterMetricsChange("font")');
  });
});

describe("toast layer", () => {
  it("stacks toasts above dialogs and prompts", () => {
    expect(read("ToastContainer.svelte")).toContain("z-index: {LAYERS.TOAST};");
  });
});

describe("op snapshot undo review", () => {
  it("says that branches and tags created since the snapshot are deleted", () => {
    const viewer = read("ReflogViewer.svelte");
    const review = between(viewer, "{#if reviewingOp}", "Allow this undo to discard");
    expect(review).toContain('data-testid="op-undo-deletes-notice"');
    expect(review).toContain("Branches and tags created after this snapshot are deleted");
  });
});
