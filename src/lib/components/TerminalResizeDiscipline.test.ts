import { readFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { describe, expect, it } from "vitest";

const here = dirname(fileURLToPath(import.meta.url));
const session = readFileSync(join(here, "TerminalSession.svelte"), "utf8");
const panel = readFileSync(join(here, "TerminalPanel.svelte"), "utf8");

/**
 * The scheduler's own behaviour is in `terminal/fitSchedule.hold.test.ts`; the
 * browser harness (`harness/terminal.html`, "Trailing-edge discipline") measures
 * the PTY resizes on the real components. These pin the wiring that connects
 * the two.
 */
describe("TerminalSession: gestures resize the PTY once, after they settle", () => {
  it("treats the native window's live-resize like a drag", () => {
    expect(session).toContain('window.addEventListener("resize", onWindowResize)');
    expect(session).toContain('window.removeEventListener("resize", onWindowResize)');
    expect(session).toContain('fits.hold("window-resize", FIT_WINDOW_SETTLE_MS)');
  });

  it("fits a font change trailing, not once per slider step", () => {
    const body = session.slice(session.indexOf("function refitAfterMetricsChange"), session.indexOf("function launcherConfig"));
    expect(body).toContain("fits.hold(cause, FIT_FONT_SETTLE_MS)");
    expect(body).not.toContain("fits.settle(");
  });

  it("lets the panel hold every pane's fits before an unzoom", () => {
    expect(session).toMatch(/export function holdFits\(cause: ResizeCause\) \{\s*fits\.hold\(cause, FIT_UNZOOM_SETTLE_MS\);/);
  });
});

describe("TerminalPanel: unzoom and sash drags", () => {
  it("tells every session to hold its fits when the zoom ends, once per change", () => {
    const at = panel.indexOf("let lastZoomedPaneId");
    expect(at).toBeGreaterThan(-1);
    const body = panel.slice(at, at + 700);
    expect(body).toContain("lastZoomedPaneId !== null && zoomed === null");
    expect(body).toContain('session?.holdFits("unzoom")');
  });

  it("coalesces sash pointermoves onto frames and applies the last one on release", () => {
    const body = panel.slice(panel.indexOf("function startSashDrag"), panel.indexOf("function handleSashKeydown"));
    expect(body).toContain("createMoveCoalescer");
    expect(body).toContain("moves.push(");
    expect(body.indexOf("moves.flush()")).toBeLessThan(body.indexOf("sashDragging = false"));
    // Snapshot panesContainerEl geometry once on pointerdown, never inside the coalesced frame or pointermove handler.
    const beforeCoalescer = body.slice(0, body.indexOf("createMoveCoalescer"));
    const afterCoalescer = body.slice(body.indexOf("createMoveCoalescer"));
    expect(beforeCoalescer).toContain("panesContainerEl.getBoundingClientRect()");
    expect(afterCoalescer).not.toContain("getBoundingClientRect");
    // No measurement in the pointermove handler itself.
    const onMove = body.slice(body.indexOf("const onMove"), body.indexOf("const finish"));
    expect(onMove).not.toContain("getBoundingClientRect");
  });

  it("tracks .terminal-panes viewport height via ResizeObserver without re-triggering layout passes", () => {
    expect(panel).toContain("computeConstrainedSplitLayout(splitRoot, activeId, zoomedPaneId, panesViewportHeight)");
    expect(panel).toContain("bind:this={panesViewportEl}");
    const observerAt = panel.indexOf("const viewport = panesViewportEl ?? canvas?.parentElement ?? null;");
    expect(observerAt).toBeGreaterThan(-1);
    const observerBody = panel.slice(observerAt, observerAt + 750);
    expect(observerBody).toContain("entry.contentRect.height");
    expect(observerBody).toContain("untrack(");
  });
});

describe("resize causes name what moved the box", () => {
  it("lets the panel say why it refits a pane, defaulting to a reveal", () => {
    expect(session).toMatch(/export function reveal\(cause: ResizeCause = "reveal", options: \{ focus\?: boolean; preserveFocus\?: boolean \} = \{\}\)/);
    const body = session.slice(session.indexOf("export function reveal("), session.indexOf("export async function openFind"));
    expect(body).toContain("fitNow(cause);");
    expect(body).toContain("fits.settle(undefined, cause);");
    expect(body).not.toContain('fitNow("reveal")');
    expect(body).not.toContain('settle(undefined, "reveal")');
    expect(panel).toMatch(/function revealTab\(\s*id: string,\s*cause: ResizeCause = "reveal",\s*options: \{ focus\?: boolean; preserveFocus\?: boolean \} = \{\},?\s*\)/);
  });

  it("tags a pane zoom as zoom and focuses without bypassing the unzoom hold on unzoom", () => {
    for (const fn of ["function toggleZoomPane()", "function zoomSplitPane("]) {
      const at = panel.indexOf(fn);
      const body = panel.slice(at, panel.indexOf("\n  }\n", at));
      expect(body, fn).toMatch(/revealTab\((activeId|id), "zoom"\)/);
      expect(body, fn).toMatch(/focusTab\((activeId|id)\)/);
      expect(body, fn).not.toContain('"unzoom"');
    }
  });

  it("holds sibling fits before split mutations and skips synchronous reveal fits during layout holds", () => {
    expect(panel).toContain('sessions[paneId]?.holdFits("split")');
    for (const fn of ["async function splitActive(", "async function splitPaneWithNewKind(", "function closeSplit()", "function removePaneFromSplit("]) {
      const at = panel.indexOf(fn);
      const body = panel.slice(at, panel.indexOf("\n  }\n", at));
      expect(body, fn).toContain("holdSplitFits(");
    }
    const revealBody = session.slice(session.indexOf("export function reveal("), session.indexOf("export async function openFind"));
    expect(revealBody).toContain("if (!fits.isHeld(LAYOUT_HOLD_CAUSES))");
  });

  it("does not call a panel toggle beside a pane that stayed on screen a reveal", () => {
    // The toggle's own body: from its signature to its closing brace. (It used to
    // end at `setExplorerOpenTarget`, the function after it, which moved into
    // ExplorerOpenTarget.svelte with the dock explorer rework.)
    const toggleAt = panel.indexOf("function toggleExplorerSidebar()");
    expect(toggleAt).toBeGreaterThan(-1);
    const toggle = panel.slice(toggleAt, panel.indexOf("\n  }\n", toggleAt));
    expect(toggle).toContain('revealTab(activeId, "observer")');
    expect(toggle).not.toMatch(/revealTab\(activeId\)/);
    // revealTab hands the cause on to the session untouched (a remap or a dropped argument re-tags the resize a reveal).
    const revealTab = panel.slice(panel.indexOf("function revealTab("), panel.indexOf("function revealTab(") + 300);
    expect(revealTab).toContain("session.reveal(cause, options)");
    const resize = panel.slice(panel.indexOf("const finish = () => {", panel.indexOf("explorerResizing = true")), panel.indexOf('window.addEventListener("pointermove", onMove);', panel.indexOf("explorerResizing = true")));
    expect(resize).toContain('revealTab(activeId, "drag-settle")');
  });

  it("gives the window's observer-first size change one fit: the session defers the observer's first report", () => {
    expect(session).toContain("observedDeferMs: FIT_OBSERVER_DEFER_MS,");
    expect(session).toContain("`${window.innerWidth}x${window.innerHeight}`");
  });
});
